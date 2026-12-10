//! DB prerequisites for ADR-021 Delta 4's later Memory consumer.
//! These exercise the exact SQL assets, not a public census or cursor contract.

use rusqlite::{params, types::Value, Connection, StatementStatus, ToSql};

const INDEXES: &str = include_str!("../sql/072-memory-supersede-census-indexes.sql");
const CARRIERS: &str = include_str!("../sql/memory-supersede-census-carriers.sql");
const EDGES: &str = include_str!("../sql/memory-supersede-census-edges.sql");
const TARGETS: &str = include_str!("../sql/memory-supersede-census-targets.sql");

fn fixture() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(include_str!("../sql/notes-ddl.sql"))
        .unwrap();
    conn.execute_batch(include_str!("../sql/graph-ddl.sql"))
        .unwrap();
    conn.execute_batch(INDEXES).unwrap();
    conn
}

fn catalog(conn: &Connection) -> Vec<(String, String, i64)> {
    conn.prepare("SELECT name,sql,rootpage FROM sqlite_schema WHERE type='index' AND name LIKE 'idx_memory_census_%' ORDER BY name")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

fn drop_census_indexes(conn: &Connection) {
    for (name, _, _) in catalog(conn) {
        conn.execute_batch(&format!("DROP INDEX {name}")).unwrap();
    }
}

#[test]
fn direct_store_and_migration_index_definitions_match() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(include_str!("../sql/notes-ddl.sql"))
        .unwrap();
    conn.execute_batch(include_str!("../sql/graph-ddl.sql"))
        .unwrap();
    let definitions = |conn: &Connection| {
        catalog(conn)
            .into_iter()
            .map(|(name, sql, _)| (name, sql.split_whitespace().collect::<Vec<_>>().join(" ")))
            .collect::<Vec<_>>()
    };
    let direct = definitions(&conn);
    assert_eq!(
        direct
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>(),
        [
            "idx_memory_census_edges",
            "idx_memory_census_live",
            "idx_memory_census_targets"
        ]
    );
    drop_census_indexes(&conn);
    conn.execute_batch(INDEXES).unwrap();
    assert_eq!(definitions(&conn), direct);
    let before = catalog(&conn);
    conn.execute_batch(INDEXES).unwrap();
    assert_eq!(
        catalog(&conn),
        before,
        "replay retains the same index trees"
    );
    assert_eq!(
        crate::migrations::MIGRATIONS
            .iter()
            .find(|migration| migration.version == 72)
            .unwrap()
            .up,
        INDEXES
    );
}

fn stored_rows(conn: &Connection, sql: &str) -> Vec<Vec<Value>> {
    let mut statement = conn.prepare(sql).unwrap();
    let columns = statement.column_count();
    statement
        .query_map([], |row| {
            (0..columns).map(|column| row.get(column)).collect()
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

#[test]
fn v72_upgrade_and_replay_preserve_rows_ledgers_and_existing_indexes() {
    use crate::migrations::{latest_schema_version, run_migrations_for_test};

    for preexisting in [false, true] {
        let mut conn = Connection::open_in_memory().unwrap();
        assert_eq!(
            run_migrations_for_test(&mut conn).unwrap(),
            latest_schema_version()
        );
        assert_eq!(
            catalog(&conn).len(),
            3,
            "fresh migration installs every census index"
        );
        note(
            &conn,
            1,
            "readable",
            "memory",
            false,
            Value::Text(r#"{"supersedes":"12345678"}"#.into()),
        );
        note(&conn, 2, "hidden", "memory", true, Value::Null);
        edge(&conn, 3, "readable", "supersedes", false);
        let snapshots = [
            "SELECT * FROM notes ORDER BY id",
            "SELECT * FROM graph_edges ORDER BY id",
            "SELECT * FROM notes_seq ORDER BY seq",
            "SELECT * FROM graph_edges_seq ORDER BY seq",
        ];
        let before = snapshots.map(|sql| stored_rows(&conn, sql));
        // Reconstruct the predecessor ledger with or without an already-installed index set.
        // Later versions go too: the runner replays only a contiguous tail.
        conn.execute("DELETE FROM _schema_migrations WHERE version>=72", [])
            .unwrap();
        if !preexisting {
            drop_census_indexes(&conn);
        }
        let prior_indexes = catalog(&conn);
        let ledger_sql = "SELECT * FROM _schema_migrations WHERE version<72 ORDER BY version";
        let prior_ledger = stored_rows(&conn, ledger_sql);
        assert_eq!(
            run_migrations_for_test(&mut conn).unwrap(),
            latest_schema_version()
        );
        let name: String = conn
            .query_row(
                "SELECT name FROM _schema_migrations WHERE version=72",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(name, "memory_supersede_census_indexes");
        assert_eq!(stored_rows(&conn, ledger_sql), prior_ledger);
        assert_eq!(snapshots.map(|sql| stored_rows(&conn, sql)), before);
        let installed = catalog(&conn);
        assert_eq!(installed.len(), 3);
        if preexisting {
            assert_eq!(installed, prior_indexes);
        }
        let complete_ledger =
            stored_rows(&conn, "SELECT * FROM _schema_migrations ORDER BY version");
        assert_eq!(
            run_migrations_for_test(&mut conn).unwrap(),
            latest_schema_version()
        );
        assert_eq!(catalog(&conn), installed);
        assert_eq!(
            stored_rows(&conn, "SELECT * FROM _schema_migrations ORDER BY version"),
            complete_ledger
        );
        assert_eq!(snapshots.map(|sql| stored_rows(&conn, sql)), before);
    }
}

fn id(number: usize) -> String {
    format!("12345678-0000-0000-0000-{number:012x}")
}

#[test]
fn public_constructors_bind_the_exact_bounded_queries_and_live_carrier_recheck() {
    use crate::memory_census;
    use khive_storage::{SqlStatement, SqlValue};
    use uuid::Uuid;

    let conn = fixture();
    note(
        &conn,
        1,
        "readable",
        "memory",
        false,
        Value::Text(r#"{"supersedes":"12345678"}"#.into()),
    );
    note(&conn, 2, "readable", "memory", true, Value::Null);
    edge(&conn, 3, "readable", "supersedes", false);
    let read = |statement: SqlStatement| {
        let arguments: Vec<Value> = statement
            .params
            .into_iter()
            .map(|value| match value {
                SqlValue::Text(value) => Value::Text(value),
                SqlValue::Integer(value) => Value::Integer(value),
                _ => panic!("unexpected census parameter type"),
            })
            .collect();
        let mut query = conn.prepare(&statement.sql).unwrap();
        assert!(query.readonly());
        let columns = query.column_count();
        query
            .query_map(rusqlite::params_from_iter(arguments.iter()), |row| {
                (0..columns)
                    .map(|column| row.get::<_, Value>(column))
                    .collect::<rusqlite::Result<Vec<_>>>()
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    };
    let first = Uuid::parse_str(&id(1)).unwrap();
    assert_eq!(
        memory_census::carrier_page("readable", None, 1).sql,
        CARRIERS
    );
    assert_eq!(memory_census::edge_page("readable", None, 1).sql, EDGES);
    assert_eq!(
        memory_census::target_page("12345678", "12345679", None, 1).sql,
        TARGETS
    );
    assert_eq!(
        read(memory_census::carrier_page("readable", None, 1)).len(),
        1
    );
    assert!(read(memory_census::carrier_page("readable", Some(first), 1)).is_empty());
    assert!(read(memory_census::carrier_page("readable", None, 1001)).is_empty());
    assert_eq!(
        read(memory_census::edge_page("readable", None, 1))[0][0],
        Value::Text(id(3))
    );
    assert_eq!(
        read(memory_census::target_page(
            "12345678",
            "12345679",
            Some(first),
            1
        ))[0][0],
        Value::Text(id(2))
    );
    let current = read(memory_census::carrier(first, "readable"));
    assert_eq!(current[0][2], Value::Integer(1));
    assert_eq!(current[0][3], Value::Text("12345678".into()));
    assert!(read(memory_census::carrier(first, "other")).is_empty());
    assert!(read(memory_census::carrier(
        Uuid::parse_str(&id(2)).unwrap(),
        "readable"
    ))
    .is_empty());
}

fn note(
    conn: &Connection,
    number: usize,
    namespace: &str,
    kind: &str,
    deleted: bool,
    value: Value,
) {
    conn.execute(
        "INSERT INTO notes(id,namespace,kind,properties,created_at,updated_at,deleted_at)
         VALUES(?1,?2,?3,?4,0,0,?5)",
        params![id(number), namespace, kind, value, deleted.then_some(1)],
    )
    .unwrap();
}

fn edge(conn: &Connection, number: usize, namespace: &str, relation: &str, deleted: bool) {
    // Distinct endpoint pairs keep each synthetic edge unique in its namespace.
    conn.execute(
        "INSERT INTO graph_edges(id,namespace,source_id,target_id,relation,created_at,updated_at,deleted_at)
         VALUES(?1,?2,?3,?4,?5,0,0,?6)",
        params![
            id(number),
            namespace,
            id(number * 2),
            id(number * 2 + 1),
            relation,
            deleted.then_some(1)
        ],
    )
    .unwrap();
}

#[derive(Debug)]
struct Page {
    rows: Vec<Vec<Value>>,
    spent: usize,
    // Internal scheduling boundary, never an outward cursor containing hidden target IDs.
    resume_after: Option<String>,
    vm_steps: i32,
}

fn page(conn: &Connection, sql: &str, args: &[&dyn ToSql], budget: usize) -> Page {
    let before = conn.total_changes();
    let mut statement = conn.prepare(sql).unwrap();
    assert!(statement.readonly());
    let columns = statement.column_count();
    let rows = statement
        .query_map(args, |row| {
            (0..columns).map(|column| row.get(column)).collect()
        })
        .unwrap()
        .collect::<rusqlite::Result<Vec<Vec<Value>>>>()
        .unwrap();
    assert!(rows.len() <= budget);
    assert_eq!(conn.total_changes(), before);
    let spent = rows.len();
    let resume_after = if spent > 0 && spent == budget {
        let Value::Text(last) = &rows.last().unwrap()[0] else {
            panic!("page ID must be text")
        };
        Some(last.clone())
    } else {
        None
    };
    Page {
        rows,
        spent,
        resume_after,
        vm_steps: statement.get_status(StatementStatus::VmStep),
    }
}

fn ids(page: &Page) -> Vec<&str> {
    page.rows
        .iter()
        .map(|row| match &row[0] {
            Value::Text(id) => id.as_str(),
            _ => panic!("page ID must be text"),
        })
        .collect()
}

#[test]
fn carrier_page_counts_nonfindings_and_keeps_the_exact_property() {
    let conn = fixture();
    for (number, value) in [
        Value::Null,
        Value::Text("{}".into()),
        Value::Text(r#""not-an-object""#.into()),
        Value::Text(r#"{"supersedes":7}"#.into()),
        Value::Text(r#"{"supersedes":"12345678"}"#.into()),
    ]
    .into_iter()
    .enumerate()
    {
        note(&conn, number, "readable", "memory", false, value);
    }
    note(&conn, 5, "readable", "memory", true, Value::Null);
    note(&conn, 6, "hidden", "memory", false, Value::Null);
    note(&conn, 7, "readable", "observation", false, Value::Null);
    conn.execute_batch("PRAGMA query_only=ON").unwrap();
    let first = page(&conn, CARRIERS, &[&"readable", &"", &4], 4);
    assert_eq!(first.spent, 4);
    assert!(first.rows.iter().all(|row| row[3] == Value::Null));
    assert_eq!(first.resume_after.as_deref(), Some(id(3).as_str()));
    let second = page(&conn, CARRIERS, &[&"readable", &id(3), &4], 4);
    assert_eq!(ids(&second), [id(4).as_str()]);
    assert_eq!(second.rows[0][3], Value::Text("12345678".into()));
    assert_eq!(second.rows[0][2], Value::Integer(1));
    assert_eq!(second.spent, 1);
    assert!(second.resume_after.is_none());
}

#[test]
fn edge_page_counts_every_scoped_live_candidate_before_endpoint_filtering() {
    let conn = fixture();
    edge(&conn, 1, "readable", "supersedes", false);
    edge(&conn, 2, "readable", "supersedes", false);
    edge(&conn, 3, "readable", "supersedes", true);
    edge(&conn, 4, "readable", "annotates", false);
    edge(&conn, 5, "hidden", "supersedes", false);
    conn.execute_batch("PRAGMA query_only=ON").unwrap();
    let first = page(&conn, EDGES, &[&"readable", &"", &1], 1);
    assert_eq!(ids(&first), [id(1).as_str()]);
    assert_eq!(first.spent, 1);
    // Endpoints are absent; this still consumes a candidate slot and continues.
    assert_eq!(first.rows[0][2], Value::Text(id(2)));
    assert_eq!(first.rows[0][3], Value::Text(id(3)));
    let second = page(&conn, EDGES, &[&"readable", &id(1), &2], 2);
    assert_eq!(ids(&second), [id(2).as_str()]);
    assert_eq!(second.spent, 1);
    assert!(second.resume_after.is_none());
}

#[test]
fn prefix_pages_include_tombstones_and_resume_inside_one_carrier() {
    let conn = fixture();
    note(
        &conn,
        0,
        "readable",
        "memory",
        false,
        Value::Text(r#"{"supersedes":"12345678"}"#.into()),
    );
    for number in 1..=2001 {
        let namespace = ["local", "owned", "hidden"][number % 3];
        note(
            &conn,
            number,
            namespace,
            "memory",
            number % 2 == 0,
            Value::Null,
        );
    }
    note(&conn, 2002, "readable", "observation", false, Value::Null);
    conn.execute_batch("PRAGMA query_only=ON").unwrap();
    let carrier = page(&conn, CARRIERS, &[&"readable", &"", &1], 1);
    assert_eq!(carrier.spent, 1);
    let mut target_after = String::new();
    let mut found = Vec::new();
    let mut budget = 1000 - carrier.spent;
    let mut pages = 0;
    loop {
        let targets = page(
            &conn,
            TARGETS,
            &[&"12345678", &"12345679", &target_after, &(budget as i64)],
            budget,
        );
        assert!(targets.spent <= budget);
        found.extend(targets.rows.iter().cloned());
        pages += 1;
        let Some(next) = targets.resume_after else {
            break;
        };
        target_after = next;
        budget = 1000;
    }
    assert_eq!(pages, 3);
    assert_eq!(found.len(), 2002);
    for (number, row) in found.iter().enumerate() {
        assert_eq!(row[0], Value::Text(id(number)));
    }
    assert!(found
        .iter()
        .any(|row| row[1] == Value::Text("hidden".into())));
    assert!(found
        .iter()
        .any(|row| row[1] == Value::Text("owned".into())));
    assert!(found
        .iter()
        .any(|row| row[1] == Value::Text("local".into())));
    assert!(found.iter().any(|row| row[2] == Value::Integer(1)));
    // The internal page intentionally applies no owned/local/readability policy.
}

#[test]
fn prefix_bounds_and_target_continuation_do_not_include_other_ids() {
    let conn = fixture();
    for number in 1..=3 {
        note(&conn, number, "hidden", "memory", false, Value::Null);
    }
    for outside in [
        "12345677-ffff-ffff-ffff-ffffffffffff",
        "12345679-0000-0000-0000-000000000000",
    ] {
        conn.execute("INSERT INTO notes(id,namespace,kind,created_at,updated_at) VALUES(?1,'hidden','memory',0,0)", [outside]).unwrap();
    }
    let first = page(
        &conn,
        TARGETS,
        &[&"12345678", &"12345679", &"", &1000],
        1000,
    );
    assert_eq!(
        ids(&first),
        [id(1), id(2), id(3)]
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
    );
    let continued = page(
        &conn,
        TARGETS,
        &[&"12345678", &"12345679", &id(2), &1000],
        1000,
    );
    assert_eq!(ids(&continued), [id(3).as_str()]);
    let invalid = page(
        &conn,
        TARGETS,
        &[&"12345678", &"12345679", &"12345677", &1000],
        1000,
    );
    assert_eq!(invalid.spent, 0);
}

#[test]
fn exact_full_page_returns_a_conservative_boundary_without_reading_a_probe() {
    let conn = fixture();
    for number in 0..1000 {
        note(&conn, number, "readable", "memory", false, Value::Null);
    }
    let first = page(&conn, CARRIERS, &[&"readable", &"", &1000], 1000);
    assert_eq!(first.spent, 1000);
    assert!(first.rows.iter().all(|row| row[3] == Value::Null));
    let after = first.resume_after.unwrap();
    assert_eq!(after, id(999));
    let end = page(&conn, CARRIERS, &[&"readable", &after, &1000], 1000);
    assert_eq!(end.spent, 0);
    assert!(end.resume_after.is_none());
}

#[test]
fn sql_budget_guard_never_turns_bad_input_into_unbounded_limit() {
    let conn = fixture();
    note(&conn, 1, "readable", "memory", false, Value::Null);
    edge(&conn, 1, "readable", "supersedes", false);
    for limit in [
        Value::Integer(-1),
        Value::Integer(1001),
        Value::Integer(0),
        Value::Real(1.5),
        Value::Text("1000".into()),
        Value::Null,
    ] {
        for sql in [CARRIERS, EDGES] {
            assert_eq!(page(&conn, sql, &[&"readable", &"", &limit], 0).spent, 0);
        }
        assert_eq!(
            page(&conn, TARGETS, &[&"12345678", &"12345679", &"", &limit], 0).spent,
            0
        );
    }
    assert_eq!(page(&conn, CARRIERS, &[&"readable", &"", &1], 1).spent, 1);
}

fn assert_plan(conn: &Connection, sql: &str, args: &[&dyn ToSql], expected: &str) {
    let mut statement = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
    let details = statement
        .query_map(args, |row| row.get::<_, String>(3))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap()
        .join("\n");
    assert!(details.contains(expected), "{details}");
    assert!(details.contains("SEARCH"), "{details}");
    assert!(!details.contains("TEMP B-TREE"), "{details}");
    assert!(!details.contains("SCAN "), "{details}");
}

#[test]
fn planner_uses_ordered_indexes_and_missing_index_fails_closed() {
    let conn = fixture();
    assert_plan(
        &conn,
        CARRIERS,
        &[&"readable", &"", &1],
        "idx_memory_census_live",
    );
    assert_plan(
        &conn,
        EDGES,
        &[&"readable", &"", &1],
        "idx_memory_census_edges",
    );
    assert_plan(
        &conn,
        TARGETS,
        &[&"12345678", &"12345679", &"", &1],
        "idx_memory_census_targets",
    );
    assert_plan(
        &conn,
        TARGETS,
        &[&"12345678", &"12345679", &id(100), &1],
        "idx_memory_census_targets",
    );
    for (name, sql, arguments) in [
        (
            "idx_memory_census_live",
            CARRIERS,
            vec![
                Value::Text("readable".into()),
                Value::Text(String::new()),
                Value::Integer(1),
            ],
        ),
        (
            "idx_memory_census_edges",
            EDGES,
            vec![
                Value::Text("readable".into()),
                Value::Text(String::new()),
                Value::Integer(1),
            ],
        ),
        (
            "idx_memory_census_targets",
            TARGETS,
            vec![
                Value::Text("12345678".into()),
                Value::Text("12345679".into()),
                Value::Text(String::new()),
                Value::Integer(1),
            ],
        ),
    ] {
        let conn = fixture();
        note(&conn, 1, "readable", "memory", false, Value::Null);
        edge(&conn, 1, "readable", "supersedes", false);
        let read = || {
            conn.query_row(sql, rusqlite::params_from_iter(arguments.iter()), |row| {
                row.get::<_, String>(0)
            })
        };
        assert_eq!(read().unwrap(), id(1));
        conn.execute_batch(&format!("DROP INDEX {name}")).unwrap();
        let error = read().unwrap_err();
        assert!(
            matches!(&error, rusqlite::Error::SqliteFailure(_, Some(message)) if message == &format!("no such index: {name}")),
            "must refuse the missing index, not silently scan or fail for another reason: {error}"
        );
        conn.execute_batch(INDEXES).unwrap();
        assert_eq!(read().unwrap(), id(1));
    }
}

#[test]
fn irrelevant_population_does_not_grow_one_page_vm_work() {
    let conn = fixture();
    note(&conn, 100_000, "readable", "memory", false, Value::Null);
    edge(&conn, 100_000, "readable", "supersedes", false);
    let measure = || {
        [
            page(&conn, CARRIERS, &[&"readable", &"", &1], 1).vm_steps,
            page(&conn, EDGES, &[&"readable", &"", &1], 1).vm_steps,
            page(
                &conn,
                TARGETS,
                &[&"12345678", &"12345679", &id(99_999), &1],
                1,
            )
            .vm_steps,
        ]
    };
    let small = measure();
    conn.execute_batch("BEGIN").unwrap();
    for number in 0..10_000 {
        note(&conn, number, "readable", "observation", false, Value::Null);
        note(
            &conn,
            10_000 + number,
            "readable",
            "memory",
            true,
            Value::Null,
        );
        note(
            &conn,
            20_000 + number,
            "hidden",
            "memory",
            false,
            Value::Null,
        );
        edge(&conn, number, "readable", "annotates", false);
        edge(&conn, 10_000 + number, "readable", "supersedes", true);
        edge(&conn, 20_000 + number, "hidden", "supersedes", false);
    }
    conn.execute_batch("COMMIT").unwrap();
    let large = measure();
    for (small, large) in small.into_iter().zip(large) {
        assert!(small > 0 && large > 0);
        assert!(
            large <= small * 2 + 64,
            "one page grew from {small} to {large} VM steps"
        );
    }
}
