use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use rusqlite::Connection;

use crate::admin_inspection::inspect_connection;
use crate::error::SqliteError;
use crate::test_hooks::TestHooks;
use crate::{
    inspect_database, inspect_schema_version, AdminInspectionAccess, AdminInspectionError,
    AdminRecoveryReason,
};

fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

fn entries(path: &Path) -> Vec<std::ffi::OsString> {
    let mut names = fs::read_dir(path)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect::<Vec<_>>();
    names.sort();
    names
}

fn open_live_wal(path: &Path) -> Connection {
    let writer = Connection::open(path).unwrap();
    writer.pragma_update(None, "journal_mode", "WAL").unwrap();
    writer.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
    writer
        .execute_batch(
            "CREATE TABLE _schema_migrations(version INTEGER PRIMARY KEY, name TEXT NOT NULL);",
        )
        .unwrap();
    writer
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
        .unwrap();
    writer
        .execute(
            "INSERT INTO _schema_migrations(version, name) VALUES (7, 'held-in-wal')",
            [],
        )
        .unwrap();
    assert!(fs::metadata(sidecar(path, "-wal")).unwrap().len() > 0);
    assert!(fs::metadata(sidecar(path, "-shm")).unwrap().len() > 0);
    writer
}

struct LiveWriter {
    child: Child,
    path: PathBuf,
}

impl LiveWriter {
    fn assert_write_locked(&self) {
        let contender = Connection::open(&self.path).unwrap();
        contender.busy_timeout(Duration::ZERO).unwrap();
        let error = contender
            .execute_batch("BEGIN IMMEDIATE")
            .expect_err("the other process must still hold its write transaction");
        assert!(matches!(
            error.sqlite_error_code(),
            Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
        ));
    }
}

impl Drop for LiveWriter {
    fn drop(&mut self) {
        if let Some(mut stdin) = self.child.stdin.take() {
            let _ = stdin.write_all(b"R");
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                _ => {
                    let _ = self.child.kill();
                    let _ = self.child.wait();
                    break;
                }
            }
        }
    }
}

fn live_wal(path: &Path) -> LiveWriter {
    let ready = sidecar(path, ".writer-ready");
    let child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "admin_inspection_tests::admin_live_writer_process",
            "--nocapture",
            "--test-threads=1",
        ])
        .env("KHIVE_ADMIN_INSPECTION_WRITER", path)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let mut writer = LiveWriter {
        child,
        path: path.to_path_buf(),
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    while !ready.exists() {
        assert!(
            writer.child.try_wait().unwrap().is_none(),
            "the exact writer helper must remain alive until inspection finishes"
        );
        assert!(Instant::now() < deadline, "writer did not become ready");
        std::thread::sleep(Duration::from_millis(10));
    }
    writer
}

#[test]
fn admin_live_writer_process() {
    let Some(path) = std::env::var_os("KHIVE_ADMIN_INSPECTION_WRITER") else {
        return;
    };
    let path = PathBuf::from(path);
    let writer = open_live_wal(&path);
    writer.execute_batch("BEGIN IMMEDIATE").unwrap();
    fs::write(sidecar(&path, ".writer-ready"), b"ready").unwrap();
    let mut release = [0_u8];
    std::io::stdin().read_exact(&mut release).unwrap();
    assert_eq!(&release, b"R");
    writer.execute_batch("ROLLBACK").unwrap();
}

#[test]
fn admin_reads_committed_live_wal_version_without_changing_database_or_wal() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("live ?#%.db");
    let writer = live_wal(&path);
    writer.assert_write_locked();
    let wal = sidecar(&path, "-wal");
    let before = (fs::read(&path).unwrap(), fs::read(&wal).unwrap());
    assert!(
        inspect_schema_version(&path).is_err(),
        "frozen API stays closed"
    );

    let report = inspect_database(&path, true).unwrap();
    assert_eq!(report.access, AdminInspectionAccess::WalReader);
    assert_eq!(report.schema_version, 7);
    assert!(report.schema_validation_error.is_none());
    assert!(report.pages.unwrap().page_count > 0);
    assert_eq!(report.integrity.unwrap().unwrap(), vec!["ok"]);
    assert_eq!((fs::read(&path).unwrap(), fs::read(&wal).unwrap()), before);

    let (reader, access) = crate::pool::open_admin_inspection_connection(&path).unwrap();
    assert_eq!(access, AdminInspectionAccess::WalReader);
    let error = reader
        .execute("DELETE FROM _schema_migrations", [])
        .expect_err("the admitted connection must remain SQLite read-only");
    assert_eq!(
        error.sqlite_error_code(),
        Some(rusqlite::ErrorCode::ReadOnly)
    );
    drop(reader);
    writer.assert_write_locked();
    assert_eq!((fs::read(&path).unwrap(), fs::read(&wal).unwrap()), before);
}

#[test]
fn admin_missing_shared_memory_is_typed_recovery_and_creates_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.db");
    let _writer = live_wal(&source);
    let path = dir.path().join("unrecovered.db");
    let wal = sidecar(&path, "-wal");
    fs::copy(&source, &path).unwrap();
    fs::copy(sidecar(&source, "-wal"), &wal).unwrap();
    let before = (
        fs::read(&path).unwrap(),
        fs::read(&wal).unwrap(),
        entries(dir.path()),
    );
    let error = inspect_database(&path, true).unwrap_err();
    assert!(matches!(error,
        AdminInspectionError::RecoveryRequired { path: ref refused, reason: AdminRecoveryReason::MissingSharedMemory }
        if refused == &path.canonicalize().unwrap()));
    assert_eq!(
        (
            fs::read(&path).unwrap(),
            fs::read(&wal).unwrap(),
            entries(dir.path())
        ),
        before
    );
    assert!(!sidecar(&path, "-shm").exists());
}

#[test]
fn admin_unusable_shared_memory_is_typed_recovery_before_open() {
    for directory in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.db");
        let _writer = live_wal(&source);
        let path = dir.path().join("unrecovered.db");
        let wal = sidecar(&path, "-wal");
        let shm = sidecar(&path, "-shm");
        fs::copy(&source, &path).unwrap();
        fs::copy(sidecar(&source, "-wal"), &wal).unwrap();
        if directory {
            fs::create_dir(&shm).unwrap();
        } else {
            fs::write(&shm, []).unwrap();
        }
        let before = (
            fs::read(&path).unwrap(),
            fs::read(&wal).unwrap(),
            entries(dir.path()),
        );
        assert!(matches!(
            inspect_database(&path, false),
            Err(AdminInspectionError::RecoveryRequired {
                reason: AdminRecoveryReason::UnusableSharedMemory,
                ..
            })
        ));
        assert_eq!(
            (
                fs::read(&path).unwrap(),
                fs::read(&wal).unwrap(),
                entries(dir.path())
            ),
            before
        );
        if !directory {
            assert!(fs::read(&shm).unwrap().is_empty());
        }
    }
}

#[test]
fn admin_frozen_wal_preserves_database_wal_and_shared_memory() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.db");
    let _writer = live_wal(&source);
    let path = dir.path().join("frozen.db");
    let paths = [path.clone(), sidecar(&path, "-wal"), sidecar(&path, "-shm")];
    for (source, destination) in [
        source.clone(),
        sidecar(&source, "-wal"),
        sidecar(&source, "-shm"),
    ]
    .iter()
    .zip(&paths)
    {
        fs::copy(source, destination).unwrap();
    }
    let permissions = paths
        .each_ref()
        .map(|path| fs::metadata(path).unwrap().permissions());
    for path in &paths {
        let mut permissions = fs::metadata(path).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(path, permissions).unwrap();
    }
    let before = paths.each_ref().map(|path| fs::read(path).unwrap());
    let names_before = entries(dir.path());
    let report = inspect_database(&path, true).unwrap();
    assert_eq!(report.access, AdminInspectionAccess::Snapshot);
    assert_eq!(report.schema_version, 7);
    assert_eq!(report.integrity.unwrap().unwrap(), vec!["ok"]);
    assert_eq!(inspect_schema_version(&path).unwrap(), 7);
    assert_eq!(paths.each_ref().map(|path| fs::read(path).unwrap()), before);
    assert_eq!(entries(dir.path()), names_before);
    for (path, permissions) in paths.iter().zip(permissions) {
        fs::set_permissions(path, permissions).unwrap();
    }
}

#[test]
fn admin_clean_wal_uses_snapshot_rules_without_creating_sidecars() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("checkpointed.db");
    let writer = open_live_wal(&path);
    writer
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
        .unwrap();
    drop(writer);
    assert!(!sidecar(&path, "-shm").exists());
    let before = (fs::read(&path).unwrap(), entries(dir.path()));
    let report = inspect_database(&path, false).unwrap();
    assert_eq!(report.access, AdminInspectionAccess::Snapshot);
    assert_eq!(report.schema_version, 7);
    assert!(report.integrity.is_none());
    assert_eq!((fs::read(&path).unwrap(), entries(dir.path())), before);
}

#[test]
fn admin_unavailable_files_are_not_reported_as_empty_schemas() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing.db");
    assert!(matches!(
        inspect_database(&missing, false),
        Err(AdminInspectionError::Unavailable(SqliteError::Io(_)))
    ));
    assert!(!missing.exists());
    let corrupt = dir.path().join("corrupt.db");
    fs::write(&corrupt, b"not a SQLite database; preserve these bytes").unwrap();
    let before = fs::read(&corrupt).unwrap();
    assert!(matches!(
        inspect_database(&corrupt, true),
        Err(AdminInspectionError::Unavailable(_))
    ));
    assert_eq!(fs::read(&corrupt).unwrap(), before);
    let empty = dir.path().join("empty.db");
    drop(Connection::open(&empty).unwrap());
    assert_eq!(inspect_database(&empty, false).unwrap().schema_version, 0);
}

#[test]
fn admin_inconsistent_live_sidecars_are_unavailable_without_creating_a_wal() {
    for directory in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.db");
        let _writer = live_wal(&source);
        let path = dir.path().join("inconsistent.db");
        let wal = sidecar(&path, "-wal");
        let shm = sidecar(&path, "-shm");
        fs::copy(&source, &path).unwrap();
        fs::copy(sidecar(&source, "-shm"), &shm).unwrap();
        if directory {
            fs::create_dir(&wal).unwrap();
        }
        let before = (
            fs::read(&path).unwrap(),
            fs::read(&shm).unwrap(),
            entries(dir.path()),
        );
        assert!(matches!(
            inspect_database(&path, true),
            Err(AdminInspectionError::Unavailable(_))
        ));
        assert_eq!(
            (
                fs::read(&path).unwrap(),
                fs::read(&shm).unwrap(),
                entries(dir.path())
            ),
            before
        );
    }
}

#[test]
fn admin_diagnostic_refusals_preserve_version_and_remain_independent() {
    let conn = crate::pool::register_test_hooks(Connection::open_in_memory().unwrap()).unwrap();
    conn.execute_batch(
        "CREATE TABLE _schema_migrations(version INTEGER PRIMARY KEY, name TEXT NOT NULL);\
         INSERT INTO _schema_migrations VALUES (7, 'fixture');",
    )
    .unwrap();
    conn.test_authorizer(Some(|context: AuthContext<'_>| match context.action {
        AuthAction::Pragma {
            pragma_name: "integrity_check" | "page_count",
            ..
        } => Authorization::Deny,
        _ => Authorization::Allow,
    }))
    .unwrap();
    let report = inspect_connection(&conn, AdminInspectionAccess::Snapshot, true).unwrap();
    assert_eq!(report.schema_version, 7);
    assert!(report.pages.is_err());
    assert!(report.integrity.unwrap().is_err());
    let without_integrity =
        inspect_connection(&conn, AdminInspectionAccess::Snapshot, false).unwrap();
    assert_eq!(without_integrity.schema_version, 7);
    assert!(without_integrity.integrity.is_none());
}

#[test]
fn admin_current_version_does_not_hide_noncanonical_schema_validation() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(
        "CREATE TABLE _schema_migrations(version INTEGER PRIMARY KEY, name TEXT NOT NULL);",
    )
    .unwrap();
    let latest = crate::migrations::latest_schema_version();
    conn.execute(
        "INSERT INTO _schema_migrations VALUES (?1, 'not-canonical')",
        [latest],
    )
    .unwrap();
    let report = inspect_connection(&conn, AdminInspectionAccess::Snapshot, false).unwrap();
    assert_eq!(report.schema_version, latest);
    assert!(report.schema_validation_error.is_some());
    assert!(report.pages.is_ok());
}

#[cfg(unix)]
#[test]
fn admin_live_wal_alias_uses_the_targets_sidecars() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("target.db");
    let _writer = live_wal(&target);
    let alias = dir.path().join("alias.db");
    std::os::unix::fs::symlink(&target, &alias).unwrap();
    let before = (
        fs::read(&target).unwrap(),
        fs::read(sidecar(&target, "-wal")).unwrap(),
    );
    let report = inspect_database(&alias, false).unwrap();
    assert_eq!(report.access, AdminInspectionAccess::WalReader);
    assert_eq!(report.schema_version, 7);
    assert!(!sidecar(&alias, "-wal").exists());
    assert!(!sidecar(&alias, "-shm").exists());
    assert_eq!(
        (
            fs::read(&target).unwrap(),
            fs::read(sidecar(&target, "-wal")).unwrap()
        ),
        before
    );
}
