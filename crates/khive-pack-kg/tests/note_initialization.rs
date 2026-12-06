use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use khive_db::test_hooks::TestHooks;
use khive_db::StorageBackend;
use khive_pack_kg::KgPack;
use khive_runtime::{KhiveRuntime, Namespace, RuntimeConfig, VerbRegistryBuilder};
use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use serde_json::json;
use uuid::Uuid;

fn legacy_notes(backend: &StorageBackend) -> Vec<Uuid> {
    backend.prepare_serving_store_schemas().unwrap();
    let mut ids = Vec::new();
    backend
        .pool()
        .try_writer()
        .unwrap()
        .autocommit_sqlite(|conn| {
            for (namespace, kind) in [
                ("kg-fixture", "observation"),
                ("kg-fixture", "insight"),
                ("other", "observation"),
            ] {
                let id = Uuid::new_v4();
                conn.execute(
                    concat!(
                        "INSERT INTO notes(id,namespace,kind,content,properties,created_at,updated_at) ",
                        "VALUES (?1,?2,?3,'legacy note','{}',1,1)"
                    ),
                    rusqlite::params![id.to_string(), namespace, kind],
                )?;
                conn.execute("DELETE FROM notes_seq WHERE note_id=?1", [id.to_string()])?;
                ids.push(id);
            }
            Ok(())
        })
        .unwrap();
    assert_eq!(backend.notes_seq_repair_run_count(), 0);
    ids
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
async fn cold_note_count_dispatch_keeps_heartbeat_running_during_notes_repair() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("kg.db");
    let backend = Arc::new(
        StorageBackend::sqlite_for_test_with_journal_mode_in(
            &db_path,
            true,
            Duration::from_secs(2),
            dir.path().join("locks"),
        )
        .unwrap(),
    );
    let runtime = KhiveRuntime::from_backend(
        backend.clone(),
        RuntimeConfig {
            db_path: Some(db_path.clone()),
            actor_id: Some("kg-reader".into()),
            ..RuntimeConfig::no_embeddings()
        },
    );
    let ids = legacy_notes(&backend);
    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(runtime.clone()));
    let registry = Arc::new(builder.build().unwrap());
    assert_eq!(backend.notes_seq_repair_run_count(), 0);

    let inserts = observe_repairs(&backend);
    let outside = rusqlite::Connection::open(&db_path).unwrap();
    outside.execute_batch("BEGIN IMMEDIATE").unwrap();
    let params = json!({
        "kind": "note",
        "group_by": "note_kind",
        "namespace": "kg-fixture"
    });
    let reader = registry.clone();
    let initial_params = params.clone();
    let pending = tokio::spawn(async move { reader.dispatch("count", initial_params).await });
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

    let expected = json!({"observation": 1, "insight": 1});
    assert_eq!(pending.await.unwrap().unwrap(), expected);
    for _ in 0..3 {
        assert_eq!(
            registry.dispatch("count", params.clone()).await.unwrap(),
            expected
        );
    }
    assert_eq!(
        registry
            .dispatch(
                "count",
                json!({"kind": "note", "group_by": "note_kind", "namespace": "other"})
            )
            .await
            .unwrap(),
        json!({"observation": 1})
    );
    let token = runtime
        .authorize(Namespace::parse("kg-fixture").unwrap())
        .unwrap();
    let notes = runtime.notes_async(&token).await.unwrap();
    for id in ids {
        assert!(notes.note_sequence(id).await.unwrap().is_some());
        assert_eq!(
            notes.get_note(id).await.unwrap().unwrap().content,
            "legacy note"
        );
    }
    assert_eq!(inserts.load(Ordering::Acquire), 1);
    assert_eq!(backend.notes_seq_repair_run_count(), 1);
}
