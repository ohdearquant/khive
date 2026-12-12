use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use khive_db::test_hooks::TestHooks;
use khive_db::StorageBackend;
use khive_pack_gtd::GtdPack;
use khive_pack_kg::KgPack;
use khive_runtime::{KhiveRuntime, RuntimeConfig, VerbRegistryBuilder};
use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use serde_json::json;
use uuid::Uuid;

fn legacy_tasks(backend: &StorageBackend) {
    backend.prepare_serving_store_schemas().unwrap();
    backend
        .pool()
        .try_writer()
        .unwrap()
        .autocommit_sqlite(|conn| {
            for (namespace, assignee) in [("local", "alice"), ("local", "bob"), ("other", "alice")] {
                let id = Uuid::new_v4().to_string();
                let properties = json!({"status": "next", "assignee": assignee}).to_string();
                conn.execute(
                    concat!(
                        "INSERT INTO notes(id,namespace,kind,content,properties,created_at,updated_at) ",
                        "VALUES (?1,?2,'task','legacy task',?3,1,1)"
                    ),
                    rusqlite::params![id, namespace, properties],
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
async fn cold_counts_dispatch_keeps_heartbeat_running_during_notes_repair() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("gtd.db");
    let backend = Arc::new(
        StorageBackend::sqlite_for_test_with_journal_mode_in(
            &db_path,
            true,
            Duration::from_secs(2),
            dir.path().join("locks"),
        )
        .unwrap(),
    );
    let runtime = KhiveRuntime::from_backend(backend.clone(), RuntimeConfig::no_embeddings());
    legacy_tasks(&backend);
    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(runtime.clone()));
    builder.register(GtdPack::new(runtime.clone()));
    let registry = Arc::new(builder.build().unwrap());
    runtime.install_edge_rules(registry.all_edge_rules());
    assert_eq!(backend.notes_seq_repair_run_count(), 0);

    let inserts = observe_repairs(&backend);
    let outside = rusqlite::Connection::open(&db_path).unwrap();
    outside.execute_batch("BEGIN IMMEDIATE").unwrap();
    let reader = registry.clone();
    let pending = tokio::spawn(async move {
        reader
            .dispatch("gtd.counts", json!({"assignee": "alice"}))
            .await
    });
    tokio::time::timeout(Duration::from_secs(3), async {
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
    for _ in 0..4 {
        let start = Instant::now();
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(
            start.elapsed() < Duration::from_millis(300),
            "async worker slept through SQLite's busy wait"
        );
        assert!(
            !pending.is_finished(),
            "the external writer still blocks repair"
        );
    }
    outside.execute_batch("ROLLBACK").unwrap();

    let expected = json!({
        "assignee": "alice",
        "by_status": {"inbox": 0, "next": 1, "waiting": 0, "someday": 0, "active": 0, "done": 0, "cancelled": 0},
        "open": 1,
        "total": 1
    });
    assert_eq!(pending.await.unwrap().unwrap(), expected);
    for _ in 0..3 {
        assert_eq!(
            registry
                .dispatch("gtd.counts", json!({"assignee": "alice"}))
                .await
                .unwrap(),
            expected
        );
    }
    assert_eq!(inserts.load(Ordering::Acquire), 1);
    assert_eq!(backend.notes_seq_repair_run_count(), 1);
}
