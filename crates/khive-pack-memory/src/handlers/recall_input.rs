use khive_brain_core::{MAX_RECALL_QUERY_ARRAY_BYTES, MAX_RECALL_QUERY_ARRAY_TERMS};
use khive_runtime::RuntimeError;
use serde_json::Value;

/// Admit every term before retrieval. Scalar recall has no aggregate byte bound.
pub(super) fn validate_query(raw: &str) -> Result<&str, RuntimeError> {
    let term = raw.trim();
    if term.is_empty() {
        return Err(RuntimeError::InvalidInput("query must not be empty".into()));
    }
    if !crate::scoring::is_meaningful_recall_query(term) {
        return Err(RuntimeError::InvalidInput(format!(
            "query {term:?} does not contain enough meaningful content \
             (must have at least 2 alphabetic or CJK characters and not consist \
             of repeated characters)"
        )));
    }
    Ok(term)
}

/// The shared diagnostic params still accept only a string. Take the public
/// array separately, leaving the first admitted input for that deserializer.
pub(super) fn take_query_array(params: &mut Value) -> Result<Option<Vec<String>>, RuntimeError> {
    let Some(slot) = params.get_mut("query") else {
        return Ok(None);
    };
    let Value::Array(entries) = slot else {
        return Ok(None);
    };
    if entries.is_empty() {
        return Err(RuntimeError::InvalidInput(
            "query array must not be empty".into(),
        ));
    }
    let mut terms: Vec<String> = Vec::new();
    let mut bytes = 0usize;
    for (index, entry) in entries.iter().enumerate() {
        let raw = entry.as_str().ok_or_else(|| {
            RuntimeError::InvalidInput(format!("query[{index}] must be a string"))
        })?;
        let term = validate_query(raw)?;
        if terms.iter().any(|seen| seen == term) {
            continue;
        }
        if terms.len() == MAX_RECALL_QUERY_ARRAY_TERMS {
            return Err(RuntimeError::InvalidInput(format!(
                "query array exceeds {MAX_RECALL_QUERY_ARRAY_TERMS} distinct terms"
            )));
        }
        bytes = bytes
            .checked_add(term.len())
            .filter(|total| *total <= MAX_RECALL_QUERY_ARRAY_BYTES)
            .ok_or_else(|| {
                RuntimeError::InvalidInput(format!(
                    "query array exceeds {MAX_RECALL_QUERY_ARRAY_BYTES} UTF-8 bytes"
                ))
            })?;
        terms.push(term.to_owned());
    }
    *slot = Value::String(terms[0].clone());
    Ok(Some(terms))
}
