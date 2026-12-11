//! Shared classification of Postgres driver errors for batch write summaries.

use khive_storage::{BatchWriteErrorClass, BatchWriteRetryability};
use tokio_postgres::error::SqlState;

/// Map a Postgres driver error onto the batch write error class and retryability used by
/// `upsert_entities` and `upsert_notes`.
pub(crate) fn classify_batch_pg_error(
    error: &tokio_postgres::Error,
) -> (BatchWriteErrorClass, BatchWriteRetryability) {
    match error.code() {
        Some(code) if code.code().starts_with("23") || *code == SqlState::RAISE_EXCEPTION => (
            BatchWriteErrorClass::Constraint,
            BatchWriteRetryability::Permanent,
        ),
        Some(code)
            if *code == SqlState::T_R_SERIALIZATION_FAILURE
                || *code == SqlState::T_R_DEADLOCK_DETECTED
                || *code == SqlState::LOCK_NOT_AVAILABLE =>
        {
            (
                BatchWriteErrorClass::Busy,
                BatchWriteRetryability::Transient,
            )
        }
        Some(code) if *code == SqlState::QUERY_CANCELED => (
            BatchWriteErrorClass::Cancelled,
            BatchWriteRetryability::Transient,
        ),
        Some(_) => (
            BatchWriteErrorClass::Driver,
            BatchWriteRetryability::Unknown,
        ),
        None => (
            BatchWriteErrorClass::Unknown,
            BatchWriteRetryability::Unknown,
        ),
    }
}
