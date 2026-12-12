use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use khive_db::test_hooks::TestHooks;
use khive_db::StorageBackend;
use khive_runtime::{
    KhiveRuntime, Namespace, NamespaceToken, NotePatchOutcome, RuntimeConfig, RuntimeError,
};
use khive_storage::{
    scope_request_read_cancellation, Note, NoteFilter, SqlStatement, SqlValue, StorageError,
};
use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use serde_json::json;
use uuid::Uuid;

fn fixture(
    dir: &tempfile::TempDir,
    busy: Duration,
) -> (Arc<StorageBackend>, KhiveRuntime, NamespaceToken) {
    let backend = Arc::new(
        StorageBackend::sqlite_for_test_with_journal_mode_in(
            dir.path().join("notes.db"),
            true,
            busy,
            dir.path().join("locks"),
        )
        .unwrap(),
    );
    let runtime = KhiveRuntime::from_backend(
        backend.clone(),
        RuntimeConfig {
            embedding_model: None,
            additional_embedding_models: vec![],
            ..RuntimeConfig::default()
        },
    );
    let token = runtime.authorize(Namespace::local()).unwrap();
    assert_eq!(backend.notes_seq_repair_run_count(), 0);
    (backend, runtime, token)
}

fn legacy_note(backend: &StorageBackend) -> Uuid {
    backend.prepare_serving_store_schemas().unwrap();
    let id = Uuid::new_v4();
    backend
        .pool()
        .try_writer()
        .unwrap()
        .autocommit_sqlite(|conn| {
            conn.execute(
                concat!(
                    "INSERT INTO notes(id,namespace,kind,content,properties,created_at,updated_at) ",
                    "VALUES (?1,'local','observation','legacy','{}',1,1)"
                ),
                [id.to_string()],
            )?;
            conn.execute("DELETE FROM notes_seq WHERE note_id=?1", [id.to_string()])?;
            Ok(())
        })
        .unwrap();
    assert_eq!(backend.notes_seq_repair_run_count(), 0);
    id
}

fn observe_repairs(backend: &StorageBackend) -> Arc<AtomicUsize> {
    let inserts = Arc::new(AtomicUsize::new(0));
    let observed = inserts.clone();
    backend
        .pool()
        .try_writer()
        .unwrap()
        .autocommit_sqlite(|conn| {
            conn.test_authorizer(Some(move |context: AuthContext<'_>| {
                if matches!(
                    context.action,
                    AuthAction::Insert {
                        table_name: "notes_seq"
                    }
                ) {
                    observed.fetch_add(1, Ordering::Release);
                }
                Authorization::Allow
            }))
        })
        .unwrap();
    inserts
}

#[tokio::test(flavor = "current_thread")]
async fn runtime_list_does_not_block_heartbeat_on_cold_ledger_repair() {
    let dir = tempfile::tempdir().unwrap();
    let (backend, runtime, token) = fixture(&dir, Duration::from_secs(2));
    let id = legacy_note(&backend);
    let inserts = observe_repairs(&backend);
    let outside = rusqlite::Connection::open(dir.path().join("notes.db")).unwrap();
    outside.execute_batch("BEGIN IMMEDIATE").unwrap();
    let reader = runtime.clone();
    let read_token = token.clone();
    let pending = tokio::spawn(async move {
        reader
            .list_notes_filtered(&read_token, NoteFilter::default(), 10, 0)
            .await
    });
    tokio::time::timeout(Duration::from_secs(3), async {
        while inserts.load(Ordering::Acquire) == 0 {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .expect("the actual repair must reach SQLite");
    for _ in 0..4 {
        let start = Instant::now();
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(
            start.elapsed() < Duration::from_millis(300),
            "async worker slept through SQLite's busy wait"
        );
        assert!(
            !pending.is_finished(),
            "outside write lock still excludes repair"
        );
    }
    outside.execute_batch("ROLLBACK").unwrap();
    let notes = pending.await.unwrap().unwrap();
    assert_eq!(
        notes.iter().map(|note| note.id).collect::<Vec<_>>(),
        vec![id]
    );
    for _ in 0..8 {
        assert_eq!(
            runtime.list_notes(&token, None, 10, 0).await.unwrap().len(),
            1
        );
    }
    assert_eq!(inserts.load(Ordering::Acquire), 1);
    assert_eq!(backend.notes_seq_repair_run_count(), 1);
    assert!(runtime
        .notes_async(&token)
        .await
        .unwrap()
        .note_sequence(id)
        .await
        .unwrap()
        .is_some());
}

#[tokio::test]
async fn async_note_store_preserves_policy_and_runtime_visible_namespace_filters() {
    let dir = tempfile::tempdir().unwrap();
    let (backend, runtime, local) = fixture(&dir, Duration::from_secs(1));
    let other = runtime
        .authorize(Namespace::parse("other").unwrap())
        .unwrap();
    let local_note = Note::new("local", "observation", "local value");
    let other_note = Note::new("other", "observation", "other value");
    let store = runtime.notes_async(&local).await.unwrap();
    store.upsert_note(local_note.clone()).await.unwrap();
    runtime
        .notes_async(&other)
        .await
        .unwrap()
        .upsert_note(other_note.clone())
        .await
        .unwrap();
    let forged = Note::new("local", "message", "forged channel provenance")
        .with_properties(json!({"quarantined": true, "channel_slug": "spoof"}));
    let error = store.upsert_note(forged.clone()).await.unwrap_err();
    assert!(
        matches!(error, StorageError::InvalidInput { .. }),
        "{error}"
    );
    assert!(store.get_note(forged.id).await.unwrap().is_none());
    assert_eq!(
        runtime.list_notes(&local, None, 10, 0).await.unwrap(),
        vec![local_note.clone()]
    );
    assert_eq!(
        runtime.list_notes(&other, None, 10, 0).await.unwrap(),
        vec![other_note.clone()]
    );
    let both = runtime
        .authorize_with_visibility(Namespace::local(), vec![Namespace::parse("other").unwrap()])
        .unwrap();
    let mut ids = runtime
        .list_notes_filtered(&both, NoteFilter::default(), 10, 0)
        .await
        .unwrap()
        .into_iter()
        .map(|note| note.id)
        .collect::<Vec<_>>();
    ids.sort();
    let mut expected = vec![local_note.id, other_note.id];
    expected.sort();
    assert_eq!(ids, expected);
    assert_eq!(
        runtime
            .notes(&local)
            .unwrap()
            .get_note(local_note.id)
            .await
            .unwrap(),
        Some(local_note)
    );
    assert_eq!(backend.notes_seq_repair_run_count(), 1);
}

#[tokio::test]
async fn cancelled_runtime_read_does_not_enter_initialization_or_consume_repair() {
    let dir = tempfile::tempdir().unwrap();
    let (backend, runtime, token) = fixture(&dir, Duration::from_secs(1));
    let id = legacy_note(&backend);
    let inserts = observe_repairs(&backend);
    let before = backend.pool().writer_acquisition_snapshot();
    let (_cancel, receiver) = tokio::sync::watch::channel(true);
    let error = scope_request_read_cancellation(
        receiver,
        runtime.list_notes_filtered(&token, NoteFilter::default(), 10, 0),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(error, RuntimeError::Storage(StorageError::Timeout { .. })),
        "{error}"
    );
    assert_eq!(inserts.load(Ordering::Acquire), 0);
    assert_eq!(backend.notes_seq_repair_run_count(), 0);
    assert_eq!(backend.pool().writer_acquisition_snapshot(), before);
    assert_eq!(
        runtime
            .get_note_including_deleted(&token, id)
            .await
            .unwrap()
            .unwrap()
            .id,
        id
    );
    assert_eq!(inserts.load(Ordering::Acquire), 1);
    assert_eq!(backend.notes_seq_repair_run_count(), 1);
}

#[tokio::test]
async fn cold_outbound_summary_and_eager_accessor_establish_schema_before_direct_sql() {
    for eager in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let (backend, runtime, token) = fixture(&dir, Duration::from_secs(1));
        if eager {
            let _ready = runtime.notes(&token).unwrap();
        } else {
            let summary = runtime
                .outbound_health_for_channel(&token, "email:", "sender@example.com", false)
                .await
                .unwrap();
            assert_eq!(summary.undelivered_rows, 0);
            assert_eq!(summary.backoff_rows, 0);
        }
        let count = runtime
            .sql()
            .reader()
            .await
            .unwrap()
            .query_scalar(SqlStatement::new("SELECT count(*) FROM notes", vec![]))
            .await
            .unwrap();
        assert!(matches!(count, Some(SqlValue::Integer(0))));
        assert_eq!(backend.notes_seq_repair_run_count(), 1);
    }
}

#[tokio::test]
async fn cold_atomic_property_patch_waits_for_readiness_and_retains_policy_checks() {
    let dir = tempfile::tempdir().unwrap();
    let (backend, runtime, token) = fixture(&dir, Duration::from_secs(1));
    let id = legacy_note(&backend);
    assert_eq!(
        runtime
            .patch_note_property_with_statements(
                &token,
                vec![id],
                &NoteFilter::default(),
                "$.safe",
                json!(true),
                2,
                vec![]
            )
            .await
            .unwrap(),
        NotePatchOutcome::Applied
    );
    assert_eq!(backend.notes_seq_repair_run_count(), 1);
    let before = runtime
        .get_note_including_deleted(&token, id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(before.properties.as_ref().unwrap()["safe"], true);
    let error = runtime
        .patch_note_property_with_statements(
            &token,
            vec![id],
            &NoteFilter::default(),
            "$.channel_slug",
            json!("forged"),
            3,
            vec![],
        )
        .await
        .unwrap_err();
    assert!(
        matches!(
            error,
            RuntimeError::Storage(StorageError::InvalidInput { .. })
        ),
        "{error}"
    );
    assert_eq!(
        runtime
            .get_note_including_deleted(&token, id)
            .await
            .unwrap()
            .unwrap(),
        before
    );
}
