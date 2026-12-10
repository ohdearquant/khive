use std::collections::{BTreeMap, BTreeSet};

use khive_types::{endpoint_matches, EdgeRelation, EntityKind, EntityTypeRegistry};

use crate::{extract::index_declarations, ExtractError, OntologySpec, RawDecl, SpecError};

/// A stored territory row supplied by the caller after its ordinary read checks.
/// This pure value confers no authority to read or link a database record.
#[derive(Clone, Debug, PartialEq)]
pub struct TerritoryAnchor {
    pub namespace: String,
    pub name: String,
    pub kind: EntityKind,
    pub entity_type: String,
    pub position: Option<[f64; 2]>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GoalReferenceStatus {
    Anchored,
    Unknown,
    MissingPosition,
    NonFinitePosition,
}

/// One distinct, exact source reference in the selected territory namespace.
/// Every known reference denotes `depends_on` with runtime dependency metadata,
/// including a target that cannot supply a position. Unknown references remain
/// source evidence; they do not identify a stored endpoint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GoalReference {
    pub name: String,
    pub status: GoalReferenceStatus,
}

/// A goal is retained even when none of its recorded references can position it.
#[derive(Clone, Debug, PartialEq)]
pub struct GoalPlacement<'a> {
    pub goal: &'a RawDecl,
    pub territory_namespace: &'a str,
    pub position: Option<[f64; 2]>,
    /// Exact-name order, independent of reference or territory input order.
    pub references: Vec<GoalReference>,
}

#[derive(Debug, thiserror::Error)]
pub enum GoalOverlayError {
    #[error(transparent)]
    Source(#[from] ExtractError),
    #[error(transparent)]
    Ontology(#[from] SpecError),
    #[error("the territory namespace must not be blank")]
    BlankTerritoryNamespace,
    #[error("goal {name:?} has non-goal kind {kind:?}")]
    NotGoal { name: String, kind: String },
    #[error("a goal name must not be blank")]
    BlankGoalName,
    #[error("a territory declaration name must not be blank")]
    BlankTerritoryName,
    #[error("duplicate territory declaration {name:?} in the selected namespace")]
    DuplicateTerritoryName { name: String },
    #[error(
        "goal {goal:?} cannot depend on territory declaration {target:?} ({kind:?}/{entity_type})"
    )]
    ForbiddenTarget {
        goal: String,
        target: String,
        kind: EntityKind,
        entity_type: String,
    },
}

/// Place formal goals at the centroid of their sorted, distinct, known references
/// with finite stored coordinates. Coordinates stay in the territory's frame:
/// no layout, normalization, embedding, or territory mutation is performed.
///
/// Goals use the scanner's record shape but are validated separately from the
/// five declaration kinds accepted by `FormalExtractor`. Namespace and reference
/// names match exactly. No prefix, alias, case-folding, or fallback scope lookup
/// is performed. The returned records borrow the untouched source goals.
pub fn overlay_goals<'a>(
    goals: &'a [RawDecl],
    territory_namespace: &'a str,
    territory: &[TerritoryAnchor],
) -> Result<Vec<GoalPlacement<'a>>, GoalOverlayError> {
    if territory_namespace.trim().is_empty() {
        return Err(GoalOverlayError::BlankTerritoryNamespace);
    }
    index_declarations(goals)?;
    let builtin = EntityTypeRegistry::builtin();
    for goal in goals {
        if goal.name.trim().is_empty() {
            return Err(GoalOverlayError::BlankGoalName);
        }
        let is_goal = builtin
            .resolve(EntityKind::Concept, Some(goal.kind.trim()))
            .is_ok_and(|kind| kind.entity_type.as_deref() == Some("goal"));
        if !is_goal {
            return Err(GoalOverlayError::NotGoal {
                name: goal.name.clone(),
                kind: goal.kind.clone(),
            });
        }
    }
    let mut by_name = BTreeMap::new();
    for anchor in territory
        .iter()
        .filter(|anchor| anchor.namespace == territory_namespace)
    {
        if anchor.name.trim().is_empty() {
            return Err(GoalOverlayError::BlankTerritoryName);
        }
        if by_name.insert(anchor.name.as_str(), anchor).is_some() {
            return Err(GoalOverlayError::DuplicateTerritoryName {
                name: anchor.name.clone(),
            });
        }
    }
    let ontology = OntologySpec::formal_math()?;
    goals
        .iter()
        .map(|goal| {
            let mut positions = Vec::new();
            let mut references = Vec::new();
            for name in goal.refs.iter().collect::<BTreeSet<_>>() {
                let status = if let Some(anchor) = by_name.get(name.as_str()) {
                    let allowed = ontology.relations().edge_rules.iter().any(|rule| {
                        rule.relation == EdgeRelation::DependsOn
                            && endpoint_matches(&rule.source, "entity", "concept", Some("goal"))
                            && endpoint_matches(
                                &rule.target,
                                "entity",
                                anchor.kind.name(),
                                Some(&anchor.entity_type),
                            )
                    });
                    if !allowed {
                        return Err(GoalOverlayError::ForbiddenTarget {
                            goal: goal.name.clone(),
                            target: anchor.name.clone(),
                            kind: anchor.kind,
                            entity_type: anchor.entity_type.clone(),
                        });
                    }
                    match anchor.position {
                        Some(position) if position.iter().all(|axis| axis.is_finite()) => {
                            positions.push(position);
                            GoalReferenceStatus::Anchored
                        }
                        Some(_) => GoalReferenceStatus::NonFinitePosition,
                        None => GoalReferenceStatus::MissingPosition,
                    }
                } else {
                    GoalReferenceStatus::Unknown
                };
                references.push(GoalReference {
                    name: name.clone(),
                    status,
                });
            }
            Ok(GoalPlacement {
                goal,
                territory_namespace,
                position: (!positions.is_empty()).then(|| centroid(&positions)),
                references,
            })
        })
        .collect()
}

fn centroid(positions: &[[f64; 2]]) -> [f64; 2] {
    std::array::from_fn(|axis| {
        let count = positions.len() as f64;
        let sum = positions.iter().map(|position| position[axis]).sum::<f64>();
        if sum.is_finite() {
            return sum / count;
        }
        // Scaling only the arithmetic avoids overflowing a finite centroid.
        // The final multiplication restores the exact input coordinate frame.
        let scale = positions
            .iter()
            .map(|position| position[axis].abs())
            .fold(0.0_f64, f64::max);
        if scale == 0.0 {
            return 0.0;
        }
        let mean = positions
            .iter()
            .map(|position| (position[axis] / scale) / count)
            .sum::<f64>();
        // Roundoff cannot legitimately place a mean outside its finite bounds.
        mean.clamp(-1.0, 1.0) * scale
    })
}
