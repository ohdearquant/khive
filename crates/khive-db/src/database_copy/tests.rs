use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use khive_storage::tx_registry::{oldest_for, TxOrigin, TxOriginFilter};
use khive_storage::{DatabaseCopy, SqlAccess, StorageError, StorageResult};
use rusqlite::Connection;

use crate::{ConnectionPool, PoolConfig};

use super::destination::sidecar;
use super::HOLDER_LABEL;

type PathHook = Arc<dyn Fn(&Path) + Send + Sync>;
type ConnectionHook = Arc<dyn Fn(&mut Connection) + Send + Sync>;

#[derive(Clone, Default)]
pub(super) struct Hooks {
    pub after_create: Option<PathHook>,
    pub after_open: Option<ConnectionHook>,
    pub before_execute: Option<PathHook>,
    pub after_statement: Option<PathHook>,
    pub progress: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl Hooks {
    pub(super) fn after_create(&self, path: &Path) {
        if let Some(hook) = &self.after_create {
            hook(path);
        }
    }
    pub(super) fn after_open(&self, conn: &mut Connection) {
        if let Some(hook) = &self.after_open {
            hook(conn);
        }
    }
    pub(super) fn before_execute(&self, path: &Path) {
        if let Some(hook) = &self.before_execute {
            hook(path);
        }
    }
    pub(super) fn after_statement(&self, path: &Path) {
        if let Some(hook) = &self.after_statement {
            hook(path);
        }
    }
}

thread_local! {
    static HOOKS: RefCell<Option<Hooks>> = const { RefCell::new(None) };
}

pub(super) fn take_hooks() -> Hooks {
    HOOKS.with(|slot| slot.borrow_mut().take().unwrap_or_default())
}

async fn copy_with(
    pool: Arc<ConnectionPool>,
    path: PathBuf,
    deadline: Instant,
    hooks: Hooks,
) -> StorageResult<DatabaseCopy> {
    HOOKS.with(|slot| {
        assert!(slot.borrow_mut().replace(hooks).is_none());
    });
    crate::sql_bridge::SqlBridge::new(pool, true)
        .copy_database(&path, deadline)
        .await
}

struct Fixture {
    pool: Arc<ConnectionPool>,
    directory: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let pool = Arc::new(
            ConnectionPool::new(PoolConfig {
                path: Some(directory.path().join("source.db")),
                write_queue_enabled: Some(false),
                max_readers: 1,
                ..PoolConfig::for_test()
            })
            .unwrap(),
        );
        pool.writer()
            .unwrap()
            .autocommit_sqlite(|conn| {
                conn.execute_batch(
                    "CREATE TABLE copy_rows(id INTEGER PRIMARY KEY, value TEXT); \
             WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < 1000) \
             INSERT INTO copy_rows SELECT x, printf('row-%d', x) FROM n;",
                )
            })
            .unwrap();
        Self { pool, directory }
    }

    fn output(&self, name: &str) -> PathBuf {
        self.directory.path().join(name)
    }

    fn view(&self) -> TxOriginFilter {
        match self.pool.origin() {
            TxOrigin::Database(identity) => TxOriginFilter::Secondary(identity),
            other => panic!("expected source database: {other:?}"),
        }
    }

    fn no_holder(&self) {
        assert!(oldest_for(&self.view()).is_none());
    }

    fn insert(&self, id: i64) {
        self.pool
            .writer()
            .unwrap()
            .autocommit_sqlite(|conn| {
                conn.execute("INSERT INTO copy_rows VALUES (?1, 'during copy')", [id])
            })
            .unwrap();
    }

    async fn copy(&self, path: PathBuf, hooks: Hooks) -> StorageResult<DatabaseCopy> {
        copy_with(
            Arc::clone(&self.pool),
            path,
            Instant::now() + Duration::from_secs(60),
            hooks,
        )
        .await
    }
}

struct ProgressGate {
    entered: Arc<tokio::sync::Notify>,
    release: Option<mpsc::Sender<()>>,
    hook: Arc<dyn Fn() + Send + Sync>,
}

impl ProgressGate {
    fn new() -> Self {
        let entered = Arc::new(tokio::sync::Notify::new());
        let notice = Arc::clone(&entered);
        let once = AtomicBool::new(false);
        let (release, wait) = mpsc::channel();
        let wait = Mutex::new(wait);
        let hook = Arc::new(move || {
            if !once.swap(true, Ordering::SeqCst) {
                notice.notify_one();
                // Dropping the test's sender releases the worker on assertion failure too.
                let _ = wait.lock().unwrap().recv_timeout(Duration::from_secs(60));
            }
        });
        Self {
            entered,
            release: Some(release),
            hook,
        }
    }

    async fn entered(&self) {
        tokio::time::timeout(Duration::from_secs(30), self.entered.notified())
            .await
            .unwrap();
    }

    fn release(&mut self) {
        self.release.take().unwrap().send(()).unwrap();
    }
}

fn assert_valid_copy(path: &Path) {
    let copied =
        Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    assert_eq!(
        copied
            .query_row("PRAGMA integrity_check", [], |row| row.get::<_, String>(0))
            .unwrap(),
        "ok"
    );
    assert_eq!(
        copied
            .query_row(
                "SELECT COUNT(*) FROM copy_rows WHERE id <= 1000",
                [],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
        1000
    );
}

#[path = "copy_controls_tests.rs"]
mod controls;
#[cfg(unix)]
#[path = "destination_controls_tests.rs"]
mod destinations;

#[tokio::test]
async fn copying_registers_source_holder_and_allows_concurrent_commits() {
    let fixture = Fixture::new();
    let mut gate = ProgressGate::new();
    let pool = Arc::clone(&fixture.pool);
    let output = fixture.output("copy'quoted.db");
    let request = output.clone();
    let before = pool.reader_acquisition_snapshot();
    let hooks = Hooks {
        progress: Some(Arc::clone(&gate.hook)),
        ..Default::default()
    };
    let copy = tokio::spawn(async move {
        copy_with(
            pool,
            request,
            Instant::now() + Duration::from_secs(60),
            hooks,
        )
        .await
    });
    gate.entered().await;
    let holder =
        oldest_for(&fixture.view()).expect("copy must register its active source snapshot");
    assert_eq!(holder.label.as_deref(), Some(HOLDER_LABEL));
    assert_eq!(holder.origin, fixture.pool.origin());
    fixture.insert(1001);
    assert!(
        !copy.is_finished(),
        "the writer committed while SQLite's copy was paused"
    );
    gate.release();
    let copied = copy.await.unwrap().unwrap();
    assert_eq!(copied.destination, output.canonicalize().unwrap());
    assert_eq!(copied.size_bytes, std::fs::metadata(&output).unwrap().len());
    assert_valid_copy(&output);
    fixture.no_holder();
    let after = fixture.pool.reader_acquisition_snapshot();
    assert_eq!(
        after.infrastructure_standalone_opens,
        before.infrastructure_standalone_opens + 1
    );
    assert_eq!(after.pooled_checkouts, before.pooled_checkouts);
    assert_eq!(after.standalone_opens, before.standalone_opens);
    assert_eq!(
        after.available_reader_admission_slots,
        before.available_reader_admission_slots
    );
}

#[tokio::test]
async fn deadline_interrupts_copy_cleans_output_and_releases_its_holder() {
    let fixture = Fixture::new();
    let mut gate = ProgressGate::new();
    let pool = Arc::clone(&fixture.pool);
    let output = fixture.output("expired.db");
    let request = output.clone();
    let deadline = Instant::now() + Duration::from_secs(10);
    let hooks = Hooks {
        progress: Some(Arc::clone(&gate.hook)),
        ..Default::default()
    };
    let copy = tokio::spawn(async move { copy_with(pool, request, deadline, hooks).await });
    gate.entered().await;
    assert_eq!(
        oldest_for(&fixture.view()).unwrap().label.as_deref(),
        Some(HOLDER_LABEL)
    );
    tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)).await;
    gate.release();
    let error = copy.await.unwrap().unwrap_err();
    assert!(matches!(error, StorageError::Timeout { .. }), "{error}");
    assert!(!output.exists());
    assert!(!sidecar(&output, "-journal").exists());
    fixture.no_holder();
    fixture.insert(1002);
    fixture
        .copy(output.clone(), Hooks::default())
        .await
        .unwrap();
    assert_valid_copy(&output);
}

#[tokio::test]
async fn second_copy_of_same_database_refuses_until_first_finishes() {
    let fixture = Fixture::new();
    let mut gate = ProgressGate::new();
    let pool = Arc::clone(&fixture.pool);
    let output = fixture.output("first.db");
    let hooks = Hooks {
        progress: Some(Arc::clone(&gate.hook)),
        ..Default::default()
    };
    let copy = tokio::spawn(async move {
        copy_with(
            pool,
            output,
            Instant::now() + Duration::from_secs(60),
            hooks,
        )
        .await
    });
    gate.entered().await;
    let second = fixture.output("second.db");
    let before = fixture
        .pool
        .reader_acquisition_snapshot()
        .infrastructure_standalone_opens;
    let error = fixture
        .copy(second.clone(), Hooks::default())
        .await
        .unwrap_err();
    assert!(error.to_string().contains("already running"), "{error}");
    assert!(!second.exists());
    assert_eq!(
        fixture
            .pool
            .reader_acquisition_snapshot()
            .infrastructure_standalone_opens,
        before
    );
    gate.release();
    copy.await.unwrap().unwrap();
    fixture.no_holder();
    fixture.copy(second, Hooks::default()).await.unwrap();
}
