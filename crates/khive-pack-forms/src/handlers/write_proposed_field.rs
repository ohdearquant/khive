//! The validated field proposal kept on an item as historical evidence (Forms A2.2/F7).
//! It neither claims field wordings nor changes which field the item is bound to.

use super::{field_spec, invalid, Args, FieldSpec, RuntimeError, FORM_ITEM};
use serde_json::{json, Value};

/// Capture before alias filtering or field creation can change the working specification.
pub(super) fn capture(spec: &FieldSpec) -> Value {
    let mut proposal = json!({
        "name": spec.name,
        "definition": spec.definition,
        "value_type": spec.value_type,
        "aliases": spec.aliases,
        "values": spec.values.iter().map(|(name, definition)| {
            json!({"name": name, "definition": definition})
        }).collect::<Vec<_>>(),
        "exclusive": spec.exclusive,
    });
    if let Some(comparison) = &spec.comparison {
        proposal["comparison"] = json!(comparison);
    }
    proposal
}

/// Replay accepts the complete canonical property emitted by add_item, never a looser request
/// spelling or unsupported field metadata. Validation stages no nodes, edges or name claims.
pub(super) fn validate_replay(kind: &str, properties: &Args) -> Result<(), RuntimeError> {
    let Some(value) = properties.get("proposed_field") else {
        return Ok(());
    };
    let refused = |message: &str| invalid(format!("proposed_field: {message}"));
    if kind != FORM_ITEM {
        return Err(refused("only a form item can retain a field proposal"));
    }
    let object = value
        .as_object()
        .ok_or_else(|| refused("the stored proposal must be an object"))?;
    if object.keys().any(|key| {
        !matches!(
            key.as_str(),
            "name"
                | "definition"
                | "value_type"
                | "aliases"
                | "values"
                | "exclusive"
                | "comparison"
        )
    }) {
        return Err(refused("the stored proposal has unsupported members"));
    }
    let spec = field_spec(object).map_err(|error| refused(&error.to_string()))?;
    if &capture(&spec) != value {
        return Err(refused(
            "the stored proposal must have its complete canonical shape",
        ));
    }
    Ok(())
}
