//! Postgres schema validation, idempotency, shape-parity, and constraint-parity
//! tests for the GTD pack.

#![cfg(feature = "postgres")]

use std::collections::{BTreeMap, BTreeSet};

use khive_db_postgres::{OpenMode, PostgresStore, PACK_LEDGER_TABLE};
use khive_pack_gtd::GtdPack;
use khive_runtime::pack::PackRuntime;
use khive_runtime::KhiveRuntime;
use khive_storage::{validate_pack_postgres_migrations, PostgresUrl, SqlStatement, SqlValue};
use khive_types::{Pack, PackSchemaPlan};
use uuid::Uuid;

/// SQLite virtual/shadow tables excluded from Postgres shape parity.
/// The GTD pack declares no virtual tables of its own.
const EXCLUDED_VIRTUAL_TABLES: &[&str] = &[];

#[derive(Debug, Clone, PartialEq, Eq)]
struct ColumnShape {
    name: String,
    not_null: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TableShape {
    columns: Vec<ColumnShape>,
    primary_key: Vec<String>,
    indexes: BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AuditRow {
    from_state: String,
    to_state: String,
    note: Option<String>,
    at: i64,
    namespace: Option<String>,
}

fn gtd_plan() -> PackSchemaPlan {
    <GtdPack as Pack>::SCHEMA_PLAN.expect("gtd pack declares a schema plan")
}

fn live_url() -> Option<PostgresUrl> {
    match std::env::var("KHIVE_TEST_POSTGRES_URL") {
        Ok(text) if !text.is_empty() => {
            Some(PostgresUrl::parse(&text).expect("KHIVE_TEST_POSTGRES_URL is a Postgres URL"))
        }
        _ => {
            assert!(
                std::env::var("KHIVE_TEST_POSTGRES_REQUIRED").as_deref() != Ok("1"),
                "KHIVE_TEST_POSTGRES_REQUIRED=1 is set and KHIVE_TEST_POSTGRES_URL is not"
            );
            None
        }
    }
}

fn fresh_schema(label: &str) -> String {
    let suffix = Uuid::new_v4().simple().to_string();
    format!("khive_gtd_{label}_{}", &suffix[..12])
}

async fn drop_schema(store: &mut PostgresStore) {
    let statement = format!("DROP SCHEMA IF EXISTS \"{}\" CASCADE", store.schema());
    let transaction = store
        .write_transaction("test_cleanup")
        .await
        .expect("cleanup transaction");
    transaction
        .batch_execute(&statement)
        .await
        .expect("drop schema");
    transaction.commit().await.expect("commit schema drop");
}

async fn open_gtd_postgres(url: &PostgresUrl, label: &str) -> PostgresStore {
    let schema = fresh_schema(label);
    let mut store = PostgresStore::open(url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open postgres store");
    let plan = gtd_plan();
    store
        .apply_pack_migrations(plan.pack, plan.postgres)
        .await
        .expect("apply gtd postgres migrations");
    store
}

fn open_gtd_sqlite() -> KhiveRuntime {
    let rt = KhiveRuntime::memory().expect("in-memory sqlite runtime");
    let plan = gtd_plan();
    rt.backend()
        .apply_pack_schema(
            plan.statements,
            <GtdPack as Pack>::SCHEMA_COLUMN_ADDITIONS,
            <GtdPack as Pack>::SCHEMA_TABLE_REPLACEMENTS,
        )
        .expect("apply gtd sqlite schema plan");
    rt
}

async fn sqlite_table_names(rt: &KhiveRuntime) -> BTreeSet<String> {
    let mut reader = rt.sql().reader().await.expect("sqlite reader");
    let rows = reader
        .query_all(SqlStatement {
            sql: "SELECT name FROM sqlite_master \
                  WHERE type = 'table' AND name NOT LIKE 'sqlite_%' \
                  ORDER BY name"
                .into(),
            params: vec![],
            label: None,
        })
        .await
        .expect("list sqlite tables");
    rows.into_iter()
        .map(|row| match row.get("name") {
            Some(SqlValue::Text(name)) => name.clone(),
            other => panic!("unexpected table name value: {other:?}"),
        })
        .collect()
}

async fn sqlite_table_shape(rt: &KhiveRuntime, table: &str) -> TableShape {
    let mut reader = rt.sql().reader().await.expect("sqlite reader");
    let col_rows = reader
        .query_all(SqlStatement {
            sql: format!(
                "SELECT name, \"notnull\", pk FROM pragma_table_info('{table}') ORDER BY cid"
            ),
            params: vec![],
            label: None,
        })
        .await
        .expect("pragma_table_info");
    let mut columns = Vec::with_capacity(col_rows.len());
    let mut pk_entries: Vec<(i64, String)> = Vec::new();
    for row in col_rows {
        let name = match row.get("name") {
            Some(SqlValue::Text(s)) => s.clone(),
            other => panic!("unexpected column name: {other:?}"),
        };
        let not_null = match row.get("notnull") {
            Some(SqlValue::Integer(flag)) => *flag != 0,
            other => panic!("unexpected notnull value: {other:?}"),
        };
        let pk = match row.get("pk") {
            Some(SqlValue::Integer(pos)) => *pos,
            other => panic!("unexpected pk value: {other:?}"),
        };
        if pk > 0 {
            pk_entries.push((pk, name.clone()));
        }
        columns.push(ColumnShape { name, not_null });
    }
    pk_entries.sort_by_key(|(pos, _)| *pos);
    let primary_key = pk_entries.into_iter().map(|(_, name)| name).collect();

    let idx_rows = reader
        .query_all(SqlStatement {
            sql: format!(
                "SELECT name FROM sqlite_master \
                 WHERE type = 'index' AND tbl_name = '{table}' AND sql IS NOT NULL \
                 ORDER BY name"
            ),
            params: vec![],
            label: None,
        })
        .await
        .expect("sqlite indexes");
    let indexes = idx_rows
        .into_iter()
        .map(|row| match row.get("name") {
            Some(SqlValue::Text(name)) => name.clone(),
            other => panic!("unexpected index name: {other:?}"),
        })
        .collect();

    TableShape {
        columns,
        primary_key,
        indexes,
    }
}

async fn postgres_table_names(store: &mut PostgresStore) -> BTreeSet<String> {
    let schema = store.schema().to_owned();
    let tx = store.read_transaction().await.expect("read transaction");
    let rows = tx
        .query_typed(
            &format!(
                "SELECT table_name FROM information_schema.tables \
                 WHERE table_schema = '{schema}' AND table_type = 'BASE TABLE' \
                 ORDER BY table_name"
            ),
            &[],
        )
        .await
        .expect("list postgres tables");
    let names = rows
        .into_iter()
        .map(|row| row.get::<_, String>(0))
        .collect();
    tx.commit().await.expect("commit read");
    names
}

async fn postgres_table_shape(store: &mut PostgresStore, table: &str) -> TableShape {
    let schema = store.schema().to_owned();
    let tx = store.read_transaction().await.expect("read transaction");
    let col_rows = tx
        .query_typed(
            &format!(
                "SELECT column_name, is_nullable \
                 FROM information_schema.columns \
                 WHERE table_schema = '{schema}' AND table_name = '{table}' \
                 ORDER BY ordinal_position"
            ),
            &[],
        )
        .await
        .expect("information_schema.columns");
    let columns = col_rows
        .into_iter()
        .map(|row| ColumnShape {
            name: row.get::<_, String>(0),
            not_null: row.get::<_, String>(1) == "NO",
        })
        .collect();

    let pk_rows = tx
        .query_typed(
            &format!(
                "SELECT kcu.column_name \
                 FROM information_schema.table_constraints tc \
                 JOIN information_schema.key_column_usage kcu \
                   ON tc.constraint_schema = kcu.constraint_schema \
                  AND tc.constraint_name = kcu.constraint_name \
                  AND tc.table_name = kcu.table_name \
                 WHERE tc.table_schema = '{schema}' \
                   AND tc.table_name = '{table}' \
                   AND tc.constraint_type = 'PRIMARY KEY' \
                 ORDER BY kcu.ordinal_position"
            ),
            &[],
        )
        .await
        .expect("primary key columns");
    let primary_key = pk_rows
        .into_iter()
        .map(|row| row.get::<_, String>(0))
        .collect();

    let idx_rows = tx
        .query_typed(
            &format!(
                "SELECT indexname FROM pg_indexes \
                 WHERE schemaname = '{schema}' AND tablename = '{table}' \
                 ORDER BY indexname"
            ),
            &[],
        )
        .await
        .expect("postgres indexes");
    let indexes = idx_rows
        .into_iter()
        .map(|row| row.get::<_, String>(0))
        .collect();

    tx.commit().await.expect("commit read");
    TableShape {
        columns,
        primary_key,
        indexes,
    }
}

async fn sqlite_exec(rt: &KhiveRuntime, sql: &str) -> Result<(), String> {
    let mut writer = rt.sql().writer().await.map_err(|e| e.to_string())?;
    writer
        .execute(SqlStatement {
            sql: sql.to_owned(),
            params: vec![],
            label: None,
        })
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
}

async fn postgres_exec(store: &mut PostgresStore, sql: &str) -> Result<(), String> {
    let tx = store
        .write_transaction("gtd_schema_test")
        .await
        .map_err(|e| e.to_string())?;
    match tx.batch_execute(sql).await {
        Ok(()) => tx.commit().await.map_err(|e| e.to_string()),
        Err(err) => Err(err.to_string()),
    }
}

async fn assert_accept_and_refuse_parity(label: &str, accept_values: &str, refuse_values: &str) {
    let Some(url) = live_url() else { return };
    let rt = open_gtd_sqlite();
    let mut store = open_gtd_postgres(&url, label).await;
    let schema = store.schema().to_owned();

    let sqlite_accept = format!(
        "INSERT INTO gtd_lifecycle_audit (note_id, from_state, to_state, note, at, namespace) \
         VALUES ({accept_values})"
    );
    let sqlite_refuse = format!(
        "INSERT INTO gtd_lifecycle_audit (note_id, from_state, to_state, note, at, namespace) \
         VALUES ({refuse_values})"
    );
    let pg_accept = format!(
        "INSERT INTO \"{schema}\".gtd_lifecycle_audit \
         (note_id, from_state, to_state, note, at, namespace) \
         VALUES ({accept_values})"
    );
    let pg_refuse = format!(
        "INSERT INTO \"{schema}\".gtd_lifecycle_audit \
         (note_id, from_state, to_state, note, at, namespace) \
         VALUES ({refuse_values})"
    );

    let sqlite_accept_res = sqlite_exec(&rt, &sqlite_accept).await;
    let pg_accept_res = postgres_exec(&mut store, &pg_accept).await;
    let sqlite_refuse_res = sqlite_exec(&rt, &sqlite_refuse).await;
    let pg_refuse_res = postgres_exec(&mut store, &pg_refuse).await;

    drop_schema(&mut store).await;

    assert!(
        sqlite_accept_res.is_ok(),
        "SQLite must accept valid row ({accept_values}): {sqlite_accept_res:?}"
    );
    assert!(
        pg_accept_res.is_ok(),
        "Postgres must accept valid row ({accept_values}): {pg_accept_res:?}"
    );
    assert!(
        sqlite_refuse_res.is_err(),
        "SQLite must refuse invalid row ({refuse_values})"
    );
    assert!(
        pg_refuse_res.is_err(),
        "Postgres must refuse invalid row ({refuse_values})"
    );
}

#[test]
fn gtd_postgres_migrations_pass_validation() {
    let plan = gtd_plan();
    assert!(
        !plan.postgres.is_empty(),
        "gtd pack must declare at least one Postgres migration"
    );
    validate_pack_postgres_migrations(plan.postgres)
        .expect("gtd Postgres migration list must satisfy pack validation rules");

    let rt = KhiveRuntime::memory().expect("in-memory runtime");
    let pack = GtdPack::new(rt);
    pack.schema_plan()
        .validate_postgres()
        .expect("PackRuntime schema_plan must also validate");
}

#[tokio::test]
async fn applying_gtd_postgres_migrations_twice_is_a_noop() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("idempotent");
    let plan = gtd_plan();

    let mut first = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("first open");
    first
        .apply_pack_migrations(plan.pack, plan.postgres)
        .await
        .expect("first apply");

    let mut second = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("second open");
    second
        .apply_pack_migrations(plan.pack, plan.postgres)
        .await
        .expect("second apply must be a no-op");
    drop(second);

    let applied = first
        .applied_pack_migrations(plan.pack)
        .await
        .expect("read pack ledger");

    let ledger_count: i64 = {
        let tx = first.read_transaction().await.expect("read tx");
        let rows = tx
            .query_typed(
                &format!(
                    "SELECT count(*) FROM \"{schema}\".{PACK_LEDGER_TABLE} WHERE pack = 'gtd'"
                ),
                &[],
            )
            .await
            .expect("count ledger rows");
        let count = rows[0].get(0);
        tx.commit().await.expect("commit count");
        count
    };

    drop_schema(&mut first).await;

    assert_eq!(applied.len(), plan.postgres.len());
    assert_eq!(ledger_count, plan.postgres.len() as i64);
    for (row, expected) in applied.iter().zip(plan.postgres.iter()) {
        assert_eq!(row.pack, plan.pack);
        assert_eq!(row.version, expected.version);
        assert_eq!(row.name, expected.name);
        assert_eq!(row.checksum.len(), 64);
    }
}

#[tokio::test]
async fn gtd_schema_shape_matches_sqlite() {
    let Some(url) = live_url() else { return };
    let plan = gtd_plan();

    // SQLite side: snapshot core tables, apply pack plan the way the runtime does, then diff.
    let rt = KhiveRuntime::memory().expect("in-memory sqlite runtime");
    let sqlite_core_tables = sqlite_table_names(&rt).await;
    rt.backend()
        .apply_pack_schema(
            plan.statements,
            <GtdPack as Pack>::SCHEMA_COLUMN_ADDITIONS,
            <GtdPack as Pack>::SCHEMA_TABLE_REPLACEMENTS,
        )
        .expect("apply gtd sqlite schema plan");
    let sqlite_all_tables = sqlite_table_names(&rt).await;
    let sqlite_pack_tables: BTreeSet<String> = sqlite_all_tables
        .difference(&sqlite_core_tables)
        .filter(|name| !EXCLUDED_VIRTUAL_TABLES.contains(&name.as_str()))
        .cloned()
        .collect();

    let mut sqlite_shapes = BTreeMap::new();
    for table in &sqlite_pack_tables {
        sqlite_shapes.insert(table.clone(), sqlite_table_shape(&rt, table).await);
    }

    // Postgres side: snapshot core tables, apply pack migrations, then diff.
    let schema = fresh_schema("shape");
    let mut store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open postgres store");
    let pg_core_tables = postgres_table_names(&mut store).await;
    store
        .apply_pack_migrations(plan.pack, plan.postgres)
        .await
        .expect("apply gtd postgres migrations");
    let pg_all_tables = postgres_table_names(&mut store).await;
    let pg_pack_tables: BTreeSet<String> = pg_all_tables
        .difference(&pg_core_tables)
        .filter(|name| name.as_str() != PACK_LEDGER_TABLE)
        .cloned()
        .collect();

    let mut pg_shapes = BTreeMap::new();
    for table in &pg_pack_tables {
        pg_shapes.insert(table.clone(), postgres_table_shape(&mut store, table).await);
    }

    // Inspect Postgres column data types and collations for house-convention verification.
    let pg_column_meta: Vec<(String, String, Option<String>)> = {
        let tx = store.read_transaction().await.expect("read meta");
        let rows = tx
            .query_typed(
                &format!(
                    "SELECT column_name, data_type, collation_name \
                     FROM information_schema.columns \
                     WHERE table_schema = '{schema}' AND table_name = 'gtd_lifecycle_audit' \
                     ORDER BY ordinal_position"
                ),
                &[],
            )
            .await
            .expect("read column metadata");
        let meta = rows
            .into_iter()
            .map(|row| {
                (
                    row.get::<_, String>(0),
                    row.get::<_, String>(1),
                    row.get::<_, Option<String>>(2),
                )
            })
            .collect();
        tx.commit().await.expect("commit meta");
        meta
    };

    drop_schema(&mut store).await;

    assert_eq!(
        pg_pack_tables, sqlite_pack_tables,
        "Postgres and SQLite must create the exact same set of pack tables"
    );
    assert!(
        pg_pack_tables.contains("gtd_lifecycle_audit"),
        "gtd_lifecycle_audit must be part of the pack schema"
    );
    assert_eq!(
        pg_shapes, sqlite_shapes,
        "column names, NOT NULL flags, primary keys, and indexes must match SQLite"
    );
    assert_eq!(
        pg_column_meta,
        vec![
            (
                "note_id".to_owned(),
                "text".to_owned(),
                Some("C".to_owned())
            ),
            (
                "from_state".to_owned(),
                "text".to_owned(),
                Some("C".to_owned())
            ),
            (
                "to_state".to_owned(),
                "text".to_owned(),
                Some("C".to_owned())
            ),
            ("note".to_owned(), "text".to_owned(), None),
            ("at".to_owned(), "bigint".to_owned(), None),
            (
                "namespace".to_owned(),
                "text".to_owned(),
                Some("C".to_owned())
            ),
        ]
    );
}

#[tokio::test]
async fn gtd_lifecycle_audit_not_null_note_id() {
    assert_accept_and_refuse_parity(
        "nn_note_id",
        "'00000000-0000-0000-0000-000000000001', 'inbox', 'next', 'ok', 1700000000000000, 'local'",
        "NULL, 'inbox', 'next', 'missing note_id', 1700000000000000, 'local'",
    )
    .await;
}

#[tokio::test]
async fn gtd_lifecycle_audit_not_null_from_state() {
    assert_accept_and_refuse_parity(
        "nn_from",
        "'00000000-0000-0000-0000-000000000002', 'inbox', 'next', NULL, 1700000000000001, 'local'",
        "'00000000-0000-0000-0000-000000000002', NULL, 'next', NULL, 1700000000000001, 'local'",
    )
    .await;
}

#[tokio::test]
async fn gtd_lifecycle_audit_not_null_to_state() {
    assert_accept_and_refuse_parity(
        "nn_to",
        "'00000000-0000-0000-0000-000000000003', 'next', 'done', NULL, 1700000000000002, 'local'",
        "'00000000-0000-0000-0000-000000000003', 'next', NULL, NULL, 1700000000000002, 'local'",
    )
    .await;
}

#[tokio::test]
async fn gtd_lifecycle_audit_not_null_at() {
    assert_accept_and_refuse_parity(
        "nn_at",
        "'00000000-0000-0000-0000-000000000004', 'active', 'done', 'finished', 1700000000000003, 'local'",
        "'00000000-0000-0000-0000-000000000004', 'active', 'done', 'finished', NULL, 'local'",
    )
    .await;
}

#[tokio::test]
async fn gtd_lifecycle_audit_allows_nullable_fields_duplicates_and_unreferenced_note_ids() {
    let Some(url) = live_url() else { return };
    let rt = open_gtd_sqlite();
    let mut store = open_gtd_postgres(&url, "append").await;
    let schema = store.schema().to_owned();

    // Arbitrary UUID not present in notes, NULL note and namespace, and duplicate rows must all
    // succeed identically on both SQLite and Postgres.
    let inserts = [
        "'00000000-0000-0000-0000-000000000099', 'inbox', 'next', NULL, 100, NULL",
        "'00000000-0000-0000-0000-000000000099', 'inbox', 'next', NULL, 100, NULL",
        "'00000000-0000-0000-0000-000000000099', 'next', 'done', 'completed', 200, 'local'",
    ];

    for values in inserts {
        let sqlite_sql = format!(
            "INSERT INTO gtd_lifecycle_audit (note_id, from_state, to_state, note, at, namespace) \
             VALUES ({values})"
        );
        let pg_sql = format!(
            "INSERT INTO \"{schema}\".gtd_lifecycle_audit \
             (note_id, from_state, to_state, note, at, namespace) \
             VALUES ({values})"
        );
        let sqlite_res = sqlite_exec(&rt, &sqlite_sql).await;
        let pg_res = postgres_exec(&mut store, &pg_sql).await;
        if sqlite_res.is_err() || pg_res.is_err() {
            drop_schema(&mut store).await;
            panic!("append insert failed: sqlite={sqlite_res:?}, pg={pg_res:?}");
        }
    }

    let sqlite_rows: Vec<AuditRow> = {
        let mut reader = rt.sql().reader().await.expect("sqlite reader");
        reader
            .query_all(SqlStatement {
                sql: "SELECT from_state, to_state, note, at, namespace \
                      FROM gtd_lifecycle_audit \
                      WHERE note_id = '00000000-0000-0000-0000-000000000099' \
                      ORDER BY at DESC"
                    .into(),
                params: vec![],
                label: None,
            })
            .await
            .expect("sqlite select")
            .into_iter()
            .map(|row| {
                let text = |key: &str| match row.get(key) {
                    Some(SqlValue::Text(s)) => s.clone(),
                    other => panic!("unexpected {key}: {other:?}"),
                };
                let opt_text = |key: &str| match row.get(key) {
                    Some(SqlValue::Text(s)) => Some(s.clone()),
                    Some(SqlValue::Null) | None => None,
                    other => panic!("unexpected {key}: {other:?}"),
                };
                let at = match row.get("at") {
                    Some(SqlValue::Integer(n)) => *n,
                    other => panic!("unexpected at: {other:?}"),
                };
                AuditRow {
                    from_state: text("from_state"),
                    to_state: text("to_state"),
                    note: opt_text("note"),
                    at,
                    namespace: opt_text("namespace"),
                }
            })
            .collect()
    };

    let pg_rows: Vec<AuditRow> = {
        let tx = store.read_transaction().await.expect("pg read");
        let rows = tx
            .query_typed(
                &format!(
                    "SELECT from_state, to_state, note, at, namespace \
                     FROM \"{schema}\".gtd_lifecycle_audit \
                     WHERE note_id = '00000000-0000-0000-0000-000000000099' \
                     ORDER BY at DESC"
                ),
                &[],
            )
            .await
            .expect("pg select");
        let out = rows
            .into_iter()
            .map(|row| AuditRow {
                from_state: row.get::<_, String>(0),
                to_state: row.get::<_, String>(1),
                note: row.get::<_, Option<String>>(2),
                at: row.get::<_, i64>(3),
                namespace: row.get::<_, Option<String>>(4),
            })
            .collect();
        tx.commit().await.expect("commit read");
        out
    };

    drop_schema(&mut store).await;

    assert_eq!(pg_rows.len(), 3);
    assert_eq!(pg_rows, sqlite_rows);
}
