use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use khive_db::test_hooks::TestHooks;
use khive_db::StorageBackend;
use khive_pack_comm::CommPack;
use khive_pack_kg::KgPack;
use khive_runtime::{KhiveRuntime, RuntimeConfig, VerbRegistryBuilder};
use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use serde_json::json;
use uuid::Uuid;

fn legacy_messages(backend: &StorageBackend) {
    backend.prepare_serving_store_schemas().unwrap();
    backend
        .pool()
        .try_writer()
        .unwrap()
        .autocommit_sqlite(|conn| {
            for namespace in ["work", "other"] {
                let id = Uuid::new_v4().to_string();
                conn.execute(
                    concat!(
                        "INSERT INTO notes(id,namespace,kind,content,properties,created_at,updated_at) ",
                        "VALUES (?1,?2,'message','legacy message','{}',1,1)"
                    ),
                    rusqlite::params![id, namespace],
                )?;
                conn.execute("DELETE FROM notes_seq WHERE note_id=?1", [id])?;
            }
            Ok(())
        })
        .unwrap();
    assert_eq!(backend.notes_seq_repair_run_count(), 0);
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
async fn cold_inbox_dispatch_keeps_heartbeat_running_during_notes_repair() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("comm.db");
    let backend = Arc::new(
        StorageBackend::sqlite_for_test_with_journal_mode_in(
            &database,
            true,
            Duration::from_secs(2),
            directory.path().join("locks"),
        )
        .unwrap(),
    );
    let runtime = KhiveRuntime::from_backend(backend.clone(), RuntimeConfig::no_embeddings());
    legacy_messages(&backend);
    let mut builder = VerbRegistryBuilder::new();
    builder.with_default_namespace("work");
    builder.with_actor_id(Some("inbox-reader".into()));
    builder.register(KgPack::new(runtime.clone()));
    builder.register(CommPack::new(runtime.clone()));
    let registry = Arc::new(builder.build().unwrap());
    assert_eq!(backend.notes_seq_repair_run_count(), 0);

    let inserts = observe_repairs(&backend);
    let outside = rusqlite::Connection::open(&database).unwrap();
    outside.execute_batch("BEGIN IMMEDIATE").unwrap();

    let reader = registry.clone();
    let pending = tokio::spawn(async move {
        reader
            .dispatch("comm.inbox", json!({"namespace": "work"}))
            .await
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while inserts.load(Ordering::Acquire) == 0 {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .expect("the actual notes_seq repair must reach SQLite");
    assert!(
        !pending.is_finished(),
        "the external writer still blocks repair"
    );
    let mut heartbeat = tokio::time::interval(Duration::from_millis(20));
    heartbeat.tick().await;
    // The lock is released only after these same-worker timer ticks. A
    // synchronous acquisition finishes its busy wait before this task resumes.
    for _ in 0..4 {
        heartbeat.tick().await;
        assert!(
            !pending.is_finished(),
            "repair must remain blocked during each tick"
        );
        assert!(
            !outside.is_autocommit(),
            "the independent writer is still held"
        );
        assert_eq!(backend.notes_seq_repair_run_count(), 0);
    }
    outside.execute_batch("ROLLBACK").unwrap();

    let first = tokio::time::timeout(Duration::from_secs(5), pending)
        .await
        .expect("the released repair completes")
        .unwrap()
        .unwrap();
    for _ in 0..3 {
        let repeated = registry
            .dispatch("comm.inbox", json!({"namespace": "work"}))
            .await
            .unwrap();
        assert_eq!(repeated, first);
    }
    assert_eq!(inserts.load(Ordering::Acquire), 1);
    assert_eq!(backend.notes_seq_repair_run_count(), 1);
    let ledger_rows: i64 = outside
        .query_row("SELECT count(*) FROM notes_seq", [], |row| row.get(0))
        .unwrap();
    assert_eq!(
        ledger_rows, 2,
        "repair includes the legacy rows in both namespaces"
    );
}
