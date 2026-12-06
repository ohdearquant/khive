use super::sole_stream_write_failure;
use khive_runtime::{runtime_error_value, DomainDisposition, RuntimeError};
use khive_storage::{StorageError, WriterTaskRequestState};

#[test]
fn only_a_sole_write_promotes_admission_and_retains_unknown_settlement() {
    for sole_write in [false, true] {
        for error in [
            StorageError::WriteQueueFull { timeout_ms: 31 },
            StorageError::WriterTaskBusy { timeout_ms: 37 },
            StorageError::writer_task_terminated(WriterTaskRequestState::NotStarted),
            StorageError::writer_task_terminated(WriterTaskRequestState::TransactionRolledBack),
        ] {
            let mapped = sole_stream_write_failure(error.into(), sole_write);
            assert_eq!(
                mapped.batch_write_disposition(),
                sole_write.then_some(DomainDisposition::NotCommitted)
            );
            assert!(matches!(mapped.refusal_source(), RuntimeError::Storage(_)));
        }
        let error = sole_stream_write_failure(
            StorageError::writer_task_terminated(WriterTaskRequestState::SideEffectsUnknown).into(),
            sole_write,
        );
        let wire = runtime_error_value(error, DomainDisposition::Unknown);
        assert_eq!(wire["domain_disposition"], "unknown");
        assert_ne!(wire["retryable"], true);
    }
}

#[test]
fn existing_settlement_and_sanitized_plan_failures_are_unchanged() {
    for sole_write in [false, true] {
        let settled =
            RuntimeError::atomic_write_failure(StorageError::WriteQueueFull { timeout_ms: 41 });
        let expected = runtime_error_value(
            RuntimeError::atomic_write_failure(StorageError::WriteQueueFull { timeout_ms: 41 }),
            DomainDisposition::NotCommitted,
        );
        assert_eq!(
            runtime_error_value(
                sole_stream_write_failure(settled, sole_write),
                DomainDisposition::NotCommitted,
            ),
            expected
        );
        let message = "stream append plan failed: statement failed in storage";
        let error = sole_stream_write_failure(RuntimeError::Internal(message.into()), sole_write);
        assert!(matches!(&error, RuntimeError::Internal(actual) if actual == message));
        assert_eq!(error.batch_write_disposition(), None);
    }
}

#[test]
fn queue_refusal_changes_only_the_observed_wire_disposition() {
    // Owner receipt 32080d5d, harness.log line 222. The verb is in the
    // outer VerbFailure envelope; both stream calls share this error shape.
    let observed = serde_json::json!({
        "capability": null,
        "code": "writer_queue_saturated",
        "domain_disposition": "unknown",
        "kind": "unavailable",
        "message": "storage: write queue full: timed out after 250ms waiting for writer task capacity",
        "operation": null,
        "retry_after_ms": 250,
        "retryable": true,
        "scope": "writer_admission",
        "stage": "writer_queue_saturated",
        "timeout_ms": 250
    });
    for sole_write in [false, true] {
        let mut expected = observed.clone();
        if sole_write {
            expected["domain_disposition"] = serde_json::json!("not_committed");
        }
        let error = sole_stream_write_failure(
            StorageError::WriteQueueFull { timeout_ms: 250 }.into(),
            sole_write,
        );
        assert_eq!(
            runtime_error_value(error, DomainDisposition::Unknown),
            expected
        );
    }
}
