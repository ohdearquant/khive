//! Parse and resolve grouped premises without changing legacy unscoped lists.

use super::*;
use crate::handlers::lines::{Declared, KnownTerms};
use crate::handlers::premises::{self, Groups, Leaf, Pending, MAX_GROUPS, MAX_LEAVES};

pub(super) struct Built {
    pub targets: Vec<Uuid>,
    pub pending: Vec<Value>,
    pub groups: Option<Value>,
}

fn only(obj: &Args, allowed: &[&str], what: &str) -> Result<(), RuntimeError> {
    if let Some(key) = obj.keys().find(|key| !allowed.contains(&key.as_str())) {
        return Err(invalid(format!("{what} has unknown member {key}")));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build(
    obj: &Args,
    text: &str,
    fields: &HashMap<String, Slot>,
    value_types: &HashMap<Uuid, String>,
    graph: &Graph,
    blocked: &HashMap<String, String>,
    declared: &Declared,
    known: &KnownTerms,
    warnings: &mut Vec<String>,
) -> Result<Built, RuntimeError> {
    let when = obj.get("when");
    if when.is_some() && obj.contains_key("depends_on") {
        return Err(invalid("a rule takes depends_on or when, not both"));
    }
    let legacy = params::list(obj, "depends_on")?;
    // A subject, a channel (ADR-223 A13.3) or a compared yes/no answer (A14.2) needs the
    // grouped representation.
    let scoped = legacy.iter().any(|leaf| {
        leaf.get("subject").is_some_and(|s| !s.is_null())
            || leaf.get("channel").is_some()
            || leaf.get("value").is_some_and(Value::is_boolean)
    });
    let grouped = when.is_some() || scoped;
    let raw: Vec<&[Value]> = if let Some(when) = when {
        let when = params::entry(when, "when")?;
        only(when, &["any"], "when")?;
        let alternatives = when
            .get("any")
            .and_then(Value::as_array)
            .ok_or_else(|| invalid("when.any must be an array"))?;
        if alternatives.is_empty() || alternatives.len() > MAX_GROUPS {
            return Err(invalid("when.any needs 1..16 alternatives"));
        }
        alternatives
            .iter()
            .map(|alternative| {
                let alternative = params::entry(alternative, "alternative")?;
                only(alternative, &["all"], "alternative")?;
                let leaves = alternative
                    .get("all")
                    .and_then(Value::as_array)
                    .filter(|a| !a.is_empty())
                    .ok_or_else(|| invalid("each alternative needs a nonempty all array"))?;
                Ok(leaves.as_slice())
            })
            .collect::<Result<_, RuntimeError>>()?
    } else {
        vec![legacy]
    };
    if grouped && raw.iter().map(|g| g.len()).sum::<usize>() > MAX_LEAVES {
        return Err(invalid(
            "grouped or scoped premises have at most 128 leaves",
        ));
    }
    let mut groups: Groups = Vec::new();
    let mut targets = Vec::new();
    let mut pending = Vec::new();
    for group in raw {
        let mut leaves = Vec::new();
        for raw_leaf in group {
            let input = params::entry(raw_leaf, "premise")?;
            if grouped {
                only(input, &["field", "value", "subject", "channel"], "premise")?;
            }
            if let Some(channel) = input.get("channel") {
                if ["field", "value", "subject"]
                    .iter()
                    .any(|key| input.contains_key(*key))
                {
                    return Err(invalid(format!(
                        "rule {text:?} has a premise that names a channel beside a field, value or subject; a channel leaf names the channel alone"
                    )));
                }
                let name = channel
                    .as_str()
                    .filter(|name| !name.trim().is_empty())
                    .ok_or_else(|| {
                        invalid(format!(
                            "rule {text:?} names a channel that is not a non-empty string"
                        ))
                    })?;
                let canonical = known
                    .get(&("channel".to_owned(), normalize(name)))
                    .ok_or_else(|| {
                        invalid(format!(
                            "rule {text:?} names channel {name:?}, which is not a loaded channel; list it under terms.channels"
                        ))
                    })?;
                leaves.push(Leaf {
                    target: None,
                    pending: None,
                    subject: None,
                    channel: Some(canonical.clone()),
                    answer: None,
                });
                continue;
            }
            let subject = match input.get("subject") {
                None | Some(Value::Null) => None,
                Some(Value::String(subject)) if !normalize(subject).is_empty() => {
                    let subject = normalize(subject);
                    if !declared.contains_key(&subject) {
                        return Err(invalid(format!("rule {text:?} names subject {subject:?}, which its form revision does not declare")));
                    }
                    Some(subject)
                }
                Some(_) => {
                    return Err(invalid(
                        "a premise subject must be a nonempty declared subject string",
                    ))
                }
            };
            let field_name = params::text(input, "field")?;
            // A JSON boolean compares a yes/no answer (ADR-223 A14.2); any other value names a
            // choice value by its text.
            let (value_name, answer) = match input.get("value") {
                Some(Value::Bool(answer)) => (None, Some(*answer)),
                _ => (params::opt_text(input, "value")?, None),
            };
            let resolved = document_field(fields, graph, &field_name)?;
            let leaf = if let Some((field, values)) = resolved {
                let value_type = value_types
                    .get(&field)
                    .cloned()
                    .or_else(|| graph.get(field).and_then(|f| prop_text(f, "value_type")));
                let boolean = value_type.as_deref() == Some("boolean");
                if let (Some(answer), false) = (answer, boolean) {
                    return Err(invalid(format!(
                        "rule {text:?} compares field {field_name:?} with {answer}, but its value_type is {}; true or false is given only for a boolean field, and a choice value is named by its text",
                        value_type.as_deref().unwrap_or("unknown")
                    )));
                }
                if let (Some(value), true) = (&value_name, boolean) {
                    return Err(invalid(format!(
                        "rule {text:?} names value {value:?} of boolean field {field_name:?}; compare its answer with the JSON value true or false"
                    )));
                }
                let target = match value_name {
                    Some(value) => *values.get(&normalize(&value)).ok_or_else(|| invalid(format!(
                        "rule {text:?} names value {value:?}, which field {field_name:?} does not list")))?,
                    None => field,
                };
                targets.push(target);
                Leaf {
                    target: Some(target.to_string()),
                    pending: None,
                    subject,
                    channel: None,
                    answer,
                }
            } else {
                let field = blocked
                    .get(&normalize(&field_name))
                    .cloned()
                    .unwrap_or(field_name);
                warnings.push(if obj.get("origin").and_then(Value::as_str) == Some("learned") {
                    format!("learned rule {text:?} has unresolved wording {field:?} and remains advisory")
                } else {
                    format!("rule {text:?} is not checked until {field:?} is decided")
                });
                let waiting = Pending {
                    field,
                    value: value_name,
                    answer,
                };
                pending.push(json!(waiting));
                Leaf {
                    target: None,
                    pending: Some(waiting),
                    subject,
                    channel: None,
                    answer: None,
                }
            };
            leaves.push(leaf);
        }
        groups.push(leaves);
    }
    Ok(Built {
        targets,
        pending,
        groups: grouped.then(|| json!(groups)),
    })
}

/// Resolves leaves in place; the same guarded transaction writes metadata and new edges.
#[allow(clippy::too_many_arguments)]
pub(super) fn settle(
    graph: &Graph,
    writes: &mut Writes,
    rule: &Entity,
    folded: &str,
    field: Uuid,
    values: &HashMap<String, Uuid>,
    value_type: Option<&str>,
    warnings: &mut Vec<String>,
) -> Result<Option<String>, RuntimeError> {
    let Some(mut groups) = premises::of(rule)? else {
        return Ok(None);
    };
    let text = prop_text(rule, "text").unwrap_or_else(|| rule.name.clone());
    let mut changed = false;
    let mut linked: HashSet<Uuid> = graph
        .out(rule.id, EdgeRelation::DependsOn)
        .into_iter()
        .collect();
    for leaf in groups.iter_mut().flatten() {
        let Some(pending) = &leaf.pending else {
            continue;
        };
        if normalize(&pending.field) != folded {
            continue;
        }
        let answer = pending.answer;
        if answer.is_some() && value_type != Some("boolean") {
            warnings.push(format!(
                "rule {text:?} compares {:?} with a true or false answer, and the decided field's value_type is {}; the rule stays unchecked",
                pending.field,
                value_type.unwrap_or("unknown")
            ));
            continue;
        }
        let target = match &pending.value {
            None => field,
            Some(value) => match values.get(&normalize(value)) {
                Some(target) => *target,
                None => {
                    warnings.push(format!("rule {text:?} names value {value:?} of {:?}, which the decided field does not list; the rule stays unchecked", pending.field));
                    continue;
                }
            },
        };
        leaf.target = Some(target.to_string());
        leaf.pending = None;
        leaf.answer = answer;
        changed = true;
        if linked.insert(target) {
            writes.link(rule.id, EdgeRelation::DependsOn, target);
        }
    }
    if !changed {
        return Ok(None);
    }
    let pending = premises::pending_summary(&groups);
    let mut properties = props(rule);
    properties.insert("premise_groups".to_owned(), json!(groups));
    if pending.is_empty() {
        properties.remove("premises_pending");
    } else {
        properties.insert("premises_pending".to_owned(), json!(pending));
    }
    writes.update_entity(rule, None, None, Some(properties))?;
    Ok(pending.is_empty().then_some(text))
}
