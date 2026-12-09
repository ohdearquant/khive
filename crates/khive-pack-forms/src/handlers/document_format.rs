//! One semantic-version decision for export and every replay validator (ADR-223 A2.7).

use khive_runtime::RuntimeError;
use serde_json::Value;

use super::write::FORMAT;
use crate::store::invalid;
use crate::vocab::{FORM_ITEM, FORM_RULE};

pub(super) const SEMANTIC_FORMAT: &str = "khive.forms/2";

/// Presence, including null or malformed values, cannot bypass the version marker.
/// Shape and meaning are still checked by the owning replay validator.
fn v2_requirement(node: &Value) -> Option<&'static str> {
    let kind = node.get("type").and_then(Value::as_str).map(str::trim);
    let properties = node.get("properties").and_then(Value::as_object)?;
    if kind == Some(FORM_ITEM)
        && properties
            .get("necessity")
            .is_some_and(|v| v == "not_stated")
    {
        return Some("explicit not_stated requires document format khive.forms/2");
    }
    if kind == Some(FORM_RULE) && properties.contains_key("when") {
        return Some("rule when requires document format khive.forms/2");
    }
    // Export already guarded this property even on an invalid non-rule node. Retain that
    // conservative marker; replay separately refuses ownership outside a form rule.
    if properties.contains_key("premise_groups") {
        return Some("grouped or scoped premises require document format khive.forms/2");
    }
    if kind == Some(FORM_RULE) {
        if properties.contains_key("necessity") {
            return Some("rule necessity requires document format khive.forms/2");
        }
        if properties.get("origin").is_some_and(|v| v == "learned") {
            return Some("learned rules require document format khive.forms/2");
        }
        if properties.contains_key("evidence") {
            return Some("rule evidence requires document format khive.forms/2");
        }
    }
    None
}

pub(super) fn export_format(nodes: &[Value]) -> &'static str {
    if nodes.iter().any(|node| v2_requirement(node).is_some()) {
        SEMANTIC_FORMAT
    } else {
        FORMAT
    }
}

pub(super) fn check_node(format: &str, node: &Value) -> Result<(), RuntimeError> {
    if format != SEMANTIC_FORMAT {
        if let Some(reason) = v2_requirement(node) {
            return Err(invalid(reason));
        }
    }
    Ok(())
}
