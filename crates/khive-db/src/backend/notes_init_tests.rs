use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use khive_storage::{Note, NoteStore, StorageError};
use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use uuid::Uuid;

use crate::backend::{StorageBackend, StoreSchemaKind};
use crate::error::SqliteError;
use crate::test_hooks::TestHooks;

fn backend(dir: &tempfile::TempDir, busy: Duration) -> Arc<StorageBackend> {
    Arc::new(
        StorageBackend::sqlite_for_test_with_journal_mode_in(
            dir.path().join("notes.db"),
            true,
            busy,
            dir.path().join("locks"),
        )
        .unwrap(),
    )
}

fn legacy_note(backend: &StorageBackend) -> Uuid {
    // The schema is ready, but the legacy ledger repair has not been performed.
    backend.ensure_store_schema(StoreSchemaKind::Notes).unwrap();
    let id = Uuid::new_v4();
    let writer = backend.pool.try_writer().unwrap();
    writer.conn().execute("INSERT INTO notes(id,namespace,kind,content,created_at,updated_at) VALUES (?1,'local','observation','legacy',1,1)", [id.to_string()]).unwrap();
    writer
        .conn()
        .execute("DELETE FROM notes_seq WHERE note_id=?1", [id.to_string()])
        .unwrap();
    assert_eq!(backend.notes_seq_repair_run_count(), 0);
    id
}

async fn wait_for(flag: &AtomicBool) {
    tokio::time::timeout(Duration::from_secs(3), async {
        while !flag.load(Ordering::Acquire) {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .expect("the real repair reached SQLite");
}

#[tokio::test(flavor = "current_thread")]
async fn cold_note_read_keeps_heartbeat_running_behind_external_sqlite_lock() {
    let dir = tempfile::tempdir().unwrap();
    let backend = backend(&dir, Duration::from_secs(2));
    let id = legacy_note(&backend);
    let entered = Arc::new(AtomicBool::new(false));
    {
        let writer = backend.pool.try_writer().unwrap();
        let entered = entered.clone();
        writer.conn().test_authorizer(Some(move |context: AuthContext<'_>| {
            if matches!(context.action, AuthAction::Insert { table_name } if table_name == "notes_seq") {
                entered.store(true, Ordering::Release);
            }
            Authorization::Allow
        })).unwrap();
    }
    let outside = rusqlite::Connection::open(dir.path().join("notes.db")).unwrap();
    outside.execute_batch("BEGIN IMMEDIATE").unwrap();
    let reader_backend = backend.clone();
    let read = tokio::spawn(async move {
        // This uses the ordinary capability forwarding path, not just the new factory.
        NoteStore::get_note(reader_backend.as_ref(), id).await
    });
    wait_for(&entered).await;
    assert!(
        !read.is_finished(),
        "repair must still be waiting for the lock"
    );
    for _ in 0..4 {
        let before = Instant::now();
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(
            before.elapsed() < Duration::from_millis(300),
            "the heartbeat slept through SQLite's busy wait"
        );
        assert!(
            !read.is_finished(),
            "the held lock still excludes the repair"
        );
    }
    outside.execute_batch("ROLLBACK").unwrap();
    assert_eq!(read.await.unwrap().unwrap().unwrap().id, id);
    assert_eq!(backend.notes_seq_repair_run_count(), 1);
    assert_eq!(backend.notes_init_attempts.lock().started, 1);
}

#[tokio::test(flavor = "current_thread")]
async fn failed_repairs_have_one_retry_then_no_more_writer_work() {
    let dir = tempfile::tempdir().unwrap();
    let backend = backend(&dir, Duration::from_millis(50));
    let id = legacy_note(&backend);
    let inserts = Arc::new(AtomicUsize::new(0));
    {
        let writer = backend.pool.try_writer().unwrap();
        let inserts = inserts.clone();
        writer.conn().test_authorizer(Some(move |context: AuthContext<'_>| {
            if matches!(context.action, AuthAction::Insert { table_name } if table_name == "notes_seq") {
                inserts.fetch_add(1, Ordering::Relaxed);
                return Authorization::Deny;
            }
            Authorization::Allow
        })).unwrap();
    }
    for _ in 0..2 {
        let error = backend.notes_async().await.map(|_| ()).unwrap_err();
        assert!(
            matches!(error, SqliteError::Rusqlite(ref inner) if inner.sqlite_error().is_some_and(|code| code.code == rusqlite::ErrorCode::AuthorizationForStatementDenied)),
            "{error}"
        );
    }
    let after_attempts = backend.pool.writer_acquisition_snapshot();
    for _ in 0..12 {
        let error = backend.notes_async().await.map(|_| ()).unwrap_err();
        assert!(
            error.to_string().contains("exhausted its 2 attempts"),
            "{error}"
        );
        assert!(error
            .to_string()
            .contains("reopen the backend before retrying"));
    }
    assert_eq!(backend.pool.writer_acquisition_snapshot(), after_attempts);
    assert_eq!(
        inserts.load(Ordering::Relaxed),
        2,
        "count the actual anti-join INSERT attempts"
    );
    assert_eq!(backend.notes_init_attempts.lock().started, 2);
    assert_eq!(backend.notes_seq_repair_run_count(), 0);
    // Reopening clears the failed backend's budget and connection-owned refusal.
    drop(backend);
    let reopened = StorageBackend::sqlite_for_test_with_journal_mode_in(
        dir.path().join("notes.db"),
        true,
        Duration::from_millis(50),
        dir.path().join("locks"),
    )
    .unwrap();
    let notes = reopened.notes_async().await.unwrap();
    assert!(notes.note_sequence(id).await.unwrap().is_some());
    assert_eq!(reopened.notes_seq_repair_run_count(), 1);
    assert_eq!(reopened.notes_init_attempts.lock().started, 1);
}

#[tokio::test(flavor = "current_thread")]
async fn repeated_sqlite_contention_does_not_exhaust_the_notes_repair_budget() {
    let dir = tempfile::tempdir().unwrap();
    let backend = backend(&dir, Duration::from_millis(50));
    let id = legacy_note(&backend);
    let outside = rusqlite::Connection::open(dir.path().join("notes.db")).unwrap();
    outside.execute_batch("BEGIN IMMEDIATE").unwrap();
    for _ in 0..2 {
        let error = backend.notes_async().await.map(|_| ()).unwrap_err();
        assert!(
            matches!(error, SqliteError::Rusqlite(ref inner) if crate::timeout_sink::is_busy_or_locked(inner)),
            "{error}"
        );
        assert_eq!(backend.notes_seq_repair_run_count(), 0);
        let attempts = backend.notes_init_attempts.lock();
        assert_eq!(attempts.started, 0);
        assert!(attempts.last_failure.is_none());
    }
    outside.execute_batch("ROLLBACK").unwrap();
    let notes = backend.notes_async().await.unwrap();
    assert!(notes.note_sequence(id).await.unwrap().is_some());
    assert_eq!(backend.notes_seq_repair_run_count(), 1);
    assert_eq!(backend.notes_init_attempts.lock().started, 1);
}

#[test]
fn synchronous_pool_timeouts_do_not_exhaust_the_notes_repair_budget() {
    let dir = tempfile::tempdir().unwrap();
    let timeout = Duration::from_millis(20);
    let backend = StorageBackend::sqlite_with_pool_config(
        dir.path().join("notes.db"),
        crate::pool::PoolConfig {
            checkout_timeout: timeout,
            volume_lock_dir: Some(dir.path().join("locks")),
            ..crate::pool::PoolConfig::for_test()
        },
        Some(0),
    )
    .unwrap();
    legacy_note(&backend);
    // With no reader pool, a reader holds the shared writer mutex without
    // acquiring a volume lease. This isolates the actual pool checkout timeout.
    let held = backend.pool.reader().unwrap();
    let before = backend.pool.writer_acquisition_snapshot();
    for _ in 0..2 {
        let error = backend
            .notes_for_namespace("local")
            .map(|_| ())
            .unwrap_err();
        assert!(
            matches!(error, SqliteError::WriterPoolCheckoutTimeout { timeout: actual } if actual == timeout),
            "{error}"
        );
        assert_eq!(backend.notes_seq_repair_run_count(), 0);
        let attempts = backend.notes_init_attempts.lock();
        assert_eq!(attempts.started, 0);
        assert!(attempts.last_failure.is_none());
    }
    assert_eq!(
        backend.pool.writer_acquisition_snapshot().timeouts,
        before.timeouts + 2
    );
    drop(held);
    backend.notes_for_namespace("local").unwrap();
    assert_eq!(backend.notes_seq_repair_run_count(), 1);
    assert_eq!(backend.notes_init_attempts.lock().started, 1);
}

#[tokio::test]
async fn a_failed_first_attempt_can_recover_once_and_stays_warm_across_handles() {
    let dir = tempfile::tempdir().unwrap();
    let backend = backend(&dir, Duration::from_millis(50));
    let id = legacy_note(&backend);
    let outside = rusqlite::Connection::open(dir.path().join("notes.db")).unwrap();
    outside.execute_batch("BEGIN IMMEDIATE").unwrap();
    assert!(backend.notes_async().await.is_err());
    outside.execute_batch("ROLLBACK").unwrap();
    let local = backend.notes_async().await.unwrap();
    assert!(local.note_sequence(id).await.unwrap().is_some());
    let before = backend.pool.writer_acquisition_snapshot();
    let other = backend.notes_for_namespace_async("other").await.unwrap();
    backend.notes_for_namespace("local").unwrap();
    assert_eq!(backend.pool.writer_acquisition_snapshot(), before);
    assert_eq!(backend.notes_seq_repair_run_count(), 1);
    assert_eq!(backend.notes_init_attempts.lock().started, 1);
    let note = Note::new("other", "observation", "after repair");
    let id = note.id;
    other.upsert_note(note).await.unwrap();
    assert!(local.note_sequence(id).await.unwrap().is_some());
    assert_eq!(backend.notes_seq_repair_run_count(), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn cancelled_before_admission_does_not_use_the_retry_budget_or_schema_writer() {
    let dir = tempfile::tempdir().unwrap();
    let backend = backend(&dir, Duration::from_millis(50));
    let before = backend.pool.writer_acquisition_snapshot();
    let (_sender, receiver) = tokio::sync::watch::channel(true);
    let error = khive_storage::scope_request_read_cancellation(receiver, async {
        backend.notes_async().await.map(|_| ())
    })
    .await
    .unwrap_err();
    assert!(
        matches!(error, SqliteError::RequestReadStopped(StorageError::Timeout { ref operation }) if operation == "notes"),
        "{error}"
    );
    assert_eq!(backend.pool.writer_acquisition_snapshot(), before);
    assert_eq!(backend.notes_init_attempts.lock().started, 0);
    assert_eq!(
        backend.store_schemas[StoreSchemaKind::Notes as usize]
            .attempts
            .load(Ordering::Relaxed),
        0
    );
    backend.notes_async().await.unwrap();
    assert_eq!(backend.notes_seq_repair_run_count(), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn dropping_the_first_waiter_does_not_restart_an_admitted_repair() {
    let dir = tempfile::tempdir().unwrap();
    let backend = backend(&dir, Duration::from_millis(50));
    legacy_note(&backend);
    let entered = Arc::new(AtomicBool::new(false));
    let release = Arc::new(AtomicBool::new(false));
    {
        let writer = backend.pool.try_writer().unwrap();
        let entered = entered.clone();
        let release = release.clone();
        writer.conn().test_authorizer(Some(move |context: AuthContext<'_>| {
            if matches!(context.action, AuthAction::Insert { table_name } if table_name == "notes_seq") {
                entered.store(true, Ordering::Release);
                let until = Instant::now() + Duration::from_secs(3);
                while !release.load(Ordering::Acquire) && Instant::now() < until {
                    std::thread::sleep(Duration::from_millis(2));
                }
            }
            Authorization::Allow
        })).unwrap();
    }
    let first_backend = backend.clone();
    let first = tokio::spawn(async move { first_backend.notes_async().await.map(|_| ()) });
    wait_for(&entered).await;
    first.abort();
    assert!(first.await.unwrap_err().is_cancelled());
    release.store(true, Ordering::Release);
    backend.notes_async().await.unwrap();
    assert_eq!(backend.notes_seq_repair_run_count(), 1);
    assert_eq!(backend.notes_init_attempts.lock().started, 1);
}

#[tokio::test]
async fn async_factory_retains_schema_errors_and_eager_accessors_still_initialize() {
    let dir = tempfile::tempdir().unwrap();
    let backend = backend(&dir, Duration::from_millis(50));
    backend
        .pool
        .try_writer()
        .unwrap()
        .conn()
        .execute_batch("PRAGMA query_only=ON")
        .unwrap();
    let error = backend.notes_async().await.map(|_| ()).unwrap_err();
    assert!(
        matches!(error, SqliteError::Rusqlite(ref inner) if inner.sqlite_error().is_some_and(|code| code.code == rusqlite::ErrorCode::ReadOnly)),
        "{error}"
    );
    assert_eq!(backend.notes_seq_repair_run_count(), 0);
    backend
        .pool
        .try_writer()
        .unwrap()
        .conn()
        .execute_batch("PRAGMA query_only=OFF")
        .unwrap();
    // Still eager even inside Tokio: callers that use acquisition as a schema
    // barrier before direct SQL keep the same explicit synchronous contract.
    backend.notes().unwrap();
    assert_eq!(backend.notes_seq_repair_run_count(), 1);
    let reader = backend.pool.reader().unwrap();
    let exists: bool = reader
        .conn()
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='notes')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(exists);
}

#[test]
fn cold_burst_waits_asynchronously_and_keeps_its_original_deadline() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(2)
        .build()
        .unwrap()
        .block_on(async {
            let dir = tempfile::tempdir().unwrap();
            let backend = backend(&dir, Duration::from_millis(50));
            legacy_note(&backend);
            let entered = Arc::new(AtomicBool::new(false));
            let release = Arc::new(AtomicBool::new(false));
            {
                let writer = backend.pool.try_writer().unwrap();
                let entered = entered.clone();
                let release = release.clone();
                writer.conn().test_authorizer(Some(move |context: AuthContext<'_>| {
                    if matches!(context.action, AuthAction::Insert { table_name } if table_name == "notes_seq") {
                        entered.store(true, Ordering::Release);
                        let until = Instant::now() + Duration::from_secs(3);
                        while !release.load(Ordering::Acquire) && Instant::now() < until {
                            std::thread::sleep(Duration::from_millis(2));
                        }
                    }
                    Authorization::Allow
                })).unwrap();
            }
            let first_backend = backend.clone();
            let first = tokio::spawn(async move { first_backend.notes_async().await.map(|_| ()) });
            wait_for(&entered).await;
            let started = Arc::new(AtomicUsize::new(0));
            let mut waiters = Vec::new();
            for _ in 0..32 {
                let backend = backend.clone();
                let started = started.clone();
                waiters.push(tokio::spawn(async move {
                    started.fetch_add(1, Ordering::Release);
                    backend.notes_async().await.map(|_| ())
                }));
            }
            while started.load(Ordering::Acquire) != 32 {
                tokio::task::yield_now().await;
            }
            let before = Instant::now();
            let deadline = khive_storage::scope_request_read_deadline(
                Duration::from_millis(30),
                backend.notes_async(),
            )
            .await;
            let elapsed = before.elapsed();
            let spare = tokio::time::timeout(
                Duration::from_millis(300),
                tokio::task::spawn_blocking(|| "spare worker"),
            )
            .await;
            // Always release the actual SQLite callback before asserting, so a
            // failed control does not leave the runtime waiting on this fixture.
            release.store(true, Ordering::Release);
            first.await.unwrap().unwrap();
            for waiter in waiters {
                waiter.await.unwrap().unwrap();
            }
            assert!(matches!(deadline, Err(SqliteError::RequestReadStopped(StorageError::Timeout { .. }))));
            assert!(elapsed < Duration::from_millis(300), "the inner wait must retain the outer deadline");
            assert_eq!(spare.unwrap().unwrap(), "spare worker");
            assert_eq!(backend.notes_seq_repair_run_count(), 1);
            assert_eq!(backend.notes_init_attempts.lock().started, 1);
        });
}
