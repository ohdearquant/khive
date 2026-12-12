//! Live Postgres schema validation, idempotency, shape-parity, and constraint-parity
//! tests for the `memory` pack.
//!
//! Reads the database URL from `KHIVE_TEST_POSTGRES_URL`. Without it, live tests return
//! immediately unless `KHIVE_TEST_POSTGRES_REQUIRED=1` is set, which fails the test so
//! a skipped run cannot pass.

#![cfg(feature = "postgres")]

use std::collections::BTreeSet;

use khive_db::StorageBackend;
use khive_db_postgres::{OpenMode, PostgresStore, PACK_LEDGER_TABLE};
use khive_pack_memory::MemoryPack;
use khive_storage::types::{SqlStatement, SqlValue};
use khive_storage::{validate_pack_postgres_migrations, PostgresUrl};
use khive_types::{Pack, PackSchemaPlan};
use uuid::Uuid;

/// Explicit list of SQLite virtual/shadow tables declared by this pack's schema plan
/// that have no Postgres migration counterpart (text and vector search are served by
/// the store's own search surface on Postgres). `MemoryPack::SCHEMA_PLAN` declares
/// none; core FTS5 and vector tables belong to `khive-db`.
const VIRTUAL_TABLES_WITHOUT_POSTGRES_COUNTERPART: &[&str] = &[];

#[derive(Debug, Clone, PartialEq, Eq)]
struct ColumnShape {
    name: String,
    not_null: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TableShape {
    columns: Vec<ColumnShape>,
    primary_key: Vec<String>,
}

fn memory_plan() -> PackSchemaPlan {
    MemoryPack::SCHEMA_PLAN.expect("memory pack declares a schema plan")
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
    format!("khive_mem_{label}_{}", &suffix[..12])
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
        .expect("drop test schema");
    transaction.commit().await.expect("commit schema drop");
}

async fn open_sqlite_with_memory_plan() -> (StorageBackend, BTreeSet<String>) {
    let plan = memory_plan();
    let backend = StorageBackend::memory().expect("open in-memory SQLite backend");
    let before = sqlite_user_tables(&backend).await;
    backend
        .apply_pack_schema(
            plan.statements,
            MemoryPack::SCHEMA_COLUMN_ADDITIONS,
            MemoryPack::SCHEMA_TABLE_REPLACEMENTS,
        )
        .expect("apply memory SQLite schema plan");
    let after = sqlite_user_tables(&backend).await;
    let pack_tables = after
        .difference(&before)
        .filter(|name| !VIRTUAL_TABLES_WITHOUT_POSTGRES_COUNTERPART.contains(&name.as_str()))
        .cloned()
        .collect();
    (backend, pack_tables)
}

async fn sqlite_user_tables(backend: &StorageBackend) -> BTreeSet<String> {
    let mut reader = backend.sql().reader().await.expect("sqlite reader");
    let rows = reader
        .query_all(SqlStatement {
            sql: "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name".into(),
            params: vec![],
            label: None,
        })
        .await
        .expect("list sqlite tables");
    rows.into_iter()
        .map(|row| match row.get("name") {
            Some(SqlValue::Text(name)) => name.clone(),
            other => panic!("expected table name text, got {other:?}"),
        })
        .collect()
}

async fn sqlite_table_shape(backend: &StorageBackend, table: &str) -> TableShape {
    let mut reader = backend.sql().reader().await.expect("sqlite reader");
    let rows = reader
        .query_all(SqlStatement {
            sql: format!(
                "SELECT name, type, \"notnull\", pk FROM pragma_table_info('{table}') ORDER BY cid"
            ),
            params: vec![],
            label: None,
        })
        .await
        .expect("read pragma_table_info");

    let mut raw_cols = Vec::with_capacity(rows.len());
    let mut pk_pairs: Vec<(i64, String)> = Vec::new();
    for row in rows {
        let name = match row.get("name") {
            Some(SqlValue::Text(value)) => value.clone(),
            other => panic!("expected column name text, got {other:?}"),
        };
        let col_type = match row.get("type") {
            Some(SqlValue::Text(value)) => value.clone(),
            other => panic!("expected column type text, got {other:?}"),
        };
        let notnull = match row.get("notnull") {
            Some(SqlValue::Integer(value)) => *value != 0,
            other => panic!("expected integer notnull flag, got {other:?}"),
        };
        let pk = match row.get("pk") {
            Some(SqlValue::Integer(value)) => *value,
            other => panic!("expected integer pk ordinal, got {other:?}"),
        };
        if pk > 0 {
            pk_pairs.push((pk, name.clone()));
        }
        raw_cols.push((name, col_type, notnull, pk));
    }
    pk_pairs.sort_by_key(|(ordinal, _)| *ordinal);
    let pk_count = pk_pairs.len();

    let columns = raw_cols
        .into_iter()
        .map(|(name, col_type, notnull, pk)| {
            // In SQLite, a single-column `INTEGER PRIMARY KEY` is a rowid alias that cannot
            // store NULL even though `pragma_table_info` reports `notnull = 0` unless
            // `NOT NULL` was written explicitly. Postgres marks every PRIMARY KEY column
            // `is_nullable = 'NO'`.
            let is_rowid_alias =
                pk == 1 && pk_count == 1 && col_type.eq_ignore_ascii_case("INTEGER");
            ColumnShape {
                name,
                not_null: notnull || is_rowid_alias,
            }
        })
        .collect();
    let primary_key = pk_pairs.into_iter().map(|(_, name)| name).collect();
    TableShape {
        columns,
        primary_key,
    }
}

async fn postgres_schema_tables(store: &mut PostgresStore) -> BTreeSet<String> {
    let schema = store.schema().to_owned();
    let transaction = store.read_transaction().await.expect("pg read transaction");
    let rows = transaction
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
    transaction.commit().await.expect("commit table list");
    rows.into_iter()
        .map(|row| row.get::<_, String>(0))
        .collect()
}

async fn postgres_table_shape(store: &mut PostgresStore, table: &str) -> TableShape {
    let schema = store.schema().to_owned();
    let transaction = store.read_transaction().await.expect("pg read transaction");
    let column_rows = transaction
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
        .expect("read information_schema.columns");
    let columns = column_rows
        .into_iter()
        .map(|row| ColumnShape {
            name: row.get::<_, String>(0),
            not_null: row.get::<_, String>(1) == "NO",
        })
        .collect();

    let pk_rows = transaction
        .query_typed(
            &format!(
                "SELECT kcu.column_name \
                 FROM information_schema.table_constraints tc \
                 JOIN information_schema.key_column_usage kcu \
                   ON tc.constraint_name = kcu.constraint_name \
                  AND tc.table_schema = kcu.table_schema \
                  AND tc.table_name = kcu.table_name \
                 WHERE tc.table_schema = '{schema}' \
                   AND tc.table_name = '{table}' \
                   AND tc.constraint_type = 'PRIMARY KEY' \
                 ORDER BY kcu.ordinal_position"
            ),
            &[],
        )
        .await
        .expect("read postgres primary key columns");
    let primary_key = pk_rows
        .into_iter()
        .map(|row| row.get::<_, String>(0))
        .collect();

    transaction.commit().await.expect("commit shape read");
    TableShape {
        columns,
        primary_key,
    }
}

async fn exec_sqlite(backend: &StorageBackend, sql: &str) -> Result<(), String> {
    let mut writer = backend
        .sql()
        .writer()
        .await
        .map_err(|error| error.to_string())?;
    writer
        .execute(SqlStatement {
            sql: sql.to_owned(),
            params: vec![],
            label: None,
        })
        .await
        .map(|_| ())
        .map_err(|error| error.to_string())
}

async fn exec_postgres(store: &mut PostgresStore, sql: &str) -> Result<(), String> {
    let transaction = store
        .write_transaction("memory_schema_parity_test")
        .await
        .map_err(|error| error.to_string())?;
    match transaction.batch_execute(sql).await {
        Ok(()) => transaction
            .commit()
            .await
            .map_err(|error| error.to_string()),
        Err(error) => Err(error.to_string()),
    }
}

#[test]
fn memory_postgres_migrations_pass_validation() {
    let plan = memory_plan();
    assert_eq!(plan.pack, "memory");
    assert!(
        !plan.postgres.is_empty(),
        "memory pack must declare its Postgres migrations"
    );
    validate_pack_postgres_migrations(plan.postgres)
        .expect("memory pack Postgres migrations must pass validation");
}

#[tokio::test]
async fn applying_memory_postgres_migrations_twice_is_idempotent() {
    let Some(url) = live_url() else { return };
    let plan = memory_plan();
    let schema = fresh_schema("idem");
    let mut store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open postgres store");

    store
        .apply_pack_migrations(plan.pack, plan.postgres)
        .await
        .expect("first apply");

    // Seed a row before the second apply to verify re-application does not disturb data.
    exec_postgres(
        &mut store,
        &format!("INSERT INTO \"{schema}\".memory_ann_epoch (id, epoch) VALUES (1, 42)"),
    )
    .await
    .expect("seed epoch row");

    store
        .apply_pack_migrations(plan.pack, plan.postgres)
        .await
        .expect("second apply on same handle is a no-op");

    let mut reopened = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("reopen postgres store");
    reopened
        .apply_pack_migrations(plan.pack, plan.postgres)
        .await
        .expect("second apply on reopened handle is a no-op");
    drop(reopened);

    let ledger = store
        .applied_pack_migrations(plan.pack)
        .await
        .expect("read pack migration ledger");
    assert_eq!(ledger.len(), plan.postgres.len());
    for (recorded, declared) in ledger.iter().zip(plan.postgres.iter()) {
        assert_eq!(recorded.pack, plan.pack);
        assert_eq!(recorded.version, declared.version);
        assert_eq!(recorded.name, declared.name);
        assert_eq!(recorded.checksum.len(), 64);
    }

    let transaction = store.read_transaction().await.expect("read transaction");
    let ledger_count: i64 = transaction
        .query_typed(
            &format!("SELECT count(*) FROM \"{schema}\".{PACK_LEDGER_TABLE} WHERE pack = 'memory'"),
            &[],
        )
        .await
        .expect("count ledger rows")[0]
        .get(0);
    let epoch_value: i64 = transaction
        .query_typed(
            &format!("SELECT epoch FROM \"{schema}\".memory_ann_epoch WHERE id = 1"),
            &[],
        )
        .await
        .expect("read seeded epoch")[0]
        .get(0);
    transaction.commit().await.expect("commit check");
    assert_eq!(ledger_count, plan.postgres.len() as i64);
    assert_eq!(epoch_value, 42);

    drop_schema(&mut store).await;
}

#[tokio::test]
async fn memory_pack_schema_matches_sqlite_shape_on_postgres() {
    let Some(url) = live_url() else { return };
    let plan = memory_plan();
    let (sqlite, sqlite_tables) = open_sqlite_with_memory_plan().await;

    let schema = fresh_schema("shape");
    let mut store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open postgres store");
    let before_pg = postgres_schema_tables(&mut store).await;
    store
        .apply_pack_migrations(plan.pack, plan.postgres)
        .await
        .expect("apply memory postgres migrations");
    let after_pg = postgres_schema_tables(&mut store).await;
    let pg_tables: BTreeSet<String> = after_pg
        .difference(&before_pg)
        .filter(|name| name.as_str() != PACK_LEDGER_TABLE)
        .cloned()
        .collect();

    assert_eq!(
        pg_tables, sqlite_tables,
        "pack-owned table set must match between Postgres and SQLite"
    );
    assert!(
        sqlite_tables.contains("memory_ann_epoch"),
        "expected memory_ann_epoch in pack-owned tables"
    );

    for table in &sqlite_tables {
        let sqlite_shape = sqlite_table_shape(&sqlite, table).await;
        let pg_shape = postgres_table_shape(&mut store, table).await;
        assert_eq!(
            pg_shape, sqlite_shape,
            "column names, NOT NULL flags, and primary key order must match for table {table}"
        );
    }

    drop_schema(&mut store).await;
}

#[tokio::test]
async fn memory_ann_epoch_singleton_id_check_constraint() {
    let Some(url) = live_url() else { return };
    let plan = memory_plan();
    let (sqlite, _) = open_sqlite_with_memory_plan().await;

    let schema = fresh_schema("chk_id");
    let mut store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open postgres store");
    store
        .apply_pack_migrations(plan.pack, plan.postgres)
        .await
        .expect("apply memory migrations");

    let accept_sqlite = "INSERT INTO memory_ann_epoch (id, epoch) VALUES (1, 0)";
    let accept_pg = format!("INSERT INTO \"{schema}\".memory_ann_epoch (id, epoch) VALUES (1, 0)");
    assert!(
        exec_sqlite(&sqlite, accept_sqlite).await.is_ok(),
        "SQLite must accept id = 1"
    );
    assert!(
        exec_postgres(&mut store, &accept_pg).await.is_ok(),
        "Postgres must accept id = 1"
    );

    let refuse_sqlite = "INSERT INTO memory_ann_epoch (id, epoch) VALUES (2, 0)";
    let refuse_pg = format!("INSERT INTO \"{schema}\".memory_ann_epoch (id, epoch) VALUES (2, 0)");
    assert!(
        exec_sqlite(&sqlite, refuse_sqlite).await.is_err(),
        "SQLite must refuse id != 1"
    );
    assert!(
        exec_postgres(&mut store, &refuse_pg).await.is_err(),
        "Postgres must refuse id != 1"
    );

    drop_schema(&mut store).await;
}

#[tokio::test]
async fn memory_ann_epoch_primary_key_uniqueness_constraint() {
    let Some(url) = live_url() else { return };
    let plan = memory_plan();
    let (sqlite, _) = open_sqlite_with_memory_plan().await;

    let schema = fresh_schema("pk_uniq");
    let mut store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open postgres store");
    store
        .apply_pack_migrations(plan.pack, plan.postgres)
        .await
        .expect("apply memory migrations");

    let first_sqlite = "INSERT INTO memory_ann_epoch (id, epoch) VALUES (1, 0)";
    let first_pg = format!("INSERT INTO \"{schema}\".memory_ann_epoch (id, epoch) VALUES (1, 0)");
    assert!(
        exec_sqlite(&sqlite, first_sqlite).await.is_ok(),
        "SQLite must accept initial singleton row"
    );
    assert!(
        exec_postgres(&mut store, &first_pg).await.is_ok(),
        "Postgres must accept initial singleton row"
    );

    let dup_sqlite = "INSERT INTO memory_ann_epoch (id, epoch) VALUES (1, 1)";
    let dup_pg = format!("INSERT INTO \"{schema}\".memory_ann_epoch (id, epoch) VALUES (1, 1)");
    assert!(
        exec_sqlite(&sqlite, dup_sqlite).await.is_err(),
        "SQLite must refuse duplicate primary key id = 1"
    );
    assert!(
        exec_postgres(&mut store, &dup_pg).await.is_err(),
        "Postgres must refuse duplicate primary key id = 1"
    );

    drop_schema(&mut store).await;
}

#[tokio::test]
async fn memory_ann_epoch_epoch_not_null_constraint() {
    let Some(url) = live_url() else { return };
    let plan = memory_plan();
    let (sqlite, _) = open_sqlite_with_memory_plan().await;

    let schema = fresh_schema("not_null");
    let mut store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open postgres store");
    store
        .apply_pack_migrations(plan.pack, plan.postgres)
        .await
        .expect("apply memory migrations");

    let refuse_sqlite = "INSERT INTO memory_ann_epoch (id, epoch) VALUES (1, NULL)";
    let refuse_pg =
        format!("INSERT INTO \"{schema}\".memory_ann_epoch (id, epoch) VALUES (1, NULL)");
    assert!(
        exec_sqlite(&sqlite, refuse_sqlite).await.is_err(),
        "SQLite must refuse NULL epoch"
    );
    assert!(
        exec_postgres(&mut store, &refuse_pg).await.is_err(),
        "Postgres must refuse NULL epoch"
    );

    let accept_sqlite = "INSERT INTO memory_ann_epoch (id) VALUES (1)";
    let accept_pg = format!("INSERT INTO \"{schema}\".memory_ann_epoch (id) VALUES (1)");
    assert!(
        exec_sqlite(&sqlite, accept_sqlite).await.is_ok(),
        "SQLite must accept omitted epoch via DEFAULT 0"
    );
    assert!(
        exec_postgres(&mut store, &accept_pg).await.is_ok(),
        "Postgres must accept omitted epoch via DEFAULT 0"
    );

    let mut reader = sqlite.sql().reader().await.expect("sqlite reader");
    let sqlite_row = reader
        .query_row(SqlStatement {
            sql: "SELECT epoch FROM memory_ann_epoch WHERE id = 1".into(),
            params: vec![],
            label: None,
        })
        .await
        .expect("read sqlite default epoch")
        .expect("row exists");
    assert!(
        matches!(sqlite_row.get("epoch"), Some(SqlValue::Integer(0))),
        "expected SQLite default epoch = 0, got {:?}",
        sqlite_row.get("epoch")
    );

    let transaction = store.read_transaction().await.expect("pg read transaction");
    let pg_epoch: i64 = transaction
        .query_typed(
            &format!("SELECT epoch FROM \"{schema}\".memory_ann_epoch WHERE id = 1"),
            &[],
        )
        .await
        .expect("read postgres default epoch")[0]
        .get(0);
    transaction.commit().await.expect("commit read");
    assert_eq!(pg_epoch, 0);

    drop_schema(&mut store).await;
}
