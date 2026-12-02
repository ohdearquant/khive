//! Grouped note counts by kind, with and without an annotation anchor.

use super::*;
use crate::pool::PoolConfig;
use rusqlite::Connection;
use std::collections::BTreeMap;

const GRAPH_DDL: &str = include_str!("../../sql/graph-ddl.sql");

fn pool(with_graph: bool) -> Arc<ConnectionPool> {
    let pool = Arc::new(
        ConnectionPool::new(PoolConfig {
            path: None,
            ..PoolConfig::default()
        })
        .unwrap(),
    );
    {
        let writer = pool.writer().unwrap();
        writer.conn().execute_batch(NOTES_DDL).unwrap();
        if with_graph {
            writer.conn().execute_batch(GRAPH_DDL).unwrap();
        }
    }
    pool
}

fn note(conn: &Connection, namespace: &str, kind: &str, status: &str, deleted: bool) -> Uuid {
    let id = Uuid::new_v4();
    conn.execute(
        "INSERT INTO notes(id, namespace, kind, status, created_at, updated_at, deleted_at) \
         VALUES (?1, ?2, ?3, ?4, 1, 1, ?5)",
        rusqlite::params![
            id.to_string(),
            namespace,
            kind,
            status,
            deleted.then_some(1i64)
        ],
    )
    .unwrap();
    id
}

fn edge(
    conn: &Connection,
    namespace: &str,
    source: Uuid,
    target: Uuid,
    relation: &str,
    deleted: bool,
) {
    conn.execute(
        "INSERT INTO graph_edges(namespace, id, source_id, target_id, relation, \
         created_at, updated_at, deleted_at) VALUES (?1, ?2, ?3, ?4, ?5, 1, 1, ?6)",
        rusqlite::params![
            namespace,
            Uuid::new_v4().to_string(),
            source.to_string(),
            target.to_string(),
            relation,
            deleted.then_some(1i64),
        ],
    )
    .unwrap();
}

/// Each kind must occur once in a report; a map built from a report with a
/// repeated kind would hide the repeat.
fn groups(report: Vec<(String, u64)>) -> BTreeMap<String, u64> {
    let len = report.len();
    let map: BTreeMap<String, u64> = report.into_iter().collect();
    assert_eq!(map.len(), len, "each observed kind occurs once");
    map
}

fn names(namespaces: &[&str]) -> Vec<String> {
    namespaces
        .iter()
        .map(|namespace| (*namespace).to_owned())
        .collect()
}

#[tokio::test]
async fn note_kind_counts_cover_status_deletion_messages_scope_and_duplicates() {
    let pool = pool(true);
    {
        let writer = pool.writer().unwrap();
        let conn = writer.conn();
        note(conn, "ns-a", "observation", "active", false);
        note(conn, "ns-a", "observation", "active", false);
        note(conn, "ns-a", "observation", "archived", false);
        note(conn, "ns-a", "observation", "active", true);
        note(conn, "ns-a", "insight", "active", false);
        note(conn, "ns-a", "Insight", "active", false);
        note(conn, "ns-a", "message", "active", false);
        note(conn, "ns-b", "decision", "active", false);
        note(conn, "ns-b", "message", "active", false);
        note(conn, "hidden", "observation", "active", false);
        note(conn, "hidden", "question", "active", false);
    }
    let store = SqlNoteStore::new(Arc::clone(&pool), false);
    // Duplicates, and more names than SQLite binds by default, count once.
    let mut scope = names(&["ns-a", "ns-b", "ns-a"]);
    scope.extend((0..1_000).map(|index| format!("empty-{index}")));
    let report = groups(
        store
            .count_notes_by_kind(&scope, None)
            .await
            .unwrap()
            .unwrap(),
    );
    assert_eq!(
        report,
        BTreeMap::from([
            ("Insight".to_owned(), 1),
            ("decision".to_owned(), 1),
            ("insight".to_owned(), 1),
            ("observation".to_owned(), 3),
        ]),
        "archived counted, deleted not, message never, hidden namespace out of scope"
    );
    let live_total = store
        .count_notes_in_namespaces(&names(&["ns-a", "ns-b"]), None)
        .await
        .unwrap();
    let messages = store
        .count_notes_in_namespaces(&names(&["ns-a", "ns-b"]), Some("message"))
        .await
        .unwrap();
    assert_eq!(messages, 2);
    assert_eq!(
        report.values().sum::<u64>(),
        live_total - messages,
        "buckets sum to the scalar live total less message notes"
    );
    assert_eq!(
        store.count_notes_by_kind(&[], None).await.unwrap(),
        Some(Vec::new())
    );
    assert_eq!(
        groups(
            store
                .count_notes_by_kind(&names(&["hidden"]), None)
                .await
                .unwrap()
                .unwrap()
        ),
        BTreeMap::from([("observation".to_owned(), 1), ("question".to_owned(), 1)])
    );
}

#[tokio::test]
async fn annotating_counts_each_live_source_once_whatever_the_edge_namespace() {
    let pool = pool(true);
    let anchor_a = Uuid::new_v4();
    let anchor_b = Uuid::new_v4();
    {
        let writer = pool.writer().unwrap();
        let conn = writer.conn();
        // Two live edges to A, in two namespaces: counted once.
        let twice = note(conn, "ns-a", "observation", "active", false);
        edge(conn, "ns-a", twice, anchor_a, "annotates", false);
        edge(conn, "elsewhere", twice, anchor_a, "annotates", false);
        // An edge in a namespace outside the scope still counts.
        let foreign_edge = note(conn, "ns-b", "insight", "active", false);
        edge(
            conn,
            "elsewhere",
            foreign_edge,
            anchor_a,
            "annotates",
            false,
        );
        let archived = note(conn, "ns-a", "observation", "archived", false);
        edge(conn, "ns-a", archived, anchor_a, "annotates", false);
        // Absent from A: annotates only B, deleted edge, deleted note,
        // message source, source out of scope, other relation.
        let b_only = note(conn, "ns-a", "observation", "active", false);
        edge(conn, "ns-a", b_only, anchor_b, "annotates", false);
        let dead_edge = note(conn, "ns-a", "decision", "active", false);
        edge(conn, "ns-a", dead_edge, anchor_a, "annotates", true);
        let dead_note = note(conn, "ns-a", "observation", "active", true);
        edge(conn, "ns-a", dead_note, anchor_a, "annotates", false);
        let message = note(conn, "ns-a", "message", "active", false);
        edge(conn, "ns-a", message, anchor_a, "annotates", false);
        let out_of_scope = note(conn, "hidden", "observation", "active", false);
        edge(conn, "hidden", out_of_scope, anchor_a, "annotates", false);
        let supports = note(conn, "ns-a", "question", "active", false);
        edge(conn, "ns-a", supports, anchor_a, "supports", false);
        // Unanchored control: the same scope has every live non-message kind.
        note(conn, "ns-b", "reference", "active", false);
    }
    let store = SqlNoteStore::new(Arc::clone(&pool), false);
    let scope = names(&["ns-a", "ns-b"]);
    assert_eq!(
        groups(
            store
                .count_notes_by_kind(&scope, Some(anchor_a))
                .await
                .unwrap()
                .unwrap()
        ),
        BTreeMap::from([("insight".to_owned(), 1), ("observation".to_owned(), 2)])
    );
    assert_eq!(
        groups(
            store
                .count_notes_by_kind(&scope, Some(anchor_b))
                .await
                .unwrap()
                .unwrap()
        ),
        BTreeMap::from([("observation".to_owned(), 1)])
    );
    assert_eq!(
        store
            .count_notes_by_kind(&scope, Some(Uuid::new_v4()))
            .await
            .unwrap(),
        Some(Vec::new()),
        "an id with no annotations has no groups at the store"
    );
    assert_eq!(
        groups(
            store
                .count_notes_by_kind(&scope, None)
                .await
                .unwrap()
                .unwrap()
        ),
        BTreeMap::from([
            ("decision".to_owned(), 1),
            ("insight".to_owned(), 1),
            ("observation".to_owned(), 3),
            ("question".to_owned(), 1),
            ("reference".to_owned(), 1),
        ])
    );
}

#[tokio::test]
async fn annotating_count_without_an_edge_table_is_unavailable_not_empty() {
    let pool = pool(false);
    {
        let writer = pool.writer().unwrap();
        note(writer.conn(), "ns-a", "observation", "active", false);
    }
    let store = SqlNoteStore::new(Arc::clone(&pool), false);
    let scope = names(&["ns-a"]);
    assert_eq!(
        store
            .count_notes_by_kind(&scope, Some(Uuid::new_v4()))
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        store.count_notes_by_kind(&scope, None).await.unwrap(),
        Some(vec![("observation".to_owned(), 1)])
    );
}

fn plan(conn: &Connection, sql: &str, anchor: Option<&str>) -> Vec<String> {
    let mut statement = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
    let scope = r#"["ns-0","ns-1"]"#;
    let read = |row: &rusqlite::Row<'_>| row.get::<_, String>(3);
    let rows = match anchor {
        Some(anchor) => statement.query_map(rusqlite::params![scope, anchor], read),
        None => statement.query_map(rusqlite::params![scope], read),
    };
    rows.unwrap().collect::<Result<_, _>>().unwrap()
}

/// Measured on a populated, analyzed store: neither statement scans a whole
/// table, and the anchored one reaches edges by an index search on target and
/// relation, so no new index is needed. The planner picks among the existing
/// edge indexes that lead to (target_id, relation); which one is its choice.
#[test]
fn note_kind_count_statements_use_existing_indexes() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(NOTES_DDL).unwrap();
    conn.execute_batch(GRAPH_DDL).unwrap();
    conn.execute_batch("BEGIN").unwrap();
    let anchor = Uuid::new_v4();
    for index in 0..4_000 {
        let namespace = format!("ns-{}", index % 40);
        let kind = ["observation", "insight", "message", "decision"][index % 4];
        let id = note(&conn, &namespace, kind, "active", false);
        let target = if index % 10 == 0 {
            anchor
        } else {
            Uuid::new_v4()
        };
        edge(&conn, &namespace, id, target, "annotates", false);
    }
    conn.execute_batch("COMMIT").unwrap();
    conn.execute_batch("ANALYZE").unwrap();
    let anchor = anchor.to_string();
    let plain = plan(&conn, kind_counts::NOTES_COUNT_BY_KIND_SQL, None);
    let anchored = plan(
        &conn,
        kind_counts::NOTES_COUNT_BY_KIND_ANNOTATING_SQL,
        Some(&anchor),
    );
    eprintln!("plain plan: {plain:?}");
    eprintln!("anchored plan: {anchored:?}");
    for (name, rows) in [("plain", &plain), ("anchored", &anchored)] {
        assert!(!rows.is_empty(), "{name}: no plan rows");
        for row in rows.iter() {
            assert!(
                !(row.starts_with("SCAN notes") || row.starts_with("SCAN graph_edges")),
                "{name}: full table scan in {rows:?}"
            );
        }
    }
    assert!(
        anchored
            .iter()
            .any(|row| row.starts_with("SEARCH graph_edges USING")
                && row.contains("target_id=?")
                && row.contains("relation=?")),
        "anchored count reaches edges by target and relation: {anchored:?}"
    );
    assert!(
        plain
            .iter()
            .any(|row| row.starts_with("SEARCH notes USING INDEX") && row.contains("namespace=?")),
        "plain count reaches notes by namespace: {plain:?}"
    );
}
