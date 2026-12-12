//! Genuine plan failures in direct prepared units retain a private cause until rollback.

use std::io::Write;
use std::sync::{Arc, Mutex};

use khive_storage::{Note, SqlStatement, SqlValue};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::{
    runtime_error_value, DomainDisposition, KhiveRuntime, Namespace, RuntimeConfig, RuntimeError,
    StreamAppendSpec, StreamBatchMember, StreamWriteSpec, VerbRegistryBuilder,
};

#[derive(Clone, Default)]
struct LogBytes(Arc<Mutex<Vec<u8>>>);
impl Write for LogBytes {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct Capture {
    bytes: LogBytes,
    _guard: tracing::subscriber::DefaultGuard,
    _other: tracing::Dispatch,
}
impl Capture {
    fn new() -> Self {
        let bytes = LogBytes::default();
        let writer = bytes.clone();
        let subscriber = tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_max_level(tracing::Level::WARN)
            .with_writer(move || writer.clone())
            .finish();
        let other = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
        let guard = tracing::subscriber::set_default(subscriber);
        Self {
            bytes,
            _guard: guard,
            _other: other,
        }
    }
    fn text(&self) -> String {
        String::from_utf8(self.bytes.0.lock().unwrap().clone()).unwrap()
    }
    fn one_failure(&self, cause: &str, label: &str, index: usize) {
        let text = self.text();
        let lines = text
            .lines()
            .filter(|line| line.contains("atomic unit rolled back"))
            .collect::<Vec<_>>();
        assert_eq!(lines.len(), 1, "{text}");
        assert!(lines[0].contains(cause), "{text}");
        assert!(lines[0].contains(label), "{text}");
        assert!(
            lines[0].contains(&format!("failed_op_index={index}")),
            "{text}"
        );
    }
}

fn fixture() -> (tempfile::TempDir, KhiveRuntime) {
    let directory = tempfile::tempdir().unwrap();
    let runtime = KhiveRuntime::new_for_test(RuntimeConfig {
        db_path: Some(directory.path().join("direct-rollback.db")),
        ..RuntimeConfig::no_embeddings()
    })
    .unwrap();
    runtime.install_kind_registry(
        vec![],
        vec!["observation".into(), "head".into(), "memory".into()],
    );
    (directory, runtime)
}

async fn statement(runtime: &KhiveRuntime, sql: &str) {
    runtime
        .sql()
        .writer()
        .await
        .unwrap()
        .execute(SqlStatement::new(sql, vec![]))
        .await
        .unwrap();
}

async fn note_count(runtime: &KhiveRuntime) -> i64 {
    match runtime
        .sql()
        .reader()
        .await
        .unwrap()
        .query_scalar(SqlStatement::new("SELECT COUNT(*) FROM notes", vec![]))
        .await
        .unwrap()
    {
        Some(SqlValue::Integer(count)) => count,
        other => panic!("unexpected note count: {other:?}"),
    }
}

fn public_storage_refusal(error: RuntimeError, cause: &str, expected: &str) {
    let reply = runtime_error_value(error, DomainDisposition::NotCommitted);
    let text = reply["message"].as_str().unwrap();
    assert!(text.contains(expected), "{reply}");
    assert!(!reply.to_string().contains(cause), "{reply}");
    assert!(!reply.to_string().contains("SqlError"), "{reply}");
}

fn append(record: Value, expected_seq: Option<i64>) -> StreamBatchMember {
    StreamBatchMember::Append(StreamAppendSpec {
        stream: "events".into(),
        record,
        expected_seq,
        embed: Some(false),
        embedding_model: None,
        note_kind: "observation".into(),
        tags: None,
        fence: None,
    })
}
fn write(key: &str, version: Option<i64>, doc: Value) -> StreamBatchMember {
    StreamBatchMember::Write(StreamWriteSpec {
        key: key.into(),
        kind: "head".into(),
        doc,
        tags: None,
        embed: Some(false),
        expected_version: version,
    })
}

#[tokio::test(flavor = "current_thread")]
async fn stream_append_plan_storage_failure_logs_once_after_whole_batch_rollback() {
    const CAUSE: &str = "private stream append SQL cause";
    let (_directory, runtime) = fixture();
    let token = runtime.authorize(Namespace::local()).unwrap();
    let registry = VerbRegistryBuilder::new().build().unwrap();
    // Initialize the note schema without leaving a row in the stream.
    runtime.notes(&token).unwrap();
    statement(&runtime, "CREATE TRIGGER reject_second_append BEFORE INSERT ON notes WHEN json_extract(NEW.content, '$.fail')=1 BEGIN SELECT RAISE(ABORT, 'private stream append SQL cause'); END").await;
    let logs = Capture::new();
    let error = runtime
        .stream_batch_atomic(
            &token,
            vec![
                append(json!({"first":true}), None),
                append(json!({"fail":true}), None),
            ],
            None,
            vec![],
            &registry,
        )
        .await
        .unwrap_err();
    public_storage_refusal(
        error,
        CAUSE,
        "stream append plan failed: note-upsert failed in storage",
    );
    logs.one_failure(CAUSE, "note-upsert", 1);
    assert_eq!(note_count(&runtime).await, 0);
    assert_eq!(
        runtime.stream_stat(&token, "events").await.unwrap()["head_seq"],
        0
    );

    let before = logs.text();
    let refusal = runtime
        .stream_batch_atomic(
            &token,
            vec![append(json!({"fail":true}), Some(2))],
            None,
            vec![],
            &registry,
        )
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(refusal.member, 0);
    assert_eq!(
        refusal
            .error
            .details()
            .and_then(|details| details.get("reason")),
        Some("seq_conflict")
    );
    assert_eq!(
        logs.text(),
        before,
        "an expected sequence refusal must not add a storage warning"
    );
    assert_eq!(note_count(&runtime).await, 0);
}

#[tokio::test(flavor = "current_thread")]
async fn stream_keyed_write_plan_storage_failure_redacts_and_keeps_versions_unchanged() {
    const CAUSE: &str = "private stream keyed write SQL cause";
    let (_directory, runtime) = fixture();
    let token = runtime.authorize(Namespace::local()).unwrap();
    let registry = VerbRegistryBuilder::new().build().unwrap();
    runtime
        .stream_batch_atomic(
            &token,
            vec![
                write("one", None, json!({"revision":0})),
                write("two", None, json!({"revision":0})),
            ],
            None,
            vec![],
            &registry,
        )
        .await
        .unwrap()
        .unwrap();
    let first = runtime
        .get_note_by_key(&token, "one", Some("head"), false)
        .await
        .unwrap();
    let second = runtime
        .get_note_by_key(&token, "two", Some("head"), false)
        .await
        .unwrap();
    statement(&runtime, "CREATE TRIGGER reject_second_keyed_write BEFORE UPDATE OF content ON notes WHEN json_extract(NEW.content, '$.fail')=1 BEGIN SELECT RAISE(ABORT, 'private stream keyed write SQL cause'); END").await;
    let logs = Capture::new();
    let error = runtime
        .stream_batch_atomic(
            &token,
            vec![
                write("one", Some(first.version), json!({"revision":1})),
                write("two", Some(second.version), json!({"fail":true})),
            ],
            None,
            vec![],
            &registry,
        )
        .await
        .unwrap_err();
    public_storage_refusal(
        error,
        CAUSE,
        "stream write plan failed: note-replace-if-unchanged failed in storage",
    );
    logs.one_failure(CAUSE, "note-replace-if-unchanged", 1);
    for before in [&first, &second] {
        assert_eq!(
            runtime
                .notes(&token)
                .unwrap()
                .get_note(before.id)
                .await
                .unwrap()
                .as_ref(),
            Some(before)
        );
    }
    let before = logs.text();
    let refusal = runtime
        .stream_batch_atomic(
            &token,
            vec![write("one", Some(first.version + 1), json!({"revision":2}))],
            None,
            vec![],
            &registry,
        )
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(refusal.member, 0);
    assert_eq!(refusal.error.kind(), khive_types::ErrorKind::Conflict);
    assert_eq!(
        logs.text(),
        before,
        "a version refusal must not add a storage warning"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn checked_note_restore_logs_real_storage_failure_but_not_namespace_refusal() {
    const CAUSE: &str = "private note restore SQL cause";
    let (_directory, runtime) = fixture();
    let token = runtime
        .authorize_with_visibility(Namespace::local(), vec![Namespace::parse("other").unwrap()])
        .unwrap();
    let mut note = Note::new("local", "memory", "restore fixture")
        .with_properties(json!({"supersedes":Uuid::nil().to_string()}));
    note.deleted_at = Some(chrono::Utc::now().timestamp_micros());
    runtime
        .notes(&token)
        .unwrap()
        .upsert_note(note.clone())
        .await
        .unwrap();
    let stored = runtime
        .notes(&token)
        .unwrap()
        .get_note_including_deleted(note.id)
        .await
        .unwrap()
        .unwrap();
    statement(&runtime, "CREATE TRIGGER reject_note_restore BEFORE UPDATE OF deleted_at ON notes WHEN OLD.deleted_at IS NOT NULL AND NEW.deleted_at IS NULL BEGIN SELECT RAISE(ABORT, 'private note restore SQL cause'); END").await;
    let logs = Capture::new();
    let error = runtime.restore_note(&token, note.id).await.unwrap_err();
    public_storage_refusal(
        error,
        CAUSE,
        "note restore rolled back: note-restore failed in storage",
    );
    logs.one_failure(CAUSE, "note-restore", 0);
    assert_eq!(
        runtime
            .notes(&token)
            .unwrap()
            .get_note_including_deleted(note.id)
            .await
            .unwrap(),
        Some(stored)
    );

    let target = Note::new("other", "memory", "foreign target");
    let other = runtime
        .authorize(Namespace::parse("other").unwrap())
        .unwrap();
    runtime
        .notes(&other)
        .unwrap()
        .upsert_note(target.clone())
        .await
        .unwrap();
    note.properties = Some(json!({"supersedes":target.id.to_string()}));
    runtime
        .notes(&token)
        .unwrap()
        .upsert_note(note.clone())
        .await
        .unwrap();
    let before = logs.text();
    let error = runtime.restore_note(&token, note.id).await.unwrap_err();
    assert!(matches!(&error, RuntimeError::InvalidInput(_)), "{error}");
    assert!(
        error.to_string().contains("is in namespace other"),
        "{error}"
    );
    assert!(!error.to_string().contains(CAUSE));
    assert_eq!(
        logs.text(),
        before,
        "namespace policy refusal must not add a storage warning"
    );
}

async fn keyed_restore_entity(
    runtime: &KhiveRuntime,
    token: &crate::NamespaceToken,
    name: &str,
) -> khive_storage::Entity {
    let created = runtime
        .create_keyed_entity_with_post_commit_report(
            token,
            "concept",
            "restore-key",
            None,
            name,
            Some("entity restore logging fixture"),
            Some(json!({"preserved":true})),
            vec!["restore-fixture".into()],
            &crate::EntityAliasChange::default(),
        )
        .await
        .unwrap();
    let crate::KeyedEntityCreate::Created { entity, .. } = created else {
        panic!("expected a fresh key holder: {created:?}")
    };
    entity
}

async fn entity_restore_image(runtime: &KhiveRuntime) -> Vec<Value> {
    let mut reader = runtime.sql().reader().await.unwrap();
    let mut image = Vec::new();
    for sql in [
        "SELECT * FROM entities ORDER BY id",
        "SELECT * FROM entity_keys ORDER BY namespace,kind,key,entity_id",
        "SELECT rowid,* FROM fts_entities ORDER BY rowid",
        "SELECT * FROM fts_entities_rowids ORDER BY namespace,subject_id",
    ] {
        image.push(
            serde_json::to_value(
                reader
                    .query_all(SqlStatement::new(sql, vec![]))
                    .await
                    .unwrap(),
            )
            .unwrap(),
        );
    }
    image
}

#[tokio::test(flavor = "current_thread")]
async fn entity_restore_storage_failures_log_once_and_preserve_tombstone_keys_and_index() {
    const CAUSE: &str = "private entity restore SQL cause";
    for (trigger, label) in [
        (
            "CREATE TRIGGER reject_entity_restore BEFORE UPDATE OF deleted_at ON entities \
             WHEN OLD.deleted_at IS NOT NULL AND NEW.deleted_at IS NULL \
             BEGIN SELECT RAISE(ABORT, 'private entity restore SQL cause'); END",
            "entity-restore",
        ),
        (
            "CREATE TRIGGER reject_entity_restore BEFORE INSERT ON fts_entities_rowids \
             BEGIN SELECT RAISE(ABORT, 'private entity restore SQL cause'); END",
            "fts-insert-map-fts_entities",
        ),
    ] {
        let (_directory, runtime) = fixture();
        runtime.install_kind_registry(vec!["concept".into()], vec![]);
        let token = runtime.authorize(Namespace::local()).unwrap();
        let entity = keyed_restore_entity(&runtime, &token, "Original").await;
        assert!(runtime
            .delete_entity(&token, entity.id, false)
            .await
            .unwrap());
        let tombstone = runtime
            .get_entity_including_deleted(&token, entity.id)
            .await
            .unwrap()
            .unwrap();
        assert!(tombstone.deleted_at.is_some());
        assert!(runtime
            .get_entity_by_key(&token, "concept", "restore-key")
            .await
            .unwrap()
            .is_none());
        let before = entity_restore_image(&runtime).await;
        statement(&runtime, trigger).await;
        let logs = Capture::new();

        let error = runtime.restore_entity(&token, entity.id).await.unwrap_err();
        assert!(matches!(&error, RuntimeError::Internal(_)), "{error}");
        public_storage_refusal(
            error,
            CAUSE,
            &format!("entity restore rolled back: {label} failed in storage"),
        );
        logs.one_failure(CAUSE, label, 0);
        assert_eq!(entity_restore_image(&runtime).await, before);

        statement(&runtime, "DROP TRIGGER reject_entity_restore").await;
        let (restored, changed) = runtime
            .restore_entity(&token, entity.id)
            .await
            .unwrap()
            .unwrap();
        assert!(changed);
        assert!(restored.deleted_at.is_none());
        assert_eq!(restored.id, entity.id);
        assert_eq!(
            runtime
                .get_entity_by_key(&token, "concept", "restore-key")
                .await
                .unwrap()
                .unwrap()
                .id,
            entity.id
        );
        logs.one_failure(CAUSE, label, 0);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn entity_restore_key_refusal_is_quiet_and_succeeds_after_holder_releases() {
    let (_directory, runtime) = fixture();
    runtime.install_kind_registry(vec!["concept".into()], vec![]);
    let token = runtime.authorize(Namespace::local()).unwrap();
    let original = keyed_restore_entity(&runtime, &token, "Original").await;
    assert!(runtime
        .delete_entity(&token, original.id, false)
        .await
        .unwrap());
    let holder = keyed_restore_entity(&runtime, &token, "Competing holder").await;
    let before = entity_restore_image(&runtime).await;
    let logs = Capture::new();

    let error = runtime
        .restore_entity(&token, original.id)
        .await
        .unwrap_err();
    let RuntimeError::Khive(conflict) = &error else {
        panic!("expected the unchanged key refusal: {error}")
    };
    assert_eq!(
        conflict.details().and_then(|details| details.get("reason")),
        Some("restore_key_conflict")
    );
    assert_eq!(entity_restore_image(&runtime).await, before);
    assert!(
        !logs.text().contains("atomic unit rolled back"),
        "{}",
        logs.text()
    );

    assert!(runtime
        .delete_entity(&token, holder.id, false)
        .await
        .unwrap());
    assert!(
        runtime
            .restore_entity(&token, original.id)
            .await
            .unwrap()
            .unwrap()
            .1
    );
    assert_eq!(
        runtime
            .get_entity_by_key(&token, "concept", "restore-key")
            .await
            .unwrap()
            .unwrap()
            .id,
        original.id
    );
    assert!(
        !logs.text().contains("atomic unit rolled back"),
        "{}",
        logs.text()
    );
}

#[tokio::test(flavor = "current_thread")]
async fn entity_restore_synthetic_key_state_refusal_does_not_log_a_storage_failure() {
    let (_directory, runtime) = fixture();
    runtime.install_kind_registry(vec!["concept".into()], vec![]);
    let token = runtime.authorize(Namespace::local()).unwrap();
    let entity = keyed_restore_entity(&runtime, &token, "Original").await;
    assert!(runtime
        .delete_entity(&token, entity.id, false)
        .await
        .unwrap());
    let tombstone = runtime
        .get_entity_including_deleted(&token, entity.id)
        .await
        .unwrap()
        .unwrap();
    let deleted_at = tombstone.deleted_at.unwrap();
    runtime
        .sql()
        .writer()
        .await
        .unwrap()
        .execute(SqlStatement::new(
            "UPDATE entity_keys SET released_at=NULL WHERE entity_id=?1",
            vec![SqlValue::Text(entity.id.to_string())],
        ))
        .await
        .unwrap();
    let before = entity_restore_image(&runtime).await;
    let logs = Capture::new();

    let error = runtime.restore_entity(&token, entity.id).await.unwrap_err();
    assert!(matches!(&error, RuntimeError::Internal(_)), "{error}");
    assert_eq!(
        error.to_string(),
        "internal: entity restore rolled back: entity-restore failed in storage"
    );
    assert_eq!(entity_restore_image(&runtime).await, before);
    assert!(
        !logs.text().contains("atomic unit rolled back"),
        "{}",
        logs.text()
    );

    runtime
        .sql()
        .writer()
        .await
        .unwrap()
        .execute(SqlStatement::new(
            "UPDATE entity_keys SET released_at=?1 WHERE entity_id=?2",
            vec![
                SqlValue::Integer(deleted_at),
                SqlValue::Text(entity.id.to_string()),
            ],
        ))
        .await
        .unwrap();
    assert!(
        runtime
            .restore_entity(&token, entity.id)
            .await
            .unwrap()
            .unwrap()
            .1
    );
    assert!(
        !logs.text().contains("atomic unit rolled back"),
        "{}",
        logs.text()
    );
}
