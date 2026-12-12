//! Postgres schema parity and invariant tests for the `comm` pack.
//!
//! Live tests read `KHIVE_TEST_POSTGRES_URL` and skip when it is unset unless
//! `KHIVE_TEST_POSTGRES_REQUIRED=1` is set. Every live test creates its own
//! schema with a random suffix and drops it before returning.

#![cfg(feature = "postgres")]

use std::collections::{BTreeMap, BTreeSet};

use khive_db::StorageBackend;
use khive_db_postgres::{OpenMode, PostgresStore, PACK_LEDGER_TABLE};
use khive_pack_comm::CommPack;
use khive_storage::types::{SqlStatement, SqlValue};
use khive_storage::{validate_pack_postgres_migrations, PostgresUrl};
use khive_types::{Pack, PackSchemaPlan};
use uuid::Uuid;

/// Explicit list of SQLite virtual and shadow tables excluded from shape parity.
/// The comm pack defines none.
const EXCLUDED_VIRTUAL_TABLES: &[&str] = &[];

/// SQLite `TEXT PRIMARY KEY` columns that omit an explicit `NOT NULL` clause.
/// Postgres enforces `NOT NULL` on every primary key column, whereas SQLite's
/// `pragma_table_info` reports `notnull = 0` unless `NOT NULL` is written.
const SQLITE_IMPLICIT_NULLABLE_PK_COLUMNS: &[(&str, &str)] = &[
    ("comm_suppression", "id"),
    ("comm_suppression_mirror", "mirror"),
];

fn comm_schema_plan() -> PackSchemaPlan {
    <CommPack as Pack>::SCHEMA_PLAN.expect("CommPack declares a schema plan")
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
    let suffix = &Uuid::new_v4().simple().to_string()[..16];
    let schema = format!("comm_{label}_{suffix}");
    assert!(
        schema.len() <= 63,
        "schema name exceeds Postgres 63-byte identifier limit: {schema}"
    );
    schema
}

async fn drop_schema(store: &mut PostgresStore) {
    let statement = format!("DROP SCHEMA IF EXISTS \"{}\" CASCADE", store.schema());
    let transaction = store
        .write_transaction("comm_schema_test_cleanup")
        .await
        .expect("cleanup transaction");
    transaction
        .batch_execute(&statement)
        .await
        .expect("drop test schema");
    transaction.commit().await.expect("commit schema drop");
}

async fn open_comm_postgres(url: &PostgresUrl, label: &str) -> PostgresStore {
    let schema = fresh_schema(label);
    let mut store = PostgresStore::open(url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open Postgres store");
    let plan = comm_schema_plan();
    store
        .apply_pack_migrations(plan.pack, plan.postgres)
        .await
        .expect("apply comm Postgres migrations");
    store
}

fn open_comm_sqlite() -> StorageBackend {
    let backend = StorageBackend::memory().expect("open in-memory SQLite backend");
    let plan = comm_schema_plan();
    backend
        .apply_pack_schema(
            plan.statements,
            <CommPack as Pack>::SCHEMA_COLUMN_ADDITIONS,
            <CommPack as Pack>::SCHEMA_TABLE_REPLACEMENTS,
        )
        .expect("apply comm SQLite schema plan");
    backend
}

async fn sqlite_table_names(backend: &StorageBackend) -> BTreeSet<String> {
    let sql = backend.sql();
    let mut reader = sql.reader().await.expect("sqlite reader");
    let rows = reader
        .query_all(SqlStatement {
            sql: "SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name".into(),
            params: vec![],
            label: None,
        })
        .await
        .expect("query sqlite_master");
    rows.into_iter()
        .map(|row| match row.get("name") {
            Some(SqlValue::Text(name)) => name.clone(),
            other => panic!("unexpected table name value: {other:?}"),
        })
        .collect()
}

async fn postgres_table_names(store: &mut PostgresStore) -> BTreeSet<String> {
    let schema = store.schema().to_owned();
    let tx = store.read_transaction().await.expect("read tx");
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
        .expect("query information_schema.tables");
    let names = rows
        .into_iter()
        .map(|row| row.get::<_, String>(0))
        .collect();
    tx.commit().await.expect("commit read tx");
    names
}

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

async fn sqlite_table_shape(backend: &StorageBackend, table: &str) -> TableShape {
    let sql = backend.sql();
    let mut reader = sql.reader().await.expect("sqlite reader");
    let rows = reader
        .query_all(SqlStatement {
            sql: format!(
                "SELECT cid, name, \"notnull\", pk FROM pragma_table_info('{table}') ORDER BY cid"
            ),
            params: vec![],
            label: None,
        })
        .await
        .expect("query pragma_table_info");
    let mut columns = Vec::with_capacity(rows.len());
    let mut pk_entries: Vec<(i64, String)> = Vec::new();
    for row in rows {
        let name = match row.get("name") {
            Some(SqlValue::Text(value)) => value.clone(),
            other => panic!("unexpected column name: {other:?}"),
        };
        let not_null = match row.get("notnull") {
            Some(SqlValue::Integer(value)) => *value != 0,
            other => panic!("unexpected notnull value: {other:?}"),
        };
        let pk = match row.get("pk") {
            Some(SqlValue::Integer(value)) => *value,
            other => panic!("unexpected pk value: {other:?}"),
        };
        columns.push(ColumnShape {
            name: name.clone(),
            not_null,
        });
        if pk > 0 {
            pk_entries.push((pk, name));
        }
    }
    pk_entries.sort_by_key(|(ord, _)| *ord);
    let primary_key = pk_entries.into_iter().map(|(_, name)| name).collect();
    TableShape {
        columns,
        primary_key,
    }
}

async fn postgres_table_shape(store: &mut PostgresStore, table: &str) -> TableShape {
    let schema = store.schema().to_owned();
    let tx = store.read_transaction().await.expect("read tx");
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
        .expect("query information_schema.columns");
    let columns = col_rows
        .into_iter()
        .map(|row| {
            let name: String = row.get(0);
            let is_nullable: String = row.get(1);
            ColumnShape {
                name,
                not_null: is_nullable == "NO",
            }
        })
        .collect();

    let pk_rows = tx
        .query_typed(
            &format!(
                "SELECT kcu.column_name \
                 FROM information_schema.table_constraints AS tc \
                 JOIN information_schema.key_column_usage AS kcu \
                   ON tc.constraint_name = kcu.constraint_name \
                  AND tc.table_schema = kcu.table_schema \
                 WHERE tc.constraint_type = 'PRIMARY KEY' \
                   AND tc.table_schema = '{schema}' \
                   AND tc.table_name = '{table}' \
                 ORDER BY kcu.ordinal_position"
            ),
            &[],
        )
        .await
        .expect("query primary key columns");
    let primary_key = pk_rows
        .into_iter()
        .map(|row| row.get::<_, String>(0))
        .collect();
    tx.commit().await.expect("commit read tx");

    TableShape {
        columns,
        primary_key,
    }
}

async fn exec_sqlite(backend: &StorageBackend, stmt: &str) -> Result<(), String> {
    let sql = backend.sql();
    let mut writer = sql.writer().await.map_err(|e| e.to_string())?;
    writer
        .execute(SqlStatement {
            sql: stmt.replace("{schema}.", ""),
            params: vec![],
            label: None,
        })
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
}

async fn exec_postgres(store: &mut PostgresStore, stmt: &str) -> Result<(), String> {
    let qualified = format!("\"{}\".", store.schema());
    let rendered = stmt.replace("{schema}.", &qualified);
    let tx = store
        .write_transaction("comm_schema_invariant")
        .await
        .map_err(|e| e.to_string())?;
    match tx.batch_execute(&rendered).await {
        Ok(()) => tx.commit().await.map_err(|e| e.to_string()),
        Err(error) => {
            drop(tx);
            Err(error.to_string())
        }
    }
}

/// Run setup statements, then verify that every refused statement fails on both
/// SQLite and Postgres and every accepted statement succeeds on both backends.
async fn assert_invariant_parity(label: &str, setup: &[&str], refused: &[&str], accepted: &[&str]) {
    let Some(url) = live_url() else { return };

    let sqlite = open_comm_sqlite();
    let mut postgres = open_comm_postgres(&url, label).await;

    let mut failures: Vec<String> = Vec::new();

    for stmt in setup {
        if let Err(err) = exec_sqlite(&sqlite, stmt).await {
            failures.push(format!("SQLite setup failed for `{stmt}`: {err}"));
        }
        if let Err(err) = exec_postgres(&mut postgres, stmt).await {
            failures.push(format!("Postgres setup failed for `{stmt}`: {err}"));
        }
    }

    for stmt in refused {
        let sqlite_res = exec_sqlite(&sqlite, stmt).await;
        let pg_res = exec_postgres(&mut postgres, stmt).await;
        if sqlite_res.is_ok() {
            failures.push(format!("SQLite unexpectedly accepted `{stmt}`"));
        }
        if pg_res.is_ok() {
            failures.push(format!("Postgres unexpectedly accepted `{stmt}`"));
        }
    }

    for stmt in accepted {
        if let Err(err) = exec_sqlite(&sqlite, stmt).await {
            failures.push(format!("SQLite unexpectedly refused `{stmt}`: {err}"));
        }
        if let Err(err) = exec_postgres(&mut postgres, stmt).await {
            failures.push(format!("Postgres unexpectedly refused `{stmt}`: {err}"));
        }
    }

    drop_schema(&mut postgres).await;

    assert!(
        failures.is_empty(),
        "invariant `{label}` parity failures:\n{}",
        failures.join("\n")
    );
}

#[test]
fn comm_postgres_migrations_pass_validation() {
    let plan = comm_schema_plan();
    assert!(
        !plan.postgres.is_empty(),
        "CommPack must declare Postgres migrations"
    );
    validate_pack_postgres_migrations(plan.postgres)
        .expect("CommPack Postgres migrations must pass validation");
}

#[tokio::test]
async fn comm_postgres_migrations_apply_twice_is_noop_with_one_ledger_row_per_migration() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("idemp");
    let plan = comm_schema_plan();

    let mut store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open Postgres store");
    store
        .apply_pack_migrations(plan.pack, plan.postgres)
        .await
        .expect("first apply");
    store
        .apply_pack_migrations(plan.pack, plan.postgres)
        .await
        .expect("second apply must be a no-op");

    let applied = store
        .applied_pack_migrations(plan.pack)
        .await
        .expect("read applied pack migrations");
    let ledger_count: i64 = {
        let tx = store.read_transaction().await.expect("read tx");
        let rows = tx
            .query_typed(
                &format!(
                    "SELECT count(*) FROM \"{schema}\".{PACK_LEDGER_TABLE} WHERE pack = 'comm'"
                ),
                &[],
            )
            .await
            .expect("count ledger rows");
        let value = rows[0].get(0);
        tx.commit().await.expect("commit");
        value
    };

    let mut reader = PostgresStore::open(&url, &schema, OpenMode::ReadOnly)
        .await
        .expect("open read-only store");
    let ro_verify = reader.apply_pack_migrations(plan.pack, plan.postgres).await;
    drop(reader);

    drop_schema(&mut store).await;

    ro_verify.expect("read-only verification must pass");
    assert_eq!(ledger_count, plan.postgres.len() as i64);
    assert_eq!(applied.len(), plan.postgres.len());
    for (recorded, declared) in applied.iter().zip(plan.postgres.iter()) {
        assert_eq!(recorded.pack, "comm");
        assert_eq!(recorded.version, declared.version);
        assert_eq!(recorded.name, declared.name);
        assert_eq!(recorded.checksum.len(), 64);
    }
}

#[tokio::test]
async fn comm_schema_shape_matches_sqlite() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("shape");
    let plan = comm_schema_plan();

    // Apply SQLite plan through the runtime path and diff tables created by the pack.
    let sqlite = StorageBackend::memory().expect("in-memory SQLite");
    let sqlite_before = sqlite_table_names(&sqlite).await;
    sqlite
        .apply_pack_schema(
            plan.statements,
            <CommPack as Pack>::SCHEMA_COLUMN_ADDITIONS,
            <CommPack as Pack>::SCHEMA_TABLE_REPLACEMENTS,
        )
        .expect("apply comm SQLite schema plan");
    let sqlite_after = sqlite_table_names(&sqlite).await;
    let sqlite_pack_tables: BTreeSet<String> = sqlite_after
        .difference(&sqlite_before)
        .filter(|name| !EXCLUDED_VIRTUAL_TABLES.contains(&name.as_str()))
        .cloned()
        .collect();

    let mut sqlite_shapes: BTreeMap<String, TableShape> = BTreeMap::new();
    for table in &sqlite_pack_tables {
        sqlite_shapes.insert(table.clone(), sqlite_table_shape(&sqlite, table).await);
    }

    // Apply Postgres migrations and diff tables created by the pack.
    let mut store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open Postgres store");
    let pg_before = postgres_table_names(&mut store).await;
    store
        .apply_pack_migrations(plan.pack, plan.postgres)
        .await
        .expect("apply comm Postgres migrations");
    let pg_after = postgres_table_names(&mut store).await;
    let pg_pack_tables: BTreeSet<String> = pg_after
        .difference(&pg_before)
        .filter(|name| name.as_str() != PACK_LEDGER_TABLE)
        .cloned()
        .collect();

    let mut pg_shapes: BTreeMap<String, TableShape> = BTreeMap::new();
    for table in &pg_pack_tables {
        pg_shapes.insert(table.clone(), postgres_table_shape(&mut store, table).await);
    }

    let current_index_present: i64 = {
        let tx = store.read_transaction().await.expect("read tx");
        let rows = tx
            .query_typed(
                &format!(
                    "SELECT count(*) FROM pg_catalog.pg_indexes \
                     WHERE schemaname = '{schema}' \
                       AND tablename = 'comm_topic_member' \
                       AND indexname = 'comm_topic_member_current'"
                ),
                &[],
            )
            .await
            .expect("query pg_indexes");
        let count = rows[0].get(0);
        tx.commit().await.expect("commit");
        count
    };

    drop_schema(&mut store).await;

    assert_eq!(
        pg_pack_tables, sqlite_pack_tables,
        "pack tables must match between Postgres and SQLite"
    );
    assert_eq!(
        current_index_present, 1,
        "comm_topic_member_current partial unique index must exist"
    );

    for (table, sqlite_shape) in &sqlite_shapes {
        let pg_shape = &pg_shapes[table];
        let sqlite_col_names: Vec<&str> = sqlite_shape
            .columns
            .iter()
            .map(|c| c.name.as_str())
            .collect();
        let pg_col_names: Vec<&str> = pg_shape.columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(
            pg_col_names, sqlite_col_names,
            "column names and order for {table}"
        );
        assert_eq!(
            pg_shape.primary_key, sqlite_shape.primary_key,
            "primary key columns in order for {table}"
        );
        for (sqlite_col, pg_col) in sqlite_shape.columns.iter().zip(pg_shape.columns.iter()) {
            let is_implicit_nullable_pk = SQLITE_IMPLICIT_NULLABLE_PK_COLUMNS
                .contains(&(table.as_str(), sqlite_col.name.as_str()));
            if is_implicit_nullable_pk {
                assert!(
                    !sqlite_col.not_null && pg_col.not_null,
                    "expected SQLite implicit nullable PK and Postgres NOT NULL PK on {table}.{}",
                    sqlite_col.name
                );
            } else {
                assert_eq!(
                    pg_col.not_null, sqlite_col.not_null,
                    "NOT NULL flag mismatch on {table}.{}",
                    sqlite_col.name
                );
            }
        }
    }
}

// --- comm_channel_cursor invariants ---

#[tokio::test]
async fn comm_channel_cursor_primary_key_channel_kind_channel_slug() {
    assert_invariant_parity(
        "cur_pk",
        &["INSERT INTO {schema}.comm_channel_cursor \
           (channel_kind, channel_slug, source, generation, high_water, updated_at) \
           VALUES ('email', 'support', 'imap', 1, 10, 100)"],
        &["INSERT INTO {schema}.comm_channel_cursor \
           (channel_kind, channel_slug, source, generation, high_water, updated_at) \
           VALUES ('email', 'support', 'imap', 2, 20, 200)"],
        &["INSERT INTO {schema}.comm_channel_cursor \
           (channel_kind, channel_slug, source, generation, high_water, updated_at) \
           VALUES ('email', 'sales', 'imap', 1, 10, 100)"],
    )
    .await;
}

#[tokio::test]
async fn comm_channel_cursor_check_channel_kind_non_blank() {
    assert_invariant_parity(
        "cur_kind",
        &[],
        &[
            "INSERT INTO {schema}.comm_channel_cursor \
             (channel_kind, channel_slug, source, generation, high_water, updated_at) \
             VALUES ('', 'support', 'imap', 1, 10, 100)",
            "INSERT INTO {schema}.comm_channel_cursor \
             (channel_kind, channel_slug, source, generation, high_water, updated_at) \
             VALUES ('   ', 'support', 'imap', 1, 10, 100)",
        ],
        &["INSERT INTO {schema}.comm_channel_cursor \
           (channel_kind, channel_slug, source, generation, high_water, updated_at) \
           VALUES ('email', 'support', 'imap', 1, 10, 100)"],
    )
    .await;
}

#[tokio::test]
async fn comm_channel_cursor_check_channel_slug_non_blank() {
    assert_invariant_parity(
        "cur_slug",
        &[],
        &[
            "INSERT INTO {schema}.comm_channel_cursor \
             (channel_kind, channel_slug, source, generation, high_water, updated_at) \
             VALUES ('email', '', 'imap', 1, 10, 100)",
            "INSERT INTO {schema}.comm_channel_cursor \
             (channel_kind, channel_slug, source, generation, high_water, updated_at) \
             VALUES ('email', '   ', 'imap', 1, 10, 100)",
        ],
        &["INSERT INTO {schema}.comm_channel_cursor \
           (channel_kind, channel_slug, source, generation, high_water, updated_at) \
           VALUES ('email', 'support', 'imap', 1, 10, 100)"],
    )
    .await;
}

#[tokio::test]
async fn comm_channel_cursor_check_source_non_blank() {
    assert_invariant_parity(
        "cur_src",
        &[],
        &[
            "INSERT INTO {schema}.comm_channel_cursor \
             (channel_kind, channel_slug, source, generation, high_water, updated_at) \
             VALUES ('email', 'support', '', 1, 10, 100)",
            "INSERT INTO {schema}.comm_channel_cursor \
             (channel_kind, channel_slug, source, generation, high_water, updated_at) \
             VALUES ('email', 'support', '   ', 1, 10, 100)",
        ],
        &["INSERT INTO {schema}.comm_channel_cursor \
           (channel_kind, channel_slug, source, generation, high_water, updated_at) \
           VALUES ('email', 'support', 'imap', 1, 10, 100)"],
    )
    .await;
}

#[tokio::test]
async fn comm_channel_cursor_check_generation_positive() {
    assert_invariant_parity(
        "cur_gen",
        &[],
        &[
            "INSERT INTO {schema}.comm_channel_cursor \
             (channel_kind, channel_slug, source, generation, high_water, updated_at) \
             VALUES ('email', 's0', 'imap', 0, 10, 100)",
            "INSERT INTO {schema}.comm_channel_cursor \
             (channel_kind, channel_slug, source, generation, high_water, updated_at) \
             VALUES ('email', 's1', 'imap', -1, 10, 100)",
        ],
        &["INSERT INTO {schema}.comm_channel_cursor \
           (channel_kind, channel_slug, source, generation, high_water, updated_at) \
           VALUES ('email', 's2', 'imap', 1, 10, 100)"],
    )
    .await;
}

#[tokio::test]
async fn comm_channel_cursor_check_high_water_null_or_positive() {
    assert_invariant_parity(
        "cur_hw",
        &[],
        &[
            "INSERT INTO {schema}.comm_channel_cursor \
             (channel_kind, channel_slug, source, generation, high_water, updated_at) \
             VALUES ('email', 's0', 'imap', 1, 0, 100)",
            "INSERT INTO {schema}.comm_channel_cursor \
             (channel_kind, channel_slug, source, generation, high_water, updated_at) \
             VALUES ('email', 's1', 'imap', 1, -5, 100)",
        ],
        &[
            "INSERT INTO {schema}.comm_channel_cursor \
             (channel_kind, channel_slug, source, generation, high_water, updated_at) \
             VALUES ('email', 's2', 'imap', 1, NULL, 100)",
            "INSERT INTO {schema}.comm_channel_cursor \
             (channel_kind, channel_slug, source, generation, high_water, updated_at) \
             VALUES ('email', 's3', 'imap', 1, 1, 100)",
        ],
    )
    .await;
}

// --- comm_channel_topic invariants ---

#[tokio::test]
async fn comm_channel_topic_primary_key_namespace_channel_chat_slug() {
    assert_invariant_parity(
        "ct_pk",
        &["INSERT INTO {schema}.comm_channel_topic \
           (namespace, channel_kind, chat_id, topic_slug, message_thread_id, bound_by, bound_at) \
           VALUES ('local', 'telegram', -1001, 'release', 10, 'actor:a', 100)"],
        &["INSERT INTO {schema}.comm_channel_topic \
           (namespace, channel_kind, chat_id, topic_slug, message_thread_id, bound_by, bound_at) \
           VALUES ('local', 'telegram', -1001, 'release', 11, 'actor:b', 200)"],
        &["INSERT INTO {schema}.comm_channel_topic \
           (namespace, channel_kind, chat_id, topic_slug, message_thread_id, bound_by, bound_at) \
           VALUES ('local', 'telegram', -1001, 'ops', 11, 'actor:b', 200)"],
    )
    .await;
}

#[tokio::test]
async fn comm_channel_topic_unique_namespace_channel_chat_thread() {
    assert_invariant_parity(
        "ct_uniq",
        &["INSERT INTO {schema}.comm_channel_topic \
           (namespace, channel_kind, chat_id, topic_slug, message_thread_id, bound_by, bound_at) \
           VALUES ('local', 'telegram', -1001, 'release', 10, 'actor:a', 100)"],
        &["INSERT INTO {schema}.comm_channel_topic \
           (namespace, channel_kind, chat_id, topic_slug, message_thread_id, bound_by, bound_at) \
           VALUES ('local', 'telegram', -1001, 'other', 10, 'actor:b', 200)"],
        &["INSERT INTO {schema}.comm_channel_topic \
           (namespace, channel_kind, chat_id, topic_slug, message_thread_id, bound_by, bound_at) \
           VALUES ('local', 'telegram', -1001, 'other', 12, 'actor:b', 200)"],
    )
    .await;
}

#[tokio::test]
async fn comm_channel_topic_check_channel_kind_non_blank() {
    assert_invariant_parity(
        "ct_kind",
        &[],
        &[
            "INSERT INTO {schema}.comm_channel_topic \
             (namespace, channel_kind, chat_id, topic_slug, message_thread_id, bound_by, bound_at) \
             VALUES ('local', '', -1001, 'release', 10, 'actor:a', 100)",
            "INSERT INTO {schema}.comm_channel_topic \
             (namespace, channel_kind, chat_id, topic_slug, message_thread_id, bound_by, bound_at) \
             VALUES ('local', '  ', -1001, 'release', 10, 'actor:a', 100)",
        ],
        &["INSERT INTO {schema}.comm_channel_topic \
           (namespace, channel_kind, chat_id, topic_slug, message_thread_id, bound_by, bound_at) \
           VALUES ('local', 'telegram', -1001, 'release', 10, 'actor:a', 100)"],
    )
    .await;
}

#[tokio::test]
async fn comm_channel_topic_check_topic_slug_length_1_to_64() {
    let slug_64 = "a".repeat(64);
    let slug_65 = "a".repeat(65);
    let bad_empty = "INSERT INTO {schema}.comm_channel_topic \
        (namespace, channel_kind, chat_id, topic_slug, message_thread_id, bound_by, bound_at) \
        VALUES ('local', 'telegram', -1001, '', 10, 'actor:a', 100)";
    let bad_65 = format!(
        "INSERT INTO {{schema}}.comm_channel_topic \
         (namespace, channel_kind, chat_id, topic_slug, message_thread_id, bound_by, bound_at) \
         VALUES ('local', 'telegram', -1001, '{slug_65}', 11, 'actor:a', 100)"
    );
    let ok_1 = "INSERT INTO {schema}.comm_channel_topic \
        (namespace, channel_kind, chat_id, topic_slug, message_thread_id, bound_by, bound_at) \
        VALUES ('local', 'telegram', -1001, 'a', 12, 'actor:a', 100)";
    let ok_64 = format!(
        "INSERT INTO {{schema}}.comm_channel_topic \
         (namespace, channel_kind, chat_id, topic_slug, message_thread_id, bound_by, bound_at) \
         VALUES ('local', 'telegram', -1001, '{slug_64}', 13, 'actor:a', 100)"
    );
    assert_invariant_parity("ct_slug", &[], &[bad_empty, &bad_65], &[ok_1, &ok_64]).await;
}

#[tokio::test]
async fn comm_channel_topic_check_message_thread_id_positive() {
    assert_invariant_parity(
        "ct_tid",
        &[],
        &[
            "INSERT INTO {schema}.comm_channel_topic \
             (namespace, channel_kind, chat_id, topic_slug, message_thread_id, bound_by, bound_at) \
             VALUES ('local', 'telegram', -1001, 's0', 0, 'actor:a', 100)",
            "INSERT INTO {schema}.comm_channel_topic \
             (namespace, channel_kind, chat_id, topic_slug, message_thread_id, bound_by, bound_at) \
             VALUES ('local', 'telegram', -1001, 's1', -3, 'actor:a', 100)",
        ],
        &["INSERT INTO {schema}.comm_channel_topic \
           (namespace, channel_kind, chat_id, topic_slug, message_thread_id, bound_by, bound_at) \
           VALUES ('local', 'telegram', -1001, 's2', 1, 'actor:a', 100)"],
    )
    .await;
}

#[tokio::test]
async fn comm_channel_topic_check_bound_by_non_blank() {
    assert_invariant_parity(
        "ct_by",
        &[],
        &[
            "INSERT INTO {schema}.comm_channel_topic \
             (namespace, channel_kind, chat_id, topic_slug, message_thread_id, bound_by, bound_at) \
             VALUES ('local', 'telegram', -1001, 's0', 1, '', 100)",
            "INSERT INTO {schema}.comm_channel_topic \
             (namespace, channel_kind, chat_id, topic_slug, message_thread_id, bound_by, bound_at) \
             VALUES ('local', 'telegram', -1001, 's1', 2, '   ', 100)",
        ],
        &["INSERT INTO {schema}.comm_channel_topic \
           (namespace, channel_kind, chat_id, topic_slug, message_thread_id, bound_by, bound_at) \
           VALUES ('local', 'telegram', -1001, 's2', 3, 'actor:a', 100)"],
    )
    .await;
}

// --- comm_suppression invariants ---

const SUP_ID_1: &str = "00000000-0000-4000-8000-000000000001";
const SUP_ID_2: &str = "00000000-0000-4000-8000-000000000002";
const SUP_ID_3: &str = "00000000-0000-4000-8000-000000000003";
const SUP_ID_4: &str = "00000000-0000-4000-8000-000000000004";

#[tokio::test]
async fn comm_suppression_primary_key_id() {
    let setup = format!(
        "INSERT INTO {{schema}}.comm_suppression \
         (id, scope, kind, value, source, created_by, created_at, reason) \
         VALUES ('{SUP_ID_1}', 'outbound', 'address', 'a@example.com', 'operator', 'admin', 1, 'r')"
    );
    let refused = format!(
        "INSERT INTO {{schema}}.comm_suppression \
         (id, scope, kind, value, source, created_by, created_at, reason) \
         VALUES ('{SUP_ID_1}', 'inbound', 'domain', 'example.com', 'one_click', 'admin', 2, 'r')"
    );
    let accepted = format!(
        "INSERT INTO {{schema}}.comm_suppression \
         (id, scope, kind, value, source, created_by, created_at, reason) \
         VALUES ('{SUP_ID_2}', 'inbound', 'domain', 'example.com', 'one_click', 'admin', 2, 'r')"
    );
    assert_invariant_parity("sup_pk", &[&setup], &[&refused], &[&accepted]).await;
}

#[tokio::test]
async fn comm_suppression_unique_scope_kind_value_source() {
    let setup = format!(
        "INSERT INTO {{schema}}.comm_suppression \
         (id, scope, kind, value, source, created_by, created_at, reason) \
         VALUES ('{SUP_ID_1}', 'outbound', 'address', 'a@example.com', 'operator', 'admin', 1, 'r')"
    );
    let refused = format!(
        "INSERT INTO {{schema}}.comm_suppression \
         (id, scope, kind, value, source, created_by, created_at, reason) \
         VALUES ('{SUP_ID_2}', 'outbound', 'address', 'a@example.com', 'operator', 'admin', 2, 'r')"
    );
    let accepted = format!(
        "INSERT INTO {{schema}}.comm_suppression \
         (id, scope, kind, value, source, created_by, created_at, reason) \
         VALUES ('{SUP_ID_2}', 'outbound', 'address', 'a@example.com', 'one_click', 'admin', 2, 'r')"
    );
    assert_invariant_parity("sup_uniq", &[&setup], &[&refused], &[&accepted]).await;
}

#[tokio::test]
async fn comm_suppression_check_id_length_36() {
    let short_id = &SUP_ID_1[..35];
    let long_id = format!("{SUP_ID_1}x");
    let bad_short = format!(
        "INSERT INTO {{schema}}.comm_suppression \
         (id, scope, kind, value, source, created_by, created_at, reason) \
         VALUES ('{short_id}', 'outbound', 'address', 'a@example.com', 'operator', 'admin', 1, 'r')"
    );
    let bad_long = format!(
        "INSERT INTO {{schema}}.comm_suppression \
         (id, scope, kind, value, source, created_by, created_at, reason) \
         VALUES ('{long_id}', 'outbound', 'address', 'b@example.com', 'operator', 'admin', 1, 'r')"
    );
    let ok = format!(
        "INSERT INTO {{schema}}.comm_suppression \
         (id, scope, kind, value, source, created_by, created_at, reason) \
         VALUES ('{SUP_ID_1}', 'outbound', 'address', 'a@example.com', 'operator', 'admin', 1, 'r')"
    );
    assert_invariant_parity("sup_idlen", &[], &[&bad_short, &bad_long], &[&ok]).await;
}

#[tokio::test]
async fn comm_suppression_check_scope_allowed_values() {
    let bad = format!(
        "INSERT INTO {{schema}}.comm_suppression \
         (id, scope, kind, value, source, created_by, created_at, reason) \
         VALUES ('{SUP_ID_1}', 'both', 'address', 'a@example.com', 'operator', 'admin', 1, 'r')"
    );
    let ok_out = format!(
        "INSERT INTO {{schema}}.comm_suppression \
         (id, scope, kind, value, source, created_by, created_at, reason) \
         VALUES ('{SUP_ID_1}', 'outbound', 'address', 'a@example.com', 'operator', 'admin', 1, 'r')"
    );
    let ok_in = format!(
        "INSERT INTO {{schema}}.comm_suppression \
         (id, scope, kind, value, source, created_by, created_at, reason) \
         VALUES ('{SUP_ID_2}', 'inbound', 'address', 'a@example.com', 'operator', 'admin', 1, 'r')"
    );
    assert_invariant_parity("sup_scope", &[], &[&bad], &[&ok_out, &ok_in]).await;
}

#[tokio::test]
async fn comm_suppression_check_kind_allowed_values() {
    let bad = format!(
        "INSERT INTO {{schema}}.comm_suppression \
         (id, scope, kind, value, source, created_by, created_at, reason) \
         VALUES ('{SUP_ID_1}', 'outbound', 'ip', '127.0.0.1', 'operator', 'admin', 1, 'r')"
    );
    let ok_addr = format!(
        "INSERT INTO {{schema}}.comm_suppression \
         (id, scope, kind, value, source, created_by, created_at, reason) \
         VALUES ('{SUP_ID_1}', 'outbound', 'address', 'a@example.com', 'operator', 'admin', 1, 'r')"
    );
    let ok_dom = format!(
        "INSERT INTO {{schema}}.comm_suppression \
         (id, scope, kind, value, source, created_by, created_at, reason) \
         VALUES ('{SUP_ID_2}', 'outbound', 'domain', 'example.com', 'operator', 'admin', 1, 'r')"
    );
    let ok_key = format!(
        "INSERT INTO {{schema}}.comm_suppression \
         (id, scope, kind, value, source, created_by, created_at, reason) \
         VALUES ('{SUP_ID_3}', 'outbound', 'recipient_key', 'rk-1', 'operator', 'admin', 1, 'r')"
    );
    assert_invariant_parity("sup_kind", &[], &[&bad], &[&ok_addr, &ok_dom, &ok_key]).await;
}

#[tokio::test]
async fn comm_suppression_check_value_non_empty() {
    let bad = format!(
        "INSERT INTO {{schema}}.comm_suppression \
         (id, scope, kind, value, source, created_by, created_at, reason) \
         VALUES ('{SUP_ID_1}', 'outbound', 'address', '', 'operator', 'admin', 1, 'r')"
    );
    let ok = format!(
        "INSERT INTO {{schema}}.comm_suppression \
         (id, scope, kind, value, source, created_by, created_at, reason) \
         VALUES ('{SUP_ID_1}', 'outbound', 'address', 'a@example.com', 'operator', 'admin', 1, 'r')"
    );
    assert_invariant_parity("sup_val", &[], &[&bad], &[&ok]).await;
}

#[tokio::test]
async fn comm_suppression_check_source_allowed_values() {
    let bad = format!(
        "INSERT INTO {{schema}}.comm_suppression \
         (id, scope, kind, value, source, created_by, created_at, reason) \
         VALUES ('{SUP_ID_1}', 'outbound', 'address', 'a@example.com', 'manual', 'admin', 1, 'r')"
    );
    let ok_1 = format!(
        "INSERT INTO {{schema}}.comm_suppression \
         (id, scope, kind, value, source, created_by, created_at, reason) \
         VALUES ('{SUP_ID_1}', 'outbound', 'address', 'a@example.com', 'operator', 'admin', 1, 'r')"
    );
    let ok_2 = format!(
        "INSERT INTO {{schema}}.comm_suppression \
         (id, scope, kind, value, source, created_by, created_at, reason) \
         VALUES ('{SUP_ID_2}', 'outbound', 'address', 'a@example.com', 'mailto_token', 'admin', 1, 'r')"
    );
    let ok_3 = format!(
        "INSERT INTO {{schema}}.comm_suppression \
         (id, scope, kind, value, source, created_by, created_at, reason) \
         VALUES ('{SUP_ID_3}', 'outbound', 'address', 'a@example.com', 'one_click', 'admin', 1, 'r')"
    );
    let ok_4 = format!(
        "INSERT INTO {{schema}}.comm_suppression \
         (id, scope, kind, value, source, created_by, created_at, reason) \
         VALUES ('{SUP_ID_4}', 'outbound', 'address', 'a@example.com', 'reply_stop', 'admin', 1, 'r')"
    );
    assert_invariant_parity("sup_src", &[], &[&bad], &[&ok_1, &ok_2, &ok_3, &ok_4]).await;
}

// --- comm_suppression_mirror invariants ---

#[tokio::test]
async fn comm_suppression_mirror_primary_key_mirror() {
    assert_invariant_parity(
        "mir_pk",
        &["INSERT INTO {schema}.comm_suppression_mirror \
           (mirror, refreshed_at, remote_as_of, remote_count) \
           VALUES ('one_click', 100, '2026-01-01T00:00:00Z', 0)"],
        &["INSERT INTO {schema}.comm_suppression_mirror \
           (mirror, refreshed_at, remote_as_of, remote_count) \
           VALUES ('one_click', 200, '2026-01-02T00:00:00Z', 1)"],
        &["UPDATE {schema}.comm_suppression_mirror \
           SET refreshed_at = 200, remote_count = 1 WHERE mirror = 'one_click'"],
    )
    .await;
}

#[tokio::test]
async fn comm_suppression_mirror_check_mirror_is_one_click() {
    assert_invariant_parity(
        "mir_val",
        &[],
        &["INSERT INTO {schema}.comm_suppression_mirror \
           (mirror, refreshed_at, remote_as_of, remote_count) \
           VALUES ('other', 100, '2026-01-01T00:00:00Z', 0)"],
        &["INSERT INTO {schema}.comm_suppression_mirror \
           (mirror, refreshed_at, remote_as_of, remote_count) \
           VALUES ('one_click', 100, '2026-01-01T00:00:00Z', 0)"],
    )
    .await;
}

#[tokio::test]
async fn comm_suppression_mirror_check_remote_as_of_non_empty() {
    assert_invariant_parity(
        "mir_asof",
        &[],
        &["INSERT INTO {schema}.comm_suppression_mirror \
           (mirror, refreshed_at, remote_as_of, remote_count) \
           VALUES ('one_click', 100, '', 0)"],
        &["INSERT INTO {schema}.comm_suppression_mirror \
           (mirror, refreshed_at, remote_as_of, remote_count) \
           VALUES ('one_click', 100, '2026-01-01T00:00:00Z', 0)"],
    )
    .await;
}

#[tokio::test]
async fn comm_suppression_mirror_check_remote_count_non_negative() {
    assert_invariant_parity(
        "mir_cnt",
        &[],
        &["INSERT INTO {schema}.comm_suppression_mirror \
           (mirror, refreshed_at, remote_as_of, remote_count) \
           VALUES ('one_click', 100, '2026-01-01T00:00:00Z', -1)"],
        &["INSERT INTO {schema}.comm_suppression_mirror \
           (mirror, refreshed_at, remote_as_of, remote_count) \
           VALUES ('one_click', 100, '2026-01-01T00:00:00Z', 0)"],
    )
    .await;
}

// --- comm_topic invariants ---

#[tokio::test]
async fn comm_topic_primary_key_id() {
    assert_invariant_parity(
        "top_pk",
        &["INSERT INTO {schema}.comm_topic \
           (id, namespace, slug, title, opened_by, opened_at, last_number, member_revision) \
           VALUES ('t1', 'local', 'release', 'Release', 'actor:a', 10, 1, 1)"],
        &["INSERT INTO {schema}.comm_topic \
           (id, namespace, slug, title, opened_by, opened_at, last_number, member_revision) \
           VALUES ('t1', 'local', 'other', 'Other', 'actor:a', 11, 1, 1)"],
        &["INSERT INTO {schema}.comm_topic \
           (id, namespace, slug, title, opened_by, opened_at, last_number, member_revision) \
           VALUES ('t2', 'local', 'other', 'Other', 'actor:a', 11, 1, 1)"],
    )
    .await;
}

#[tokio::test]
async fn comm_topic_unique_namespace_slug() {
    assert_invariant_parity(
        "top_uniq",
        &["INSERT INTO {schema}.comm_topic \
           (id, namespace, slug, title, opened_by, opened_at, last_number, member_revision) \
           VALUES ('t1', 'local', 'release', 'Release', 'actor:a', 10, 1, 1)"],
        &["INSERT INTO {schema}.comm_topic \
           (id, namespace, slug, title, opened_by, opened_at, last_number, member_revision) \
           VALUES ('t2', 'local', 'release', 'Release 2', 'actor:b', 11, 1, 1)"],
        &["INSERT INTO {schema}.comm_topic \
           (id, namespace, slug, title, opened_by, opened_at, last_number, member_revision) \
           VALUES ('t2', 'tenant', 'release', 'Release 2', 'actor:b', 11, 1, 1)"],
    )
    .await;
}

#[tokio::test]
async fn comm_topic_check_last_number_at_least_one() {
    assert_invariant_parity(
        "top_num",
        &[],
        &["INSERT INTO {schema}.comm_topic \
           (id, namespace, slug, title, opened_by, opened_at, last_number, member_revision) \
           VALUES ('t0', 'local', 's0', 'Title', 'actor:a', 10, 0, 1)"],
        &["INSERT INTO {schema}.comm_topic \
           (id, namespace, slug, title, opened_by, opened_at, last_number, member_revision) \
           VALUES ('t1', 'local', 's1', 'Title', 'actor:a', 10, 1, 1)"],
    )
    .await;
}

#[tokio::test]
async fn comm_topic_check_member_revision_at_least_one() {
    assert_invariant_parity(
        "top_rev",
        &[],
        &["INSERT INTO {schema}.comm_topic \
           (id, namespace, slug, title, opened_by, opened_at, last_number, member_revision) \
           VALUES ('t0', 'local', 's0', 'Title', 'actor:a', 10, 1, 0)"],
        &["INSERT INTO {schema}.comm_topic \
           (id, namespace, slug, title, opened_by, opened_at, last_number, member_revision) \
           VALUES ('t1', 'local', 's1', 'Title', 'actor:a', 10, 1, 1)"],
    )
    .await;
}

// --- comm_topic_member invariants ---

#[tokio::test]
async fn comm_topic_member_unique_current_membership() {
    assert_invariant_parity(
        "tm_uniq",
        &["INSERT INTO {schema}.comm_topic_member \
           (topic_id, actor, joined_at, joined_by, left_at, left_by, last_post_number, seen_number) \
           VALUES ('t1', 'actor:a', 10, 'actor:a', NULL, NULL, 1, 0)"],
        &["INSERT INTO {schema}.comm_topic_member \
           (topic_id, actor, joined_at, joined_by, left_at, left_by, last_post_number, seen_number) \
           VALUES ('t1', 'actor:a', 20, 'actor:a', NULL, NULL, 0, 0)"],
        &[
            "INSERT INTO {schema}.comm_topic_member \
             (topic_id, actor, joined_at, joined_by, left_at, left_by, last_post_number, seen_number) \
             VALUES ('t1', 'actor:a', 1, 'actor:a', 5, 'actor:a', 0, 0)",
            "INSERT INTO {schema}.comm_topic_member \
             (topic_id, actor, joined_at, joined_by, left_at, left_by, last_post_number, seen_number) \
             VALUES ('t1', 'actor:a', 6, 'actor:a', 8, 'actor:a', 0, 0)",
            "INSERT INTO {schema}.comm_topic_member \
             (topic_id, actor, joined_at, joined_by, left_at, left_by, last_post_number, seen_number) \
             VALUES ('t1', 'actor:b', 10, 'actor:a', NULL, NULL, 0, 0)",
        ],
    )
    .await;
}

#[tokio::test]
async fn comm_topic_member_check_last_post_number_non_negative() {
    assert_invariant_parity(
        "tm_lpn",
        &[],
        &["INSERT INTO {schema}.comm_topic_member \
           (topic_id, actor, joined_at, joined_by, last_post_number, seen_number) \
           VALUES ('t1', 'actor:bad', 10, 'actor:a', -1, 0)"],
        &["INSERT INTO {schema}.comm_topic_member \
           (topic_id, actor, joined_at, joined_by, last_post_number, seen_number) \
           VALUES ('t1', 'actor:ok', 10, 'actor:a', 0, 0)"],
    )
    .await;
}

#[tokio::test]
async fn comm_topic_member_check_seen_number_non_negative() {
    assert_invariant_parity(
        "tm_seen",
        &[],
        &["INSERT INTO {schema}.comm_topic_member \
           (topic_id, actor, joined_at, joined_by, last_post_number, seen_number) \
           VALUES ('t1', 'actor:bad', 10, 'actor:a', 0, -1)"],
        &["INSERT INTO {schema}.comm_topic_member \
           (topic_id, actor, joined_at, joined_by, last_post_number, seen_number) \
           VALUES ('t1', 'actor:ok', 10, 'actor:a', 0, 0)"],
    )
    .await;
}

#[tokio::test]
async fn comm_topic_member_check_left_at_and_left_by_paired() {
    assert_invariant_parity(
        "tm_left",
        &[],
        &[
            "INSERT INTO {schema}.comm_topic_member \
             (topic_id, actor, joined_at, joined_by, left_at, left_by) \
             VALUES ('t1', 'actor:bad1', 10, 'actor:a', 20, NULL)",
            "INSERT INTO {schema}.comm_topic_member \
             (topic_id, actor, joined_at, joined_by, left_at, left_by) \
             VALUES ('t1', 'actor:bad2', 10, 'actor:a', NULL, 'actor:a')",
        ],
        &[
            "INSERT INTO {schema}.comm_topic_member \
             (topic_id, actor, joined_at, joined_by, left_at, left_by) \
             VALUES ('t1', 'actor:ok1', 10, 'actor:a', NULL, NULL)",
            "INSERT INTO {schema}.comm_topic_member \
             (topic_id, actor, joined_at, joined_by, left_at, left_by) \
             VALUES ('t1', 'actor:ok2', 10, 'actor:a', 20, 'actor:a')",
        ],
    )
    .await;
}
