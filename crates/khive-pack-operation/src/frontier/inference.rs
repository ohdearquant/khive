//! Applying acts as evidence for earlier units (ADR-222 A3.5).
//!
//! This index follows the selected graph, including rule-skipped intermediate steps. Rules
//! still decide whether a target unit is asked; only that evaluator may use an inferred act.

use super::{
    variants, ActHeld, Applied, Identity, IdentityKey, OperationType, Payload, State, StepType,
};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Conformance-only roots that were not asked when their actual act occurred.
pub(super) type Excluded = BTreeMap<String, BTreeSet<i64>>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Evidence {
    pub step: String,
    pub identity: Option<Identity>,
    pub sequence: i64,
}

#[cfg(test)]
#[path = "inference_tests.rs"]
mod tests;

struct Candidate {
    evidence: Evidence,
    by: String,
    repeats: bool,
    position: usize,
}

struct Reopen {
    position: usize,
    identity: Option<IdentityKey>,
}

pub(super) struct Index {
    candidates: Vec<Candidate>,
    ancestors: HashMap<String, BTreeSet<String>>,
    reopens: HashMap<String, Vec<Reopen>>,
    /// A reopening may void an identity-less own act of a singleton even when it names a
    /// different identity. That actual void must also block inference from before the reopen.
    voids: HashMap<String, Vec<(Option<IdentityKey>, usize)>>,
}

fn matches_unit(act: &ActHeld, identity: Option<&IdentityKey>, repeats: bool) -> bool {
    match (identity, &act.identity) {
        (None, _) => true,
        (Some(wanted), Some(held)) => *wanted == held.identity_key(),
        (Some(_), None) => !repeats,
    }
}

impl Index {
    pub fn new(
        definition: &OperationType,
        step_types: &HashMap<String, StepType>,
        state: &State,
        records: &[Applied],
        selection: &variants::Selection,
    ) -> Result<Self, String> {
        let positions: HashMap<i64, usize> = records
            .iter()
            .enumerate()
            .map(|(position, record)| (record.sequence, position))
            .collect();
        let steps: HashMap<_, _> = definition
            .steps
            .iter()
            .map(|step| (step.name.as_str(), step))
            .collect();
        let mut candidates = Vec::new();
        let mut all_ancestors = HashMap::new();
        let mut voids: HashMap<String, Vec<(Option<IdentityKey>, usize)>> = HashMap::new();
        for step in definition
            .steps
            .iter()
            .filter(|step| selection.asks(&step.name))
        {
            let step_type = step_types
                .get(&step.name)
                .ok_or_else(|| format!("step type for {} is missing", step.name))?;
            let slot = definition.slot(&step_type.by).ok_or_else(|| {
                format!("step {} is by undeclared slot {}", step.name, step_type.by)
            })?;
            let bound = state
                .bindings
                .get(&step_type.by)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let mut ancestors = BTreeSet::new();
            let mut pending: Vec<&str> = step
                .after
                .iter()
                .chain(&step.derived_after)
                .map(String::as_str)
                .collect();
            while let Some(name) = pending.pop() {
                if !selection.asks(name) || !ancestors.insert(name.to_owned()) {
                    continue;
                }
                let predecessor = steps
                    .get(name)
                    .ok_or_else(|| format!("step {} comes after missing step {name}", step.name))?;
                pending.extend(
                    predecessor
                        .after
                        .iter()
                        .chain(&predecessor.derived_after)
                        .map(String::as_str),
                );
            }
            all_ancestors.insert(step.name.clone(), ancestors);
            for act in state.acts.get(&step.name).into_iter().flatten() {
                if let Some(sequence) = act.voided_by {
                    let position = *positions
                        .get(&sequence)
                        .ok_or_else(|| format!("voiding observation {sequence} is missing"))?;
                    voids
                        .entry(step.name.clone())
                        .or_default()
                        .push((act.identity.as_ref().map(Identity::identity_key), position));
                    continue;
                }
                let belongs = if slot.repeats {
                    act.identity.as_ref().is_some_and(|identity| {
                        bound
                            .iter()
                            .any(|held| held.identity_key() == identity.identity_key())
                    })
                } else {
                    let identity = bound.first().map(Identity::identity_key);
                    matches_unit(act, identity.as_ref(), false)
                };
                if !belongs {
                    continue;
                }
                let position = *positions.get(&act.sequence).ok_or_else(|| {
                    format!("act {} is missing from applying records", act.sequence)
                })?;
                candidates.push(Candidate {
                    evidence: Evidence {
                        step: step.name.clone(),
                        identity: act.identity.clone(),
                        sequence: act.sequence,
                    },
                    by: step_type.by.clone(),
                    repeats: slot.repeats,
                    position,
                });
            }
        }
        // Stable sorting keeps definition step order when one placed act names several steps.
        candidates.sort_by_key(|candidate| candidate.position);
        let mut reopens: HashMap<String, Vec<Reopen>> = HashMap::new();
        for (position, record) in records.iter().enumerate() {
            if let Payload::Observation { word, identity, .. } = &record.payload {
                for step in definition.reopens.get(word).into_iter().flatten() {
                    reopens.entry(step.clone()).or_default().push(Reopen {
                        position,
                        identity: identity.as_ref().map(Identity::identity_key),
                    });
                }
            }
        }
        Ok(Self {
            candidates,
            ancestors: all_ancestors,
            reopens,
            voids,
        })
    }

    /// Remove terminal evidence only. Keep the ancestor graph intact so inference still
    /// traverses skipped intermediate steps. Live frontier reads never call this method.
    pub fn exclude(&mut self, excluded: &Excluded) {
        self.candidates.retain(|candidate| {
            !excluded
                .get(&candidate.evidence.step)
                .is_some_and(|sequences| sequences.contains(&candidate.evidence.sequence))
        });
    }

    /// Earliest applying evidence, after every reopening that reaches this unit. The caller
    /// first checks that the unit is asked and has no own live act; an own act always wins.
    pub fn for_unit(
        &self,
        step: &str,
        by: &str,
        identity: Option<&IdentityKey>,
        repeats: bool,
    ) -> Option<Evidence> {
        let reopened = self
            .reopens
            .get(step)
            .into_iter()
            .flatten()
            .filter(|reopen| match (reopen.identity.as_ref(), identity) {
                (None, _) | (_, None) => true,
                (Some(about), Some(wanted)) => about == wanted,
            })
            .map(|reopen| reopen.position);
        let voided = self
            .voids
            .get(step)
            .into_iter()
            .flatten()
            .filter(|(acted, _)| match (identity, acted.as_ref()) {
                (None, _) => true,
                (Some(wanted), Some(acted)) => wanted == acted,
                (Some(_), None) => !repeats,
            })
            .map(|(_, position)| *position);
        let after = reopened.chain(voided).max();
        self.candidates
            .iter()
            .find(|candidate| {
                self.ancestors
                    .get(&candidate.evidence.step)
                    .is_some_and(|ancestors| ancestors.contains(step))
                    && after.is_none_or(|after| candidate.position > after)
                    && (!repeats
                        || !candidate.repeats
                        || (candidate.by == by
                            && candidate
                                .evidence
                                .identity
                                .as_ref()
                                .map(Identity::identity_key)
                                .as_ref()
                                == identity))
            })
            .map(|candidate| candidate.evidence.clone())
    }
}
