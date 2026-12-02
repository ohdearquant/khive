use crate::disk_guard::VolumeIdentity;
use crate::test_hooks::TestHooks;
use crate::{ConnectionPool, DiskGuardEnvironment, PoolConfig, SqliteError};
use rusqlite::hooks::{AuthAction, AuthContext, Authorization, TransactionOperation};
use rusqlite::Connection;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn poison(conn: &Connection, terminal: bool) {
    conn.execute_batch("INSERT INTO admission_payload VALUES (1)")
        .unwrap();
    std::mem::forget(conn.prepare("SELECT 1").unwrap());
    conn.test_authorizer(Some(|context: AuthContext<'_>| match context.action {
        AuthAction::Transaction {
            operation: TransactionOperation::Rollback,
        } => Authorization::Deny,
        _ => Authorization::Allow,
    }))
    .unwrap();
    if terminal {
        super::force_rollback_denial_for_test();
    }
    eprintln!("OWNED_SETTLEMENT_ACTUAL_WRITE_AND_STATEMENT_LEAK");
}

fn assert_recovered(root: &Path) {
    let path = root.join("owner.db");
    let identity = VolumeIdentity::resolve(&path).unwrap();
    let _lease = identity
        .acquire(Duration::from_millis(2000), Some(&root.join("locks")))
        .unwrap();
    let conn = crate::test_hooks::registered(Connection::open(&path).unwrap());
    conn.busy_timeout(Duration::ZERO).unwrap();
    conn.execute_batch("BEGIN IMMEDIATE")
        .expect("OWNED_SETTLEMENT_LIVE_REOPEN: old owner must settle before this process exits");
    assert_eq!(
        conn.query_row("SELECT count(*) FROM admission_payload", [], |row| row
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    conn.execute_batch("ROLLBACK").unwrap();
    let second_path = root.join("same-volume.db");
    assert_eq!(identity, VolumeIdentity::resolve(&second_path).unwrap());
    let second = crate::test_hooks::registered(Connection::open(second_path).unwrap());
    second
        .execute_batch("CREATE TABLE successor (id INTEGER); INSERT INTO successor VALUES (1)")
        .unwrap();
}

// The retired connection could neither roll back nor close, so its transaction
// stays open inside SQLite. The library does not end the process: the failed
// write reported the unknown outcome, every later write is refused before it
// starts, and the lease has been released.
fn assert_terminal_contract(pool: &ConnectionPool, root: &Path) {
    assert!(
        matches!(pool.writer(), Err(SqliteError::WriterPoisoned)),
        "a poisoned pool must refuse a pooled write before it starts"
    );
    assert!(
        matches!(
            pool.autocommit_write_unit(),
            Err(SqliteError::WriterPoisoned)
        ),
        "a poisoned pool must refuse an autocommit write unit"
    );
    assert!(
        matches!(
            pool.standalone_transaction_write_unit(),
            Err(SqliteError::WriterPoisoned)
        ),
        "a poisoned pool must refuse a standalone write"
    );
    let identity = VolumeIdentity::resolve(&root.join("owner.db")).unwrap();
    identity
        .acquire(Duration::from_millis(2000), Some(&root.join("locks")))
        .expect("the volume lease must be free once the terminal path returned");
}

fn exercise_owner(root: &Path, owner: &str, terminal: bool) {
    let pool = ConnectionPool::new(PoolConfig {
        path: Some(root.join("owner.db")),
        volume_lock_dir: Some(root.join("locks")),
        // No one else can hold this lease: the lock directory belongs to this
        // child alone. The guard deadline also covers creating the lock
        // directory and file before the first lock attempt, so the 100 ms
        // minimum can run out on a stalled runner with no holder at all.
        disk_guard_config: Some(
            DiskGuardEnvironment::default()
                .resolve(
                    Some(0),
                    Some(crate::disk_guard_config::DEFAULT_DISK_GUARD_DEADLINE_MS),
                )
                .unwrap(),
        ),
        write_queue_enabled: Some(false),
        ..PoolConfig::for_test()
    })
    .unwrap();
    pool.writer()
        .unwrap()
        .conn()
        .execute_batch(include_str!("../tests/fixtures/disk-admission.sql"))
        .unwrap();
    match owner {
        "pooled" => {
            let writer = pool.writer().unwrap();
            let result: Result<(), SqliteError> = writer.transaction(|conn| {
                poison(conn, terminal);
                Err(SqliteError::InvalidData(
                    "retire leaked-statement pooled writer".into(),
                ))
            });
            assert!(
                matches!(result, Err(SqliteError::WriterSettlementUnknown)),
                "the failed rollback is a typed unknown outcome"
            );
            assert!(pool.try_writer().is_err());
        }
        "standalone" => {
            let unit = pool.standalone_transaction_write_unit().unwrap();
            poison(unit.conn(), terminal);
            drop(unit);
        }
        "lifetime" => {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async {
                    let writer = crate::writer_task::spawn(&pool, 1).unwrap();
                    let result = writer
                        .send(move |conn| {
                            poison(conn, terminal);
                            Err::<(), _>(khive_storage::StorageError::Internal(
                                "retire leaked-statement lifetime writer".into(),
                            ))
                        })
                        .await;
                    assert!(result.is_err());
                    drop(writer);
                    pool.take_writer_task_join().unwrap().await.unwrap();
                });
        }
        _ => panic!("unknown owned-settlement fixture: {owner}"),
    }
    if terminal {
        assert_terminal_contract(&pool, root);
        eprintln!("OWNED_SETTLEMENT_TERMINAL_CONTRACT_PASSED");
        return;
    }
    // This must execute while the deliberately leaked statement is still alive.
    assert_recovered(root);
    eprintln!("OWNED_SETTLEMENT_LIVE_REOPEN_PASSED");
}

fn run_case(owner: &str, terminal: bool) {
    const CHILD: &str = "KHIVE_OWNED_SETTLEMENT_CHILD";
    let thread = std::thread::current();
    let test = thread.name().unwrap();
    if let Some(root) = std::env::var_os(CHILD) {
        assert_eq!(
            std::env::args().skip(1).collect::<Vec<_>>(),
            ["--exact", test, "--nocapture", "--test-threads=1"]
        );
        exercise_owner(Path::new(&root), owner, terminal);
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture", "--test-threads=1"])
        .env(CHILD, root.path())
        .current_dir(root.path())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            child.kill().unwrap();
            let output = child.wait_with_output().unwrap();
            panic!(
                "owned-settlement child timed out: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let output = child.wait_with_output().unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    eprintln!("{stderr}");
    assert!(
        stdout.contains("running 1 test"),
        "exact child fixture must be selected: {stdout}"
    );
    assert_eq!(
        stderr
            .matches("OWNED_SETTLEMENT_ACTUAL_WRITE_AND_STATEMENT_LEAK")
            .count(),
        1
    );
    assert!(
        output.status.success(),
        "OWNED_SETTLEMENT_CONTRACT: {owner} terminal={terminal}: status={} {stdout} {stderr}",
        output.status
    );
    let identity = VolumeIdentity::resolve(&root.path().join("owner.db")).unwrap();
    assert!(
        stderr.contains(&format!("volume={}", identity.diagnostic_key())),
        "{stderr}"
    );
    assert!(
        stderr.contains(&format!(
            "path={}",
            root.path()
                .join("owner.db")
                .canonicalize()
                .unwrap()
                .display()
        )),
        "{stderr}"
    );
    assert!(
        stderr.contains(
            "close_error=unable to close due to unfinalized statements or unfinished backups"
        ),
        "SQLite must report actual close BUSY: {stderr}"
    );
    if terminal {
        assert!(stderr.contains("owned SQLite settlement failed; outcome unknown"));
        assert!(stderr.contains("rollback_error=not authorized"));
        assert_eq!(
            stderr
                .matches("OWNED_SETTLEMENT_TERMINAL_CONTRACT_PASSED")
                .count(),
            1
        );
        assert!(!stderr.contains("OWNED_SETTLEMENT_LIVE_REOPEN_PASSED"));
        // The child has exited, which releases the open transaction its
        // unclosable connection held.
        assert_recovered(root.path());
    } else {
        assert!(
            stdout.contains("test result: ok. 1 passed; 0 failed; 0 ignored"),
            "{stdout}"
        );
        assert_eq!(
            stderr
                .matches("OWNED_SETTLEMENT_AUTOCOMMIT_RECOVERED")
                .count(),
            1
        );
        assert_eq!(
            stderr
                .matches("OWNED_SETTLEMENT_LIVE_REOPEN_PASSED")
                .count(),
            1
        );
    }
}

#[test]
fn pooled_close_busy_recovers_autocommit_before_release() {
    run_case("pooled", false);
}
#[test]
fn standalone_close_busy_recovers_autocommit_before_release() {
    run_case("standalone", false);
}
#[test]
fn lifetime_close_busy_recovers_autocommit_before_release() {
    run_case("lifetime", false);
}
#[test]
fn pooled_unsettled_close_busy_poisons_the_pool_and_releases_the_lease() {
    run_case("pooled", true);
}
#[test]
fn standalone_unsettled_close_busy_poisons_the_pool_and_releases_the_lease() {
    run_case("standalone", true);
}
#[test]
fn lifetime_unsettled_close_busy_poisons_the_pool_and_releases_the_lease() {
    run_case("lifetime", true);
}

#[test]
fn terminal_settlement_failure_is_a_typed_unknown_outcome() {
    let dir = tempfile::tempdir().unwrap();
    let conn =
        crate::test_hooks::registered(Connection::open(dir.path().join("terminal.db")).unwrap());
    conn.execute_batch(include_str!("../tests/fixtures/disk-admission.sql"))
        .unwrap();
    conn.execute_batch("BEGIN IMMEDIATE").unwrap();
    poison(&conn, true);
    let result = super::close_retired_connection(conn, "terminal.db", "test-volume");
    assert!(
        matches!(result, Err(SqliteError::WriterSettlementUnknown)),
        "{result:?}"
    );
}
