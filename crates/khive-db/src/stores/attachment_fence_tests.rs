use super::*;
use khive_storage::{Attachment, AttachmentSubstrate, ContentRef, NewAttachment, StorageError};

fn native(code: i32, message: Option<&str>) -> rusqlite::Error {
    rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(code), message.map(str::to_string))
}

#[test]
fn recognizes_only_the_native_trigger_and_exact_message() {
    assert!(is_attachment_blob_sweep_fence(&native(
        rusqlite::ffi::SQLITE_CONSTRAINT_TRIGGER,
        Some(ATTACHMENT_BLOB_SWEEP_FENCE_MESSAGE),
    )));
    for error in [
        native(
            rusqlite::ffi::SQLITE_CONSTRAINT,
            Some(ATTACHMENT_BLOB_SWEEP_FENCE_MESSAGE),
        ),
        native(
            rusqlite::ffi::SQLITE_BUSY,
            Some(ATTACHMENT_BLOB_SWEEP_FENCE_MESSAGE),
        ),
        native(
            rusqlite::ffi::SQLITE_CONSTRAINT_TRIGGER,
            Some("another trigger refused"),
        ),
        native(rusqlite::ffi::SQLITE_CONSTRAINT_TRIGGER, None),
        native(
            rusqlite::ffi::SQLITE_CONSTRAINT_TRIGGER,
            Some(&format!("prefix {ATTACHMENT_BLOB_SWEEP_FENCE_MESSAGE}")),
        ),
        native(
            rusqlite::ffi::SQLITE_CONSTRAINT_TRIGGER,
            Some(&format!("{ATTACHMENT_BLOB_SWEEP_FENCE_MESSAGE} suffix")),
        ),
        rusqlite::Error::InvalidQuery,
    ] {
        assert!(!is_attachment_blob_sweep_fence(&error), "{error:?}");
    }
    let same_text = std::io::Error::other(ATTACHMENT_BLOB_SWEEP_FENCE_MESSAGE);
    assert!(!is_attachment_blob_sweep_fence(&same_text));
}

/// The fences a migrated store actually holds, read from its schema rather than from the
/// migration's text, so a later migration that redefines or drops one fails here.
#[test]
fn migrated_store_fences_all_four_attachment_writes_with_the_shared_message() {
    let backend = crate::StorageBackend::memory().unwrap();
    backend.pool().run_migrations().unwrap();
    let raise = format!("SELECT RAISE(ABORT, '{ATTACHMENT_BLOB_SWEEP_FENCE_MESSAGE}');");
    let writer = backend.pool().writer().unwrap();
    for (name, table) in [
        ("attachments_reject_claimed_blob_insert", "attachments"),
        ("attachments_reject_claimed_blob_update", "attachments"),
        (
            "attachment_quarantine_reject_claimed_blob_insert",
            "attachment_quarantine",
        ),
        (
            "attachment_quarantine_reject_claimed_blob_update",
            "attachment_quarantine",
        ),
    ] {
        let (tbl_name, sql): (String, String) = writer
            .conn()
            .query_row(
                "SELECT tbl_name, sql FROM sqlite_master WHERE type = 'trigger' AND name = ?1",
                rusqlite::params![name],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap_or_else(|error| panic!("{name} missing from the migrated schema: {error}"));
        assert_eq!(tbl_name, table, "{name}");
        assert_eq!(sql.matches(&raise).count(), 1, "{name}: {sql}");
    }
}

fn source(error: &StorageError) -> &(dyn std::error::Error + 'static) {
    match error {
        StorageError::SqliteWrite { source: inner, .. }
        | StorageError::WriterTaskRequestFailed { source: inner, .. } => source(inner),
        StorageError::Driver { source, .. } => source.as_ref(),
        other => panic!("expected original native driver source: {other:?}"),
    }
}

#[tokio::test]
async fn actual_attachment_insert_preserves_typed_fence_and_native_write_evidence() {
    let backend = crate::StorageBackend::memory().unwrap();
    backend.pool().run_migrations().unwrap();
    let claimed = ContentRef::from_hex("a".repeat(64)).unwrap();
    {
        let writer = backend.pool().writer().unwrap();
        writer
            .conn()
            .execute(
                "INSERT INTO blob_gc_claims(root_key, content_ref, claimed_at) VALUES (?1, ?2, ?3)",
                rusqlite::params!["actual-attachment-fence", claimed.to_string(), 1i64],
            )
            .unwrap();
    }
    let store = backend.attachments().unwrap();
    let id = uuid::Uuid::new_v4();
    let attachment = |content_ref| {
        Attachment::from_new(
            id,
            AttachmentSubstrate::Note,
            NewAttachment {
                role: "quarantine-original".into(),
                content_ref,
                media_type: None,
                size_bytes: None,
            },
            1,
        )
    };
    let error = store
        .try_insert_attachment(attachment(claimed))
        .await
        .unwrap_err();
    assert!(is_attachment_blob_sweep_fence(source(&error)), "{error:?}");
    let evidence = crate::error::native_write_failure(
        &error,
        khive_storage::error::SqliteWriteStage::Statement,
    )
    .unwrap();
    assert_eq!(
        evidence.extended_code,
        rusqlite::ffi::SQLITE_CONSTRAINT_TRIGGER
    );
    assert!(!evidence.settlement_unknown);
    assert!(store
        .get_attachment(id, "quarantine-original")
        .await
        .unwrap()
        .is_none());

    let unclaimed = ContentRef::from_hex("b".repeat(64)).unwrap();
    assert!(store
        .try_insert_attachment(attachment(unclaimed.clone()))
        .await
        .unwrap());
    assert_eq!(
        store
            .get_attachment(id, "quarantine-original")
            .await
            .unwrap()
            .unwrap()
            .content_ref,
        unclaimed
    );
}
