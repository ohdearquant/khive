//! Policy provenance established by a typed handler error, never its display text.

use crate::RuntimeError;
use khive_storage::StorageError;
use serde_json::{json, Value};

pub(super) fn evidence(error: &RuntimeError) -> Option<Value> {
    match error.refusal_source() {
        RuntimeError::SecretDetected(_) => Some(secret_evidence()),
        RuntimeError::CrossNamespaceWrite { .. } => {
            Some(json!({"name": "remote_namespace_read_only"}))
        }
        RuntimeError::WriteBudgetExceeded { .. } => Some(json!({"name": "compound_write_budget"})),
        RuntimeError::Storage(error) => storage_evidence(error),
        error if error.is_stream_policy_refusal() => {
            Some(json!({"name": "stream_member_immutable"}))
        }
        // PermissionDenied, Unauthorized and receipt reason/code alone do not
        // establish a policy issuer. Never infer one from arbitrary error text.
        _ => None,
    }
}

fn storage_evidence(mut error: &StorageError) -> Option<Value> {
    loop {
        error = match error {
            StorageError::SqliteWrite { source, .. }
            | StorageError::WriterTaskRequestFailed { source, .. }
            | StorageError::WriterOwnerUnavailable { source, .. } => source,
            StorageError::SecretDetected { .. } => return Some(secret_evidence()),
            StorageError::CapacityFloor { .. } => {
                return Some(json!({"name": "storage_capacity_floor"}));
            }
            _ => return None,
        };
    }
}

fn secret_evidence() -> Value {
    // SecretMatch.detector is public and accepts arbitrary static text. Until
    // storage exposes a validated rule identifier, persist only our fixed issuer.
    json!({"name": "secret_gate"})
}

#[cfg(test)]
#[path = "audit_policy_tests.rs"]
mod tests;
