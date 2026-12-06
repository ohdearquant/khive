use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;

use khive_runtime::RuntimeError;
use rusqlite::{functions::FunctionFlags, Connection};
use serde_json::json;

use super::{graph, open, run, snapshot, Analysis};

const SCHEMA: &str = "CREATE TABLE entities (id TEXT PRIMARY KEY, kind TEXT, entity_type TEXT, name TEXT, deleted_at INTEGER);
    CREATE TABLE graph_edges (source_id TEXT, target_id TEXT, relation TEXT, deleted_at INTEGER, target_backend TEXT);
    INSERT INTO entities VALUES ('a', 'concept', 'module', 'A', NULL);";

fn root() -> tempfile::TempDir {
    tempfile::tempdir_in(std::env::temp_dir().canonicalize().unwrap()).unwrap()
}

fn database(path: &Path) -> Connection {
    let connection = Connection::open(path).unwrap();
    connection.execute_batch(SCHEMA).unwrap();
    connection
}

#[test]
fn all_analysis_kinds_share_physical_admission_and_release_after_errors() {
    let root = root();
    let path = root.path().join("map.db");
    let other = root.path().join("other.db");
    drop(database(&path));
    drop(database(&other));
    let (connection, admission) = open(&path, &[]).unwrap();
    let kinds = [
        Analysis::Modules { top_n: 50 },
        Analysis::Projects { top_n: 50 },
        Analysis::Health { top_n: 10 },
        Analysis::Cycles {
            limit: 20,
            max_members: 100,
        },
    ];
    for kind in kinds {
        let error = run(&path, &[], kind).unwrap_err();
        assert!(
            matches!(error, RuntimeError::InvalidInput(ref text) if text.contains("analysis busy") && text.contains(path.to_str().unwrap())),
            "{error:?}"
        );
        run(&other, &[], kind).unwrap();
    }
    drop(connection);
    drop(admission);
    run(&path, &[], Analysis::Health { top_n: 10 }).unwrap();
    let writer = Connection::open(&path).unwrap();
    writer.execute_batch("DROP TABLE graph_edges").unwrap();
    assert!(run(&path, &[], Analysis::Health { top_n: 10 }).is_err());
    writer.execute_batch("CREATE TABLE graph_edges (source_id TEXT, target_id TEXT, relation TEXT, deleted_at INTEGER, target_backend TEXT)").unwrap();
    run(&path, &[], Analysis::Health { top_n: 10 }).unwrap();
}

#[test]
fn health_releases_a_coherent_snapshot_before_graph_work() {
    let root = root();
    let path = root.path().join("snapshot.db");
    let writer = database(&path);
    // Only selecting module names reaches this barrier: grouped counts have already established the snapshot.
    writer.execute_batch("ALTER TABLE entities RENAME TO stored_entities;
        CREATE VIEW entities AS SELECT id, kind, entity_type, snapshot_name(name) AS name, deleted_at FROM stored_entities;").unwrap();
    drop(writer);
    let (mut reader, admission) = open(&path, &[]).unwrap();
    let (start_tx, start_rx) = mpsc::channel();
    let (written_tx, written_rx) = mpsc::channel();
    let (commit_tx, commit_rx) = mpsc::channel();
    let written_rx = std::sync::Mutex::new(written_rx);
    let reached = Arc::new(AtomicBool::new(false));
    let reached_in_read = reached.clone();
    reader
        .create_scalar_function(
            "snapshot_name",
            1,
            FunctionFlags::SQLITE_UTF8,
            move |context| {
                if !reached_in_read.swap(true, Ordering::SeqCst) {
                    start_tx.send(()).unwrap();
                    written_rx
                        .lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(10))
                        .unwrap();
                }
                context.get::<String>(0)
            },
        )
        .unwrap();
    let writer_path = path.clone();
    let writer = std::thread::spawn(move || {
        let connection = Connection::open(writer_path).unwrap();
        connection.busy_timeout(Duration::from_secs(10)).unwrap();
        start_rx.recv_timeout(Duration::from_secs(10)).unwrap();
        connection
            .execute_batch(
                "BEGIN IMMEDIATE;
            INSERT INTO stored_entities VALUES ('b', 'concept', 'module', 'B', NULL);
            INSERT INTO graph_edges VALUES ('a', 'b', 'depends_on', NULL, NULL);
            INSERT INTO graph_edges VALUES ('b', 'a', 'depends_on', NULL, NULL);",
            )
            .unwrap();
        written_tx.send(()).unwrap();
        connection.execute_batch("COMMIT").unwrap();
        commit_tx.send(()).unwrap();
    });
    let captured = snapshot::read(&mut reader, Analysis::Health { top_n: 10 }).unwrap();
    assert!(reached.load(Ordering::SeqCst));
    assert!(
        reader.is_autocommit(),
        "snapshot transaction must finish before graph work"
    );
    commit_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    writer.join().unwrap();
    let old = graph::report(captured, Analysis::Health { top_n: 10 });
    assert_eq!(
        old,
        json!({"entities_by_kind":{"concept":1}, "edges_by_relation":{},
        "coupling_outliers":[{"entity_id":"a","name":"A","fan_in":0,"fan_out":0}],
        "dead_module_candidate_count":1,"cyclic_component_count":0})
    );
    let new = snapshot::read(&mut reader, Analysis::Health { top_n: 10 }).unwrap();
    drop(reader);
    drop(admission);
    let new = graph::report(new, Analysis::Health { top_n: 10 });
    assert_eq!(new["entities_by_kind"], json!({"concept":2}));
    assert_eq!(new["edges_by_relation"], json!({"depends_on":2}));
    assert_eq!(new["cyclic_component_count"], 1);
    assert_eq!(new["dead_module_candidate_count"], 0);
}
