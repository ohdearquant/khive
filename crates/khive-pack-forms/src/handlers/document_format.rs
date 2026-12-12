//! One semantic-version decision for export and every replay validator (ADR-223 A2.7).

use khive_runtime::RuntimeError;
use serde_json::Value;

use super::write::FORMAT;
use crate::store::invalid;
use crate::vocab::{FIELD, FORM_ITEM, FORM_RULE, FORM_TERM};

pub(super) const SEMANTIC_FORMAT: &str = "khive.forms/2";
pub(super) const VALUE_TYPES_FORMAT: &str = "khive.forms/3";
pub(super) const ROLE_ISSUER_CLASSES_FORMAT: &str = "khive.forms/4";
pub(super) const COMPUTED_FORMAT: &str = "khive.forms/5";
pub(super) const CHANNEL_FORMAT: &str = "khive.forms/6";
pub(super) const BOOLEAN_PREMISE_FORMAT: &str = "khive.forms/7";

/// A rule whose premise groups hold a leaf comparing a yes/no answer, bound or waiting
/// (ADR-223 A14.4). Presence decides, so a malformed leaf cannot pass an earlier format.
fn v7_requirement(node: &Value) -> bool {
    node.get("properties")
        .and_then(|properties| properties.get("premise_groups"))
        .and_then(Value::as_array)
        .is_some_and(|groups| {
            groups
                .iter()
                .filter_map(Value::as_array)
                .flatten()
                .any(|leaf| {
                    leaf.get("answer").is_some()
                        || leaf
                            .get("pending")
                            .is_some_and(|pending| pending.get("answer").is_some())
                })
        })
}

/// A channel term, or a rule whose premise groups hold a channel leaf (ADR-223 A13.8).
/// Presence decides, so a malformed leaf cannot pass an earlier format.
fn v6_requirement(node: &Value) -> bool {
    let kind = node.get("type").and_then(Value::as_str).map(str::trim);
    let Some(properties) = node.get("properties").and_then(Value::as_object) else {
        return false;
    };
    if kind == Some(FORM_TERM) && properties.get("list").is_some_and(|l| l == "channel") {
        return true;
    }
    properties
        .get("premise_groups")
        .and_then(Value::as_array)
        .is_some_and(|groups| {
            groups
                .iter()
                .filter_map(Value::as_array)
                .flatten()
                .any(|leaf| leaf.get("channel").is_some())
        })
}

/// A computing line, or a `computed_from` on any node (ADR-223 A12.6). Presence decides, so a
/// malformed member cannot pass an earlier format.
fn v5_requirement(node: &Value) -> bool {
    let kind = node.get("type").and_then(Value::as_str).map(str::trim);
    node.get("properties")
        .and_then(Value::as_object)
        .is_some_and(|properties| {
            properties.contains_key("computed_from")
                || (kind == Some(FORM_ITEM)
                    && properties.get("relation").is_some_and(|r| r == "computes"))
        })
}

fn v4_requirement(node: &Value) -> bool {
    node.get("properties")
        .and_then(Value::as_object)
        .is_some_and(|properties| properties.contains_key("role_issuer_classes"))
}

fn v3_requirement(node: &Value) -> bool {
    let kind = node.get("type").and_then(Value::as_str).map(str::trim);
    let properties = node.get("properties").and_then(Value::as_object);
    let value_type = match kind {
        Some(FIELD) => properties.and_then(|p| p.get("value_type")),
        Some(FORM_ITEM) => properties
            .and_then(|p| p.get("proposed_field"))
            .and_then(Value::as_object)
            .and_then(|p| p.get("value_type")),
        _ => None,
    };
    value_type
        .and_then(Value::as_str)
        .is_some_and(|value| matches!(value, "boolean" | "list"))
}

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
    if nodes.iter().any(v7_requirement) {
        BOOLEAN_PREMISE_FORMAT
    } else if nodes.iter().any(v6_requirement) {
        CHANNEL_FORMAT
    } else if nodes.iter().any(v5_requirement) {
        COMPUTED_FORMAT
    } else if nodes.iter().any(v4_requirement) {
        ROLE_ISSUER_CLASSES_FORMAT
    } else if nodes.iter().any(v3_requirement) {
        VALUE_TYPES_FORMAT
    } else if nodes.iter().any(|node| v2_requirement(node).is_some()) {
        SEMANTIC_FORMAT
    } else {
        FORMAT
    }
}

pub(super) fn check_node(format: &str, node: &Value) -> Result<(), RuntimeError> {
    if format != BOOLEAN_PREMISE_FORMAT && v7_requirement(node) {
        return Err(invalid(
            "premises that compare a true or false answer require document format khive.forms/7",
        ));
    }
    if format != CHANNEL_FORMAT && format != BOOLEAN_PREMISE_FORMAT && v6_requirement(node) {
        return Err(invalid(
            "channel terms and channel premises require document format khive.forms/6",
        ));
    }
    if format != COMPUTED_FORMAT
        && format != CHANNEL_FORMAT
        && format != BOOLEAN_PREMISE_FORMAT
        && v5_requirement(node)
    {
        return Err(invalid(
            "computed lines require document format khive.forms/5",
        ));
    }
    if format != ROLE_ISSUER_CLASSES_FORMAT
        && format != COMPUTED_FORMAT
        && format != CHANNEL_FORMAT
        && format != BOOLEAN_PREMISE_FORMAT
        && v4_requirement(node)
    {
        return Err(invalid(
            "role issuer classes require document format khive.forms/4",
        ));
    }
    if format != VALUE_TYPES_FORMAT
        && format != ROLE_ISSUER_CLASSES_FORMAT
        && format != COMPUTED_FORMAT
        && format != CHANNEL_FORMAT
        && format != BOOLEAN_PREMISE_FORMAT
        && v3_requirement(node)
    {
        return Err(invalid(
            "boolean and list fields and field proposals require document format khive.forms/3",
        ));
    }
    if format == FORMAT {
        if let Some(reason) = v2_requirement(node) {
            return Err(invalid(reason));
        }
    }
    Ok(())
}
