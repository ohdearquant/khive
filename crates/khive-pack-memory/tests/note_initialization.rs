use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use khive_db::test_hooks::TestHooks;
use khive_db::StorageBackend;
use khive_pack_kg::KgPack;
use khive_pack_memory::MemoryPack;
use khive_runtime::{KhiveRuntime, Namespace, RuntimeConfig, VerbRegistryBuilder};
use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use serde_json::json;
use uuid::Uuid;

fn legacy_memory(backend: &StorageBackend) -> Uuid {
    backend.prepare_core_schema().unwrap();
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
                    "VALUES (?1,'other','memory','legacy memory','{}',1,1)"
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
async fn cold_remember_dispatch_keeps_heartbeat_running_during_notes_repair() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("memory.db");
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
            actor_id: Some("memory-reader".into()),
            ..RuntimeConfig::no_embeddings()
        },
    );
    let legacy_id = legacy_memory(&backend);
    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(runtime.clone()));
    builder.register(MemoryPack::new(runtime.clone()));
    let registry = Arc::new(builder.build().unwrap());
    runtime.install_edge_rules(registry.all_edge_rules());
    assert_eq!(backend.notes_seq_repair_run_count(), 0);

    let inserts = observe_repairs(&backend);
    let outside = rusqlite::Connection::open(&db_path).unwrap();
    outside.execute_batch("BEGIN IMMEDIATE").unwrap();
    let params = json!({
        "namespace": "memory-fixture",
        "content": "The synthetic orchard opens at sunrise.",
        "key": "cold-remember-fixture",
        "memory_type": "semantic"
    });
    let writer = registry.clone();
    let initial_params = params.clone();
    let pending =
        tokio::spawn(async move { writer.dispatch("memory.remember", initial_params).await });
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

    let reply = pending.await.unwrap().unwrap();
    assert_eq!(reply["kind"], "memory");
    assert_eq!(reply["memory_type"], "semantic");
    assert!(reply.get("replayed").is_none());
    let id = Uuid::parse_str(reply["id"].as_str().unwrap()).unwrap();
    assert_ne!(id, legacy_id);
    let token = runtime
        .authorize(Namespace::parse("memory-fixture").unwrap())
        .unwrap();
    let notes = runtime.notes_async(&token).await.unwrap();
    let stored = notes.get_note(id).await.unwrap().unwrap();
    assert_eq!(stored.namespace, "memory-fixture");
    assert_eq!(stored.kind, "memory");
    assert_eq!(stored.content, params["content"].as_str().unwrap());
    let legacy = notes.get_note(legacy_id).await.unwrap().unwrap();
    assert_eq!(legacy.namespace, "other");
    assert_eq!(legacy.content, "legacy memory");
    assert!(notes.note_sequence(legacy_id).await.unwrap().is_some());
    for _ in 0..3 {
        let replay = registry
            .dispatch("memory.remember", params.clone())
            .await
            .unwrap();
        assert_eq!(replay["id"], reply["id"]);
        assert_eq!(replay["replayed"], true);
        assert_eq!(notes.get_note(id).await.unwrap().unwrap(), stored);
    }
    assert_eq!(inserts.load(Ordering::Acquire), 1);
    assert_eq!(backend.notes_seq_repair_run_count(), 1);
}
