use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use rusqlite::Connection;
use serde_json::Value;

struct Fixture {
    dir: tempfile::TempDir,
    config: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("selected.toml");
        fs::write(&config, "").unwrap();
        Self { dir, config }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn backends(&self, backends: &[(&str, &Path)]) {
        let mut config = String::new();
        for (name, path) in backends {
            config.push_str(&format!(
                "[[backends]]\nname = {name:?}\nkind = \"sqlite\"\npath = {:?}\n\n",
                path.to_str().unwrap()
            ));
        }
        fs::write(&self.config, config).unwrap();
    }

    fn command(&self, action: &str) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_kkernel"));
        command
            .args(["db", action, "--config"])
            .arg(&self.config)
            .current_dir(self.dir.path())
            .env("KHIVE_VOLUME_LOCK_DIR", self.path("locks"))
            .env("KHIVE_NO_DAEMON", "1")
            .env_remove("KHIVE_CONFIG")
            .env_remove("KHIVE_DB");
        command
    }

    fn check(&self, args: &[&str]) -> Output {
        self.command("check").args(args).output().unwrap()
    }
}

fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

fn closed_database(path: &Path, version: u32) {
    let connection = Connection::open(path).unwrap();
    connection
        .execute_batch(
            "CREATE TABLE _schema_migrations(version INTEGER PRIMARY KEY, name TEXT NOT NULL);",
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO _schema_migrations VALUES (?1, 'fixture')",
            [version],
        )
        .unwrap();
}

fn live_database(path: &Path) -> Connection {
    let writer = Connection::open(path).unwrap();
    writer.pragma_update(None, "journal_mode", "WAL").unwrap();
    writer.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
    writer
        .execute_batch(
            "CREATE TABLE _schema_migrations(version INTEGER PRIMARY KEY, name TEXT NOT NULL);\
         PRAGMA wal_checkpoint(TRUNCATE);",
        )
        .unwrap();
    writer
        .execute(
            "INSERT INTO _schema_migrations VALUES (7, 'uncheckpointed')",
            [],
        )
        .unwrap();
    assert!(fs::metadata(sidecar(path, "-wal")).unwrap().len() > 0);
    writer
}

fn json_report(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "expected a full JSON report even after refusal: {error}; stdout={}; stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

fn backend<'a>(report: &'a Value, name: &str) -> &'a Value {
    report["backends"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["backend"] == name)
        .unwrap()
}

#[test]
fn live_writer_and_closed_backend_both_report_versions_without_database_or_wal_writes() {
    let fixture = Fixture::new();
    let live = fixture.path("live.db");
    let closed = fixture.path("closed.db");
    let _writer = live_database(&live);
    closed_database(&closed, 3);
    fixture.backends(&[("main", &live), ("secondary", &closed)]);
    let wal = sidecar(&live, "-wal");
    let before = (
        fs::read(&live).unwrap(),
        fs::read(&wal).unwrap(),
        fs::read(&closed).unwrap(),
    );
    let output = fixture.check(&["--integrity"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report = json_report(&output);
    assert_eq!(report["backends"].as_array().unwrap().len(), 2);
    assert_eq!(backend(&report, "main")["current_version"], 7);
    assert_eq!(backend(&report, "main")["inspection_mode"], "wal_reader");
    assert_eq!(
        backend(&report, "main")["integrity"],
        serde_json::json!(["ok"])
    );
    assert_eq!(backend(&report, "secondary")["current_version"], 3);
    assert_eq!(
        backend(&report, "secondary")["integrity"],
        serde_json::json!(["ok"])
    );
    assert!(report.get("complete").is_none());
    let human = fixture.check(&["--human"]);
    assert!(human.status.success());
    let text = String::from_utf8(human.stdout).unwrap();
    assert!(
        text.contains("main: V7") && text.contains("WAL reader"),
        "{text}"
    );
    assert!(text.contains("secondary: V3"), "{text}");
    assert_eq!(
        (
            fs::read(&live).unwrap(),
            fs::read(&wal).unwrap(),
            fs::read(&closed).unwrap()
        ),
        before
    );
}

#[test]
fn recovery_before_or_after_a_readable_backend_reports_every_row_then_exits_nonzero() {
    for failed_name in ["main", "secondary"] {
        let fixture = Fixture::new();
        let source = fixture.path("source.db");
        let _writer = live_database(&source);
        let recovery = fixture.path("needs-recovery.db");
        let wal = sidecar(&recovery, "-wal");
        fs::copy(&source, &recovery).unwrap();
        fs::copy(sidecar(&source, "-wal"), &wal).unwrap();
        let readable = fixture.path("readable.db");
        closed_database(&readable, 3);
        let readable_name = if failed_name == "main" {
            "secondary"
        } else {
            "main"
        };
        fixture.backends(&[(failed_name, &recovery), (readable_name, &readable)]);
        let before = (
            fs::read(&recovery).unwrap(),
            fs::read(&wal).unwrap(),
            fs::read(&readable).unwrap(),
        );
        for args in [vec![], vec!["--strict"]] {
            let output = fixture.check(&args);
            assert!(!output.status.success());
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(
                stderr.contains(failed_name) && stderr.contains("inspection incomplete"),
                "{stderr}"
            );
            assert!(!stderr.contains("remove the transient -shm"), "{stderr}");
            let report = json_report(&output);
            assert_eq!(report["complete"], false);
            assert_eq!(report["backends"].as_array().unwrap().len(), 2);
            let refused = backend(&report, failed_name);
            assert_eq!(refused["status"], "recovery_required");
            assert_eq!(refused["recovery_reason"], "missing_shared_memory");
            assert!(refused["current_version"].is_null());
            assert!(refused["pending"].is_null());
            assert!(refused["inspection_error"].is_string());
            assert_eq!(backend(&report, readable_name)["current_version"], 3);
        }
        let output = fixture.check(&["--human", "--strict"]);
        assert!(!output.status.success());
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(
            text.contains(&format!("{failed_name}: needs recovery")),
            "{text}"
        );
        assert!(text.contains(&format!("{readable_name}: V3")), "{text}");
        assert!(!text.contains(&format!("{failed_name}: V0")), "{text}");
        assert!(!sidecar(&recovery, "-shm").exists());
        assert_eq!(
            (
                fs::read(&recovery).unwrap(),
                fs::read(&wal).unwrap(),
                fs::read(&readable).unwrap()
            ),
            before
        );
    }
}

#[test]
fn unavailable_and_recovery_backends_are_both_named_without_hiding_a_readable_backend() {
    let fixture = Fixture::new();
    let source = fixture.path("source.db");
    let _writer = live_database(&source);
    let recovery = fixture.path("recovery.db");
    fs::copy(&source, &recovery).unwrap();
    fs::copy(sidecar(&source, "-wal"), sidecar(&recovery, "-wal")).unwrap();
    let corrupt = fixture.path("corrupt.db");
    fs::write(&corrupt, b"not SQLite; do not mutate this file").unwrap();
    let readable = fixture.path("readable.db");
    closed_database(&readable, 3);
    fixture.backends(&[
        ("main", &recovery),
        ("broken", &corrupt),
        ("secondary", &readable),
    ]);
    let corrupt_before = fs::read(&corrupt).unwrap();
    let output = fixture.check(&["--strict", "--integrity"]);
    assert!(!output.status.success());
    let report = json_report(&output);
    assert_eq!(report["backends"].as_array().unwrap().len(), 3);
    assert_eq!(backend(&report, "main")["status"], "recovery_required");
    assert_eq!(backend(&report, "broken")["status"], "unavailable");
    assert!(backend(&report, "broken")["current_version"].is_null());
    assert_eq!(backend(&report, "secondary")["current_version"], 3);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("main:") && stderr.contains("broken:"),
        "{stderr}"
    );
    assert_eq!(fs::read(&corrupt).unwrap(), corrupt_before);
    assert!(!sidecar(&recovery, "-shm").exists());
}

#[test]
fn missing_database_keeps_the_version_zero_reply_and_is_not_created() {
    let fixture = Fixture::new();
    let missing = fixture.path("missing.db");
    fixture.backends(&[("main", &missing)]);
    let output = fixture.check(&[]);
    assert!(output.status.success());
    let report = json_report(&output);
    let row = backend(&report, "main");
    assert_eq!(row["current_version"], 0);
    assert_eq!(row["pending"], report["latest_version"]);
    assert!(row["page_count"].is_null());
    assert!(row.get("status").is_none());
    assert!(row.get("inspection_error").is_none());
    assert!(report.get("complete").is_none());
    let strict = fixture.check(&["--strict"]);
    assert!(!strict.status.success());
    assert_eq!(backend(&json_report(&strict), "main")["current_version"], 0);
    assert!(!missing.exists());
}

#[test]
fn current_schema_and_noncanonical_schema_keep_their_strict_dispositions() {
    let fixture = Fixture::new();
    let path = fixture.path("canonical.db");
    fixture.backends(&[("main", &path)]);
    let migrated = fixture.command("migrate").output().unwrap();
    assert!(
        migrated.status.success(),
        "{}",
        String::from_utf8_lossy(&migrated.stderr)
    );
    let before = fs::read(&path).unwrap();
    let current = fixture.check(&["--strict", "--integrity"]);
    assert!(
        current.status.success(),
        "{}",
        String::from_utf8_lossy(&current.stderr)
    );
    let report = json_report(&current);
    assert_eq!(report["current"], true);
    let row = backend(&report, "main");
    assert_eq!(row["current_version"], report["latest_version"]);
    assert!(row["validation_error"].is_null());
    assert_eq!(row["integrity"], serde_json::json!(["ok"]));
    assert!(row.get("status").is_none());
    assert!(row.get("inspection_error").is_none());
    assert_eq!(fs::read(&path).unwrap(), before);

    let writer = Connection::open(&path).unwrap();
    writer.pragma_update(None, "journal_mode", "WAL").unwrap();
    writer.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
    writer.execute("UPDATE _schema_migrations SET name = 'not-canonical' WHERE version = (SELECT MAX(version) FROM _schema_migrations)", []).unwrap();
    let before = (
        fs::read(&path).unwrap(),
        fs::read(sidecar(&path, "-wal")).unwrap(),
    );
    let ordinary = fixture.check(&[]);
    assert!(ordinary.status.success());
    let ordinary_report = json_report(&ordinary);
    assert_eq!(ordinary_report["current"], false);
    assert!(backend(&ordinary_report, "main")["validation_error"].is_string());
    let strict = fixture.check(&["--strict"]);
    assert!(!strict.status.success());
    let stderr = String::from_utf8_lossy(&strict.stderr);
    assert!(
        stderr.contains("schema topology is not current") && stderr.contains("main:"),
        "{stderr}"
    );
    assert_eq!(
        (
            fs::read(&path).unwrap(),
            fs::read(sidecar(&path, "-wal")).unwrap()
        ),
        before
    );
}
