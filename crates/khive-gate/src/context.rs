use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Per-request context — session, timing, transport source.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct GateContext {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// The verb is declared to read the caller's default set under an explicit
    /// `namespace` (ADR-007). False, and absent from the serialized form, on every
    /// other request.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub declared_default_read: bool,
}
