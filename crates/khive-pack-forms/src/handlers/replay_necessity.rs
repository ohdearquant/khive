//! The explicit-unstated necessity is semantic data: old replay must not silently read it.

use khive_runtime::RuntimeError;
use serde_json::Value;

use super::{params, FORMAT};
use crate::store::invalid;
use crate::vocab::{self, FORM_ITEM, FORM_RULE, LINE_RELATIONS, NECESSITIES};

const NECESSITY_FORMAT: &str = "khive.forms/2";

pub(crate) fn export_format(nodes: &[Value]) -> &'static str {
    if nodes.iter().any(|node| {
        (node["type"] == FORM_ITEM && node["properties"]["necessity"] == "not_stated")
            || node["properties"].get("premise_groups").is_some()
            || (node["type"] == FORM_RULE && node["properties"]["origin"] == "learned")
    }) {
        NECESSITY_FORMAT
    } else {
        FORMAT
    }
}

/// All checks precede staging/committing nodes. Replay keeps a value, never supplies defaults.
pub(super) fn check(doc: &params::Args) -> Result<(), RuntimeError> {
    let format = params::text(doc, "format")?;
    if format != FORMAT && format != NECESSITY_FORMAT {
        return Err(invalid(format!(
            "document format is \"{format}\"; forms.replay reads \"{FORMAT}\" or \"{NECESSITY_FORMAT}\""
        )));
    }
    for node in params::list(doc, "nodes")? {
        let node = params::entry(node, "node")?;
        // Match replay's own type parser: a padded spelling must not bypass the format guard.
        if params::text(node, "type")? != FORM_ITEM {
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
        if necessity == Some("not_stated") && format == FORMAT {
            return Err(invalid(
                "explicit not_stated requires document format khive.forms/2",
            ));
        }
        let relation = params::one_of(
            params::opt_text(properties, "relation")?.unwrap_or_else(|| "asks".to_owned()),
            "relation",
            &LINE_RELATIONS,
        )?;
        if necessity.is_some() && relation == "states" {
            return Err(invalid("a replayed stating line has no necessity"));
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
