//! Opt-in V65 cost attribution on disposable synthetic stores (#6459).
//! This measures the raw DB migration entry, not Runtime/MCP boot or cold-cache I/O.
//! The historical V70 control requires 4b9b893bc. Use current_graph_index_upgrade on this tree.

use std::path::Path;
use std::time::{Duration, Instant};

use rusqlite::{params, Connection, TransactionBehavior};
use serde_json::{json, Value};

use super::{
    apply_versioned_migration, bootstrap_migration_ledger, latest_schema_version,
    migration_test_policy, read_schema_version, run_migrations_with_database_gc_owner,
    run_migrations_with_policy, validate_applied_migration_ledger, MigrationStep,
    MigrationTransactions, MigrationWritePolicy, RawMigrationTransactions, RawMigrationWriteUnit,
    SqliteError, WriteAdmission, MIGRATIONS, V65_UP,
};
use crate::stores::blob::try_acquire_database_gc_owner_for_path;

const BASELINE: u32 = 63;
const INDEX_VERSION: u32 = 65;
const PINNED_LATEST: u32 = 70;
const ENTITIES: usize = 20_000;
const MAX_EDGES: usize = 5_000_000;
const INDEX: &str = "idx_graph_edges_target_relation";

fn requested_edges() -> usize {
    let raw = std::env::var("KHIVE_GRAPH_INDEX_EDGES")
        .expect("set KHIVE_GRAPH_INDEX_EDGES to an integer in 1..=5000000");
    assert!(
        !raw.is_empty() && raw.bytes().all(|byte| byte.is_ascii_digit()),
        "KHIVE_GRAPH_INDEX_EDGES must contain only decimal digits"
    );
    let rows: usize = raw.parse().expect("edge count fits usize");
    assert!((1..=MAX_EDGES).contains(&rows));
    rows
}

fn open(path: &Path) -> Connection {
    let connection = Connection::open(path).unwrap();
    connection
        .execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;")
        .unwrap();
    let mode: String = connection
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .unwrap();
    let synchronous: i64 = connection
        .query_row("PRAGMA synchronous", [], |row| row.get(0))
        .unwrap();
    assert_eq!(mode, "wal");
    assert_eq!(synchronous, 1);
    connection
}

fn write_admission(connection: &Connection, policy: &MigrationWritePolicy) -> WriteAdmission {
    WriteAdmission::for_migration_policy(
        super::canonical_connection_database_path(connection).unwrap(),
        policy,
    )
    .unwrap()
}

fn through(connection: &mut Connection, policy: &MigrationWritePolicy, version: u32) {
    let path = super::canonical_connection_database_path(connection)
        .unwrap()
        .unwrap();
    let _owner = try_acquire_database_gc_owner_for_path(path).unwrap();
    let admission = write_admission(connection, policy);
    let mut writes = RawMigrationTransactions::new(connection, &admission);
    let current = writes
        .admitted(|conn| bootstrap_migration_ledger(conn, &admission))
        .unwrap();
    let latest = latest_schema_version();
    for migration in MIGRATIONS
        .iter()
        .filter(|migration| current < migration.version && migration.version <= version)
    {
        let result = writes
            .admitted(|conn| apply_versioned_migration(conn, migration, &admission, latest))
            .unwrap();
        assert!(matches!(result, MigrationStep::Applied));
    }
    assert_eq!(read_schema_version(connection).unwrap(), version);
    validate_applied_migration_ledger(connection, version).unwrap();
}

fn seed(connection: &mut Connection, policy: &MigrationWritePolicy, edges: usize) {
    let admission = write_admission(connection, policy);
    RawMigrationWriteUnit::new(connection, &admission)
        .unwrap()
        .run(|connection| {
            let transaction =
                connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            admission.check()?;
            let ids: Vec<_> = (0..ENTITIES)
                .map(|index| format!("00000000-0000-4000-8000-{index:012x}"))
                .collect();
            {
                let mut entities = transaction.prepare(
                    "INSERT INTO entities (id, namespace, kind, name, created_at, updated_at)
                     VALUES (?1, 'measurement', 'concept', ?2, 1, 1)",
                )?;
                for (index, id) in ids.iter().enumerate() {
                    entities.execute(params![id, format!("Synthetic {index}")])?;
                }
                let mut insert = transaction.prepare(
                    "INSERT INTO graph_edges
                     (namespace, id, source_id, target_id, relation, created_at, updated_at)
                     VALUES ('measurement', ?1, ?2, ?3, ?4, 1, 1)",
                )?;
                for index in 0..edges {
                    let source = index % ENTITIES;
                    let target = (source + 1 + index / ENTITIES) % ENTITIES;
                    let relation = ["depends_on", "relates_to", "supports"][index % 3];
                    insert.execute(params![
                        format!("10000000-0000-4000-8000-{index:012x}"),
                        &ids[source],
                        &ids[target],
                        relation
                    ])?;
                }
            }
            transaction.commit()?;
            Ok(())
        })
        .unwrap();
}

fn assert_index(connection: &Connection, present: bool) {
    let count: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM sqlite_schema WHERE type = 'index' AND name = ?1",
            [INDEX],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(count, i64::from(present));
    if present {
        let columns = connection
            .prepare("SELECT name FROM pragma_index_info(?1) ORDER BY seqno")
            .unwrap()
            .query_map([INDEX], |row| row.get::<_, String>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(columns, ["target_id", "relation"]);
        let definition: String = connection
            .query_row(
                "SELECT sql FROM sqlite_schema WHERE type = 'index' AND name = ?1",
                [INDEX],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            definition,
            "CREATE INDEX idx_graph_edges_target_relation ON graph_edges(target_id, relation)"
        );
    }
}

fn assert_data(connection: &Connection, edges: usize) {
    let counts: (i64, i64, i64) = connection
        .query_row(
            "SELECT (SELECT COUNT(*) FROM entities),
                    (SELECT COUNT(*) FROM graph_edges),
                    (SELECT COUNT(*) FROM graph_edges_seq)",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(counts, (ENTITIES as i64, edges as i64, edges as i64));
    for (index, relation) in ["depends_on", "relates_to", "supports"].iter().enumerate() {
        let count: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM graph_edges WHERE relation = ?1",
                [relation],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, (edges / 3 + usize::from(index < edges % 3)) as i64);
    }
}

fn ledger(connection: &Connection) -> Vec<(u32, String, i64)> {
    connection
        .prepare("SELECT version, name, applied_at FROM _schema_migrations ORDER BY version")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

fn micros(duration: Duration) -> u64 {
    duration.as_micros().try_into().unwrap()
}

struct TimedMigrations<'a> {
    connection: &'a mut Connection,
    admission: &'a WriteAdmission,
    steps: Vec<(u32, Duration)>,
}

impl MigrationTransactions for TimedMigrations<'_> {
    fn admitted<T>(
        &mut self,
        operation: impl FnOnce(&mut Connection) -> Result<T, SqliteError>,
    ) -> Result<T, SqliteError> {
        let started = Instant::now();
        let (result, before, after) = RawMigrationWriteUnit::new(self.connection, self.admission)?
            .run(|connection| {
                let before = read_schema_version(connection)?;
                let result = operation(connection)?;
                let after = read_schema_version(connection)?;
                Ok((result, before, after))
            })?;
        let elapsed = started.elapsed();
        if after != before {
            assert_eq!(after, before + 1);
            self.steps.push((after, elapsed));
        }
        Ok(result)
    }
}

fn measure(edges: usize) -> Value {
    let latest = latest_schema_version();
    let temp = tempfile::tempdir().unwrap();
    let baseline = temp.path().join("baseline.sqlite3");
    let policy = migration_test_policy();
    let mut connection = open(&baseline);
    through(&mut connection, &policy, BASELINE);
    seed(&mut connection, &policy, edges);
    assert_index(&connection, false);
    assert_data(&connection, edges);
    let sqlite_version: String = connection
        .query_row("SELECT sqlite_version()", [], |row| row.get(0))
        .unwrap();
    let page_size: i64 = connection
        .query_row("PRAGMA page_size", [], |row| row.get(0))
        .unwrap();
    connection.close().unwrap();
    // No open handles or WAL contents are copied. Every target is fixture-owned.
    for suffix in ["-wal", "-shm"] {
        assert!(!Path::new(&format!("{}{suffix}", baseline.display())).exists());
    }
    let statement_path = temp.path().join("statement.sqlite3");
    let upgrade_path = temp.path().join("upgrade.sqlite3");
    let baseline_bytes = std::fs::copy(&baseline, &statement_path).unwrap();
    assert_eq!(
        std::fs::copy(&baseline, &upgrade_path).unwrap(),
        baseline_bytes
    );

    let mut statement = open(&statement_path);
    through(&mut statement, &policy, INDEX_VERSION - 1);
    assert_index(&statement, false);
    let statement_ledger = ledger(&statement);
    let admission = write_admission(&statement, &policy);
    let (statement_time, commit_time) = RawMigrationWriteUnit::new(&mut statement, &admission)
        .unwrap()
        .run(|connection| {
            let transaction =
                connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            admission.check()?;
            let started = Instant::now();
            transaction.execute_batch(V65_UP)?;
            let statement_time = started.elapsed();
            let started = Instant::now();
            transaction.commit()?;
            Ok((statement_time, started.elapsed()))
        })
        .unwrap();
    assert_index(&statement, true);
    assert_eq!(
        ledger(&statement),
        statement_ledger,
        "DDL alone writes no migration receipt"
    );
    assert_data(&statement, edges);
    // Finish this independent cohort normally; IF NOT EXISTS must retain the exact index.
    assert_eq!(
        run_migrations_with_policy(&mut statement, &policy).unwrap(),
        latest
    );
    validate_applied_migration_ledger(&statement, latest).unwrap();
    assert_index(&statement, true);
    statement.close().unwrap();

    let started = Instant::now();
    let mut upgraded = open(&upgrade_path);
    let owner =
        try_acquire_database_gc_owner_for_path(upgrade_path.canonicalize().unwrap()).unwrap();
    let admission = write_admission(&upgraded, &policy);
    let mut writes = TimedMigrations {
        connection: &mut upgraded,
        admission: &admission,
        steps: Vec::new(),
    };
    assert_eq!(
        run_migrations_with_database_gc_owner(&mut writes, &owner, &admission).unwrap(),
        latest
    );
    let steps = writes.steps;
    drop(owner);
    let upgrade_time = started.elapsed();
    assert_eq!(
        steps
            .iter()
            .map(|(version, _)| *version)
            .collect::<Vec<_>>(),
        ((BASELINE + 1)..=latest).collect::<Vec<_>>()
    );
    let index_time = steps
        .iter()
        .find(|(version, _)| *version == INDEX_VERSION)
        .unwrap()
        .1;
    let rest_time = upgrade_time.checked_sub(index_time).unwrap();
    assert_index(&upgraded, true);
    assert_data(&upgraded, edges);
    validate_applied_migration_ledger(&upgraded, latest).unwrap();
    let upgraded_ledger = ledger(&upgraded);
    upgraded.close().unwrap();

    let started = Instant::now();
    let mut reopened = open(&upgrade_path);
    assert_eq!(
        run_migrations_with_policy(&mut reopened, &policy).unwrap(),
        latest
    );
    let reopen_time = started.elapsed();
    assert_index(&reopened, true);
    assert_eq!(
        ledger(&reopened),
        upgraded_ledger,
        "current reopen must not rewrite receipts"
    );
    assert_data(&reopened, edges);
    reopened.close().unwrap();

    let label = if latest == PINNED_LATEST {
        "synthetic_v63_graph_index_upgrade"
    } else {
        "synthetic_v63_graph_index_upgrade_current"
    };
    json!({
        "label": label, "entities": ENTITIES, "edges": edges,
        "baseline_version": BASELINE, "latest_version": latest, "baseline_bytes": baseline_bytes,
        "sqlite_version": sqlite_version, "platform": format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH),
        "page_size": page_size, "journal_mode": "wal", "synchronous": "normal",
        "cache_condition": "fixture copies and OS cache uncontrolled; not a cold-cache claim",
        "scope": "raw DB open plus migrations; excludes Runtime/MCP boot and fixture preparation",
        "v65_statement_us": micros(statement_time), "v65_statement_commit_us": micros(commit_time),
        "full_open_upgrade_us": micros(upgrade_time), "v65_admitted_us_in_upgrade": micros(index_time),
        "upgrade_rest_us": micros(rest_time), "already_current_reopen_us": micros(reopen_time),
        "migration_units": steps.iter().map(|(version, time)| json!({"version":version,"admitted_us":micros(*time)})).collect::<Vec<_>>(),
        "instrumentation": "two schema-version reads per admitted unit; V65 unit includes admission, DDL, ledger and commit",
        "memory_measurement": "not collected; external owner instrumentation required"
    })
}

#[test]
#[ignore = "opt-in synthetic measurement; set KHIVE_GRAPH_INDEX_EDGES=1..5000000"]
fn graph_index_migration_measurement() {
    let edges = requested_edges();
    assert_eq!(
        latest_schema_version(),
        PINNED_LATEST,
        "use the pinned V70 source revision"
    );
    for count in [0, edges] {
        println!("{}", measure(count));
    }
}

#[test]
#[ignore = "opt-in current upgrade, set KHIVE_GRAPH_INDEX_EDGES=1..5000000"]
fn current_graph_index_upgrade() {
    // V71 indexes pending work, V72 also scans edges for live supersedes
    // (absent in this fixture), and V73 indexes acknowledgement recipients.
    // Keep their costs in upgrade_rest_us and visible in migration_units.
    assert_eq!(
        latest_schema_version(),
        73,
        "review new migration costs before measuring"
    );
    for count in [0, requested_edges()] {
        println!("{}", measure(count));
    }
}
