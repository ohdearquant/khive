//! Printed rules retain their authority; learned rules retain evidence and stay advisory.

use std::collections::HashSet;

use khive_runtime::RuntimeError;
use khive_storage::Entity;
use serde_json::{json, Map, Value};

use super::params::{self, Args};
use crate::store::{invalid, prop, props};
use crate::vocab::{FORM, FORM_RULE};

fn origin(args: &Args) -> Result<&str, RuntimeError> {
    match args.get("origin") {
        None => Ok("printed"),
        Some(Value::String(value)) if matches!(value.as_str(), "printed" | "learned") => Ok(value),
        _ => Err(invalid("rule origin must be printed or learned")),
    }
}

fn evidence(args: &Args) -> Result<Vec<String>, RuntimeError> {
    let entries = args
        .get("evidence")
        .and_then(Value::as_array)
        .filter(|entries| (1..=16).contains(&entries.len()))
        .ok_or_else(|| invalid("a learned rule needs 1–16 evidence references"))?;
    let mut seen = HashSet::new();
    entries
        .iter()
        .map(|entry| {
            let text = entry
                .as_str()
                .filter(|text| !text.trim().is_empty() && text.len() <= 2048)
                .ok_or_else(|| {
                    invalid(
                        "each learned evidence reference is nonempty text of at most 2048 bytes",
                    )
                })?;
            if !seen.insert(text) {
                return Err(invalid("learned evidence references must be distinct"));
            }
            // References are opaque: preserve their exact spelling and caller order.
            Ok(text.to_owned())
        })
        .collect()
}

/// The provenance properties only; the caller supplies text and owning form.
pub(super) fn load(args: &Args) -> Result<Map<String, Value>, RuntimeError> {
    let kind = origin(args)?;
    let mut properties = Map::new();
    if kind == "learned" {
        if args.contains_key("page") {
            return Err(invalid("a learned rule must omit page"));
        }
        properties.insert("origin".to_owned(), json!(kind));
        properties.insert("evidence".to_owned(), json!(evidence(args)?));
    } else {
        if args.contains_key("evidence") {
            return Err(invalid("a printed rule has no learned evidence"));
        }
        properties.insert("source_page".to_owned(), params::number(args, "page")?);
    }
    Ok(properties)
}

pub(super) fn learned(rule: &Entity) -> bool {
    prop(rule, "origin").and_then(Value::as_str) == Some("learned")
}

/// Add provenance to an existing source/detail view without fabricating a learned page.
pub(super) fn decorate(rule: &Entity, view: &mut Value) {
    view["origin"] = json!(if learned(rule) { "learned" } else { "printed" });
    if learned(rule) {
        view.as_object_mut()
            .expect("rule view is an object")
            .remove("page");
        view["evidence"] = prop(rule, "evidence").cloned().unwrap_or(Value::Null);
    }
}

fn stored(args: &Args) -> Result<(), RuntimeError> {
    if origin(args)? == "learned" {
        if args.contains_key("source_page") {
            return Err(invalid("a learned rule must omit source_page"));
        }
        evidence(args)?;
    } else if args.contains_key("evidence") {
        return Err(invalid("a printed rule has no learned evidence"));
    }
    Ok(())
}

pub(super) fn valid_source(rule: &Entity) -> bool {
    stored(&props(rule)).is_ok()
}

pub(super) fn valid_evidence(rule: &Entity) -> bool {
    evidence(&props(rule)).is_ok()
}

/// Validate all new semantics before replay stages any records. Old printed rows are unchanged.
pub(super) fn replay(doc: &Args) -> Result<(), RuntimeError> {
    let nodes = params::list(doc, "nodes")?;
    let mut forms = HashSet::new();
    for node in nodes {
        let node = params::entry(node, "node")?;
        if params::text(node, "type")? == FORM {
            forms.insert(params::text(node, "key")?);
        }
    }
    for node in nodes {
        let node = params::entry(node, "node")?;
        if params::text(node, "type")? != FORM_RULE {
            continue;
        }
        let properties = params::object(node, "properties")?
            .ok_or_else(|| invalid("a replayed rule needs properties"))?;
        stored(properties)?;
        if origin(properties)? == "learned" {
            if params::text(doc, "format")? != "khive.forms/2" {
                return Err(invalid(
                    "learned rules require document format khive.forms/2",
                ));
            }
            let owner = properties.get("form_key").and_then(Value::as_str);
            if !owner.is_some_and(|key| forms.contains(key)) {
                return Err(invalid("a replayed learned rule needs its owning form"));
            }
        }
    }
    Ok(())
}
