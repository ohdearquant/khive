use std::borrow::Cow;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const MAX_RECALL_QUERY_ARRAY_TERMS: usize = 8;
pub const MAX_RECALL_QUERY_ARRAY_BYTES: usize = 4_096;

/// Evidence on the Memory-to-Brain serve wire. Array terms have already
/// passed Memory's query admission and are in first-occurrence order.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(untagged)]
pub enum ServeQuery {
    Scalar(String),
    Array(Vec<String>),
}

impl ServeQuery {
    /// Check the array envelope at the ledger boundary before any write.
    pub fn validate(&self) -> Result<(), String> {
        let Self::Array(terms) = self else {
            return Ok(());
        };
        if terms.is_empty() || terms.len() > MAX_RECALL_QUERY_ARRAY_TERMS {
            return Err(format!(
                "query_raw must contain 1 to {MAX_RECALL_QUERY_ARRAY_TERMS} query terms"
            ));
        }
        let mut bytes = 0usize;
        for term in terms {
            bytes = bytes
                .checked_add(term.len())
                .filter(|total| *total <= MAX_RECALL_QUERY_ARRAY_BYTES)
                .ok_or_else(|| {
                    format!("query_raw array exceeds {MAX_RECALL_QUERY_ARRAY_BYTES} UTF-8 bytes")
                })?;
            if term.trim().is_empty() {
                return Err("query_raw array terms must not be blank".into());
            }
        }
        Ok(())
    }

    /// Use the same stored text in the event and ledger.
    pub fn stored_raw(&self) -> Cow<'_, str> {
        match self {
            Self::Scalar(query) => Cow::Borrowed(query),
            Self::Array(terms) => Cow::Owned(serde_json::Value::from(terms.clone()).to_string()),
        }
    }

    /// Hash the original query terms before applying JSON escaping.
    pub fn query_class(&self) -> String {
        match self {
            Self::Scalar(query) => compute_query_class(query),
            Self::Array(terms) => compute_query_class(&terms.join(" ")),
        }
    }
}

/// Compute the deterministic query-class key defined by ADR-081 section 4.
pub fn compute_query_class(query_raw: &str) -> String {
    let lowered = query_raw.to_lowercase();
    let stripped: String = lowered
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect();
    let mut tokens: Vec<&str> = stripped.split_whitespace().collect();
    tokens.sort_unstable();
    tokens.dedup();
    let normalized = tokens.join(" ");
    let mut hasher = Sha256::new();
    hasher.update(normalized.as_bytes());
    let digest = hasher.finalize();
    hex::encode(digest)[..16].to_string()
}
