//! Internal choice diagnostics retain their input attribution, but share Forms'
//! matcher, placement and final asking decision with the public check.

use super::*;

pub(super) fn matching_value(graph: &Graph, values: &[Uuid], text: &str) -> Option<Uuid> {
    values.iter().copied().find(|value| {
        graph
            .get(*value)
            .is_some_and(|node| normalize(&node.name) == normalize(text))
    })
}

pub(super) struct Rejected {
    answer: usize,
    field: Uuid,
    value: Value,
    position: Option<usize>,
}

pub(super) fn rejected(
    graph: &Graph,
    field: &Entity,
    answer: usize,
    value: &Value,
) -> Vec<Rejected> {
    if prop_text(field, "value_type").as_deref() != Some("choice") {
        return Vec::new();
    }
    let values = graph.values_of_field(field.id);
    let member = |position, value: &Value| {
        let text = scalar(value)?;
        matching_value(graph, &values, &text)
            .is_none()
            .then(|| Rejected {
                answer,
                field: field.id,
                value: value.clone(),
                position,
            })
    };
    match value {
        Value::Array(list) => list
            .iter()
            .enumerate()
            .filter_map(|(position, value)| member(Some(position), value))
            .collect(),
        value => member(None, value).into_iter().collect(),
    }
}

pub(super) fn reply(
    graph: &Graph,
    printing: &[Line<'_>],
    gates: &HashMap<Uuid, bool>,
    subjects: &HashMap<Uuid, HashMap<String, Uuid>>,
    rejected: Vec<Rejected>,
) -> Value {
    let mut findings = Vec::new();
    for rejected in rejected {
        let mut seen = HashSet::new();
        let mut lines: Vec<Value> = printing
            .iter()
            .filter(|line| line.slot.2 == rejected.field)
            .filter(|line| seen.insert((line.form.id, line.item.id)))
            .map(|line| {
                json!({
                    "form": prop_text(line.form, "form_id"),
                    "revision": prop_text(line.form, "revision"),
                    "line": line.item.id.to_string(),
                    "item": label(line.item),
                    "asked": !is_stating(line.item) && asked(graph, line, gates, subjects),
                })
            })
            .collect();
        if lines.is_empty() {
            continue;
        }
        lines.sort_by_cached_key(|line| {
            ["form", "revision", "item", "line"]
                .map(|key| line[key].as_str().unwrap_or_default().to_owned())
        });
        let Some(field) = graph.get(rejected.field) else {
            continue;
        };
        findings.push(json!({
            "answer": rejected.answer,
            "field": field.name,
            "value": rejected.value,
            "position": rejected.position,
            "allowed": names(graph, &graph.values_of_field(field.id)),
            "lines": lines,
        }));
    }
    json!({"findings": findings})
}
