use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use khive_db::test_hooks::TestHooks;
use khive_db::StorageBackend;
use khive_pack_comm::CommPack;
use khive_pack_kg::KgPack;
use khive_runtime::{KhiveRuntime, RuntimeConfig, VerbRegistryBuilder};
use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use serde_json::{json, Value};
use uuid::Uuid;

fn legacy_health(backend: &StorageBackend) {
    backend.prepare_serving_store_schemas().unwrap();
    backend
        .pool()
        .try_writer()
        .unwrap()
        .autocommit_sqlite(|conn| {
            for (namespace, kind, slug) in [
                ("work", "channel_health", "visible"),
                ("other", "channel_health", "other-namespace"),
                ("work", "observation", "other-kind"),
            ] {
                let id = Uuid::new_v4().to_string();
                let properties = json!({"channel_kind":"email", "channel_slug":slug});
                conn.execute(
                    concat!(
                        "INSERT INTO notes(id,namespace,kind,content,properties,created_at,updated_at) ",
                        "VALUES (?1,?2,?3,'legacy channel state',?4,1,1)"
                    ),
                    rusqlite::params![id, namespace, kind, properties.to_string()],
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

fn check_health(value: &Value) {
    assert_eq!(value["namespace"], "work");
    assert_eq!(value["role"], "daemon");
    assert_eq!(value["source"], "daemon-heartbeat");
    assert_eq!(value["quarantined_count"], 0);
    assert_eq!(value["channels"].as_array().unwrap().len(), 1);
    let channel = &value["channels"][0];
    assert_eq!(channel["channel_kind"], "email");
    assert_eq!(channel["channel_slug"], "visible");
    assert!(channel["stalled"].is_null());
    assert!(channel["outbox"].is_null());
}

#[tokio::test(flavor = "current_thread")]
async fn cold_health_dispatch_keeps_heartbeat_running_during_notes_repair() {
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
    legacy_health(&backend);
    let mut builder = VerbRegistryBuilder::new();
    builder.with_default_namespace("work");
    builder.with_actor_id(Some("health-reader".into()));
    builder.register(KgPack::new(runtime.clone()));
    builder.register(CommPack::new(runtime.clone()));
    let registry = Arc::new(builder.build().unwrap());
    assert_eq!(backend.notes_seq_repair_run_count(), 0);

    let inserts = observe_repairs(&backend);
    let outside = rusqlite::Connection::open(&database).unwrap();
    outside.execute_batch("BEGIN IMMEDIATE").unwrap();
    assert!(registry
        .dispatch("comm.health", json!({"unexpected":true}))
        .await
        .is_err());
    assert_eq!(inserts.load(Ordering::Acquire), 0);
    assert_eq!(backend.notes_seq_repair_run_count(), 0);

    let reader = registry.clone();
    let pending = tokio::spawn(async move {
        reader
            .dispatch("comm.health", json!({"namespace": "work"}))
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

    let result = tokio::time::timeout(Duration::from_secs(5), pending)
        .await
        .expect("the released repair completes")
        .unwrap()
        .unwrap();
    check_health(&result);
    for _ in 0..3 {
        let repeated = registry
            .dispatch("comm.health", json!({"namespace": "work"}))
            .await
            .unwrap();
        check_health(&repeated);
        assert_eq!(repeated["channels"], result["channels"]);
    }
    assert_eq!(inserts.load(Ordering::Acquire), 1);
    assert_eq!(backend.notes_seq_repair_run_count(), 1);
    let ledger_rows: i64 = outside
        .query_row("SELECT count(*) FROM notes_seq", [], |row| row.get(0))
        .unwrap();
    assert_eq!(
        ledger_rows, 3,
        "repair includes the legacy rows in both namespaces"
    );
}
