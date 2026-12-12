//! The explicit-unstated necessity is semantic data: old replay must not silently read it.

use std::collections::HashMap;

use khive_runtime::RuntimeError;
use serde_json::Value;

use super::super::document_format::{
    self, BOOLEAN_PREMISE_FORMAT, CHANNEL_FORMAT, COMPUTED_FORMAT, ROLE_ISSUER_CLASSES_FORMAT,
    SEMANTIC_FORMAT, VALUE_TYPES_FORMAT,
};
use super::{params, FORMAT};
use crate::store::invalid;
use crate::vocab::{self, FORM_ITEM, FORM_RULE, LINE_RELATIONS, NECESSITIES};

/// All checks precede staging/committing nodes. Replay keeps a value, never supplies defaults.
pub(super) fn check(doc: &params::Args) -> Result<(), RuntimeError> {
    let format = params::text(doc, "format")?;
    if format != FORMAT
        && format != SEMANTIC_FORMAT
        && format != VALUE_TYPES_FORMAT
        && format != ROLE_ISSUER_CLASSES_FORMAT
        && format != COMPUTED_FORMAT
        && format != CHANNEL_FORMAT
        && format != BOOLEAN_PREMISE_FORMAT
    {
        return Err(invalid(format!(
            "document format is \"{format}\"; forms.replay reads \"{FORMAT}\", \"{SEMANTIC_FORMAT}\", \"{VALUE_TYPES_FORMAT}\", \"{ROLE_ISSUER_CLASSES_FORMAT}\", \"{COMPUTED_FORMAT}\", \"{CHANNEL_FORMAT}\" or \"{BOOLEAN_PREMISE_FORMAT}\""
        )));
    }
    let nodes = params::list(doc, "nodes")?;
    let mut by_key = HashMap::new();
    for node in nodes {
        let node = params::entry(node, "node")?;
        by_key.insert(params::text(node, "key")?, node);
    }
    let mut conclusions: Option<HashMap<String, Vec<String>>> = None;
    for node in nodes {
        document_format::check_node(&format, node)?;
        let node = params::entry(node, "node")?;
        let kind = params::text(node, "type")?;
        if kind == FORM_RULE {
            let Some(properties) = params::object(node, "properties")? else {
                continue;
            };
            let necessity = match properties.get("necessity") {
                None | Some(Value::Null) => continue,
                Some(Value::String(value)) if NECESSITIES.contains(&value.as_str()) => value,
                Some(_) => {
                    return Err(invalid(
                        "replayed rule necessity must be a canonical necessity",
                    ))
                }
            };
            let rule_key = params::text(node, "key")?;
            let mut enables_item = false;
            if conclusions.is_none() {
                let mut index: HashMap<String, Vec<String>> = HashMap::new();
                for edge in params::list(doc, "edges")? {
                    let edge = params::entry(edge, "edge")?;
                    if params::text(edge, "relation")? == "enables" {
                        index
                            .entry(params::text(edge, "source")?)
                            .or_default()
                            .push(params::text(edge, "target")?);
                    }
                }
                conclusions = Some(index);
            }
            for target_key in conclusions
                .as_ref()
                .and_then(|index| index.get(&rule_key))
                .into_iter()
                .flatten()
            {
                let Some(target) = by_key.get(target_key) else {
                    continue;
                };
                if params::text(target, "type")? != FORM_ITEM {
                    continue;
                }
                enables_item = true;
                let item = params::object(target, "properties")?.ok_or_else(|| {
                    invalid("a rule gives a necessity to a line without properties")
                })?;
                if params::text(item, "form_key")? != params::text(properties, "form_key")? {
                    return Err(invalid(
                        "a replayed rule gives a necessity to a line of another form revision",
                    ));
                }
                let relation =
                    params::opt_text(item, "relation")?.unwrap_or_else(|| "asks".to_owned());
                let item_kind = params::text(item, "item_kind")?;
                if relation == "states"
                    || relation == "computes"
                    || (relation != "requires" && !vocab::item_needs_field(&item_kind))
                {
                    return Err(invalid(
                        "a replayed rule gives a necessity to a line that has none",
                    ));
                }
                if necessity == "one_of" && params::opt_text(item, "group")?.is_none() {
                    return Err(invalid(
                        "a replayed rule gives one_of to a line without a group",
                    ));
                }
            }
            if !enables_item {
                return Err(invalid(
                    "a replayed rule gives a necessity but enables no line",
                ));
            }
            continue;
        }
        // Match replay's own type parser: a padded spelling must not bypass the format guard.
        if kind != FORM_ITEM {
            continue;
        }
        let Some(properties) = params::object(node, "properties")? else {
            continue;
        };
        let necessity = match properties.get("necessity") {
            None | Some(Value::Null) => None,
            Some(Value::String(value)) if NECESSITIES.contains(&value.as_str()) => {
                Some(value.as_str())
            }
            Some(_) => {
                return Err(invalid(
                    "replayed item necessity must be a canonical necessity",
                ))
            }
        };
        let relation = params::one_of(
            params::opt_text(properties, "relation")?.unwrap_or_else(|| "asks".to_owned()),
            "relation",
            &LINE_RELATIONS,
        )?;
        if necessity.is_some() && relation == "states" {
            return Err(invalid("a replayed stating line has no necessity"));
        }
        if necessity.is_some() && relation == "computes" {
            return Err(invalid("a replayed computing line has no necessity"));
        }
        if necessity.is_some() && relation == "asks" {
            let kind = params::text(properties, "item_kind")?;
            if !vocab::item_needs_field(&kind) {
                return Err(invalid(
                    "a replayed line that asks for no field has no necessity",
                ));
            }
        }
        let group = params::opt_text(properties, "group")?;
        match (necessity, group) {
            (Some("one_of"), None) => {
                return Err(invalid("a replayed one_of line needs its group"))
            }
            (Some("one_of"), Some(_)) | (_, None) => {}
            (_, Some(_)) => return Err(invalid("only a replayed one_of line has a group")),
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "document_format_tests.rs"]
mod tests;
