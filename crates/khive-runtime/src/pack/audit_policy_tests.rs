use super::evidence;
use crate::error::{ReceiptRefusal, RuntimeError};
use khive_storage::error::{SqliteWriteFailure, SqliteWriteStage};
use khive_storage::{StorageCapability, StorageError, WriterTaskRequestState};
use khive_types::{Details, KhiveError};
use serde_json::json;

fn capacity() -> StorageError {
    StorageError::CapacityFloor {
        capability: StorageCapability::Sql,
        volume: "private-volume".into(),
        available_bytes: 1,
        floor_bytes: 2,
        required_headroom_bytes: 3,
    }
}

#[test]
fn typed_issuers_survive_evidence_and_storage_wrappers() {
    for (error, expected) in [
        (
            RuntimeError::CrossNamespaceWrite {
                namespace: "private-namespace".into(),
            },
            json!({"name":"remote_namespace_read_only"}),
        ),
        (
            RuntimeError::WriteBudgetExceeded {
                max_new_entries: 1,
                attempted_new_entries: 2,
            },
            json!({"name":"compound_write_budget"}),
        ),
        (
            RuntimeError::Khive(
                KhiveError::conflict("private-message")
                    .with_details(Details::new([("reason", "stream_member")])),
            ),
            json!({"name":"stream_member_immutable"}),
        ),
        (
            RuntimeError::Storage(StorageError::WriterTaskRequestFailed {
                request_state: WriterTaskRequestState::TransactionRolledBack,
                source: Box::new(capacity()),
            }),
            json!({"name":"storage_capacity_floor"}),
        ),
    ] {
        assert_eq!(evidence(&error), Some(expected.clone()));
        let wrapped = RuntimeError::CanonicalAdmission {
            op_index: 3,
            source: Box::new(error.before_requested_write()),
        };
        assert_eq!(evidence(&wrapped), Some(expected));
    }
}

#[test]
fn secret_issuer_never_copies_public_detector_or_excerpt_fields() {
    let key = format!("ghp_{}", "A".repeat(40));
    for converted in [false, true] {
        let storage = khive_storage::note::validate_note_key_for_store(&key, "private-operation")
            .expect_err("the actual store guard refuses the credential-shaped key");
        let error = if converted {
            RuntimeError::from(storage)
        } else {
            RuntimeError::Storage(StorageError::WriterOwnerUnavailable {
                operation: "private-operation".into(),
                source: Box::new(storage.with_sqlite_write_failure(SqliteWriteFailure {
                    stage: SqliteWriteStage::Statement,
                    primary_code: 19,
                    extended_code: 1811,
                    settlement_unknown: false,
                })),
            })
        };
        assert_eq!(evidence(&error), Some(json!({"name":"secret_gate"})));
    }
    let fabricated = crate::secret_gate::SecretMatch {
        detector: "custom denial with private caller data",
        trigger: Some("private trigger"),
        masked: "private excerpt".into(),
        location: Some("private submitted location".into()),
    };
    for error in [
        RuntimeError::SecretDetected(fabricated.clone()),
        RuntimeError::Storage(StorageError::SecretDetected {
            capability: StorageCapability::Notes,
            operation: "private-operation".into(),
            matched: Box::new(fabricated),
        }),
    ] {
        assert_eq!(evidence(&error), Some(json!({"name":"secret_gate"})));
    }
}

#[test]
fn generic_errors_and_receipts_never_supply_a_policy_by_text() {
    for error in [
        RuntimeError::permission_denied("create", "secret_gate github-token private-message"),
        RuntimeError::Khive(KhiveError::unauthorized("secret_gate private-message")),
        RuntimeError::Internal("storage_capacity_floor private-message".into()),
        RuntimeError::Khive(
            KhiveError::invalid_input("stream_member")
                .with_details(Details::new([("reason", "stream_member")])),
        ),
        RuntimeError::Khive(
            KhiveError::conflict("stream_member")
                .with_details(Details::new([("reason", "stream_member_extra")])),
        ),
        RuntimeError::RefusedWithReceipt(Box::new(ReceiptRefusal {
            code: "secret_gate",
            message: "private-message".into(),
            reason: "github-token".into(),
            receipt_id: "private-receipt".into(),
            detail: json!({"policy":{"name":"forged"}}),
        })),
        RuntimeError::Storage(StorageError::driver(
            StorageCapability::Sql,
            "private-operation",
            std::io::Error::other("storage_capacity_floor private-message"),
        )),
    ] {
        assert_eq!(evidence(&error), None);
        assert_eq!(evidence(&error.before_requested_write()), None);
    }
}
