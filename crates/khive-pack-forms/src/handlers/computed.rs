//! Computed lines (ADR-223 Amendment 12): a line whose value follows from other (subject, field)
//! lines of the same revision. The pack records which lines a computed line follows from and
//! checks that declaration; it computes no value.

use std::collections::{HashMap, HashSet};

use khive_runtime::RuntimeError;
use khive_storage::Entity;
use khive_types::EdgeRelation;
use serde_json::{json, Value};
use uuid::Uuid;

use super::lines::Declared;
use super::params::Args;
use crate::store::{invalid, label, line_relation, prop, prop_text, type_of, Graph};
use crate::text::normalize;
use crate::vocab::{FIELD, FIELD_VALUE, FORM_ITEM};

/// The relation of a line that computes its field.
pub(crate) const COMPUTES: &str = "computes";

/// The most sources one computed line names.
pub(crate) const MAX_SOURCES: usize = 16;

/// One (subject, field) a computed line follows from: the subject's id as its form declares it,
/// the bound field and the field's name.
#[derive(Clone, Debug)]
pub(crate) struct Source {
    pub(crate) subject: String,
    pub(crate) field: Uuid,
    pub(crate) field_name: String,
}

impl Source {
    fn key(&self) -> (String, Uuid) {
        (normalize(&self.subject), self.field)
    }

    /// The source as an item property keeps it.
    pub(crate) fn stored(&self) -> Value {
        json!({"subject": self.subject, "field": self.field.to_string()})
    }
}

/// A line of one revision as the computed-line checks read it.
pub(crate) struct Line {
    pub(crate) label: String,
    pub(crate) relation: String,
    pub(crate) about: Option<String>,
    pub(crate) field: Option<Uuid>,
    pub(crate) field_name: Option<String>,
    pub(crate) computed_from: Vec<Source>,
}

impl Line {
    fn key(&self) -> Option<(String, Uuid)> {
        Some((normalize(self.about.as_deref()?), self.field?))
    }

    fn describe(&self) -> String {
        format!(
            "(\"{}\", \"{}\")",
            self.about.as_deref().unwrap_or_default(),
            self.field_name.as_deref().unwrap_or_default()
        )
    }
}

/// Reads `computed_from` from an item whose relation is `relation`, resolving each field with
/// `resolve`, which refuses a wording that does not name one field now. Only a computing line
/// takes the member, and a computing line needs it.
pub(crate) fn parse(
    obj: &Args,
    label: &str,
    relation: &str,
    declared: &Declared,
    mut resolve: impl FnMut(&str) -> Result<(Uuid, String), RuntimeError>,
) -> Result<Vec<Source>, RuntimeError> {
    let given = obj.get("computed_from").filter(|value| !value.is_null());
    if relation != COMPUTES {
        if given.is_some() {
            return Err(invalid(format!(
                "item \"{label}\" names computed_from, which only a line that computes its field (relation computes) takes"
            )));
        }
        return Ok(Vec::new());
    }
    if declared.is_empty() {
        return Err(invalid(format!(
            "item \"{label}\" computes its field, but its form declares no subjects; a computed line follows from (subject, field) pairs"
        )));
    }
    let entries = match given {
        Some(Value::Array(entries)) if (1..=MAX_SOURCES).contains(&entries.len()) => entries,
        Some(Value::Array(entries)) => {
            return Err(invalid(format!(
                "item \"{label}\": computed_from names {} sources; a computed line follows from 1 to {MAX_SOURCES}",
                entries.len()
            )))
        }
        _ => {
            return Err(invalid(format!(
                "item \"{label}\" computes its field; name what it follows from as computed_from, a list of 1 to {MAX_SOURCES} {{subject, field}}"
            )))
        }
    };
    let mut out: Vec<Source> = Vec::new();
    for entry in entries {
        let Some(member) = entry.as_object() else {
            return Err(invalid(format!(
                "item \"{label}\": each entry of computed_from is {{subject, field}}"
            )));
        };
        if let Some(key) = member
            .keys()
            .find(|key| key.as_str() != "subject" && key.as_str() != "field")
        {
            return Err(invalid(format!(
                "item \"{label}\": an entry of computed_from has the member \"{key}\"; it has subject and field only"
            )));
        }
        let text = |key: &str| -> Result<String, RuntimeError> {
            member
                .get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_owned)
                .ok_or_else(|| {
                    invalid(format!(
                        "item \"{label}\": each entry of computed_from names a non-empty {key}"
                    ))
                })
        };
        let subject = text("subject")?;
        let wording = text("field")?;
        let Some(declared_subject) = declared.get(&normalize(&subject)) else {
            return Err(invalid(format!(
                "item \"{label}\" computes from subject \"{subject}\", which its form does not declare"
            )));
        };
        let (field, field_name) = resolve(&wording)?;
        let source = Source {
            subject: declared_subject.id.clone(),
            field,
            field_name,
        };
        if out.iter().any(|held| held.key() == source.key()) {
            return Err(invalid(format!(
                "item \"{label}\" names (\"{}\", \"{}\") twice in computed_from",
                source.subject, source.field_name
            )));
        }
        out.push(source);
    }
    Ok(out)
}

/// The checks across one revision's lines: every source is carried by an asking, stating or
/// computing line of the revision, no (subject, field) a computing line carries is carried by
/// another line, and the computing lines close no cycle.
pub(crate) fn check_revision(lines: &[Line]) -> Result<(), RuntimeError> {
    let computing: Vec<&Line> = lines.iter().filter(|l| l.relation == COMPUTES).collect();
    // Each (subject, field) with the lines that carry it in revision order, and the pairs an
    // asking, stating or computing line carries, read in one pass so a long revision stays linear.
    let mut carriers: HashMap<(String, Uuid), Vec<usize>> = HashMap::new();
    let mut sourced: HashSet<(String, Uuid)> = HashSet::new();
    for (index, line) in lines.iter().enumerate() {
        let Some(key) = line.key() else {
            continue;
        };
        if matches!(line.relation.as_str(), "asks" | "states" | COMPUTES) {
            sourced.insert(key.clone());
        }
        carriers.entry(key).or_default().push(index);
    }
    for (index, line) in lines.iter().enumerate() {
        if line.relation != COMPUTES {
            continue;
        }
        let Some(key) = line.key() else {
            return Err(invalid(format!(
                "computed_line_unbound: item \"{}\" computes its field, so it names the subject it is about and a field that resolves now",
                line.label
            )));
        };
        if let Some(other) = carriers
            .get(&key)
            .and_then(|carrying| carrying.iter().find(|other| **other != index))
            .map(|other| &lines[*other])
        {
            return Err(invalid(format!(
                "computed_collision: item \"{}\" computes {}, which item \"{}\" of the same revision also carries; a computed value is never also asked",
                line.label,
                line.describe(),
                other.label
            )));
        }
        for source in &line.computed_from {
            if !sourced.contains(&source.key()) {
                return Err(invalid(format!(
                    "computed_source_missing: item \"{}\" computes from (\"{}\", \"{}\"), which no asking, stating or computing line of the same revision carries",
                    line.label, source.subject, source.field_name
                )));
            }
        }
    }
    if let Some(cycle) = find_cycle(&computing) {
        return Err(invalid(format!(
            "computed_cycle: the computed lines {} follow from each other",
            cycle
                .iter()
                .map(|label| format!("\"{label}\""))
                .collect::<Vec<_>>()
                .join(" -> ")
        )));
    }
    Ok(())
}

/// A cycle among computing lines, as the labels along it with the first repeated at the end.
fn find_cycle(computing: &[&Line]) -> Option<Vec<String>> {
    let by_key: HashMap<(String, Uuid), usize> = computing
        .iter()
        .enumerate()
        .filter_map(|(index, line)| Some((line.key()?, index)))
        .collect();
    // 0 unvisited, 1 on the path, 2 done.
    let mut state = vec![0u8; computing.len()];
    // The path as an explicit stack, each line with the index of the next source to follow, so
    // a chain as long as the revision never deepens the thread's own stack.
    let mut path: Vec<(usize, usize)> = Vec::new();
    for root in 0..computing.len() {
        if state[root] != 0 {
            continue;
        }
        state[root] = 1;
        path.push((root, 0));
        while let Some(&(node, cursor)) = path.last() {
            let Some(source) = computing[node].computed_from.get(cursor) else {
                path.pop();
                state[node] = 2;
                continue;
            };
            let top = path.len() - 1;
            path[top].1 = cursor + 1;
            let Some(&next) = by_key.get(&source.key()) else {
                continue;
            };
            match state[next] {
                1 => {
                    let start = path.iter().position(|(n, _)| *n == next).unwrap_or(0);
                    let mut labels: Vec<String> = path[start..]
                        .iter()
                        .map(|(n, _)| computing[*n].label.clone())
                        .collect();
                    labels.push(computing[next].label.clone());
                    return Some(labels);
                }
                0 => {
                    state[next] = 1;
                    path.push((next, 0));
                }
                _ => {}
            }
        }
    }
    None
}

/// The field a stored item binds: the field itself, or the field of the value it binds.
pub(crate) fn bound_field(graph: &Graph, item: &Entity) -> Option<Uuid> {
    let target = *graph.out(item.id, EdgeRelation::VariantOf).first()?;
    if graph.is(target, FIELD_VALUE) {
        graph.parent_field(target)
    } else {
        Some(target)
    }
}

/// The sources a stored item keeps, with each field's name read from the graph: none when it
/// keeps no `computed_from`. `None` when the stored member is malformed: not a list of 1 to
/// [`MAX_SOURCES`] entries, an entry other than `{subject, field}` with a field id, or one
/// (subject, field) named twice. Keep unresolved ids visible on item reads.
pub(crate) fn stored_sources(graph: &Graph, item: &Entity) -> Option<Vec<Source>> {
    let Some(value) = prop(item, "computed_from").filter(|value| !value.is_null()) else {
        return Some(Vec::new());
    };
    let entries = value.as_array()?;
    if entries.is_empty() || entries.len() > MAX_SOURCES {
        return None;
    }
    let mut out: Vec<Source> = Vec::new();
    for entry in entries {
        if entry.as_object()?.len() != 2 {
            return None;
        }
        let subject = entry.get("subject")?.as_str()?.to_owned();
        let field = Uuid::parse_str(entry.get("field")?.as_str()?).ok()?;
        let field_name = graph
            .get(field)
            .filter(|f| type_of(f) == FIELD)
            .map(|f| f.name.clone())
            .unwrap_or_else(|| field.to_string());
        let source = Source {
            subject,
            field,
            field_name,
        };
        if out.iter().any(|held| held.key() == source.key()) {
            return None;
        }
        out.push(source);
    }
    Some(out)
}

/// The sources a stored computing item follows from, refused, naming the item, when its stored
/// member is malformed, names no source or points outside the stored fields.
pub(crate) fn computing_sources(graph: &Graph, item: &Entity) -> Result<Vec<Source>, RuntimeError> {
    stored_sources(graph, item)
        .filter(|sources| !sources.is_empty() && sources.iter().all(|s| graph.is(s.field, FIELD)))
        .ok_or_else(|| {
            invalid(format!(
                "computed_source_malformed: item \"{}\" needs 1 to {MAX_SOURCES} distinct {{subject, field}} entries in computed_from, each naming an existing field",
                label(item)
            ))
        })
}

/// The lines of one stored revision, for the checks above. A computing item whose stored sources
/// are malformed, and any other item that keeps a `computed_from`, is refused, naming it.
pub(crate) fn stored_lines(graph: &Graph, form_key: &str) -> Result<Vec<Line>, RuntimeError> {
    let mut out = Vec::new();
    for item in graph.of_type(FORM_ITEM) {
        if prop_text(item, "form_key").as_deref() != Some(form_key) {
            continue;
        }
        let field = bound_field(graph, item);
        let relation = line_relation(item);
        let computed_from = if relation == COMPUTES {
            computing_sources(graph, item)?
        } else if prop(item, "computed_from").is_some_and(|value| !value.is_null()) {
            return Err(invalid(format!(
                "computed_from_misplaced: item \"{}\" keeps a computed_from, which only a line that computes its field takes",
                label(item)
            )));
        } else {
            Vec::new()
        };
        out.push(Line {
            label: label(item),
            relation,
            about: prop_text(item, "about"),
            field,
            field_name: field.and_then(|f| graph.get(f)).map(|f| f.name.clone()),
            computed_from,
        });
    }
    Ok(out)
}

/// `computed_from` with each source's field mapped by `map`: ids to content keys on export, keys
/// to ids on replay.
pub(crate) fn map_fields(
    value: &Value,
    mut map: impl FnMut(&str) -> Result<String, RuntimeError>,
) -> Result<Value, RuntimeError> {
    let entries = value
        .as_array()
        .ok_or_else(|| invalid("computed_from is a list of {subject, field}"))?;
    entries
        .iter()
        .map(|entry| {
            match (
                entry.get("subject").and_then(Value::as_str),
                entry.get("field").and_then(Value::as_str),
                entry.as_object().map(|o| o.len()),
            ) {
                (Some(subject), Some(field), Some(2)) => {
                    Ok(json!({"subject": subject, "field": map(field)?}))
                }
                _ => Err(invalid("each entry of computed_from is {subject, field}")),
            }
        })
        .collect::<Result<Vec<_>, _>>()
        .map(Value::Array)
}

/// `computed_from` as a read gives it: each source's subject and its field's name.
pub(crate) fn view(graph: &Graph, item: &Entity) -> Option<Value> {
    let sources = stored_sources(graph, item)?;
    if sources.is_empty() {
        return None;
    }
    Some(Value::Array(
        sources
            .iter()
            .map(|s| json!({"subject": s.subject, "field": s.field_name}))
            .collect(),
    ))
}

#[cfg(test)]
#[path = "computed_tests.rs"]
mod tests;
