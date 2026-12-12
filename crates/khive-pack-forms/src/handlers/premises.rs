//! The bounded, ordered premise representation (ADR-223 A2.4/A2.5/A2.7).

use khive_runtime::RuntimeError;
use khive_storage::Entity;
use khive_types::EdgeRelation;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::store::{invalid, prop, Graph};
use crate::text::normalize;
use crate::vocab::{FIELD, FIELD_VALUE};

pub(super) const MAX_GROUPS: usize = 16;
pub(super) const MAX_LEAVES: usize = 128;
pub(super) type Groups = Vec<Vec<Leaf>>;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Pending {
    pub field: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    /// The yes/no answer the leaf compares, kept while its wording waits (ADR-223 A14.2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<bool>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Leaf {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending: Option<Pending>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    /// A submission channel term (ADR-223 A13.3), stored by its canonical name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    /// The yes/no answer a leaf on a boolean field compares (ADR-223 A14.2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<bool>,
}

pub(super) fn parse(value: &Value) -> Result<Groups, RuntimeError> {
    let groups: Groups = serde_json::from_value(value.clone())
        .map_err(|e| invalid(format!("invalid premise_groups: {e}")))?;
    if groups.is_empty()
        || groups.len() > MAX_GROUPS
        || groups.iter().any(Vec::is_empty)
        || groups.iter().map(Vec::len).sum::<usize>() > MAX_LEAVES
    {
        return Err(invalid(
            "premise_groups needs 1..16 nonempty groups and at most 128 leaves",
        ));
    }
    let text = |s: &str| !s.is_empty() && s.trim() == s;
    for leaf in groups.iter().flatten() {
        let bound = [
            leaf.target.is_some(),
            leaf.pending.is_some(),
            leaf.channel.is_some(),
        ];
        if bound.iter().filter(|b| **b).count() != 1
            || (leaf.channel.is_some() && leaf.subject.is_some())
            || leaf.channel.as_deref().is_some_and(|s| !text(s))
            || leaf.target.as_deref().is_some_and(|s| !text(s))
            || leaf
                .subject
                .as_deref()
                .is_some_and(|s| !text(s) || normalize(s) != s)
            || leaf
                .pending
                .as_ref()
                .is_some_and(|p| !text(&p.field) || p.value.as_deref().is_some_and(|s| !text(s)))
        {
            return Err(invalid("each premise leaf needs exactly one of target, pending or channel, with canonical text and an optional canonical subject that a channel leaf never takes"));
        }
        if (leaf.answer.is_some() && leaf.target.is_none())
            || leaf
                .pending
                .as_ref()
                .is_some_and(|p| p.answer.is_some() && p.value.is_some())
        {
            return Err(invalid("a compared true or false answer sits beside a field target, or beside a waiting field that names no value"));
        }
    }
    // Option fields must be omitted, not null: there is only one stored/exported spelling.
    if serde_json::to_value(&groups).map_err(|e| invalid(e.to_string()))? != *value {
        return Err(invalid("premise_groups must use its canonical leaf shape"));
    }
    Ok(groups)
}

pub(super) fn of(rule: &Entity) -> Result<Option<Groups>, RuntimeError> {
    prop(rule, "premise_groups").map(parse).transpose()
}

/// The channels a rule's leaves name, in order of first appearance (ADR-223 A13.5).
pub(super) fn channels(groups: &Groups) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for channel in groups
        .iter()
        .flatten()
        .filter_map(|leaf| leaf.channel.as_ref())
    {
        if !out.iter().any(|seen| normalize(seen) == normalize(channel)) {
            out.push(channel.clone());
        }
    }
    out
}

pub(super) fn pending_summary(groups: &Groups) -> Vec<Value> {
    groups
        .iter()
        .flatten()
        .filter_map(|leaf| leaf.pending.as_ref())
        .map(|pending| json!(pending))
        .collect()
}

pub(super) fn pending_details(groups: &Groups) -> Vec<Value> {
    groups
        .iter()
        .enumerate()
        .flat_map(|(index, group)| {
            group.iter().filter_map(move |leaf| {
                let mut value = pending_view(leaf.pending.as_ref()?);
                value["group"] = json!(index + 1);
                if let Some(subject) = &leaf.subject {
                    value["subject"] = json!(subject);
                }
                Some(value)
            })
        })
        .collect()
}

/// A waiting leaf as reads give it: a compared yes/no answer is its `value` (ADR-223 A14.2).
fn pending_view(pending: &Pending) -> Value {
    let mut value = json!({"field": pending.field});
    if let Some(name) = &pending.value {
        value["value"] = json!(name);
    } else if let Some(answer) = pending.answer {
        value["value"] = json!(answer);
    }
    value
}

/// The public leaf grammar; a value target names both its field and its value, and a
/// leaf on a boolean field names the answer it compares.
pub(super) fn view(graph: &Graph, groups: &Groups) -> Result<Value, RuntimeError> {
    let mut alternatives = Vec::new();
    for group in groups {
        let mut leaves = Vec::new();
        for leaf in group {
            let mut value = if let Some(channel) = &leaf.channel {
                json!({"channel": channel})
            } else if let Some(pending) = &leaf.pending {
                pending_view(pending)
            } else {
                let target = leaf
                    .target
                    .as_deref()
                    .and_then(|s| Uuid::parse_str(s).ok())
                    .and_then(|id| graph.get(id))
                    .ok_or_else(|| invalid("a grouped premise target is missing"))?;
                if graph.is(target.id, FIELD) {
                    match leaf.answer {
                        Some(answer) => json!({"field": target.name, "value": answer}),
                        None => json!({"field": target.name}),
                    }
                } else if graph.is(target.id, FIELD_VALUE) && leaf.answer.is_none() {
                    let field = graph
                        .incoming(target.id, EdgeRelation::Contains)
                        .into_iter()
                        .filter_map(|id| graph.get(id))
                        .filter(|node| graph.is(node.id, FIELD))
                        .min_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)))
                        .ok_or_else(|| invalid("a grouped value premise has no field"))?;
                    json!({"field": field.name, "value": target.name})
                } else {
                    return Err(invalid("a grouped premise target is not a field or value"));
                }
            };
            if let Some(subject) = &leaf.subject {
                value["subject"] = json!(subject);
            }
            leaves.push(value);
        }
        alternatives.push(json!({"all": leaves}));
    }
    Ok(json!({"any": alternatives}))
}

pub(super) fn map_targets(
    value: &Value,
    mut target: impl FnMut(&str) -> Result<String, RuntimeError>,
) -> Result<Value, RuntimeError> {
    let mut groups = parse(value)?;
    for leaf in groups.iter_mut().flatten() {
        if let Some(bound) = &mut leaf.target {
            *bound = target(bound)?;
        }
    }
    serde_json::to_value(groups).map_err(|e| invalid(e.to_string()))
}
