use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use khive_db::test_hooks::TestHooks;
use khive_db::StorageBackend;
use khive_runtime::{KhiveRuntime, Namespace, RuntimeConfig};
use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use uuid::Uuid;

use super::count_notes;

#[tokio::test(flavor = "current_thread")]
async fn cold_reindex_note_count_keeps_heartbeat_running_during_notes_repair() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("reindex.db");
    let backend = Arc::new(
        StorageBackend::sqlite_for_test_with_journal_mode_in(
            &database,
            true,
            Duration::from_secs(2),
            directory.path().join("locks"),
        )
        .unwrap(),
    );
    backend.prepare_serving_store_schemas().unwrap();
    let ids = [Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4()];
    backend
        .pool()
        .try_writer()
        .unwrap()
        .autocommit_sqlite(|conn| {
            for (id, namespace) in ids.iter().zip(["work", "work", "other"]) {
                conn.execute(
                    concat!(
                        "INSERT INTO notes(id,namespace,kind,content,properties,created_at,updated_at) ",
                        "VALUES (?1,?2,'observation','legacy reindex note','{}',1,1)"
                    ),
                    rusqlite::params![id.to_string(), namespace],
                )?;
                conn.execute("DELETE FROM notes_seq WHERE note_id=?1", [id.to_string()])?;
            }
            Ok(())
        })
        .unwrap();
    let runtime = KhiveRuntime::from_backend(
        backend.clone(),
        RuntimeConfig {
            db_path: Some(database.clone()),
            ..RuntimeConfig::no_embeddings()
        },
    );
    let token = runtime
        .authorize(Namespace::parse("work").unwrap())
        .unwrap();
    assert_eq!(backend.notes_seq_repair_run_count(), 0);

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
    let outside = rusqlite::Connection::open(&database).unwrap();
    outside.execute_batch("BEGIN IMMEDIATE").unwrap();
    let reader = runtime.clone();
    let read_token = token.clone();
    let pending = tokio::spawn(async move { count_notes(&reader, &read_token).await });
    tokio::time::timeout(Duration::from_secs(5), async {
        while inserts.load(Ordering::Acquire) == 0 {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .expect("the actual reindex count reaches notes_seq repair");
    assert!(!pending.is_finished(), "the external writer blocks repair");
    let mut heartbeat = tokio::time::interval(Duration::from_millis(20));
    heartbeat.tick().await;
    // The first eager caller would finish its busy wait before this worker
    // could observe the barrier, returning the helper's fallback count of zero.
    for _ in 0..4 {
        heartbeat.tick().await;
        assert!(
            !pending.is_finished(),
            "repair remains blocked during each tick"
        );
        assert!(!outside.is_autocommit());
        assert_eq!(backend.notes_seq_repair_run_count(), 0);
    }
    outside.execute_batch("ROLLBACK").unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(5), pending)
            .await
            .expect("released repair completes")
            .unwrap(),
        2
    );
    for _ in 0..3 {
        assert_eq!(count_notes(&runtime, &token).await, 2);
    }
    let other = runtime
        .authorize(Namespace::parse("other").unwrap())
        .unwrap();
    assert_eq!(count_notes(&runtime, &other).await, 1);
    let notes = runtime.notes_async(&token).await.unwrap();
    for id in ids {
        assert!(notes.note_sequence(id).await.unwrap().is_some());
        assert_eq!(
            notes.get_note(id).await.unwrap().unwrap().content,
            "legacy reindex note"
        );
    }
    assert_eq!(inserts.load(Ordering::Acquire), 1);
    assert_eq!(backend.notes_seq_repair_run_count(), 1);
}
