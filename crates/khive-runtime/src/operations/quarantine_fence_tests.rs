use super::owner_insert_was_fenced;
use khive_db::stores::attachment::ATTACHMENT_BLOB_SWEEP_FENCE_MESSAGE;
use khive_storage::error::{SqliteWriteFailure, SqliteWriteStage};
use khive_storage::{StorageCapability, StorageError, WriterTaskRequestState};

fn driver(capability: StorageCapability, operation: &'static str) -> StorageError {
    StorageError::driver(
        capability,
        operation,
        rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CONSTRAINT_TRIGGER),
            Some(ATTACHMENT_BLOB_SWEEP_FENCE_MESSAGE.into()),
        ),
    )
}

fn fence() -> StorageError {
    driver(StorageCapability::Attachments, "try_insert_attachment")
}

fn sqlite(source: StorageError, settlement_unknown: bool) -> StorageError {
    StorageError::SqliteWrite {
        failure: SqliteWriteFailure {
            stage: SqliteWriteStage::Statement,
            primary_code: rusqlite::ffi::SQLITE_CONSTRAINT,
            extended_code: rusqlite::ffi::SQLITE_CONSTRAINT_TRIGGER,
            settlement_unknown,
        },
        source: Box::new(source),
    }
}

fn writer(source: StorageError, request_state: WriterTaskRequestState) -> StorageError {
    StorageError::WriterTaskRequestFailed {
        request_state,
        source: Box::new(source),
    }
}

#[test]
fn only_a_typed_attachment_insert_fence_is_a_retention_outcome() {
    assert!(owner_insert_was_fenced(&fence()));
    for error in [
        driver(StorageCapability::Sql, "try_insert_attachment"),
        driver(StorageCapability::Attachments, "upsert_attachment"),
        StorageError::driver(
            StorageCapability::Attachments,
            "try_insert_attachment",
            std::io::Error::other(ATTACHMENT_BLOB_SWEEP_FENCE_MESSAGE),
        ),
        StorageError::driver(
            StorageCapability::Attachments,
            "try_insert_attachment",
            rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_IOERR),
                Some(ATTACHMENT_BLOB_SWEEP_FENCE_MESSAGE.into()),
            ),
        ),
        StorageError::driver(
            StorageCapability::Attachments,
            "try_insert_attachment",
            rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CONSTRAINT_TRIGGER),
                Some("another trigger refused".into()),
            ),
        ),
    ] {
        assert!(!owner_insert_was_fenced(&error), "{error:?}");
    }
}

#[test]
fn fence_classification_preserves_noncommit_and_unknown_wrapper_boundaries() {
    use WriterTaskRequestState::{NotStarted, SideEffectsUnknown, TransactionRolledBack};
    for error in [
        sqlite(fence(), false),
        writer(fence(), NotStarted),
        writer(fence(), TransactionRolledBack),
        sqlite(writer(fence(), TransactionRolledBack), false),
        writer(sqlite(fence(), false), TransactionRolledBack),
    ] {
        assert!(owner_insert_was_fenced(&error), "{error:?}");
    }
    for error in [
        sqlite(fence(), true),
        writer(fence(), SideEffectsUnknown),
        sqlite(writer(fence(), SideEffectsUnknown), false),
        sqlite(writer(fence(), TransactionRolledBack), true),
        writer(sqlite(fence(), true), TransactionRolledBack),
        writer(sqlite(fence(), false), SideEffectsUnknown),
        StorageError::WriterTaskTerminated {
            request_state: TransactionRolledBack,
        },
    ] {
        assert!(!owner_insert_was_fenced(&error), "{error:?}");
    }
}
