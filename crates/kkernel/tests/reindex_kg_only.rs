#![cfg(all(
    not(feature = "pack-knowledge"),
    not(feature = "pack-memory"),
    not(feature = "pack-comm")
))]

use std::{fs, process::Command};

#[test]
fn reindex_completes_for_kg_only() {
    let scratch = tempfile::tempdir().unwrap();
    let config = scratch.path().join("khive.toml");
    let database = scratch.path().join("graph.db");
    fs::write(&config, "").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_kkernel"))
        .current_dir(scratch.path())
        .env_remove("KHIVE_PACKS")
        .env_remove("KHIVE_DB")
        .env_remove("KHIVE_NAMESPACE")
        .env("HOME", scratch.path())
        .args(["reindex", "--fts-only", "--config"])
        .arg(&config)
        .arg("--db")
        .arg(&database)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["entities_processed"], 0);
    assert_eq!(report["notes_processed"], 0);
    assert_eq!(report["errors_skipped"], 0);
}

#[test]
fn pack_data_refuses_before_database_mutation() {
    for (pack, fixture, expected_epoch) in [
        (
            "memory",
            "INSERT INTO memory_ann_epoch VALUES (1, 17)",
            Some(17),
        ),
        ("memory", "INSERT INTO notes VALUES ('memory')", None),
        ("comm", "INSERT INTO notes VALUES ('message')", None),
        (
            "knowledge",
            "INSERT INTO knowledge_atoms VALUES ('atom')",
            None,
        ),
    ] {
        let scratch = tempfile::tempdir().unwrap();
        let config = scratch.path().join("khive.toml");
        let database = scratch.path().join("guard.db");
        fs::write(&config, "").unwrap();
        let connection = rusqlite::Connection::open(&database).unwrap();
        connection
            .execute_batch(&format!(
                "CREATE TABLE notes(kind TEXT); CREATE TABLE knowledge_atoms(id TEXT); \
             CREATE TABLE memory_ann_epoch(id INTEGER PRIMARY KEY, epoch INTEGER); \
             CREATE TABLE fixture_vectors(id TEXT, embedding BLOB); \
             INSERT INTO fixture_vectors VALUES ('vector', X'01020304'); {fixture};"
            ))
            .unwrap();
        drop(connection);
        let before = fs::read(&database).unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_kkernel"))
            .current_dir(scratch.path())
            .env_remove("KHIVE_PACKS")
            .env_remove("KHIVE_DB")
            .env_remove("KHIVE_NAMESPACE")
            .env("HOME", scratch.path())
            .args(["reindex", "--fts-only", "--config"])
            .arg(&config)
            .arg("--db")
            .arg(&database)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{pack}: {stderr}");
        assert!(stderr.contains(&format!("pack-{pack}")), "{pack}: {stderr}");
        assert_eq!(
            fs::read(&database).unwrap(),
            before,
            "{pack} changed the database"
        );
        let connection = rusqlite::Connection::open(&database).unwrap();
        let epoch: Option<i64> = connection
            .query_row("SELECT MAX(epoch) FROM memory_ann_epoch", [], |row| {
                row.get(0)
            })
            .unwrap();
        let vector: Vec<u8> = connection
            .query_row("SELECT embedding FROM fixture_vectors", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(epoch, expected_epoch);
        assert_eq!(vector, [1, 2, 3, 4]);
    }
}

#[test]
fn sync_embed_refuses_pack_data_before_rebuild() {
    let scratch = tempfile::tempdir().unwrap();
    let database = scratch.path().join("guard.db");
    let config = scratch.path().join("khive.toml");
    fs::write(&config, "").unwrap();
    let connection = rusqlite::Connection::open(&database).unwrap();
    connection
        .execute_batch("CREATE TABLE notes(kind TEXT); INSERT INTO notes VALUES ('message');")
        .unwrap();
    drop(connection);
    let before = fs::read(&database).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_kkernel"))
        .current_dir(scratch.path())
        .env_remove("KHIVE_PACKS")
        .env_remove("KHIVE_DB")
        .env("HOME", scratch.path())
        .args(["sync", "--embed", "--config"])
        .arg(&config)
        .arg("--db")
        .arg(&database)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(stderr.contains("pack-comm"), "{stderr}");
    assert_eq!(fs::read(&database).unwrap(), before);
}

#[test]
fn reindex_refuses_unlinked_ann_segment_before_database_creation() {
    for (pack, key) in [
        ("memory", "global::memory_vamana::model"),
        ("knowledge", "local::vamana::model"),
    ] {
        let scratch = tempfile::tempdir().unwrap();
        let database = scratch.path().join("guard.db");
        let root = scratch.path().join("guard.db.ann");
        let encoded: String = key.bytes().map(|byte| format!("{byte:02x}")).collect();
        fs::create_dir_all(root.join(encoded)).unwrap();
        let config = scratch.path().join("khive.toml");
        fs::write(&config, "").unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_kkernel"))
            .current_dir(scratch.path())
            .env_remove("KHIVE_PACKS")
            .env_remove("KHIVE_DB")
            .env("HOME", scratch.path())
            .args(["reindex", "--fts-only", "--config"])
            .arg(&config)
            .arg("--db")
            .arg(&database)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{stderr}");
        assert!(stderr.contains(&format!("pack-{pack}")), "{stderr}");
        assert!(!database.exists(), "guard created a database");
    }
}

#[test]
fn live_wal_is_not_inspected_as_an_immutable_empty_store() {
    let scratch = tempfile::tempdir().unwrap();
    let database = scratch.path().join("guard.db");
    let config = scratch.path().join("khive.toml");
    fs::write(&config, "").unwrap();
    let connection = rusqlite::Connection::open(&database).unwrap();
    connection.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE notes(kind TEXT); INSERT INTO notes VALUES ('memory'); CREATE TABLE memory_ann_epoch(id INTEGER PRIMARY KEY, epoch INTEGER); INSERT INTO memory_ann_epoch VALUES (1,17); CREATE TABLE fixture_vectors(id TEXT, embedding BLOB); INSERT INTO fixture_vectors VALUES ('vector', X'01020304');").unwrap();
    let before = fs::read(&database).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_kkernel"))
        .current_dir(scratch.path())
        .env_remove("KHIVE_PACKS")
        .env_remove("KHIVE_DB")
        .env("HOME", scratch.path())
        .args(["reindex", "--fts-only", "--config"])
        .arg(&config)
        .arg("--db")
        .arg(&database)
        .output()
        .unwrap();
    assert!(
        !output.status.success(),
        "live WAL must not be treated as empty"
    );
    assert_eq!(fs::read(&database).unwrap(), before);
    let epoch: i64 = connection
        .query_row("SELECT epoch FROM memory_ann_epoch", [], |row| row.get(0))
        .unwrap();
    let vector: Vec<u8> = connection
        .query_row("SELECT embedding FROM fixture_vectors", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(epoch, 17);
    assert_eq!(vector, [1, 2, 3, 4]);
}

#[test]
fn existing_kg_database_with_empty_memory_epoch_can_reindex() {
    let scratch = tempfile::tempdir().unwrap();
    let database = scratch.path().join("kg.db");
    let config = scratch.path().join("khive.toml");
    let claim = scratch.path().join(".kg.db.khived.lock");
    fs::write(&config, "").unwrap();
    let run = || {
        Command::new(env!("CARGO_BIN_EXE_kkernel"))
            .current_dir(scratch.path())
            .env_remove("KHIVE_PACKS")
            .env_remove("KHIVE_DB")
            .env("HOME", scratch.path())
            .args(["reindex", "--fts-only", "--config"])
            .arg(&config)
            .arg("--db")
            .arg(&database)
            .output()
            .unwrap()
    };
    let first = run();
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    assert!(!claim.exists(), "inspection must not create a claim");
    let connection = rusqlite::Connection::open(&database).unwrap();
    connection
        .execute_batch("CREATE TABLE memory_ann_epoch(id INTEGER PRIMARY KEY, epoch INTEGER);")
        .unwrap();
    drop(connection);
    let second = run();
    assert!(
        second.status.success(),
        "{}",
        String::from_utf8_lossy(&second.stderr)
    );
    assert!(!claim.exists(), "inspection must not create a claim");
    let connection = rusqlite::Connection::open(&database).unwrap();
    let rows: i64 = connection
        .query_row("SELECT COUNT(*) FROM memory_ann_epoch", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(rows, 0);
}

#[cfg(unix)]
#[test]
fn held_daemon_store_claim_refuses_symlink_target_without_changing_claim_or_database() {
    use std::os::unix::fs::symlink;
    let scratch = tempfile::tempdir().unwrap();
    let database = scratch.path().join("kg.db");
    let alias = scratch.path().join("alias.db");
    let config = scratch.path().join("khive.toml");
    fs::write(&config, "").unwrap();
    let connection = rusqlite::Connection::open(&database).unwrap();
    connection
        .execute_batch("CREATE TABLE sentinel(value INTEGER); INSERT INTO sentinel VALUES (17);")
        .unwrap();
    drop(connection);
    let canonical = database.canonicalize().unwrap();
    let claims =
        khive_runtime::daemon::claim_stores(std::slice::from_ref(&canonical), &[]).unwrap();
    let claim = scratch.path().join(".kg.db.khived.lock");
    let claim_before = fs::read(&claim).unwrap();
    let db_before = fs::read(&database).unwrap();
    symlink(&database, &alias).unwrap();
    let run = || {
        Command::new(env!("CARGO_BIN_EXE_kkernel"))
            .current_dir(scratch.path())
            .env_remove("KHIVE_PACKS")
            .env_remove("KHIVE_DB")
            .env("HOME", scratch.path())
            .args(["reindex", "--fts-only", "--config"])
            .arg(&config)
            .args(["--db", "alias.db"])
            .output()
            .unwrap()
    };
    let blocked = run();
    let stderr = String::from_utf8_lossy(&blocked.stderr);
    assert!(
        !blocked.status.success(),
        "daemon claim must refuse reindex"
    );
    assert!(stderr.contains("stop the daemon"), "{stderr}");
    assert_eq!(fs::read(&claim).unwrap(), claim_before);
    assert_eq!(fs::read(&database).unwrap(), db_before);
    drop(claims);
    let stale_claim = run();
    let stderr = String::from_utf8_lossy(&stale_claim.stderr);
    assert!(
        !stderr.contains("stop the daemon"),
        "unheld claim must not block: {stderr}"
    );
    assert_eq!(fs::read(&claim).unwrap(), claim_before);
}

#[cfg(unix)]
#[test]
fn reindex_refuses_symlinked_daemon_claim_without_following_it() {
    use std::os::unix::fs::symlink;
    let scratch = tempfile::tempdir().unwrap();
    let database = scratch.path().join("kg.db");
    let target = scratch.path().join("claim-target");
    let config = scratch.path().join("khive.toml");
    fs::write(&config, "").unwrap();
    fs::write(&target, "do not touch").unwrap();
    let connection = rusqlite::Connection::open(&database).unwrap();
    connection
        .execute_batch("CREATE TABLE sentinel(value INTEGER); INSERT INTO sentinel VALUES (17);")
        .unwrap();
    drop(connection);
    let before = fs::read(&database).unwrap();
    symlink(&target, scratch.path().join(".kg.db.khived.lock")).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_kkernel"))
        .current_dir(scratch.path())
        .env_remove("KHIVE_PACKS")
        .env_remove("KHIVE_DB")
        .env("HOME", scratch.path())
        .args(["reindex", "--fts-only", "--config"])
        .arg(&config)
        .arg("--db")
        .arg(&database)
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("daemon store claim"));
    assert_eq!(fs::read(&database).unwrap(), before);
    assert_eq!(fs::read(&target).unwrap(), b"do not touch");
}

#[cfg(unix)]
#[test]
fn reindex_refuses_ann_at_canonical_target_of_database_alias() {
    use std::os::unix::fs::symlink;
    let scratch = tempfile::tempdir().unwrap();
    let database = scratch.path().join("kg.db");
    let alias = scratch.path().join("alias.db");
    let config = scratch.path().join("khive.toml");
    fs::write(&config, "").unwrap();
    fs::write(&database, b"existing database, not opened").unwrap();
    symlink(&database, &alias).unwrap();
    let encoded: String = "global::memory_vamana::model"
        .bytes()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    fs::create_dir_all(scratch.path().join("kg.db.ann").join(encoded)).unwrap();
    let before = fs::read(&database).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_kkernel"))
        .current_dir(scratch.path())
        .env_remove("KHIVE_PACKS")
        .env_remove("KHIVE_DB")
        .env("HOME", scratch.path())
        .args(["reindex", "--fts-only", "--config"])
        .arg(&config)
        .args(["--db", "alias.db"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("pack-memory"));
    assert_eq!(fs::read(&database).unwrap(), before);
}
