//! A21 semantic part preimages. These are private projection values, not public verb wire.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Deserializer};
use serde_json::{json, Value};

use super::{canonical_json, check_name, digest, OperationType, Refusal, StepType, Term};

pub(crate) type Approvers = BTreeMap<String, Vec<String>>;

/// Absence is legacy/unapprovable; an explicitly supplied declaration must be an object.
pub(super) fn given_approvers<'de, D>(deserializer: D) -> Result<Option<Approvers>, D::Error>
where
    D: Deserializer<'de>,
{
    Approvers::deserialize(deserializer).map(Some)
}

pub(super) fn validate_approvers<'a>(
    declaration: Option<&Approvers>,
    requirements: impl Iterator<Item = &'a str>,
    performing_slots: impl Iterator<Item = &'a str>,
) -> Result<(), Refusal> {
    let Some(declaration) = declaration else {
        return Ok(());
    };
    let parts: BTreeSet<String> = requirements
        .map(|name| format!("requirement:{name}"))
        .chain(performing_slots.map(|name| format!("slot:{name}")))
        .chain(std::iter::once("outcome".into()))
        .collect();
    let unknown: Vec<_> = declaration
        .keys()
        .filter(|part| !parts.contains(*part))
        .collect();
    if !unknown.is_empty() {
        return Err(Refusal::new(
            "approver_part_unknown",
            format!(
                "unknown contract parts: {}",
                unknown.into_iter().cloned().collect::<Vec<_>>().join(", ")
            ),
        ));
    }
    let missing: Vec<_> = parts
        .iter()
        .filter(|part| declaration.get(*part).is_none_or(Vec::is_empty))
        .cloned()
        .collect();
    if !missing.is_empty() {
        return Err(Refusal::new(
            "approver_part_missing",
            format!(
                "contract parts with no allowed role: {}",
                missing.join(", ")
            ),
        ));
    }
    for roles in declaration.values() {
        for role in roles {
            check_name("approver role", role)?;
        }
    }
    Ok(())
}

fn invalid(message: impl Into<String>) -> Refusal {
    Refusal::new("invalid_contract", message)
}

fn value(value: impl serde::Serialize) -> Result<Value, Refusal> {
    serde_json::to_value(value).map_err(|error| invalid(error.to_string()))
}

/// Keep references and each reachable condition's semantic body, once by name. A5.1 says
/// the stored explanatory note is read by nothing; it remains in the full projection only.
fn conditions<'a>(
    definition: &'a OperationType,
    terms: impl IntoIterator<Item = &'a Term>,
) -> Result<BTreeMap<String, Value>, Refusal> {
    let lookup: BTreeMap<_, _> = definition
        .conditions
        .iter()
        .map(|c| (c.name.as_str(), c))
        .collect();
    let mut bodies = BTreeMap::new();
    let mut pending: Vec<_> = terms.into_iter().collect();
    while let Some(term) = pending.pop() {
        if let Term::Condition { name } = term {
            if bodies.contains_key(name) {
                continue;
            }
            let condition = lookup
                .get(name.as_str())
                .ok_or_else(|| invalid(format!("missing condition {name}")))?;
            bodies.insert(name.clone(), value(&condition.holds)?);
            pending.extend(&condition.holds);
        }
    }
    Ok(bodies)
}

fn part(definition: &OperationType, name: String, content: Value) -> Result<Value, Refusal> {
    let bytes = canonical_json(&json!({"part": name, "content": content}))
        .map_err(|error| invalid(error.to_string()))?;
    let approvers = definition
        .approvers
        .as_ref()
        .and_then(|all| all.get(&name))
        .cloned()
        .unwrap_or_default();
    Ok(
        json!({"part":name,"content":content,"digest":digest(bytes.as_bytes()),"approvers":approvers}),
    )
}

/// Published callers supply every pin-checked step by its operation-step name. No instance,
/// live Forms state, approval rows or other part's content enters these preimages.
pub(crate) fn project(
    definition: &OperationType,
    step_types: &BTreeMap<String, StepType>,
) -> Result<Vec<Value>, Refusal> {
    let mut performing = BTreeSet::new();
    for step in &definition.steps {
        let body = step_types
            .get(&step.name)
            .ok_or_else(|| invalid(format!("missing step {}", step.name)))?;
        if definition.slot(&body.by).is_none() {
            return Err(invalid(format!("unknown performing slot {}", body.by)));
        }
        performing.insert(body.by.as_str());
    }
    validate_approvers(
        definition.approvers.as_ref(),
        definition
            .requirements
            .iter()
            .map(|requirement| requirement.name.as_str()),
        performing.iter().copied(),
    )?;
    let mut parts = Vec::new();
    for requirement in &definition.requirements {
        let fields: BTreeSet<_> = definition
            .condition_leaves(&requirement.holds)
            .filter_map(|term| match term {
                Term::Fact(fact) => Some((fact.field.as_str(), fact.slot.as_deref())),
                _ => None,
            })
            .collect();
        let mut declarations: Vec<_> = definition
            .facts
            .iter()
            .flatten()
            .filter(|fact| fields.contains(&(fact.field.as_str(), fact.slot.as_deref())))
            .collect();
        declarations
            .sort_by(|left, right| (&left.field, &left.slot).cmp(&(&right.field, &right.slot)));
        let mut declared = value(requirement)?;
        declared
            .as_object_mut()
            .ok_or_else(|| invalid("requirement is not an object"))?
            .remove("name");
        parts.push(part(
            definition,
            format!("requirement:{}", requirement.name),
            json!({
                "requirement": declared,
                "facts": declarations,
                "conditions": conditions(definition, &requirement.holds)?
            }),
        )?);
    }
    // Declaration order carries no meaning for these names; rule and condition
    // order below remains exactly as declared.
    let mut ordered_steps: Vec<_> = definition.steps.iter().collect();
    ordered_steps.sort_by(|left, right| left.name.cmp(&right.name));
    for slot in &definition.slots {
        if !performing.contains(slot.name.as_str()) {
            continue;
        }
        let mut steps = Vec::new();
        for step in &ordered_steps {
            let body = step_types
                .get(&step.name)
                .ok_or_else(|| invalid(format!("missing step {}", step.name)))?;
            if body.by != slot.name {
                continue;
            }
            let mut content = value(body)?;
            let object = content
                .as_object_mut()
                .ok_or_else(|| invalid("step content is not an object"))?;
            object.remove("id");
            object.remove("version");
            // The pin digest lives on StepRef; it is never copied into this body.
            let rules: Vec<_> = definition
                .rules
                .iter()
                .filter(|rule| rule.step == step.name)
                .collect();
            let condition_bodies = conditions(
                definition,
                rules
                    .iter()
                    .flat_map(|rule| rule.when.iter().chain(&rule.unless).flatten()),
            )?;
            let rules = rules
                .into_iter()
                .map(|rule| {
                    let mut rule = value(rule)?;
                    rule.as_object_mut()
                        .ok_or_else(|| invalid("rule is not an object"))?
                        .remove("citation");
                    Ok(rule)
                })
                .collect::<Result<Vec<_>, Refusal>>()?;
            let variants: Vec<_> = definition
                .variants
                .iter()
                .enumerate()
                .filter(|(_, variant)| variant.steps.contains(&step.name))
                .map(|(index, variant)| {
                    Ok(json!({
                        "name": variant.name,
                        "position": index,
                        "when": variant.when,
                        "conditions": conditions(definition, &variant.when)?
                    }))
                })
                .collect::<Result<_, Refusal>>()?;
            let mut after = step.after.clone();
            after.sort();
            let mut derived_after = step.derived_after.clone();
            derived_after.sort();
            steps.push(json!({"name":step.name,"definition":content,"after":after,
                "derived_after":derived_after,"rules":rules,"conditions":condition_bodies,"variants":variants}));
        }
        // A21.2 enumerates this subset: required/defined_by and StepRef.supplies remain
        // visible in the full projection but are not independently added to this digest.
        parts.push(part(
            definition,
            format!("slot:{}", slot.name),
            json!({
                "slot":{"role":slot.role,"qualifier":slot.qualifier,"kind":slot.kind,
                    "repeats":slot.repeats,"issuer_classes":slot.issuer_classes},"steps":steps
            }),
        )?);
    }
    let outcomes: Vec<_> = definition
        .steps
        .iter()
        .filter(|step| step.outcome)
        .collect();
    if outcomes.len() != 1 {
        return Err(invalid("the type must have exactly one outcome"));
    }
    // Current compiled grammar declares the outcome by this one step's flag. It declares
    // no separate outcome status-word expression; unrelated status_words/reopens stay out.
    parts.push(part(
        definition,
        "outcome".into(),
        json!({"step":outcomes[0].name}),
    )?);
    Ok(parts)
}

#[cfg(test)]
#[path = "contract_part_tests.rs"]
mod tests;
