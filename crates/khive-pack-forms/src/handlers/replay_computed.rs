//! Computed lines in a replayed document (ADR-223 A12.6): every revision's computed lines pass
//! the checks forms.load runs, before anything is written, and the first failure refuses the
//! whole document.

use std::collections::{HashMap, HashSet};

use khive_runtime::RuntimeError;
use serde_json::Value;
use uuid::Uuid;

use super::computed::{self, Line, Source, COMPUTES};
use super::params::{self, Args};
use crate::store::invalid;
use crate::text::normalize;
use crate::vocab::{DOCUMENT_TYPE, FIELD, FIELD_VALUE, FORM, FORM_ITEM, FORM_SUBJECT};

pub(super) fn check(doc: &Args) -> Result<(), RuntimeError> {
    let nodes = params::list(doc, "nodes")?;
    let mut by_key: HashMap<String, &Args> = HashMap::new();
    for node in nodes {
        let node = params::entry(node, "node")?;
        by_key.insert(params::text(node, "key")?, node);
    }
    let type_of = |key: &str| -> Option<String> {
        by_key
            .get(key)
            .and_then(|node| node.get("type"))
            .and_then(Value::as_str)
            .map(|t| t.trim().to_owned())
    };
    let is_system = |key: &str| -> bool {
        by_key
            .get(key)
            .and_then(|node| node.get("properties"))
            .and_then(|properties| properties.get("system"))
            .and_then(Value::as_bool)
            == Some(true)
    };
    let mut bound: HashMap<String, String> = HashMap::new();
    let mut parent: HashMap<String, String> = HashMap::new();
    // The form revisions a system document type contains, whose lines only state.
    let mut system_forms: HashSet<String> = HashSet::new();
    for edge in params::list(doc, "edges")? {
        let edge = params::entry(edge, "edge")?;
        let (source, relation, target) = (
            params::text(edge, "source")?,
            params::text(edge, "relation")?,
            params::text(edge, "target")?,
        );
        match relation.as_str() {
            "variant_of" if type_of(&source).as_deref() == Some(FORM_ITEM) => {
                bound.insert(source, target);
            }
            "contains"
                if type_of(&source).as_deref() == Some(FIELD)
                    && type_of(&target).as_deref() == Some(FIELD_VALUE) =>
            {
                parent.insert(target, source);
            }
            "contains"
                if type_of(&source).as_deref() == Some(DOCUMENT_TYPE)
                    && type_of(&target).as_deref() == Some(FORM)
                    && is_system(&source) =>
            {
                system_forms.insert(target);
            }
            _ => {}
        }
    }
    // A stand-in id for each field key, so the load checks can run on the document alone.
    let mut ids: HashMap<String, Uuid> = HashMap::new();
    let mut id_of = |key: &str| -> Uuid {
        let next = Uuid::from_u128(ids.len() as u128 + 1);
        *ids.entry(key.to_owned()).or_insert(next)
    };
    let field_name = |key: &str| -> Option<String> {
        by_key
            .get(key)
            .and_then(|node| node.get("name"))
            .and_then(Value::as_str)
            .map(str::to_owned)
    };

    let mut subjects: HashMap<String, Vec<String>> = HashMap::new();
    let mut revisions: HashMap<String, Vec<Line>> = HashMap::new();
    let mut keys: Vec<&String> = by_key.keys().collect();
    keys.sort();
    for key in keys {
        let node = by_key[key];
        let kind = params::text(node, "type")?;
        let Some(properties) = params::object(node, "properties")? else {
            continue;
        };
        let form_key = params::opt_text(properties, "form_key")?;
        if kind.trim() == FORM_SUBJECT {
            if let (Some(form_key), Some(id)) =
                (form_key, params::opt_text(properties, "subject_id")?)
            {
                subjects.entry(form_key).or_default().push(normalize(&id));
            }
            continue;
        }
        if kind.trim() != FORM_ITEM {
            if properties.contains_key("computed_from") {
                return Err(invalid("computed_from belongs only to a form item"));
            }
            continue;
        }
        let relation =
            params::opt_text(properties, "relation")?.unwrap_or_else(|| "asks".to_owned());
        let label = params::opt_text(properties, "label")?
            .or_else(|| params::opt_text(node, "name").ok().flatten())
            .unwrap_or_default();
        let given = properties.get("computed_from").filter(|v| !v.is_null());
        if relation != COMPUTES && given.is_some() {
            return Err(invalid(format!(
                "a replayed item \"{label}\" names computed_from, which only a computing line takes"
            )));
        }
        if relation == COMPUTES {
            // What forms.load refuses on a computing line (ADR-223 A12.3); a necessity and a
            // group are refused by the replay necessity checks before this one runs.
            let item_kind = params::opt_text(properties, "item_kind")?.unwrap_or_default();
            if item_kind != "text" && item_kind != "choice" {
                return Err(invalid(format!(
                    "a replayed computing line \"{label}\" is a text or choice item, not \"{item_kind}\""
                )));
            }
            for (member, why) in [
                ("filled_by", "no subject fills it in"),
                (
                    "known_to",
                    "no subject holds its value apart from the document",
                ),
                ("document_type", "it takes no attached document"),
                ("selects", "it is never answered, so it selects nothing"),
            ] {
                if properties.get(member).is_some_and(|value| !value.is_null()) {
                    return Err(invalid(format!(
                        "a replayed computing line \"{label}\" names {member}, which it does not take: {why}"
                    )));
                }
            }
            if bound
                .get(key)
                .is_some_and(|target| type_of(target).as_deref() == Some(FIELD_VALUE))
            {
                return Err(invalid(format!(
                    "a replayed computing line \"{label}\" binds a value of its field; a computing line binds the field"
                )));
            }
            match form_key.as_deref() {
                None => {
                    return Err(invalid(format!(
                        "a replayed computing line \"{label}\" names no form_key"
                    )))
                }
                Some(form) if system_forms.contains(form) => {
                    return Err(invalid(format!(
                        "a replayed computing line \"{label}\" is on a revision of a system document type, whose lines only state"
                    )))
                }
                Some(_) => {}
            }
        }
        let field_key = bound
            .get(key)
            .map(|target| match type_of(target).as_deref() {
                Some(FIELD_VALUE) => parent.get(target).cloned(),
                _ => Some(target.clone()),
            });
        let field_key = field_key.flatten();
        let mut sources = Vec::new();
        if relation == COMPUTES {
            let Some(Value::Array(entries)) = given else {
                return Err(invalid(format!(
                    "a replayed computing line \"{label}\" has no computed_from list"
                )));
            };
            if entries.is_empty() || entries.len() > computed::MAX_SOURCES {
                return Err(invalid(format!(
                    "a replayed computing line \"{label}\" names {} sources; a computed line follows from 1 to {}",
                    entries.len(),
                    computed::MAX_SOURCES
                )));
            }
            for entry in entries {
                let (Some(subject), Some(source_key), Some(2)) = (
                    entry.get("subject").and_then(Value::as_str),
                    entry.get("field").and_then(Value::as_str),
                    entry.as_object().map(|o| o.len()),
                ) else {
                    return Err(invalid(format!(
                        "a replayed computing line \"{label}\" has an entry of computed_from that is not {{subject, field}}"
                    )));
                };
                if type_of(source_key).as_deref() != Some(FIELD) {
                    return Err(invalid(format!(
                        "a replayed computing line \"{label}\" computes from \"{source_key}\", which is no field of the document"
                    )));
                }
                let source = Source {
                    subject: subject.to_owned(),
                    field: id_of(source_key),
                    field_name: field_name(source_key).unwrap_or_else(|| source_key.to_owned()),
                };
                if sources.iter().any(|s: &Source| {
                    normalize(&s.subject) == normalize(subject) && s.field == source.field
                }) {
                    return Err(invalid(format!(
                        "a replayed computing line \"{label}\" names (\"{subject}\", \"{}\") twice",
                        source.field_name
                    )));
                }
                sources.push(source);
            }
        }
        let Some(form_key) = form_key else {
            continue;
        };
        revisions.entry(form_key).or_default().push(Line {
            label,
            relation,
            about: params::opt_text(properties, "about")?,
            field: field_key.as_deref().map(&mut id_of),
            field_name: field_key.as_deref().and_then(field_name),
            computed_from: sources,
        });
    }

    let mut forms: Vec<&String> = revisions.keys().collect();
    forms.sort();
    for form_key in forms {
        let lines = &revisions[form_key];
        if !lines.iter().any(|l| l.relation == COMPUTES) {
            continue;
        }
        let declared = subjects.get(form_key).cloned().unwrap_or_default();
        for line in lines {
            for source in &line.computed_from {
                if !declared.contains(&normalize(&source.subject)) {
                    return Err(invalid(format!(
                        "a replayed computing line \"{}\" computes from subject \"{}\", which its form does not declare",
                        line.label, source.subject
                    )));
                }
            }
        }
        computed::check_revision(lines)?;
    }
    Ok(())
}
