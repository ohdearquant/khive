//! Live and cross-backend tests for `SqlAccess`, `SqlReader`, and `SqlWriter` on `PostgresStores`.
//!
//! Runs against direct Postgres and a transaction-mode connection pooler via
//! `KHIVE_TEST_POSTGRES_URL`. Shared query and error tests execute the same generic test
//! functions over `&dyn SqlAccess` against both a temporary SQLite `StorageBackend` and a
//! live Postgres schema.

#![cfg(feature = "postgres")]

mod common;

use std::any::Any;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{TimeZone, Utc};
use common::{count, drop_schema, fresh_schema, live_url, take_test_claim};
use khive_db::StorageBackend;
use khive_db_postgres::{OpenMode, PoolStatus, PostgresStore, PostgresStores, WriterClaimStatus};
use khive_storage::{
    render_sql, PageRequest, SqlAccess, SqlDialect, SqlRow, SqlRowConsumer, SqlStatement, SqlValue,
    StorageCapability, StorageError, StorageResult, TopLevelMaintenance,
};
use serde_json::json;
use uuid::Uuid;

// =============================================================================
// Shared helpers
// =============================================================================

/// Build a [`SqlStatement`] from a pack-style `{schema}.` + `?N` template.
///
/// On Postgres, the template passes straight into [`SqlAccess`] unchanged so the Postgres
/// backend's own `render_sql` call is exercised on every call. On SQLite, `khive-db`'s
/// `SqlBridge` expects SQLite-rendered text (without `{schema}.`), so the helper renders
/// for `SqlDialect::Sqlite` while keeping `?1`, `?2`, ... intact.
fn pack_stmt(access: &dyn SqlAccess, template: &str, params: Vec<SqlValue>) -> SqlStatement {
    let sql = match access.dialect() {
        SqlDialect::Postgres => template.to_owned(),
        SqlDialect::Sqlite => {
            render_sql(template, SqlDialect::Sqlite, None).expect("render sqlite template")
        }
    };
    SqlStatement::new(sql, params)
}

fn pack_script(access: &dyn SqlAccess, template: &str) -> String {
    match access.dialect() {
        SqlDialect::Postgres => template.to_owned(),
        SqlDialect::Sqlite => {
            render_sql(template, SqlDialect::Sqlite, None).expect("render sqlite script")
        }
    }
}

fn temp_sqlite_backend() -> StorageBackend {
    StorageBackend::memory().expect("in-memory sqlite open")
}

/// Compare two `SqlValue`s for exact equality across all variants (handling float NaN).
fn assert_sql_value_eq(actual: &SqlValue, expected: &SqlValue) {
    match (actual, expected) {
        (SqlValue::Null, SqlValue::Null) => {}
        (SqlValue::Bool(a), SqlValue::Bool(b)) => assert_eq!(a, b),
        (SqlValue::Integer(a), SqlValue::Integer(b)) => assert_eq!(a, b),
        (SqlValue::Float(a), SqlValue::Float(b)) => {
            if a.is_nan() && b.is_nan() {
                return;
            }
            assert_eq!(a.to_bits(), b.to_bits(), "float mismatch: {a} vs {b}");
        }
        (SqlValue::Text(a), SqlValue::Text(b)) => assert_eq!(a, b),
        (SqlValue::Blob(a), SqlValue::Blob(b)) => assert_eq!(a, b),
        (SqlValue::Json(a), SqlValue::Json(b)) => assert_eq!(a, b),
        (SqlValue::Uuid(a), SqlValue::Uuid(b)) => assert_eq!(a, b),
        (SqlValue::Timestamp(a), SqlValue::Timestamp(b)) => assert_eq!(a, b),
        _ => panic!("SqlValue mismatch: actual={actual:?}, expected={expected:?}"),
    }
}

fn assert_rows_eq(actual: &[SqlRow], expected: &[SqlRow]) {
    assert_eq!(
        actual.len(),
        expected.len(),
        "row count mismatch: actual={actual:?}, expected={expected:?}"
    );
    for (row_idx, (a_row, e_row)) in actual.iter().zip(expected.iter()).enumerate() {
        assert_eq!(
            a_row.columns.len(),
            e_row.columns.len(),
            "column count mismatch at row {row_idx}"
        );
        for (a_col, e_col) in a_row.columns.iter().zip(e_row.columns.iter()) {
            assert_eq!(
                a_col.name, e_col.name,
                "column name mismatch at row {row_idx}"
            );
            assert_sql_value_eq(&a_col.value, &e_col.value);
        }
    }
}

struct CollectingConsumer {
    rows: Vec<SqlRow>,
    fail_at: Option<usize>,
}

impl CollectingConsumer {
    fn new() -> Self {
        Self {
            rows: Vec::new(),
            fail_at: None,
        }
    }

    fn failing_at(index: usize) -> Self {
        Self {
            rows: Vec::new(),
            fail_at: Some(index),
        }
    }
}

impl SqlRowConsumer for CollectingConsumer {
    fn push_row(&mut self, row: SqlRow) -> StorageResult<()> {
        if self.fail_at == Some(self.rows.len()) {
            return Err(StorageError::Internal("consumer aborted".to_owned()));
        }
        self.rows.push(row);
        Ok(())
    }

    fn into_any(self: Box<Self>) -> Box<dyn Any + Send> {
        self
    }
}

/// Shared query parity suite executed identically over `&dyn SqlAccess` on both SQLite and
/// Postgres, returning the observed results so the caller can assert exact cross-backend parity.
struct SharedQueryOutputs {
    row_hit: Option<SqlRow>,
    row_miss: Option<SqlRow>,
    all_rows: Vec<SqlRow>,
    page_middle: Vec<SqlRow>,
    page_past_end: Vec<SqlRow>,
    page_zero_limit: Vec<SqlRow>,
    consumed_rows: Vec<SqlRow>,
    scalar_hit: Option<SqlValue>,
    scalar_miss: Option<SqlValue>,
    count_value: u64,
}

async fn run_shared_query_suite(access: &dyn SqlAccess) -> SharedQueryOutputs {
    let mut writer = access.writer().await.expect("acquire writer");
    let ddl = match access.dialect() {
        SqlDialect::Postgres => {
            "\
            CREATE TABLE {schema}.shared_items (
                id BIGINT PRIMARY KEY,
                name TEXT NOT NULL,
                score DOUBLE PRECISION,
                payload BYTEA
            );"
        }
        SqlDialect::Sqlite => {
            "\
            CREATE TABLE shared_items (
                id INTEGER PRIMARY KEY,
                name TEXT NOT NULL,
                score REAL,
                payload BLOB
            );"
        }
    };
    writer
        .execute_script(ddl.to_owned())
        .await
        .expect("create shared_items");

    let insert_tpl = "INSERT INTO {schema}.shared_items (id, name, score, payload) \
                      VALUES (?1, ?2, ?3, ?4)";
    let rows_to_insert = [
        (1, "alpha", Some(1.5), Some(vec![0x01, 0x02])),
        (2, "beta", Some(2.25), None),
        (3, "gamma", None, Some(vec![0xde, 0xad, 0xbe, 0xef])),
        (4, "delta", Some(-0.5), Some(Vec::new())),
        (5, "epsilon", Some(100.0), Some(vec![0xff])),
    ];
    for (id, name, score, payload) in rows_to_insert {
        let affected = writer
            .execute(pack_stmt(
                access,
                insert_tpl,
                vec![
                    SqlValue::Integer(id),
                    SqlValue::Text(name.to_owned()),
                    score.map_or(SqlValue::Null, SqlValue::Float),
                    payload.map_or(SqlValue::Null, SqlValue::Blob),
                ],
            ))
            .await
            .expect("insert shared item");
        assert_eq!(affected, 1);
    }
    drop(writer);

    let mut reader = access.reader().await.expect("acquire reader");

    let select_ordered =
        "SELECT id, name, score, payload FROM {schema}.shared_items ORDER BY id ASC";
    let select_by_range = "SELECT id, name, score, payload FROM {schema}.shared_items \
                           WHERE id >= ?1 AND id <= ?2 ORDER BY id ASC";

    // query_row: hit (first of multiple matching rows) and miss.
    let row_hit = reader
        .query_row(pack_stmt(
            access,
            select_by_range,
            vec![SqlValue::Integer(2), SqlValue::Integer(4)],
        ))
        .await
        .expect("query_row hit");
    let row_miss = reader
        .query_row(pack_stmt(
            access,
            select_by_range,
            vec![SqlValue::Integer(99), SqlValue::Integer(100)],
        ))
        .await
        .expect("query_row miss");

    // query_all
    let all_rows = reader
        .query_all(pack_stmt(access, select_ordered, vec![]))
        .await
        .expect("query_all");

    // query_page: middle slice, past end, and limit == 0
    let page_middle = reader
        .query_page(
            pack_stmt(access, select_ordered, vec![]),
            PageRequest {
                offset: 1,
                limit: 2,
            },
        )
        .await
        .expect("query_page middle");
    let page_past_end = reader
        .query_page(
            pack_stmt(access, select_ordered, vec![]),
            PageRequest {
                offset: 10,
                limit: 5,
            },
        )
        .await
        .expect("query_page past end");
    let page_zero_limit = reader
        .query_page(
            pack_stmt(access, select_ordered, vec![]),
            PageRequest {
                offset: 0,
                limit: 0,
            },
        )
        .await
        .expect("query_page zero limit");

    // query_page with limit == 0 still validates invalid SQL.
    let invalid_page = reader
        .query_page(
            pack_stmt(
                access,
                "SELECT * FROM {schema}.does_not_exist_zero_page",
                vec![],
            ),
            PageRequest {
                offset: 0,
                limit: 0,
            },
        )
        .await;
    assert!(
        matches!(invalid_page, Err(StorageError::Driver { .. })),
        "zero-limit page must still fail on missing table, got {invalid_page:?}"
    );

    // query_consume: full consumption, consumer error propagation, and tx-control refusal.
    let done = reader
        .query_consume(
            pack_stmt(access, select_ordered, vec![]),
            Box::new(CollectingConsumer::new()),
        )
        .await
        .expect("query_consume");
    let consumed_rows = done
        .into_any()
        .downcast::<CollectingConsumer>()
        .expect("downcast consumer")
        .rows;

    let consumer_err = reader
        .query_consume(
            pack_stmt(access, select_ordered, vec![]),
            Box::new(CollectingConsumer::failing_at(2)),
        )
        .await
        .err()
        .expect("consumer error must propagate");
    assert!(
        matches!(consumer_err, StorageError::Internal(ref msg) if msg == "consumer aborted"),
        "expected consumer Internal error, got {consumer_err:?}"
    );

    let tx_consume_err = reader
        .query_consume(
            SqlStatement::new("BEGIN", vec![]),
            Box::new(CollectingConsumer::new()),
        )
        .await
        .err()
        .expect("query_consume must reject transaction control");
    assert!(
        matches!(tx_consume_err, StorageError::InvalidInput { .. }),
        "expected InvalidInput for BEGIN in query_consume, got {tx_consume_err:?}"
    );

    // query_scalar & count
    let scalar_hit = reader
        .query_scalar(pack_stmt(
            access,
            "SELECT name FROM {schema}.shared_items WHERE id = ?1",
            vec![SqlValue::Integer(3)],
        ))
        .await
        .expect("query_scalar hit");
    let scalar_miss = reader
        .query_scalar(pack_stmt(
            access,
            "SELECT name FROM {schema}.shared_items WHERE id = ?1",
            vec![SqlValue::Integer(999)],
        ))
        .await
        .expect("query_scalar miss");
    let count_value = reader
        .count(pack_stmt(
            access,
            "SELECT count(*) FROM {schema}.shared_items WHERE id >= ?1",
            vec![SqlValue::Integer(2)],
        ))
        .await
        .expect("count");

    SharedQueryOutputs {
        row_hit,
        row_miss,
        all_rows,
        page_middle,
        page_past_end,
        page_zero_limit,
        consumed_rows,
        scalar_hit,
        scalar_miss,
        count_value,
    }
}

/// Shared error-mapping harness over `&dyn SqlAccess`, asserting that each of the six SQL error
/// situations produces `StorageError::Driver` (`Sql`), that unique violation on `execute`
/// satisfies `is_unique_constraint_violation()`, and that neither `Display` nor `Debug` exposes
/// any canary parameter value or secret URL fragment.
async fn run_shared_error_mapping_suite(access: &dyn SqlAccess, secret_url_canary: Option<&str>) {
    let mut writer = access.writer().await.expect("acquire writer");
    let ddl = match access.dialect() {
        SqlDialect::Postgres => {
            "\
            CREATE TABLE {schema}.err_parent (
                id TEXT PRIMARY KEY
            );
            CREATE TABLE {schema}.err_child (
                id TEXT PRIMARY KEY,
                parent_id TEXT NOT NULL REFERENCES {schema}.err_parent (id),
                label TEXT NOT NULL,
                amount BIGINT NOT NULL CHECK (amount > 0)
            );"
        }
        SqlDialect::Sqlite => {
            "\
            PRAGMA foreign_keys = ON;
            CREATE TABLE err_parent (
                id TEXT PRIMARY KEY
            );
            CREATE TABLE err_child (
                id TEXT PRIMARY KEY,
                parent_id TEXT NOT NULL REFERENCES err_parent (id),
                label TEXT NOT NULL,
                amount INTEGER NOT NULL CHECK (amount > 0)
            );"
        }
    };
    writer
        .execute_script(ddl.to_owned())
        .await
        .expect("create error test tables");

    let parent_canary = "canary-parent-secret-9911";
    let child_canary = "canary-child-secret-2233";
    let missing_fk_canary = "canary-missing-fk-4455";
    let label_canary = "canary-label-secret-6677";
    let check_canary = "canary-check-secret-8899";

    writer
        .execute(pack_stmt(
            access,
            "INSERT INTO {schema}.err_parent (id) VALUES (?1)",
            vec![SqlValue::Text(parent_canary.to_owned())],
        ))
        .await
        .expect("insert parent");

    writer
        .execute(pack_stmt(
            access,
            "INSERT INTO {schema}.err_child (id, parent_id, label, amount) VALUES (?1, ?2, ?3, ?4)",
            vec![
                SqlValue::Text(child_canary.to_owned()),
                SqlValue::Text(parent_canary.to_owned()),
                SqlValue::Text(label_canary.to_owned()),
                SqlValue::Integer(10),
            ],
        ))
        .await
        .expect("insert first child");

    let assert_no_leaks = |err: &StorageError, canaries: &[&str], case: &str| {
        let display = err.to_string();
        let debug = format!("{err:?}");
        for canary in canaries {
            assert!(
                !display.contains(canary),
                "{case}: Display leaked canary {canary:?}: {display}"
            );
            assert!(
                !debug.contains(canary),
                "{case}: Debug leaked canary {canary:?}: {debug}"
            );
        }
        if let Some(url_canary) = secret_url_canary {
            assert!(
                !display.contains(url_canary),
                "{case}: Display leaked URL fragment: {display}"
            );
            assert!(
                !debug.contains(url_canary),
                "{case}: Debug leaked URL fragment: {debug}"
            );
        }
    };

    // 1. Unique violation
    let unique_err = writer
        .execute(pack_stmt(
            access,
            "INSERT INTO {schema}.err_child (id, parent_id, label, amount) VALUES (?1, ?2, ?3, ?4)",
            vec![
                SqlValue::Text(child_canary.to_owned()),
                SqlValue::Text(parent_canary.to_owned()),
                SqlValue::Text(label_canary.to_owned()),
                SqlValue::Integer(20),
            ],
        ))
        .await
        .expect_err("duplicate PK must fail");
    assert!(
        matches!(
            unique_err.without_sqlite_write_stage(),
            StorageError::Driver {
                capability: StorageCapability::Sql,
                ..
            }
        ),
        "unique violation must map to Driver(Sql), got {unique_err:?}"
    );
    assert!(
        unique_err.is_unique_constraint_violation(),
        "unique violation on execute must satisfy is_unique_constraint_violation(): {unique_err:?}"
    );
    assert_no_leaks(
        &unique_err,
        &[child_canary, parent_canary, label_canary],
        "unique_violation",
    );

    // 2. Foreign key violation
    let fk_err = writer
        .execute(pack_stmt(
            access,
            "INSERT INTO {schema}.err_child (id, parent_id, label, amount) VALUES (?1, ?2, ?3, ?4)",
            vec![
                SqlValue::Text("fk-row".to_owned()),
                SqlValue::Text(missing_fk_canary.to_owned()),
                SqlValue::Text(label_canary.to_owned()),
                SqlValue::Integer(10),
            ],
        ))
        .await
        .expect_err("bad FK must fail");
    assert!(
        matches!(
            fk_err.without_sqlite_write_stage(),
            StorageError::Driver {
                capability: StorageCapability::Sql,
                ..
            }
        ),
        "FK violation must map to Driver(Sql), got {fk_err:?}"
    );
    assert!(
        !fk_err.is_unique_constraint_violation(),
        "FK violation must not classify as unique violation"
    );
    assert_no_leaks(
        &fk_err,
        &[missing_fk_canary, label_canary],
        "foreign_key_violation",
    );

    // 3. Not-null violation
    let not_null_err = writer
        .execute(pack_stmt(
            access,
            "INSERT INTO {schema}.err_child (id, parent_id, label, amount) VALUES (?1, ?2, ?3, ?4)",
            vec![
                SqlValue::Text("nn-row".to_owned()),
                SqlValue::Text(parent_canary.to_owned()),
                SqlValue::Null,
                SqlValue::Integer(10),
            ],
        ))
        .await
        .expect_err("NULL into NOT NULL must fail");
    assert!(
        matches!(
            not_null_err.without_sqlite_write_stage(),
            StorageError::Driver {
                capability: StorageCapability::Sql,
                ..
            }
        ),
        "NOT NULL violation must map to Driver(Sql), got {not_null_err:?}"
    );
    assert_no_leaks(&not_null_err, &[parent_canary], "not_null_violation");

    // 4. Check violation
    let check_err = writer
        .execute(pack_stmt(
            access,
            "INSERT INTO {schema}.err_child (id, parent_id, label, amount) VALUES (?1, ?2, ?3, ?4)",
            vec![
                SqlValue::Text("chk-row".to_owned()),
                SqlValue::Text(parent_canary.to_owned()),
                SqlValue::Text(check_canary.to_owned()),
                SqlValue::Integer(-5),
            ],
        ))
        .await
        .expect_err("CHECK violation must fail");
    assert!(
        matches!(
            check_err.without_sqlite_write_stage(),
            StorageError::Driver {
                capability: StorageCapability::Sql,
                ..
            }
        ),
        "CHECK violation must map to Driver(Sql), got {check_err:?}"
    );
    assert_no_leaks(
        &check_err,
        &[parent_canary, check_canary],
        "check_violation",
    );

    drop(writer);
    let mut reader = access.reader().await.expect("acquire reader");

    // 5. Syntax error
    let syntax_err = reader
        .query_all(SqlStatement::new(
            "SELECT FROM WHERE",
            vec![SqlValue::Text(label_canary.to_owned())],
        ))
        .await
        .expect_err("syntax error must fail");
    assert!(
        matches!(
            syntax_err,
            StorageError::Driver {
                capability: StorageCapability::Sql,
                ..
            }
        ),
        "syntax error must map to Driver(Sql), got {syntax_err:?}"
    );
    assert_no_leaks(&syntax_err, &[label_canary], "syntax_error");

    // 6. Missing table
    let missing_err = reader
        .query_all(pack_stmt(
            access,
            "SELECT * FROM {schema}.completely_missing_table WHERE id = ?1",
            vec![SqlValue::Text(label_canary.to_owned())],
        ))
        .await
        .expect_err("missing table must fail");
    assert!(
        matches!(
            missing_err,
            StorageError::Driver {
                capability: StorageCapability::Sql,
                ..
            }
        ),
        "missing table must map to Driver(Sql), got {missing_err:?}"
    );
    assert_no_leaks(&missing_err, &[label_canary], "missing_table");
}

// =============================================================================
// Live tests (run on both direct Postgres and transaction-mode pooler)
// =============================================================================

#[tokio::test]
async fn dialect_identity_and_file_maintenance_refusals() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("sql_meta");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");
    let stores = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
    );
    take_test_claim(&stores, "sql-meta", "test-holder").await;

    let sql: Arc<dyn SqlAccess> = stores.sql_access();
    assert_eq!(sql.dialect(), SqlDialect::Postgres);
    assert_eq!(stores.dialect(), SqlDialect::Postgres);
    assert_eq!(sql.database_path(), None);

    match sql
        .copy_database(
            Path::new("/tmp/never-created.db"),
            Instant::now() + Duration::from_secs(5),
        )
        .await
    {
        Err(StorageError::Unsupported {
            capability,
            operation,
            ..
        }) => {
            assert_eq!(capability, StorageCapability::Sql);
            assert_eq!(operation, "copy_database");
        }
        other => panic!("expected Unsupported(copy_database), got {other:?}"),
    }

    let mut writer = sql.writer().await.expect("acquire writer");
    match writer
        .execute_script_top_level(TopLevelMaintenance::WalCheckpointTruncate)
        .await
    {
        Err(StorageError::Unsupported {
            capability,
            operation,
            ..
        }) => {
            assert_eq!(capability, StorageCapability::Sql);
            assert_eq!(operation, "checkpoint");
        }
        other => panic!("expected Unsupported(checkpoint), got {other:?}"),
    }
    match writer
        .execute_script_top_level(TopLevelMaintenance::Vacuum)
        .await
    {
        Err(StorageError::Unsupported {
            capability,
            operation,
            ..
        }) => {
            assert_eq!(capability, StorageCapability::Sql);
            assert_eq!(operation, "vacuum_capacity");
        }
        other => panic!("expected Unsupported(vacuum_capacity), got {other:?}"),
    }
    drop(writer);
    drop(sql);
    drop(stores);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn every_sql_value_variant_round_trips_and_unsupported_types_refuse() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("sql_vals");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");
    let stores = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
    );
    take_test_claim(&stores, "sql-vals", "test-holder").await;
    let sql = stores.sql_access();

    let mut writer = sql.writer().await.expect("writer");
    writer
        .execute_script(
            "CREATE TABLE {schema}.all_types (
                id TEXT PRIMARY KEY,
                v_bool BOOLEAN,
                v_int BIGINT,
                v_int4 INTEGER,
                v_int2 SMALLINT,
                v_float DOUBLE PRECISION,
                v_float4 REAL,
                v_text TEXT,
                v_blob BYTEA,
                v_json JSONB,
                v_uuid UUID,
                v_ts TIMESTAMPTZ
            );"
            .to_owned(),
        )
        .await
        .expect("create all_types");

    let sample_uuid = Uuid::new_v4();
    let sample_ts = Utc
        .timestamp_opt(1_735_000_123, 654_321_000)
        .single()
        .expect("timestamp");
    let sample_json = json!({"nested": [1, true, "ok", null], "count": 7});
    let sample_blob = vec![0x00, 0x01, 0x7f, 0x80, 0xfe, 0xff];

    // Non-null round-trip for every variant.
    writer
        .execute(SqlStatement::new(
            "INSERT INTO {schema}.all_types \
             (id, v_bool, v_int, v_int4, v_int2, v_float, v_float4, v_text, v_blob, v_json, v_uuid, v_ts) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            vec![
                SqlValue::Text("full".to_owned()),
                SqlValue::Bool(true),
                SqlValue::Integer(i64::MIN + 7),
                SqlValue::Integer(123_456),
                SqlValue::Integer(-42),
                SqlValue::Float(std::f64::consts::PI),
                SqlValue::Float(1.5),
                SqlValue::Text("hello 🌍".to_owned()),
                SqlValue::Blob(sample_blob.clone()),
                SqlValue::Json(sample_json.clone()),
                SqlValue::Uuid(sample_uuid),
                SqlValue::Timestamp(sample_ts),
            ],
        ))
        .await
        .expect("insert full row");

    // Untyped Null parameters into every single column type (works through pooler too).
    writer
        .execute(SqlStatement::new(
            "INSERT INTO {schema}.all_types \
             (id, v_bool, v_int, v_int4, v_int2, v_float, v_float4, v_text, v_blob, v_json, v_uuid, v_ts) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            vec![
                SqlValue::Text("nulls".to_owned()),
                SqlValue::Null,
                SqlValue::Null,
                SqlValue::Null,
                SqlValue::Null,
                SqlValue::Null,
                SqlValue::Null,
                SqlValue::Null,
                SqlValue::Null,
                SqlValue::Null,
                SqlValue::Null,
                SqlValue::Null,
            ],
        ))
        .await
        .expect("insert null row");
    drop(writer);

    let mut reader = sql.reader().await.expect("reader");
    let full = reader
        .query_row(SqlStatement::new(
            "SELECT v_bool, v_int, v_int4, v_int2, v_float, v_float4, v_text, v_blob, v_json, v_uuid, v_ts \
             FROM {schema}.all_types WHERE id = ?1",
            vec![SqlValue::Text("full".to_owned())],
        ))
        .await
        .expect("query full")
        .expect("full row exists");

    assert_sql_value_eq(full.get("v_bool").unwrap(), &SqlValue::Bool(true));
    assert_sql_value_eq(full.get("v_int").unwrap(), &SqlValue::Integer(i64::MIN + 7));
    assert_sql_value_eq(full.get("v_int4").unwrap(), &SqlValue::Integer(123_456));
    assert_sql_value_eq(full.get("v_int2").unwrap(), &SqlValue::Integer(-42));
    assert_sql_value_eq(
        full.get("v_float").unwrap(),
        &SqlValue::Float(std::f64::consts::PI),
    );
    assert_sql_value_eq(full.get("v_float4").unwrap(), &SqlValue::Float(1.5));
    assert_sql_value_eq(
        full.get("v_text").unwrap(),
        &SqlValue::Text("hello 🌍".to_owned()),
    );
    assert_sql_value_eq(full.get("v_blob").unwrap(), &SqlValue::Blob(sample_blob));
    assert_sql_value_eq(full.get("v_json").unwrap(), &SqlValue::Json(sample_json));
    assert_sql_value_eq(full.get("v_uuid").unwrap(), &SqlValue::Uuid(sample_uuid));
    assert_sql_value_eq(full.get("v_ts").unwrap(), &SqlValue::Timestamp(sample_ts));

    let nulls = reader
        .query_row(SqlStatement::new(
            "SELECT v_bool, v_int, v_int4, v_int2, v_float, v_float4, v_text, v_blob, v_json, v_uuid, v_ts \
             FROM {schema}.all_types WHERE id = ?1",
            vec![SqlValue::Text("nulls".to_owned())],
        ))
        .await
        .expect("query nulls")
        .expect("null row exists");
    for col in &nulls.columns {
        assert_sql_value_eq(&col.value, &SqlValue::Null);
    }

    // Untyped null parameter in COALESCE and IS NOT DISTINCT FROM.
    let coalesced = reader
        .query_scalar(SqlStatement::new(
            "SELECT COALESCE(?1, 'fallback')",
            vec![SqlValue::Null],
        ))
        .await
        .expect("coalesce null")
        .expect("scalar present");
    assert_sql_value_eq(&coalesced, &SqlValue::Text("fallback".to_owned()));

    let matched_null = reader
        .query_scalar(SqlStatement::new(
            "SELECT id FROM {schema}.all_types WHERE v_int IS NOT DISTINCT FROM ?1",
            vec![SqlValue::Null],
        ))
        .await
        .expect("is not distinct from null")
        .expect("null row matched");
    assert_sql_value_eq(&matched_null, &SqlValue::Text("nulls".to_owned()));

    // Postgres types with no lossless SqlValue rule refuse with a named Unsupported error.
    for (expr, expected_type) in [
        (
            "SELECT 12345678901234567890.123456::numeric AS val",
            "numeric",
        ),
        ("SELECT ARRAY[1, 2, 3] AS val", "_int4"),
        ("SELECT INTERVAL '1 day' AS val", "interval"),
        ("SELECT INET '127.0.0.1' AS val", "inet"),
    ] {
        let err = reader
            .query_row(SqlStatement::new(expr, vec![]))
            .await
            .expect_err(&format!("unsupported type {expected_type} must refuse"));
        match err {
            StorageError::Unsupported {
                capability,
                message,
                ..
            } => {
                assert_eq!(capability, StorageCapability::Sql);
                assert!(
                    message.contains("val") && message.contains(expected_type),
                    "expected column and type in message, got {message}"
                );
            }
            other => panic!("expected Unsupported for {expected_type}, got {other:?}"),
        }
    }

    // Already Postgres-shaped statement ($1, $2 and quoted schema) passes through unchanged.
    let pg_shaped =
        format!("SELECT id, v_text FROM \"{schema}\".all_types WHERE id = $1 AND v_bool = $2");
    let direct_row = reader
        .query_row(SqlStatement::new(
            pg_shaped,
            vec![SqlValue::Text("full".to_owned()), SqlValue::Bool(true)],
        ))
        .await
        .expect("postgres-shaped query")
        .expect("row exists");
    assert_eq!(direct_row.text("id").unwrap(), "full");
    assert_eq!(direct_row.text("v_text").unwrap(), "hello 🌍");

    drop(reader);
    drop(sql);
    drop(stores);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn shared_reads_match_sqlite_on_query_row_all_page_and_consume() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("sql_parity");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");
    let stores = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
    );
    take_test_claim(&stores, "sql-parity", "test-holder").await;

    let sqlite_backend = temp_sqlite_backend();
    let sqlite_sql = sqlite_backend.sql();
    let pg_sql = stores.sql_access();

    let sqlite_out = run_shared_query_suite(sqlite_sql.as_ref()).await;
    let pg_out = run_shared_query_suite(pg_sql.as_ref()).await;

    assert_rows_eq(sqlite_out.row_hit.as_slice(), pg_out.row_hit.as_slice());
    assert!(sqlite_out.row_miss.is_none() && pg_out.row_miss.is_none());
    assert_rows_eq(&pg_out.all_rows, &sqlite_out.all_rows);
    assert_rows_eq(&pg_out.page_middle, &sqlite_out.page_middle);
    assert_eq!(pg_out.page_middle.len(), 2);
    assert_rows_eq(&pg_out.page_past_end, &sqlite_out.page_past_end);
    assert!(pg_out.page_past_end.is_empty());
    assert_rows_eq(&pg_out.page_zero_limit, &sqlite_out.page_zero_limit);
    assert!(pg_out.page_zero_limit.is_empty());
    assert_rows_eq(&pg_out.consumed_rows, &sqlite_out.consumed_rows);
    assert_eq!(pg_out.consumed_rows.len(), 5);
    assert_sql_value_eq(
        pg_out.scalar_hit.as_ref().unwrap(),
        sqlite_out.scalar_hit.as_ref().unwrap(),
    );
    assert!(pg_out.scalar_miss.is_none() && sqlite_out.scalar_miss.is_none());
    assert_eq!(pg_out.count_value, sqlite_out.count_value);
    assert_eq!(pg_out.count_value, 4);

    drop(pg_sql);
    drop(stores);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn execute_batch_is_atomic_and_rejects_transaction_control() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("sql_batch");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");
    let stores = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
    );
    take_test_claim(&stores, "sql-batch", "test-holder").await;
    let sql = stores.sql_access();

    let mut writer = sql.writer().await.expect("writer");
    writer
        .execute_script(
            "CREATE TABLE {schema}.batch_items (id TEXT PRIMARY KEY, val BIGINT NOT NULL);"
                .to_owned(),
        )
        .await
        .expect("create batch_items");

    // Rejects BEGIN (and other transaction-control statements) before running anything.
    let begin_err = writer
        .execute_batch(vec![
            SqlStatement::new(
                "INSERT INTO {schema}.batch_items (id, val) VALUES (?1, ?2)",
                vec![SqlValue::Text("never".to_owned()), SqlValue::Integer(1)],
            ),
            SqlStatement::new("BEGIN", vec![]),
        ])
        .await
        .expect_err("execute_batch must reject BEGIN");
    match begin_err {
        StorageError::InvalidInput {
            capability,
            operation,
            message,
        } => {
            assert_eq!(capability, StorageCapability::Sql);
            assert_eq!(operation, "execute_batch");
            assert!(message.contains("BEGIN"), "{message}");
        }
        other => panic!("expected InvalidInput for BEGIN in execute_batch, got {other:?}"),
    }

    // Atomic rollback: second statement fails unique constraint, first leaves no row.
    let batch_err = writer
        .execute_batch(vec![
            SqlStatement::new(
                "INSERT INTO {schema}.batch_items (id, val) VALUES (?1, ?2)",
                vec![SqlValue::Text("dup".to_owned()), SqlValue::Integer(1)],
            ),
            SqlStatement::new(
                "INSERT INTO {schema}.batch_items (id, val) VALUES (?1, ?2)",
                vec![SqlValue::Text("dup".to_owned()), SqlValue::Integer(2)],
            ),
        ])
        .await
        .expect_err("second duplicate insert must fail batch");
    assert!(
        matches!(
            batch_err,
            StorageError::Driver {
                capability: StorageCapability::Sql,
                ..
            }
        ),
        "expected Driver(Sql), got {batch_err:?}"
    );
    // Batch unique errors must NOT classify as single-execute unique violations.
    assert!(!batch_err.is_unique_constraint_violation());

    // Valid batch commits all rows and returns total affected.
    let count_after_fail = writer
        .count(SqlStatement::new(
            "SELECT count(*) FROM {schema}.batch_items",
            vec![],
        ))
        .await
        .expect("count after failed batch");
    assert_eq!(count_after_fail, 0, "failed batch must leave no row");

    let affected = writer
        .execute_batch(vec![
            SqlStatement::new(
                "INSERT INTO {schema}.batch_items (id, val) VALUES (?1, ?2)",
                vec![SqlValue::Text("a".to_owned()), SqlValue::Integer(10)],
            ),
            SqlStatement::new(
                "INSERT INTO {schema}.batch_items (id, val) VALUES (?1, ?2)",
                vec![SqlValue::Text("b".to_owned()), SqlValue::Integer(20)],
            ),
        ])
        .await
        .expect("valid batch");
    assert_eq!(affected, 2);

    let count_after_ok = writer
        .count(SqlStatement::new(
            "SELECT count(*) FROM {schema}.batch_items",
            vec![],
        ))
        .await
        .expect("count after ok batch");
    assert_eq!(count_after_ok, 2);

    // execute_batch inside an explicit transaction uses a savepoint so a failed batch rolls back
    // only itself without aborting the outer transaction.
    writer
        .execute(SqlStatement::new("BEGIN", vec![]))
        .await
        .expect("begin outer tx");
    writer
        .execute(SqlStatement::new(
            "INSERT INTO {schema}.batch_items (id, val) VALUES (?1, ?2)",
            vec![SqlValue::Text("outer".to_owned()), SqlValue::Integer(30)],
        ))
        .await
        .expect("insert outer");
    let inner_batch_err = writer
        .execute_batch(vec![
            SqlStatement::new(
                "INSERT INTO {schema}.batch_items (id, val) VALUES (?1, ?2)",
                vec![SqlValue::Text("inner-1".to_owned()), SqlValue::Integer(40)],
            ),
            SqlStatement::new(
                "INSERT INTO {schema}.batch_items (id, val) VALUES (?1, ?2)",
                vec![SqlValue::Text("a".to_owned()), SqlValue::Integer(41)],
            ),
        ])
        .await
        .expect_err("duplicate PK inside nested batch must fail");
    assert!(matches!(inner_batch_err, StorageError::Driver { .. }));
    // Outer transaction stays healthy and can still commit its own row.
    writer
        .execute(SqlStatement::new("COMMIT", vec![]))
        .await
        .expect("commit outer after failed inner batch");

    let final_ids: Vec<String> = writer
        .query_all(SqlStatement::new(
            "SELECT id FROM {schema}.batch_items ORDER BY id",
            vec![],
        ))
        .await
        .expect("select final batch_items")
        .iter()
        .map(|r| r.text("id").unwrap().to_owned())
        .collect();
    assert_eq!(final_ids, vec!["a", "b", "outer"]);

    // execute_script is also atomic: a second failing statement rolls back the first.
    let script_err = writer
        .execute_script(
            "INSERT INTO {schema}.batch_items (id, val) VALUES ('script-1', 50);
             INSERT INTO {schema}.batch_items (id, val) VALUES ('a', 51);"
                .to_owned(),
        )
        .await
        .expect_err("second statement in script must fail");
    assert!(matches!(script_err, StorageError::Driver { .. }));
    assert_eq!(
        writer
            .count(SqlStatement::new(
                "SELECT count(*) FROM {schema}.batch_items WHERE id = ?1",
                vec![SqlValue::Text("script-1".to_owned())],
            ))
            .await
            .expect("count after failed script"),
        0
    );

    drop(writer);
    drop(sql);
    drop(stores);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn explicit_transactions_commit_rollback_savepoint_and_drop_cleanup() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("sql_tx");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");
    let stores = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
    );
    take_test_claim(&stores, "sql-tx", "test-holder").await;
    let sql = stores.sql_access();

    {
        let mut writer = sql.writer().await.expect("writer");
        writer
            .execute_script(
                "CREATE TABLE {schema}.tx_items (id TEXT PRIMARY KEY, val BIGINT NOT NULL);"
                    .to_owned(),
            )
            .await
            .expect("create tx_items");

        // Stray COMMIT/ROLLBACK outside a transaction fails cleanly.
        assert!(matches!(
            writer.execute(SqlStatement::new("COMMIT", vec![])).await,
            Err(StorageError::Transaction { .. })
        ));
        assert!(matches!(
            writer.execute(SqlStatement::new("ROLLBACK", vec![])).await,
            Err(StorageError::Transaction { .. })
        ));

        // 1. BEGIN ... ROLLBACK leaves no row.
        writer
            .execute(SqlStatement::new("BEGIN", vec![]))
            .await
            .expect("begin 1");
        writer
            .execute(SqlStatement::new(
                "INSERT INTO {schema}.tx_items (id, val) VALUES (?1, ?2)",
                vec![
                    SqlValue::Text("rolled-back".to_owned()),
                    SqlValue::Integer(1),
                ],
            ))
            .await
            .expect("insert 1");
        // Visible on the same writer inside the transaction.
        assert_eq!(
            writer
                .count(SqlStatement::new(
                    "SELECT count(*) FROM {schema}.tx_items WHERE id = ?1",
                    vec![SqlValue::Text("rolled-back".to_owned())],
                ))
                .await
                .expect("count inside tx"),
            1
        );
        // Invisible on another reader before commit.
        let mut other_reader = sql.reader().await.expect("other reader");
        assert_eq!(
            other_reader
                .count(SqlStatement::new(
                    "SELECT count(*) FROM {schema}.tx_items WHERE id = ?1",
                    vec![SqlValue::Text("rolled-back".to_owned())],
                ))
                .await
                .expect("other reader count"),
            0
        );
        drop(other_reader);

        // Nested BEGIN is rejected without aborting the outer transaction.
        assert!(matches!(
            writer.execute(SqlStatement::new("BEGIN", vec![])).await,
            Err(StorageError::Transaction { .. })
        ));

        writer
            .execute(SqlStatement::new("ROLLBACK", vec![]))
            .await
            .expect("rollback 1");

        assert_eq!(
            writer
                .count(SqlStatement::new(
                    "SELECT count(*) FROM {schema}.tx_items",
                    vec![],
                ))
                .await
                .expect("count after rollback"),
            0
        );

        // 2. BEGIN ... SAVEPOINT ... ROLLBACK TO ... COMMIT persists only kept rows.
        writer
            .execute(SqlStatement::new("BEGIN IMMEDIATE", vec![]))
            .await
            .expect("begin immediate");
        writer
            .execute(SqlStatement::new(
                "INSERT INTO {schema}.tx_items (id, val) VALUES (?1, ?2)",
                vec![SqlValue::Text("kept".to_owned()), SqlValue::Integer(10)],
            ))
            .await
            .expect("insert kept");
        writer
            .execute(SqlStatement::new("SAVEPOINT sp_a", vec![]))
            .await
            .expect("savepoint");
        writer
            .execute(SqlStatement::new(
                "INSERT INTO {schema}.tx_items (id, val) VALUES (?1, ?2)",
                vec![SqlValue::Text("undone".to_owned()), SqlValue::Integer(20)],
            ))
            .await
            .expect("insert undone");
        writer
            .execute(SqlStatement::new("ROLLBACK TO SAVEPOINT sp_a", vec![]))
            .await
            .expect("rollback to savepoint");
        writer
            .execute(SqlStatement::new("RELEASE SAVEPOINT sp_a", vec![]))
            .await
            .expect("release savepoint");
        writer
            .execute(SqlStatement::new("COMMIT", vec![]))
            .await
            .expect("commit");

        // Aborted transaction (25P02) recovers cleanly after ROLLBACK.
        writer
            .execute(SqlStatement::new("BEGIN", vec![]))
            .await
            .expect("begin for abort recovery");
        let _ = writer
            .execute(SqlStatement::new(
                "INSERT INTO {schema}.tx_items (id, val) VALUES (?1, ?2)",
                vec![SqlValue::Text("kept".to_owned()), SqlValue::Integer(99)],
            ))
            .await
            .expect_err("duplicate PK aborts transaction");
        let aborted_err = writer
            .query_all(SqlStatement::new(
                "SELECT id FROM {schema}.tx_items",
                vec![],
            ))
            .await
            .expect_err("query in aborted tx fails with 25P02");
        assert!(
            matches!(aborted_err, StorageError::Transaction { .. }),
            "expected Transaction(25P02), got {aborted_err:?}"
        );
        writer
            .execute(SqlStatement::new("ROLLBACK", vec![]))
            .await
            .expect("rollback recovers aborted transaction");
    }

    // 3. Dropped writer with an open transaction rolls back and leaves no row.
    {
        let mut writer = sql.writer().await.expect("writer for drop test");
        writer
            .execute(SqlStatement::new("BEGIN", vec![]))
            .await
            .expect("begin before drop");
        writer
            .execute(SqlStatement::new(
                "INSERT INTO {schema}.tx_items (id, val) VALUES (?1, ?2)",
                vec![
                    SqlValue::Text("abandoned".to_owned()),
                    SqlValue::Integer(99),
                ],
            ))
            .await
            .expect("insert abandoned");
        // Drop without COMMIT or ROLLBACK.
    }

    // Acquire a new writer (waits until drop cleanup releases the write gate) and verify only
    // "kept" exists and the pool/connection is healthy for a new write.
    {
        let mut writer = sql.writer().await.expect("writer after abandoned drop");
        let ids = writer
            .query_all(SqlStatement::new(
                "SELECT id FROM {schema}.tx_items ORDER BY id",
                vec![],
            ))
            .await
            .expect("select after drop");
        assert_eq!(ids.len(), 1);
        assert_eq!(ids[0].text("id").unwrap(), "kept");

        writer
            .execute(SqlStatement::new(
                "INSERT INTO {schema}.tx_items (id, val) VALUES (?1, ?2)",
                vec![
                    SqlValue::Text("after-drop".to_owned()),
                    SqlValue::Integer(30),
                ],
            ))
            .await
            .expect("insert after abandoned drop");
    }

    // 4. atomic_unit commits on Ok, rolls back on Err, and refuses bare BEGIN/COMMIT.
    let schema_err_outcome = sql
        .atomic_unit(Box::new(|w| {
            Box::pin(async move {
                w.execute(SqlStatement::new(
                    "INSERT INTO {schema}.tx_items (id, val) VALUES (?1, ?2)",
                    vec![SqlValue::Text("atomic-rb".to_owned()), SqlValue::Integer(5)],
                ))
                .await?;
                Err(StorageError::Internal("abort unit".to_owned()))
            })
        }))
        .await;
    assert!(matches!(schema_err_outcome, Err(StorageError::Internal(_))));

    let bad_begin_outcome = sql
        .atomic_unit(Box::new(|w| {
            Box::pin(async move {
                w.execute(SqlStatement::new("COMMIT", vec![])).await?;
                Ok(Box::new(()) as Box<dyn Any + Send>)
            })
        }))
        .await;
    assert!(matches!(
        bad_begin_outcome,
        Err(StorageError::InvalidInput { .. })
    ));

    let committed = sql
        .atomic_unit(Box::new(|w| {
            Box::pin(async move {
                let n = w
                    .execute(SqlStatement::new(
                        "INSERT INTO {schema}.tx_items (id, val) VALUES (?1, ?2)",
                        vec![SqlValue::Text("atomic-ok".to_owned()), SqlValue::Integer(7)],
                    ))
                    .await?;
                Ok(Box::new(n) as Box<dyn Any + Send>)
            })
        }))
        .await
        .expect("atomic_unit commit");
    assert_eq!(*committed.downcast::<u64>().unwrap(), 1);

    let mut reader = sql.reader().await.expect("final reader");
    let final_ids: Vec<String> = reader
        .query_all(SqlStatement::new(
            "SELECT id FROM {schema}.tx_items ORDER BY id",
            vec![],
        ))
        .await
        .expect("final ids")
        .iter()
        .map(|r| r.text("id").unwrap().to_owned())
        .collect();
    assert_eq!(final_ids, vec!["after-drop", "atomic-ok", "kept"]);

    drop(reader);
    drop(sql);
    drop(stores);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn read_only_store_refuses_writer_and_reader_returns_connection_on_drop() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("sql_ro");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");

    let ro_stores = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadOnly)
            .await
            .expect("open read-only"),
    );
    let ro_sql = ro_stores.sql_access();

    match ro_sql.writer().await {
        Err(StorageError::Unsupported {
            capability,
            operation,
            ..
        }) => {
            assert_eq!(capability, StorageCapability::Sql);
            assert_eq!(operation, "writer");
        }
        Ok(_) => panic!("read-only store must refuse writer()"),
        Err(other) => panic!("expected Unsupported(writer), got {other:?}"),
    }

    match ro_sql
        .atomic_unit(Box::new(|_| {
            Box::pin(async { Ok(Box::new(()) as Box<dyn Any + Send>) })
        }))
        .await
    {
        Err(StorageError::Unsupported {
            capability,
            operation,
            ..
        }) => {
            assert_eq!(capability, StorageCapability::Sql);
            assert_eq!(operation, "atomic_unit");
        }
        other => panic!("expected Unsupported(atomic_unit), got {other:?}"),
    }

    // Reader checks out a pooled connection and returns it to idle on drop.
    assert_eq!(
        ro_stores.pool_status(),
        PoolStatus {
            open: 1,
            idle: 1,
            cap: 4,
        }
    );
    {
        let mut reader = ro_sql.reader().await.expect("ro reader");
        assert_eq!(
            ro_stores.pool_status(),
            PoolStatus {
                open: 1,
                idle: 0,
                cap: 4,
            }
        );
        let n = reader
            .count(SqlStatement::new(
                "SELECT count(*) FROM {schema}.entities",
                vec![],
            ))
            .await
            .expect("ro count");
        assert_eq!(n, 0);
    }
    assert_eq!(
        ro_stores.pool_status(),
        PoolStatus {
            open: 1,
            idle: 1,
            cap: 4,
        },
        "dropping SqlReader must return its pooled connection"
    );

    drop(ro_sql);
    drop(ro_stores);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn second_writer_waits_for_first_bounded_by_checkout_timeout() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("sql_gate");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");
    let stores = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
    );
    take_test_claim(&stores, "sql-gate", "test-holder").await;

    let short_timeout = stores.with_checkout_timeout(Duration::from_millis(150));
    let sql = stores.sql_access();
    let bounded_sql = short_timeout.sql_access();

    // Hold the first writer.
    let first_writer = sql.writer().await.expect("first writer");

    // A reader on the same handle still succeeds concurrently without waiting on the write gate.
    let mut reader = bounded_sql.reader().await.expect("concurrent reader");
    assert_eq!(
        reader
            .count(SqlStatement::new(
                "SELECT count(*) FROM {schema}.entities",
                vec![],
            ))
            .await
            .expect("reader count while writer held"),
        0
    );
    drop(reader);

    // A second writer times out on the write gate after checkout_timeout.
    let started = Instant::now();
    match bounded_sql.writer().await {
        Err(StorageError::Pool { operation, message }) => {
            assert_eq!(operation, "postgres_write_gate");
            assert!(message.contains("write gate"), "{message}");
        }
        Ok(_) => panic!("second writer must not bypass write gate while first is held"),
        Err(other) => panic!("expected Pool(postgres_write_gate), got {other:?}"),
    }
    assert!(
        started.elapsed() >= Duration::from_millis(100),
        "second writer should wait near checkout_timeout before failing"
    );

    // A waiting second writer proceeds as soon as the first writer drops.
    let waiter_sql = Arc::clone(&sql);
    let waiter = tokio::spawn(async move {
        let mut second = waiter_sql
            .writer()
            .await
            .expect("second writer after release");
        second
            .query_scalar(SqlStatement::new("SELECT 1::bigint", vec![]))
            .await
            .expect("scalar on second writer")
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    drop(first_writer);
    let result = tokio::time::timeout(Duration::from_secs(5), waiter)
        .await
        .expect("waiting writer finishes after release")
        .expect("waiter task did not panic");
    assert_sql_value_eq(result.as_ref().unwrap(), &SqlValue::Integer(1));

    // A PgWriteUnit shares the same write gate as SqlAccess::writer().
    let unit = stores.write_unit().await.expect("open write_unit");
    match bounded_sql.writer().await {
        Err(StorageError::Pool { operation, .. }) => {
            assert_eq!(operation, "postgres_write_gate");
        }
        Ok(_) => panic!("sql writer must wait on write gate while write_unit is open"),
        Err(other) => panic!("expected Pool(postgres_write_gate), got {other:?}"),
    }
    drop(unit);

    drop(bounded_sql);
    drop(sql);
    drop(short_timeout);
    drop(stores);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn writer_claim_is_enforced_across_execute_begin_and_execute_batch() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("sql_claim");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");

    let stores_a = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores A"),
    );
    let stores_b = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores B"),
    );

    {
        let tx = admin
            .write_transaction("setup_claim_probe")
            .await
            .expect("setup tx");
        tx.batch_execute(&format!(
            "CREATE TABLE \"{schema}\".claim_probe (id TEXT PRIMARY KEY);"
        ))
        .await
        .expect("create claim_probe");
        tx.commit().await.expect("commit claim_probe");
    }

    let sql_a = stores_a.sql_access();

    // Handle A claims the project with a short lease, then handle B takes over after expiry.
    stores_a
        .take_writer_claim("proj-sql", "host-a", Duration::from_millis(120))
        .await
        .expect("A takes claim");

    // Acquire a writer on A *before* expiry so we test the in-transaction claim check on BEGIN.
    let mut writer_a = sql_a.writer().await.expect("writer A while claim held");

    tokio::time::sleep(Duration::from_millis(200)).await;
    stores_b
        .take_writer_claim("proj-sql", "host-b", Duration::from_secs(10))
        .await
        .expect("B takes expired claim");

    // BEGIN on writer_a must verify the claim right after BEGIN and refuse with Conflict.
    let begin_err = writer_a
        .execute(SqlStatement::new("BEGIN", vec![]))
        .await
        .expect_err("BEGIN must fail when writer claim was lost");
    assert!(
        matches!(begin_err, StorageError::Conflict { .. }),
        "expected Conflict on lost claim at BEGIN, got {begin_err:?}"
    );
    assert!(stores_a.writer_claim_status().is_lost());

    // Subsequent execute and execute_batch on writer_a also refuse without writing.
    let exec_err = writer_a
        .execute(SqlStatement::new(
            "INSERT INTO {schema}.claim_probe (id) VALUES (?1)",
            vec![SqlValue::Text("ghost".to_owned())],
        ))
        .await
        .expect_err("execute must fail when claim lost");
    assert!(matches!(exec_err, StorageError::Conflict { .. }));

    let batch_err = writer_a
        .execute_batch(vec![SqlStatement::new(
            "INSERT INTO {schema}.claim_probe (id) VALUES (?1)",
            vec![SqlValue::Text("ghost-batch".to_owned())],
        )])
        .await
        .expect_err("execute_batch must fail when claim lost");
    assert!(matches!(batch_err, StorageError::Conflict { .. }));
    drop(writer_a);

    // Acquiring a fresh writer on A refuses immediately now that the claim is marked lost.
    assert!(matches!(
        sql_a.writer().await,
        Err(StorageError::Conflict { .. })
    ));

    // Handle B still writes cleanly and no ghost rows from A exist.
    let sql_b = stores_b.sql_access();
    let mut writer_b = sql_b.writer().await.expect("writer B");
    writer_b
        .execute(SqlStatement::new(
            "INSERT INTO {schema}.claim_probe (id) VALUES (?1)",
            vec![SqlValue::Text("from-b".to_owned())],
        ))
        .await
        .expect("B writes");
    assert_eq!(
        writer_b
            .count(SqlStatement::new(
                "SELECT count(*) FROM {schema}.claim_probe",
                vec![],
            ))
            .await
            .expect("count"),
        1
    );
    drop(writer_b);

    stores_b
        .release_writer_claim()
        .await
        .expect("release B claim");
    drop(sql_a);
    drop(sql_b);
    drop(stores_a);
    drop(stores_b);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn error_mappings_match_sqlite_and_never_leak_params_or_url() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("sql_errs");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");
    let stores = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
    );
    take_test_claim(&stores, "sql-errs", "test-holder").await;

    let sqlite_backend = temp_sqlite_backend();
    let sqlite_sql = sqlite_backend.sql();
    let pg_sql = stores.sql_access();

    let raw_url = std::env::var("KHIVE_TEST_POSTGRES_URL").ok();

    run_shared_error_mapping_suite(sqlite_sql.as_ref(), None).await;
    run_shared_error_mapping_suite(pg_sql.as_ref(), raw_url.as_deref()).await;

    // Also verify schema rendering errors map to InvalidInput without leaking values.
    let mut reader = pg_sql.reader().await.expect("reader");
    let bare_err = reader
        .query_all(SqlStatement::new(
            "SELECT * FROM {schema}.err_parent WHERE id = ?",
            vec![SqlValue::Text("secret-render-canary".to_owned())],
        ))
        .await
        .expect_err("bare '?' must refuse");
    assert!(matches!(
        bare_err,
        StorageError::InvalidInput {
            capability: StorageCapability::Sql,
            ..
        }
    ));
    assert!(!bare_err.to_string().contains("secret-render-canary"));

    drop(reader);
    drop(pg_sql);
    drop(stores);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn explain_returns_text_plan_rows_on_reader_and_writer() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("sql_explain");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");
    let stores = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
    );
    take_test_claim(&stores, "sql-explain", "test-holder").await;
    let sql = stores.sql_access();

    let mut writer = sql.writer().await.expect("writer");
    let writer_plan = writer
        .explain(SqlStatement::new(
            "SELECT id, name FROM {schema}.entities WHERE namespace = ?1 AND kind = ?2",
            vec![
                SqlValue::Text("local".to_owned()),
                SqlValue::Text("concept".to_owned()),
            ],
        ))
        .await
        .expect("writer explain");
    assert!(
        !writer_plan.is_empty(),
        "EXPLAIN on writer must return at least one plan row"
    );
    for row in &writer_plan {
        assert!(
            matches!(row.columns.first().map(|c| &c.value), Some(SqlValue::Text(s)) if !s.is_empty()),
            "expected non-empty Text plan row, got {row:?}"
        );
    }
    drop(writer);

    let mut reader = sql.reader().await.expect("reader");
    let reader_plan = reader
        .explain(SqlStatement::new(
            "SELECT id FROM {schema}.entities WHERE id = ?1",
            vec![SqlValue::Text("e1".to_owned())],
        ))
        .await
        .expect("reader explain");
    assert!(
        !reader_plan.is_empty(),
        "EXPLAIN on reader must return at least one plan row"
    );
    for row in &reader_plan {
        assert!(
            matches!(row.columns.first().map(|c| &c.value), Some(SqlValue::Text(s)) if !s.is_empty()),
            "expected non-empty Text plan row, got {row:?}"
        );
    }

    drop(reader);
    drop(sql);
    drop(stores);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn schema_and_numbered_placeholders_run_unchanged_across_both_backends() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("sql_tpl");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");
    let stores = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
    );
    take_test_claim(&stores, "sql-tpl", "test-holder").await;
    let sqlite_backend = temp_sqlite_backend();

    async fn check_template(access: &dyn SqlAccess) -> Vec<SqlRow> {
        let mut w = access.writer().await.expect("writer");
        w.execute_script(pack_script(
            access,
            "CREATE TABLE {schema}.tpl_probe (k TEXT PRIMARY KEY, v TEXT NOT NULL);",
        ))
        .await
        .expect("create tpl_probe");
        w.execute(pack_stmt(
            access,
            "INSERT INTO {schema}.tpl_probe (k, v) VALUES (?1, ?2)",
            vec![
                SqlValue::Text("k1".to_owned()),
                SqlValue::Text("v1".to_owned()),
            ],
        ))
        .await
        .expect("insert tpl_probe");
        drop(w);

        let mut r = access.reader().await.expect("reader");
        r.query_all(pack_stmt(
            access,
            "SELECT k, v FROM {schema}.tpl_probe WHERE k = ?1 AND v = ?2",
            vec![
                SqlValue::Text("k1".to_owned()),
                SqlValue::Text("v1".to_owned()),
            ],
        ))
        .await
        .expect("select tpl_probe")
    }

    let sqlite_rows = check_template(sqlite_backend.sql().as_ref()).await;
    let pg_rows = check_template(stores.sql_access().as_ref()).await;
    assert_rows_eq(&pg_rows, &sqlite_rows);
    assert_eq!(pg_rows.len(), 1);
    assert_eq!(pg_rows[0].text("k").unwrap(), "k1");
    assert_eq!(pg_rows[0].text("v").unwrap(), "v1");

    drop(stores);
    drop_schema(&mut admin).await;
}

fn assert_not_taken_conflict(err: StorageError, expected_op: &str) {
    match err {
        StorageError::Conflict {
            capability,
            operation,
            message,
        } => {
            assert_eq!(capability, StorageCapability::Sql);
            assert_eq!(
                operation, expected_op,
                "expected operation '{expected_op}', got '{operation}' ({message})"
            );
            assert!(
                message.contains("has not taken"),
                "expected not-taken wording in message: {message}"
            );
            assert!(
                !message.to_ascii_lowercase().contains("lost"),
                "expected not-taken error rather than lost: {message}"
            );
        }
        other => panic!("expected Conflict for untaken claim ({expected_op}), got {other:?}"),
    }
}

#[tokio::test]
async fn unclaimed_read_write_handle_refuses_writes_and_allows_reads() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("sql_unclaimed");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");

    {
        let tx = admin
            .write_transaction("setup_unclaimed_probe")
            .await
            .expect("setup tx");
        tx.batch_execute(&format!(
            "CREATE TABLE \"{schema}\".unclaimed_probe (id TEXT PRIMARY KEY); \
             INSERT INTO \"{schema}\".unclaimed_probe (id) VALUES ('seed');"
        ))
        .await
        .expect("create and seed unclaimed_probe");
        tx.commit().await.expect("commit setup");
    }

    let stores = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open read-write stores"),
    );
    assert_eq!(stores.writer_claim_status(), WriterClaimStatus::None);
    let sql = stores.sql_access();

    // Fresh unclaimed read-write handle refuses writer() and atomic_unit() before touching the DB.
    let writer_err = sql
        .writer()
        .await
        .err()
        .expect("unclaimed handle must refuse writer()");
    assert_not_taken_conflict(writer_err, "writer");

    let atomic_err = sql
        .atomic_unit(Box::new(|w| {
            Box::pin(async move {
                w.execute(SqlStatement::new(
                    "INSERT INTO {schema}.unclaimed_probe (id) VALUES (?1)",
                    vec![SqlValue::Text("from-atomic".to_owned())],
                ))
                .await?;
                Ok(Box::new(()) as Box<dyn Any + Send>)
            })
        }))
        .await
        .expect_err("unclaimed handle must refuse atomic_unit()");
    assert_not_taken_conflict(atomic_err, "atomic_unit");

    // Reads on the unclaimed handle succeed.
    let mut reader = sql.reader().await.expect("reader on unclaimed handle");
    let rows = reader
        .query_all(SqlStatement::new(
            "SELECT id FROM {schema}.unclaimed_probe ORDER BY id",
            vec![],
        ))
        .await
        .expect("read on unclaimed handle");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].text("id").unwrap(), "seed");
    drop(reader);

    // An already-acquired writer whose handle releases its claim (returning to unclaimed status)
    // refuses execute, execute_batch, execute_script, and BEGIN without modifying the table.
    take_test_claim(&stores, "sql-unclaimed-release", "test-holder").await;
    let mut writer = sql.writer().await.expect("writer while claim held");
    stores
        .release_writer_claim()
        .await
        .expect("release claim while writer held");
    assert_eq!(stores.writer_claim_status(), WriterClaimStatus::None);

    let exec_err = writer
        .execute(SqlStatement::new(
            "INSERT INTO {schema}.unclaimed_probe (id) VALUES (?1)",
            vec![SqlValue::Text("from-exec".to_owned())],
        ))
        .await
        .expect_err("execute must refuse on unclaimed handle");
    assert_not_taken_conflict(exec_err, "execute");

    let batch_err = writer
        .execute_batch(vec![SqlStatement::new(
            "INSERT INTO {schema}.unclaimed_probe (id) VALUES (?1)",
            vec![SqlValue::Text("from-batch".to_owned())],
        )])
        .await
        .expect_err("execute_batch must refuse on unclaimed handle");
    assert_not_taken_conflict(batch_err, "execute_batch");

    let script_err = writer
        .execute_script(
            "INSERT INTO {schema}.unclaimed_probe (id) VALUES ('from-script');".to_owned(),
        )
        .await
        .expect_err("execute_script must refuse on unclaimed handle");
    assert_not_taken_conflict(script_err, "execute_script");

    let begin_err = writer
        .execute(SqlStatement::new("BEGIN", vec![]))
        .await
        .expect_err("BEGIN must refuse on unclaimed handle");
    assert_not_taken_conflict(begin_err, "execute");

    // Reads through both the writer and a fresh reader still work, and the table is unchanged.
    let writer_rows = writer
        .query_all(SqlStatement::new(
            "SELECT id FROM {schema}.unclaimed_probe ORDER BY id",
            vec![],
        ))
        .await
        .expect("writer read on unclaimed handle");
    assert_eq!(writer_rows.len(), 1);
    assert_eq!(writer_rows[0].text("id").unwrap(), "seed");
    drop(writer);

    let mut reader = sql.reader().await.expect("reader after refused writes");
    let reader_rows = reader
        .query_all(SqlStatement::new(
            "SELECT id FROM {schema}.unclaimed_probe ORDER BY id",
            vec![],
        ))
        .await
        .expect("reader query after refused writes");
    assert_eq!(reader_rows.len(), 1);
    assert_eq!(reader_rows[0].text("id").unwrap(), "seed");
    drop(reader);

    assert_eq!(
        count(
            &mut admin,
            &format!("SELECT count(*) FROM \"{schema}\".unclaimed_probe")
        )
        .await,
        1
    );

    drop(sql);
    drop(stores);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn numeric_decoding_rules_cover_integers_exact_floats_and_refusals() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("sql_numeric");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");
    let stores = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
    );
    let sql = stores.sql_access();
    let mut reader = sql.reader().await.expect("reader");

    // Integer NUMERIC values (no fractional digits, within i64 range).
    for (expr, expected) in [
        ("SELECT 0::numeric", SqlValue::Integer(0)),
        ("SELECT 42::numeric", SqlValue::Integer(42)),
        ("SELECT (-42)::numeric", SqlValue::Integer(-42)),
        (
            "SELECT 9223372036854775807::numeric",
            SqlValue::Integer(i64::MAX),
        ),
        (
            "SELECT (-9223372036854775808)::numeric",
            SqlValue::Integer(i64::MIN),
        ),
        ("SELECT NULL::numeric", SqlValue::Null),
    ] {
        let val = reader
            .query_scalar(SqlStatement::new(expr, vec![]))
            .await
            .expect(expr)
            .expect("scalar present");
        assert_sql_value_eq(&val, &expected);
    }

    // Fractional NUMERIC values whose canonical decimal text round-trips through f64.
    for (expr, expected) in [
        ("SELECT 0.0::numeric", SqlValue::Float(0.0)),
        ("SELECT 1.5::numeric", SqlValue::Float(1.5)),
        ("SELECT 1.5000000000000000::numeric", SqlValue::Float(1.5)),
        ("SELECT 15.0000000000000000::numeric", SqlValue::Float(15.0)),
        ("SELECT (-0.0005)::numeric", SqlValue::Float(-0.0005)),
        ("SELECT 0.1::numeric", SqlValue::Float(0.1)),
        (
            "SELECT AVG(v) FROM (VALUES (10::bigint), (20::bigint)) AS t(v)",
            SqlValue::Float(15.0),
        ),
        (
            "SELECT AVG(v) FROM (VALUES (1::bigint), (2::bigint)) AS t(v)",
            SqlValue::Float(1.5),
        ),
    ] {
        let val = reader
            .query_scalar(SqlStatement::new(expr, vec![]))
            .await
            .expect(expr)
            .expect("scalar present");
        assert_sql_value_eq(&val, &expected);
    }

    // Overflowing integers, precision-losing decimals, and special NUMERIC values refuse.
    for expr in [
        "SELECT 9223372036854775808::numeric AS num_col",
        "SELECT (-9223372036854775809)::numeric AS num_col",
        "SELECT 12345678901234567890.123456::numeric AS num_col",
        "SELECT 0.1234567890123456789::numeric AS num_col",
        "SELECT 'NaN'::numeric AS num_col",
        "SELECT 'Infinity'::numeric AS num_col",
        "SELECT '-Infinity'::numeric AS num_col",
    ] {
        let err = reader
            .query_row(SqlStatement::new(expr, vec![]))
            .await
            .expect_err(&format!("lossy/special numeric must refuse: {expr}"));
        match err {
            StorageError::Unsupported {
                capability,
                message,
                ..
            } => {
                assert_eq!(capability, StorageCapability::Sql);
                assert!(
                    message.contains("num_col") && message.contains("numeric"),
                    "expected column and numeric type in message, got {message}"
                );
            }
            other => panic!("expected Unsupported for {expr}, got {other:?}"),
        }
    }

    drop(reader);
    drop(sql);
    drop(stores);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn date_and_time_columns_decode_to_iso_text() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("sql_datetime");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");
    let stores = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
    );
    take_test_claim(&stores, "sql-datetime", "test-holder").await;
    let sql = stores.sql_access();

    let mut writer = sql.writer().await.expect("writer");
    writer
        .execute_script(
            "CREATE TABLE {schema}.dt_probe (
                id TEXT PRIMARY KEY,
                d DATE,
                t TIME
            );
            INSERT INTO {schema}.dt_probe (id, d, t) VALUES
                ('whole', DATE '2026-12-11', TIME '14:30:05'),
                ('micros', DATE '2000-01-02', TIME '09:05:01.123456'),
                ('nulls', NULL, NULL);"
                .to_owned(),
        )
        .await
        .expect("create and populate dt_probe");
    drop(writer);

    let mut reader = sql.reader().await.expect("reader");
    let rows = reader
        .query_all(SqlStatement::new(
            "SELECT id, d, t FROM {schema}.dt_probe ORDER BY id",
            vec![],
        ))
        .await
        .expect("select dt_probe");
    assert_eq!(rows.len(), 3);

    // micros
    assert_eq!(rows[0].text("id").unwrap(), "micros");
    assert_sql_value_eq(
        rows[0].get("d").unwrap(),
        &SqlValue::Text("2000-01-02".to_owned()),
    );
    assert_sql_value_eq(
        rows[0].get("t").unwrap(),
        &SqlValue::Text("09:05:01.123456".to_owned()),
    );

    // nulls
    assert_eq!(rows[1].text("id").unwrap(), "nulls");
    assert_sql_value_eq(rows[1].get("d").unwrap(), &SqlValue::Null);
    assert_sql_value_eq(rows[1].get("t").unwrap(), &SqlValue::Null);

    // whole
    assert_eq!(rows[2].text("id").unwrap(), "whole");
    assert_sql_value_eq(
        rows[2].get("d").unwrap(),
        &SqlValue::Text("2026-12-11".to_owned()),
    );
    assert_sql_value_eq(
        rows[2].get("t").unwrap(),
        &SqlValue::Text("14:30:05".to_owned()),
    );

    drop(reader);
    drop(sql);
    drop(stores);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn one_dimensional_text_int8_and_uuid_arrays_decode_to_json_arrays() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("sql_arrays");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");
    let stores = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
    );
    take_test_claim(&stores, "sql-arrays", "test-holder").await;
    let sql = stores.sql_access();

    let u1 = Uuid::new_v4();
    let u2 = Uuid::new_v4();

    let mut writer = sql.writer().await.expect("writer");
    writer
        .execute_script(format!(
            "CREATE TABLE {{schema}}.arr_probe (
                id TEXT PRIMARY KEY,
                texts TEXT[],
                ints BIGINT[],
                uuids UUID[]
            );
            INSERT INTO {{schema}}.arr_probe (id, texts, ints, uuids) VALUES
                ('populated', ARRAY['alpha', NULL, 'beta']::text[], ARRAY[-5, 0, NULL, 9223372036854775807]::bigint[], ARRAY['{u1}'::uuid, NULL, '{u2}'::uuid]),
                ('empty', ARRAY[]::text[], ARRAY[]::bigint[], ARRAY[]::uuid[]),
                ('nulls', NULL, NULL, NULL);"
        ))
        .await
        .expect("create and populate arr_probe");
    drop(writer);

    let mut reader = sql.reader().await.expect("reader");
    let rows = reader
        .query_all(SqlStatement::new(
            "SELECT id, texts, ints, uuids FROM {schema}.arr_probe ORDER BY id",
            vec![],
        ))
        .await
        .expect("select arr_probe");
    assert_eq!(rows.len(), 3);

    // empty
    assert_eq!(rows[0].text("id").unwrap(), "empty");
    assert_sql_value_eq(rows[0].get("texts").unwrap(), &SqlValue::Json(json!([])));
    assert_sql_value_eq(rows[0].get("ints").unwrap(), &SqlValue::Json(json!([])));
    assert_sql_value_eq(rows[0].get("uuids").unwrap(), &SqlValue::Json(json!([])));

    // nulls
    assert_eq!(rows[1].text("id").unwrap(), "nulls");
    assert_sql_value_eq(rows[1].get("texts").unwrap(), &SqlValue::Null);
    assert_sql_value_eq(rows[1].get("ints").unwrap(), &SqlValue::Null);
    assert_sql_value_eq(rows[1].get("uuids").unwrap(), &SqlValue::Null);

    // populated
    assert_eq!(rows[2].text("id").unwrap(), "populated");
    assert_sql_value_eq(
        rows[2].get("texts").unwrap(),
        &SqlValue::Json(json!(["alpha", null, "beta"])),
    );
    assert_sql_value_eq(
        rows[2].get("ints").unwrap(),
        &SqlValue::Json(json!([-5, 0, null, i64::MAX])),
    );
    assert_sql_value_eq(
        rows[2].get("uuids").unwrap(),
        &SqlValue::Json(json!([u1.to_string(), null, u2.to_string()])),
    );

    // Multi-dimensional arrays and unsupported element array types refuse with Unsupported.
    for (expr, expected_type) in [
        (
            "SELECT ARRAY[['a', 'b'], ['c', 'd']]::text[][] AS arr_col",
            "_text",
        ),
        (
            "SELECT ARRAY[[1, 2], [3, 4]]::bigint[][] AS arr_col",
            "_int8",
        ),
        (
            &format!("SELECT ARRAY[ARRAY['{u1}'::uuid], ARRAY['{u2}'::uuid]] AS arr_col"),
            "_uuid",
        ),
        ("SELECT ARRAY[1, 2, 3]::int4[] AS arr_col", "_int4"),
    ] {
        let err = reader
            .query_row(SqlStatement::new(expr, vec![]))
            .await
            .expect_err(&format!("unsupported array must refuse: {expr}"));
        match err {
            StorageError::Unsupported {
                capability,
                message,
                ..
            } => {
                assert_eq!(capability, StorageCapability::Sql);
                assert!(
                    message.contains("arr_col") && message.contains(expected_type),
                    "expected column and type {expected_type} in message, got {message}"
                );
            }
            other => panic!("expected Unsupported for {expr}, got {other:?}"),
        }
    }

    drop(reader);
    drop(sql);
    drop(stores);
    drop_schema(&mut admin).await;
}

struct SharedAggregateOutputs {
    empty_row: SqlRow,
    populated_row: SqlRow,
    avg_empty: Option<SqlValue>,
    avg_whole: Option<SqlValue>,
    avg_half: Option<SqlValue>,
}

async fn run_shared_aggregates_suite(access: &dyn SqlAccess) -> SharedAggregateOutputs {
    let mut writer = access.writer().await.expect("writer");
    let ddl = match access.dialect() {
        SqlDialect::Postgres => {
            "CREATE TABLE {schema}.agg_items (id BIGINT PRIMARY KEY, n BIGINT);"
        }
        SqlDialect::Sqlite => "CREATE TABLE agg_items (id INTEGER PRIMARY KEY, n INTEGER);",
    };
    writer
        .execute_script(ddl.to_owned())
        .await
        .expect("create agg_items");
    drop(writer);

    let agg_sql =
        "SELECT COUNT(*), SUM(n), MAX(n), MIN(n), COALESCE(SUM(n), 0) FROM {schema}.agg_items";

    let mut reader = access.reader().await.expect("reader on empty");
    let empty_row = reader
        .query_row(pack_stmt(access, agg_sql, vec![]))
        .await
        .expect("aggregates on empty table")
        .expect("aggregate row present");
    let avg_empty = reader
        .query_scalar(pack_stmt(
            access,
            "SELECT AVG(n) FROM {schema}.agg_items",
            vec![],
        ))
        .await
        .expect("avg on empty table");
    drop(reader);

    let mut writer = access.writer().await.expect("writer insert");
    for (id, n) in [(1, Some(10)), (2, Some(25)), (3, Some(-5)), (4, None)] {
        writer
            .execute(pack_stmt(
                access,
                "INSERT INTO {schema}.agg_items (id, n) VALUES (?1, ?2)",
                vec![
                    SqlValue::Integer(id),
                    n.map_or(SqlValue::Null, SqlValue::Integer),
                ],
            ))
            .await
            .expect("insert agg item");
    }
    drop(writer);

    let mut reader = access.reader().await.expect("reader on populated");
    let populated_row = reader
        .query_row(pack_stmt(access, agg_sql, vec![]))
        .await
        .expect("aggregates on populated table")
        .expect("aggregate row present");
    let avg_whole = reader
        .query_scalar(pack_stmt(
            access,
            "SELECT AVG(n) FROM {schema}.agg_items WHERE id IN (1, 2, 3)",
            vec![],
        ))
        .await
        .expect("avg whole");
    let avg_half = reader
        .query_scalar(pack_stmt(
            access,
            "SELECT AVG(n) FROM {schema}.agg_items WHERE id IN (1, 2)",
            vec![],
        ))
        .await
        .expect("avg half");
    drop(reader);

    SharedAggregateOutputs {
        empty_row,
        populated_row,
        avg_empty,
        avg_whole,
        avg_half,
    }
}

fn assert_row_values_eq(actual: &SqlRow, expected: &SqlRow) {
    assert_eq!(
        actual.columns.len(),
        expected.columns.len(),
        "column count mismatch: actual={actual:?}, expected={expected:?}"
    );
    for (a_col, e_col) in actual.columns.iter().zip(expected.columns.iter()) {
        assert_sql_value_eq(&a_col.value, &e_col.value);
    }
}

#[tokio::test]
async fn shared_bigint_aggregates_match_sqlite() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("sql_agg");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");
    let stores = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
    );
    take_test_claim(&stores, "sql-agg", "test-holder").await;

    let sqlite_backend = temp_sqlite_backend();
    let sqlite_out = run_shared_aggregates_suite(sqlite_backend.sql().as_ref()).await;
    let pg_out = run_shared_aggregates_suite(stores.sql_access().as_ref()).await;

    assert_row_values_eq(&pg_out.empty_row, &sqlite_out.empty_row);
    assert_sql_value_eq(&pg_out.empty_row.columns[0].value, &SqlValue::Integer(0));
    assert_sql_value_eq(&pg_out.empty_row.columns[1].value, &SqlValue::Null);
    assert_sql_value_eq(&pg_out.empty_row.columns[2].value, &SqlValue::Null);
    assert_sql_value_eq(&pg_out.empty_row.columns[3].value, &SqlValue::Null);
    assert_sql_value_eq(&pg_out.empty_row.columns[4].value, &SqlValue::Integer(0));

    assert_row_values_eq(&pg_out.populated_row, &sqlite_out.populated_row);
    assert_sql_value_eq(
        &pg_out.populated_row.columns[0].value,
        &SqlValue::Integer(4),
    );
    assert_sql_value_eq(
        &pg_out.populated_row.columns[1].value,
        &SqlValue::Integer(30),
    );
    assert_sql_value_eq(
        &pg_out.populated_row.columns[2].value,
        &SqlValue::Integer(25),
    );
    assert_sql_value_eq(
        &pg_out.populated_row.columns[3].value,
        &SqlValue::Integer(-5),
    );
    assert_sql_value_eq(
        &pg_out.populated_row.columns[4].value,
        &SqlValue::Integer(30),
    );

    assert_sql_value_eq(
        pg_out.avg_empty.as_ref().unwrap(),
        sqlite_out.avg_empty.as_ref().unwrap(),
    );
    assert_sql_value_eq(pg_out.avg_empty.as_ref().unwrap(), &SqlValue::Null);

    assert_sql_value_eq(
        pg_out.avg_whole.as_ref().unwrap(),
        sqlite_out.avg_whole.as_ref().unwrap(),
    );
    assert_sql_value_eq(pg_out.avg_whole.as_ref().unwrap(), &SqlValue::Float(10.0));

    assert_sql_value_eq(
        pg_out.avg_half.as_ref().unwrap(),
        sqlite_out.avg_half.as_ref().unwrap(),
    );
    assert_sql_value_eq(pg_out.avg_half.as_ref().unwrap(), &SqlValue::Float(17.5));

    drop(stores);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn bool_columns_decode_to_sql_value_bool() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("sql_bool");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");
    let stores = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
    );
    take_test_claim(&stores, "sql-bool", "test-holder").await;
    let sql = stores.sql_access();

    let mut writer = sql.writer().await.expect("writer");
    writer
        .execute_script(
            "CREATE TABLE {schema}.bool_probe (id TEXT PRIMARY KEY, flag BOOLEAN);
             INSERT INTO {schema}.bool_probe (id, flag) VALUES
                 ('a_true', TRUE),
                 ('b_false', FALSE),
                 ('c_null', NULL);"
                .to_owned(),
        )
        .await
        .expect("create and populate bool_probe");
    drop(writer);

    let mut reader = sql.reader().await.expect("reader");
    let rows = reader
        .query_all(SqlStatement::new(
            "SELECT id, flag FROM {schema}.bool_probe ORDER BY id",
            vec![],
        ))
        .await
        .expect("select bool_probe");
    assert_eq!(rows.len(), 3);
    assert!(matches!(rows[0].get("flag"), Some(SqlValue::Bool(true))));
    assert!(matches!(rows[1].get("flag"), Some(SqlValue::Bool(false))));
    assert!(matches!(rows[2].get("flag"), Some(SqlValue::Null)));

    let expr_row = reader
        .query_row(SqlStatement::new(
            "SELECT TRUE AS t, FALSE AS f, NULL::boolean AS n",
            vec![],
        ))
        .await
        .expect("select boolean expressions")
        .expect("row present");
    assert!(matches!(expr_row.get("t"), Some(SqlValue::Bool(true))));
    assert!(matches!(expr_row.get("f"), Some(SqlValue::Bool(false))));
    assert!(matches!(expr_row.get("n"), Some(SqlValue::Null)));

    drop(reader);
    drop(sql);
    drop(stores);
    drop_schema(&mut admin).await;
}

fn assert_script_tx_refusal(err: StorageError, expected_keyword: &str) {
    match err {
        StorageError::InvalidInput {
            capability,
            operation,
            message,
        } => {
            assert_eq!(capability, StorageCapability::Sql);
            assert_eq!(operation, "execute_script");
            assert!(
                message.contains(expected_keyword),
                "expected keyword {expected_keyword:?} in refusal message, got {message}"
            );
        }
        other => panic!(
            "expected InvalidInput(execute_script) naming {expected_keyword:?}, got {other:?}"
        ),
    }
}

#[tokio::test]
async fn execute_script_refuses_tx_control_inside_explicit_transaction_without_breaking_it() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("sql_sc_tx");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");
    let stores = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
    );
    take_test_claim(&stores, "sql-sc-tx", "test-holder").await;
    let sql = stores.sql_access();

    let mut writer = sql.writer().await.expect("writer");
    writer
        .execute_script("CREATE TABLE {schema}.script_tx_probe (id TEXT PRIMARY KEY);".to_owned())
        .await
        .expect("create table");

    writer
        .execute(SqlStatement::new("BEGIN", vec![]))
        .await
        .expect("begin explicit tx");
    writer
        .execute(SqlStatement::new(
            "INSERT INTO {schema}.script_tx_probe (id) VALUES (?1)",
            vec![SqlValue::Text("before".to_owned())],
        ))
        .await
        .expect("insert before refusal");

    let err = writer
        .execute_script(
            "COMMIT; INSERT INTO {schema}.script_tx_probe (id) VALUES ('escaped');".to_owned(),
        )
        .await
        .expect_err("execute_script must refuse COMMIT inside explicit tx");
    assert_script_tx_refusal(err, "COMMIT");

    // The explicit transaction is still open (uncommitted to other readers) and still usable.
    let mut other_reader = sql.reader().await.expect("other reader");
    assert_eq!(
        other_reader
            .count(SqlStatement::new(
                "SELECT count(*) FROM {schema}.script_tx_probe",
                vec![],
            ))
            .await
            .expect("count on other reader before commit"),
        0
    );
    drop(other_reader);

    writer
        .execute(SqlStatement::new(
            "INSERT INTO {schema}.script_tx_probe (id) VALUES (?1)",
            vec![SqlValue::Text("after".to_owned())],
        ))
        .await
        .expect("insert after refusal inside same explicit tx");

    writer
        .execute(SqlStatement::new("COMMIT", vec![]))
        .await
        .expect("commit explicit tx");
    drop(writer);

    let mut reader = sql.reader().await.expect("reader after commit");
    let ids: Vec<String> = reader
        .query_all(SqlStatement::new(
            "SELECT id FROM {schema}.script_tx_probe ORDER BY id",
            vec![],
        ))
        .await
        .expect("select committed ids")
        .iter()
        .map(|row| row.text("id").unwrap().to_owned())
        .collect();
    assert_eq!(ids, vec!["after", "before"]);

    drop(reader);
    drop(sql);
    drop(stores);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn execute_script_refuses_tx_control_inside_atomic_unit_and_rolls_back() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("sql_sc_au");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");
    let stores = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
    );
    take_test_claim(&stores, "sql-sc-au", "test-holder").await;
    let sql = stores.sql_access();

    {
        let mut writer = sql.writer().await.expect("writer");
        writer
            .execute_script(
                "CREATE TABLE {schema}.script_au_probe (id TEXT PRIMARY KEY);".to_owned(),
            )
            .await
            .expect("create table");
    }

    let err = sql
        .atomic_unit(Box::new(|w| {
            Box::pin(async move {
                w.execute(SqlStatement::new(
                    "INSERT INTO {schema}.script_au_probe (id) VALUES (?1)",
                    vec![SqlValue::Text("before".to_owned())],
                ))
                .await?;
                w.execute_script(
                    "COMMIT; INSERT INTO {schema}.script_au_probe (id) VALUES ('escaped');"
                        .to_owned(),
                )
                .await?;
                Ok(Box::new(()) as Box<dyn Any + Send>)
            })
        }))
        .await
        .expect_err("atomic_unit must fail on execute_script with COMMIT");
    assert_script_tx_refusal(err, "COMMIT");

    let mut reader = sql.reader().await.expect("reader");
    assert_eq!(
        reader
            .count(SqlStatement::new(
                "SELECT count(*) FROM {schema}.script_au_probe",
                vec![],
            ))
            .await
            .expect("count after rolled-back atomic_unit"),
        0
    );

    drop(reader);
    drop(sql);
    drop(stores);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn execute_script_refuses_tx_control_at_top_level_without_persisting() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("sql_sc_top");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");
    let stores = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
    );
    take_test_claim(&stores, "sql-sc-top", "test-holder").await;
    let sql = stores.sql_access();

    let mut writer = sql.writer().await.expect("writer");
    writer
        .execute_script("CREATE TABLE {schema}.script_top_probe (id TEXT PRIMARY KEY);".to_owned())
        .await
        .expect("create table");

    for (script, expected_keyword) in [
        (
            "INSERT INTO {schema}.script_top_probe (id) VALUES ('x'); COMMIT; INSERT INTO {schema}.script_top_probe (id) VALUES ('y');",
            "COMMIT",
        ),
        (
            "BEGIN; INSERT INTO {schema}.script_top_probe (id) VALUES ('x');",
            "BEGIN",
        ),
        (
            "START TRANSACTION; INSERT INTO {schema}.script_top_probe (id) VALUES ('x');",
            "START TRANSACTION",
        ),
        (
            "INSERT INTO {schema}.script_top_probe (id) VALUES ('x'); END;",
            "END",
        ),
        (
            "INSERT INTO {schema}.script_top_probe (id) VALUES ('x'); ROLLBACK;",
            "ROLLBACK",
        ),
        (
            "INSERT INTO {schema}.script_top_probe (id) VALUES ('x'); ROLLBACK TO sp1;",
            "ROLLBACK",
        ),
        (
            "INSERT INTO {schema}.script_top_probe (id) VALUES ('x'); ABORT;",
            "ABORT",
        ),
        (
            "INSERT INTO {schema}.script_top_probe (id) VALUES ('x'); SAVEPOINT sp1;",
            "SAVEPOINT",
        ),
        (
            "INSERT INTO {schema}.script_top_probe (id) VALUES ('x'); RELEASE SAVEPOINT sp1;",
            "RELEASE",
        ),
        (
            "INSERT INTO {schema}.script_top_probe (id) VALUES ('x'); PREPARE TRANSACTION 'g1';",
            "PREPARE TRANSACTION",
        ),
        ("COMMIT PREPARED 'g1';", "COMMIT PREPARED"),
        ("ROLLBACK PREPARED 'g1';", "ROLLBACK PREPARED"),
    ] {
        let err = writer
            .execute_script(script.to_owned())
            .await
            .expect_err(&format!("top-level execute_script must refuse {script:?}"));
        assert_script_tx_refusal(err, expected_keyword);
    }

    assert_eq!(
        writer
            .count(SqlStatement::new(
                "SELECT count(*) FROM {schema}.script_top_probe",
                vec![],
            ))
            .await
            .expect("count after top-level refusals"),
        0
    );

    drop(writer);
    drop(sql);
    drop(stores);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn execute_script_catches_case_variants_leading_comments_and_bom() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("sql_sc_lex");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");
    let stores = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
    );
    take_test_claim(&stores, "sql-sc-lex", "test-holder").await;
    let sql = stores.sql_access();

    let mut writer = sql.writer().await.expect("writer");
    writer
        .execute_script("CREATE TABLE {schema}.script_lex_probe (id TEXT PRIMARY KEY);".to_owned())
        .await
        .expect("create table");

    for (script, expected_keyword) in [
        (
            "begin; INSERT INTO {schema}.script_lex_probe (id) VALUES ('a');",
            "BEGIN",
        ),
        (
            "INSERT INTO {schema}.script_lex_probe (id) VALUES ('b'); CoMmIt;",
            "COMMIT",
        ),
        (
            "  -- line comment\n  /* outer /* nested */ comment */ StArT /* mid */ TrAnSaCtIoN;",
            "START TRANSACTION",
        ),
        ("\u{feff}rollback;", "ROLLBACK"),
        (
            "\u{feff}-- bom + line comment\n/* block */ aBoRt;",
            "ABORT",
        ),
        (
            "INSERT INTO {schema}.script_lex_probe (id) VALUES ('c');\n/* c */\n\u{feff}pRePaRe TrAnSaCtIoN 'g2';",
            "PREPARE TRANSACTION",
        ),
    ] {
        let err = writer
            .execute_script(script.to_owned())
            .await
            .expect_err(&format!("must refuse {script:?}"));
        assert_script_tx_refusal(err, expected_keyword);
    }

    assert_eq!(
        writer
            .count(SqlStatement::new(
                "SELECT count(*) FROM {schema}.script_lex_probe",
                vec![],
            ))
            .await
            .expect("count after lex refusals"),
        0
    );

    drop(writer);
    drop(sql);
    drop(stores);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn execute_script_allows_do_block_and_dollar_quoted_function_with_begin_end() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("sql_sc_fn");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");
    let stores = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
    );
    take_test_claim(&stores, "sql-sc-fn", "test-holder").await;
    let sql = stores.sql_access();

    let mut writer = sql.writer().await.expect("writer");
    writer
        .execute_script(format!(
            "CREATE TABLE {{schema}}.script_fn_probe (id TEXT PRIMARY KEY, val BIGINT NOT NULL);
             DO $$
             BEGIN
                 INSERT INTO \"{schema}\".script_fn_probe (id, val) VALUES ('from-do', 10);
             END
             $$;
             CREATE FUNCTION {{schema}}.add_one(x BIGINT) RETURNS BIGINT
             LANGUAGE plpgsql AS $fn$
             BEGIN
                 RETURN x + 1;
             END;
             $fn$;
             CREATE FUNCTION {{schema}}.add_two(x BIGINT) RETURNS BIGINT
             LANGUAGE plpgsql AS $$
             BEGIN
                 RETURN x + 2;
             END;
             $$;"
        ))
        .await
        .expect("DO block and dollar-quoted functions must pass and run");

    // SQL-standard BEGIN ATOMIC ... END function bodies are deliberately refused.
    let atomic_fn_err = writer
        .execute_script(
            "CREATE FUNCTION {schema}.atomic_fn() RETURNS BIGINT LANGUAGE SQL \
             BEGIN ATOMIC SELECT 1::bigint; END;"
                .to_owned(),
        )
        .await
        .expect_err("BEGIN ATOMIC function body must be refused");
    assert_script_tx_refusal(atomic_fn_err, "BEGIN ATOMIC");
    drop(writer);

    let mut reader = sql.reader().await.expect("reader");
    let from_do = reader
        .query_scalar(SqlStatement::new(
            "SELECT val FROM {schema}.script_fn_probe WHERE id = ?1",
            vec![SqlValue::Text("from-do".to_owned())],
        ))
        .await
        .expect("select from_do")
        .expect("row exists");
    assert_sql_value_eq(&from_do, &SqlValue::Integer(10));

    let fn1 = reader
        .query_scalar(SqlStatement::new(
            "SELECT {schema}.add_one(?1)",
            vec![SqlValue::Integer(41)],
        ))
        .await
        .expect("call add_one")
        .expect("scalar present");
    assert_sql_value_eq(&fn1, &SqlValue::Integer(42));

    let fn2 = reader
        .query_scalar(SqlStatement::new(
            "SELECT {schema}.add_two(?1)",
            vec![SqlValue::Integer(40)],
        ))
        .await
        .expect("call add_two")
        .expect("scalar present");
    assert_sql_value_eq(&fn2, &SqlValue::Integer(42));

    drop(reader);
    drop(sql);
    drop(stores);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn execute_script_allows_string_literals_identifiers_and_comments_containing_commit() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("sql_sc_lit");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");
    let stores = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
    );
    take_test_claim(&stores, "sql-sc-lit", "test-holder").await;
    let sql = stores.sql_access();

    let mut writer = sql.writer().await.expect("writer");
    writer
        .execute_script(
            "-- COMMIT; ROLLBACK; BEGIN;
             /* COMMIT /* nested ROLLBACK */ END */
             CREATE TABLE {schema}.script_lit_probe (
                 id TEXT PRIMARY KEY,
                 \"COMMIT\" TEXT NOT NULL
             );
             INSERT INTO {schema}.script_lit_probe (id, \"COMMIT\") VALUES
                 ('plain', 'COMMIT; ROLLBACK;'),
                 ('doubled', 'don''t COMMIT; yet'),
                 ('escaped', E'escaped \\' ; COMMIT; still literal');"
                .to_owned(),
        )
        .await
        .expect("strings, quoted identifiers, and comments containing COMMIT must pass");
    drop(writer);

    let mut reader = sql.reader().await.expect("reader");
    let rows = reader
        .query_all(SqlStatement::new(
            "SELECT id, \"COMMIT\" AS note FROM {schema}.script_lit_probe ORDER BY id",
            vec![],
        ))
        .await
        .expect("select lit probe");
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].text("id").unwrap(), "doubled");
    assert_eq!(rows[0].text("note").unwrap(), "don't COMMIT; yet");
    assert_eq!(rows[1].text("id").unwrap(), "escaped");
    assert_eq!(
        rows[1].text("note").unwrap(),
        "escaped ' ; COMMIT; still literal"
    );
    assert_eq!(rows[2].text("id").unwrap(), "plain");
    assert_eq!(rows[2].text("note").unwrap(), "COMMIT; ROLLBACK;");

    drop(reader);
    drop(sql);
    drop(stores);
    drop_schema(&mut admin).await;
}

fn assert_backslash_refusal(err: StorageError, expected_operation: &str) {
    match err {
        StorageError::InvalidInput {
            capability,
            operation,
            message,
        } => {
            assert_eq!(capability, StorageCapability::Sql);
            assert_eq!(operation, expected_operation);
            assert!(
                message.contains("backslash") && message.contains("E'...'"),
                "expected backslash and E'...' guidance for {expected_operation}, got: {message}"
            );
        }
        other => panic!(
            "expected InvalidInput({expected_operation}) for ambiguous backslash literal, got {other:?}"
        ),
    }
}

fn assert_execute_tx_refusal(err: StorageError, expected_keyword: &str) {
    match err {
        StorageError::InvalidInput {
            capability,
            operation,
            message,
        } => {
            assert_eq!(capability, StorageCapability::Sql);
            assert_eq!(operation, "execute");
            assert!(
                message.contains(expected_keyword),
                "expected keyword {expected_keyword:?} in refusal message, got: {message}"
            );
        }
        other => {
            panic!("expected InvalidInput(execute) naming {expected_keyword:?}, got {other:?}")
        }
    }
}

#[tokio::test]
async fn execute_script_refuses_ordinary_backslash_string_under_nonstandard_conforming_strings() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("sql_sc_scs");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");
    let stores = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
    );
    take_test_claim(&stores, "sql-sc-scs", "test-holder").await;
    let sql = stores.sql_access();

    let mut writer = sql.writer().await.expect("writer");
    writer
        .execute_script(
            "CREATE TABLE {schema}.scs_probe (id TEXT PRIMARY KEY, val TEXT NOT NULL);
             INSERT INTO {schema}.scs_probe (id, val) VALUES ('target', 'original');"
                .to_owned(),
        )
        .await
        .expect("seed scs_probe");

    writer
        .execute(SqlStatement::new("BEGIN", vec![]))
        .await
        .expect("begin explicit tx");
    writer
        .execute(SqlStatement::new(
            "SET LOCAL standard_conforming_strings = off",
            vec![],
        ))
        .await
        .expect("turn off standard_conforming_strings for tx");
    let mode_before = writer
        .query_scalar(SqlStatement::new(
            "SHOW standard_conforming_strings",
            vec![],
        ))
        .await
        .expect("show standard_conforming_strings")
        .expect("mode value");
    assert_sql_value_eq(&mode_before, &SqlValue::Text("off".to_owned()));

    writer
        .execute(SqlStatement::new(
            "INSERT INTO {schema}.scs_probe (id, val) VALUES (?1, ?2)",
            vec![
                SqlValue::Text("in-tx".to_owned()),
                SqlValue::Text("pending".to_owned()),
            ],
        ))
        .await
        .expect("insert marker row inside explicit tx");

    let sneaky_script = format!(
        "SELECT 'x\\'; blah'; COMMIT; UPDATE \"{schema}\".scs_probe SET val = 'tampered' \
         WHERE id = 'target'; -- '"
    );

    let script_err = writer
        .execute_script(sneaky_script)
        .await
        .expect_err("execute_script must refuse ordinary string containing backslash");
    assert_backslash_refusal(script_err, "execute_script");

    // Separate reader confirms neither COMMIT nor UPDATE ran.
    let mut other_reader = sql.reader().await.expect("other reader");
    let external_target = other_reader
        .query_scalar(SqlStatement::new(
            "SELECT val FROM {schema}.scs_probe WHERE id = 'target'",
            vec![],
        ))
        .await
        .expect("read target on other reader")
        .expect("target row");
    assert_sql_value_eq(&external_target, &SqlValue::Text("original".to_owned()));
    assert_eq!(
        other_reader
            .count(SqlStatement::new(
                "SELECT count(*) FROM {schema}.scs_probe WHERE id = 'in-tx'",
                vec![],
            ))
            .await
            .expect("count in-tx on other reader"),
        0
    );
    drop(other_reader);

    // Inside the writer, the exact transaction we opened is still open: SET LOCAL is still active,
    // the uncommitted marker row is still visible, and target is unchanged.
    let mode_after = writer
        .query_scalar(SqlStatement::new(
            "SHOW standard_conforming_strings",
            vec![],
        ))
        .await
        .expect("show standard_conforming_strings after refusal")
        .expect("mode value");
    assert_sql_value_eq(&mode_after, &SqlValue::Text("off".to_owned()));
    let internal_target = writer
        .query_scalar(SqlStatement::new(
            "SELECT val FROM {schema}.scs_probe WHERE id = 'target'",
            vec![],
        ))
        .await
        .expect("read target inside tx")
        .expect("target row");
    assert_sql_value_eq(&internal_target, &SqlValue::Text("original".to_owned()));
    assert_eq!(
        writer
            .count(SqlStatement::new(
                "SELECT count(*) FROM {schema}.scs_probe WHERE id = 'in-tx'",
                vec![],
            ))
            .await
            .expect("count in-tx inside tx"),
        1
    );

    writer
        .execute(SqlStatement::new("COMMIT", vec![]))
        .await
        .expect("commit original explicit tx");
    drop(writer);

    let mut reader = sql.reader().await.expect("reader after commit");
    let final_target = reader
        .query_scalar(SqlStatement::new(
            "SELECT val FROM {schema}.scs_probe WHERE id = 'target'",
            vec![],
        ))
        .await
        .expect("read final target")
        .expect("target row");
    assert_sql_value_eq(&final_target, &SqlValue::Text("original".to_owned()));
    assert_eq!(
        reader
            .count(SqlStatement::new(
                "SELECT count(*) FROM {schema}.scs_probe WHERE id = 'in-tx'",
                vec![],
            ))
            .await
            .expect("count in-tx after commit"),
        1
    );

    drop(reader);
    drop(sql);
    drop(stores);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn execute_recognizes_abort_end_start_transaction_and_refuses_prepared_forms() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("sql_tx_syn");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");
    let stores = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
    );
    take_test_claim(&stores, "sql-tx-syn", "test-holder").await;
    let sql = stores.sql_access();

    {
        let mut writer = sql.writer().await.expect("writer for ddl");
        writer
            .execute_script("CREATE TABLE {schema}.tx_syn_probe (id TEXT PRIMARY KEY);".to_owned())
            .await
            .expect("create tx_syn_probe");
    }

    // 1. START TRANSACTION opens and END commits; lower case and leading comments are recognised.
    {
        let mut writer = sql.writer().await.expect("writer");
        writer
            .execute(SqlStatement::new("START TRANSACTION", vec![]))
            .await
            .expect("START TRANSACTION opens explicit tx");
        writer
            .execute(SqlStatement::new(
                "INSERT INTO {schema}.tx_syn_probe (id) VALUES (?1)",
                vec![SqlValue::Text("from-start-end".to_owned())],
            ))
            .await
            .expect("insert inside START TRANSACTION");

        let mut other = sql.reader().await.expect("other reader");
        assert_eq!(
            other
                .count(SqlStatement::new(
                    "SELECT count(*) FROM {schema}.tx_syn_probe WHERE id = 'from-start-end'",
                    vec![],
                ))
                .await
                .expect("count before END"),
            0
        );
        drop(other);

        writer
            .execute(SqlStatement::new("END", vec![]))
            .await
            .expect("END commits explicit tx");

        // Stray END outside a transaction fails cleanly.
        assert!(matches!(
            writer.execute(SqlStatement::new("END", vec![])).await,
            Err(StorageError::Transaction { .. })
        ));

        // Lower case + leading comments for start transaction / end / begin / abort.
        writer
            .execute(SqlStatement::new(
                "  -- open tx\n  start /* nested /* c */ */ transaction",
                vec![],
            ))
            .await
            .expect("lower-case start transaction with leading comment");
        writer
            .execute(SqlStatement::new(
                "INSERT INTO {schema}.tx_syn_probe (id) VALUES (?1)",
                vec![SqlValue::Text("from-lower-end".to_owned())],
            ))
            .await
            .expect("insert in lower-case tx");
        writer
            .execute(SqlStatement::new("/* done */\n  end transaction;", vec![]))
            .await
            .expect("lower-case end with leading comment");

        writer
            .execute(SqlStatement::new("  -- open for abort\n  begin", vec![]))
            .await
            .expect("lower-case begin with leading comment");
        writer
            .execute(SqlStatement::new(
                "INSERT INTO {schema}.tx_syn_probe (id) VALUES (?1)",
                vec![SqlValue::Text("from-lower-abort".to_owned())],
            ))
            .await
            .expect("insert before lower-case abort");
        writer
            .execute(SqlStatement::new("/* roll back */\n  abort work;", vec![]))
            .await
            .expect("lower-case abort with leading comment");

        // 2. Prepared transaction forms are refused by name at top level and inside explicit tx.
        for (stmt, keyword) in [
            (
                "PREPARE TRANSACTION 'khive_prep_top'",
                "PREPARE TRANSACTION",
            ),
            (
                "  -- lead\n prepare transaction 'khive_prep_top'",
                "PREPARE TRANSACTION",
            ),
            ("COMMIT PREPARED 'khive_prep_top'", "COMMIT PREPARED"),
            (
                "/* c */ commit prepared 'khive_prep_top'",
                "COMMIT PREPARED",
            ),
            ("ROLLBACK PREPARED 'khive_prep_top'", "ROLLBACK PREPARED"),
            (
                "-- lead\n rollback prepared 'khive_prep_top'",
                "ROLLBACK PREPARED",
            ),
        ] {
            let err = writer
                .execute(SqlStatement::new(stmt, vec![]))
                .await
                .expect_err(&format!("top-level execute must refuse {stmt:?}"));
            assert_execute_tx_refusal(err, keyword);
        }

        writer
            .execute(SqlStatement::new("BEGIN", vec![]))
            .await
            .expect("begin tx for prepared refusal check");
        writer
            .execute(SqlStatement::new(
                "INSERT INTO {schema}.tx_syn_probe (id) VALUES (?1)",
                vec![SqlValue::Text("survived-prepared-refusal".to_owned())],
            ))
            .await
            .expect("insert before prepared refusals");
        for (stmt, keyword) in [
            ("PREPARE TRANSACTION 'khive_prep_tx'", "PREPARE TRANSACTION"),
            ("COMMIT PREPARED 'khive_prep_tx'", "COMMIT PREPARED"),
            ("ROLLBACK PREPARED 'khive_prep_tx'", "ROLLBACK PREPARED"),
        ] {
            let err = writer
                .execute(SqlStatement::new(stmt, vec![]))
                .await
                .expect_err(&format!("in-tx execute must refuse {stmt:?}"));
            assert_execute_tx_refusal(err, keyword);
        }
        // Explicit transaction is still open and usable after the refusals.
        let mut other = sql.reader().await.expect("other reader");
        assert_eq!(
            other
                .count(SqlStatement::new(
                    "SELECT count(*) FROM {schema}.tx_syn_probe \
                     WHERE id = 'survived-prepared-refusal'",
                    vec![],
                ))
                .await
                .expect("count before commit"),
            0
        );
        drop(other);
        writer
            .execute(SqlStatement::new("COMMIT", vec![]))
            .await
            .expect("commit tx after prepared refusals");
    }

    // 3. Prepared transaction forms are also refused inside atomic_unit and roll back the unit.
    for (idx, (stmt, keyword)) in [
        ("PREPARE TRANSACTION 'khive_prep_au'", "PREPARE TRANSACTION"),
        ("COMMIT PREPARED 'khive_prep_au'", "COMMIT PREPARED"),
        ("ROLLBACK PREPARED 'khive_prep_au'", "ROLLBACK PREPARED"),
    ]
    .into_iter()
    .enumerate()
    {
        let row_id = format!("au-prep-{idx}");
        let stmt_owned = stmt.to_owned();
        let err = sql
            .atomic_unit(Box::new(move |w| {
                Box::pin(async move {
                    w.execute(SqlStatement::new(
                        "INSERT INTO {schema}.tx_syn_probe (id) VALUES (?1)",
                        vec![SqlValue::Text(row_id)],
                    ))
                    .await?;
                    w.execute(SqlStatement::new(stmt_owned, vec![])).await?;
                    Ok(Box::new(()) as Box<dyn Any + Send>)
                })
            }))
            .await
            .expect_err(&format!("atomic_unit must refuse {stmt:?}"));
        assert_execute_tx_refusal(err, keyword);
    }

    // 4. execute("ABORT") inside an explicit transaction rolls back what was written, clears the
    // explicit state, and the next write is claim-checked (releasing the claim refuses it).
    {
        let mut writer = sql.writer().await.expect("writer for ABORT claim check");
        writer
            .execute(SqlStatement::new("BEGIN", vec![]))
            .await
            .expect("begin tx before ABORT");
        writer
            .execute(SqlStatement::new(
                "INSERT INTO {schema}.tx_syn_probe (id) VALUES (?1)",
                vec![SqlValue::Text("rolled-back-by-abort".to_owned())],
            ))
            .await
            .expect("insert inside tx before ABORT");
        assert_eq!(
            writer
                .count(SqlStatement::new(
                    "SELECT count(*) FROM {schema}.tx_syn_probe \
                     WHERE id = 'rolled-back-by-abort'",
                    vec![],
                ))
                .await
                .expect("row visible inside tx before ABORT"),
            1
        );

        writer
            .execute(SqlStatement::new("ABORT", vec![]))
            .await
            .expect("ABORT rolls back explicit tx");

        // The write was rolled back and the explicit transaction state was cleared.
        assert_eq!(
            writer
                .count(SqlStatement::new(
                    "SELECT count(*) FROM {schema}.tx_syn_probe \
                     WHERE id = 'rolled-back-by-abort'",
                    vec![],
                ))
                .await
                .expect("row gone after ABORT"),
            0
        );
        assert!(matches!(
            writer.execute(SqlStatement::new("ABORT", vec![])).await,
            Err(StorageError::Transaction { .. })
        ));

        // Release the writer claim while keeping the same writer: because ABORT cleared
        // in_explicit_tx, the next write must open a claim-checked transaction and refuse.
        stores
            .release_writer_claim()
            .await
            .expect("release writer claim after ABORT");

        let err = writer
            .execute(SqlStatement::new(
                "INSERT INTO {schema}.tx_syn_probe (id) VALUES (?1)",
                vec![SqlValue::Text("after-abort-no-claim".to_owned())],
            ))
            .await
            .expect_err("write after ABORT and released claim must be refused");
        assert!(
            matches!(err, StorageError::Conflict { .. }),
            "expected Conflict on write after ABORT with released claim, got {err:?}"
        );
    }

    // Verify final table state and that no prepared transactions exist.
    let mut reader = sql.reader().await.expect("final reader");
    let ids: Vec<String> = reader
        .query_all(SqlStatement::new(
            "SELECT id FROM {schema}.tx_syn_probe ORDER BY id",
            vec![],
        ))
        .await
        .expect("select final rows")
        .iter()
        .map(|row| row.text("id").unwrap().to_owned())
        .collect();
    assert_eq!(
        ids,
        vec![
            "from-lower-end",
            "from-start-end",
            "survived-prepared-refusal",
        ]
    );
    assert_eq!(
        reader
            .count(SqlStatement::new(
                "SELECT count(*) FROM pg_prepared_xacts WHERE gid LIKE 'khive_prep_%'",
                vec![],
            ))
            .await
            .expect("check pg_prepared_xacts"),
        0
    );

    drop(reader);
    drop(sql);
    drop(stores);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn like_escape_backslash_works_across_extended_protocol_paths() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("sql_like_esc");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");
    let stores = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
    );
    take_test_claim(&stores, "sql-like-esc", "test-holder").await;
    let sql = stores.sql_access();

    {
        let mut writer = sql.writer().await.expect("writer for setup");
        writer
            .execute_script(
                "CREATE TABLE {schema}.like_probe (id TEXT PRIMARY KEY, tag TEXT NOT NULL);
                 INSERT INTO {schema}.like_probe (id, tag) VALUES ('a_b', 'init'), ('axb', 'init');"
                    .to_owned(),
            )
            .await
            .expect("seed like_probe");
    }

    let pattern = SqlValue::Text("a\\_b".to_owned());
    let select_sql = "SELECT id FROM {schema}.like_probe WHERE id LIKE ?1 ESCAPE '\\' ORDER BY id";

    // Reader query paths (all extended protocol) match only 'a_b'.
    {
        let mut reader = sql.reader().await.expect("reader");
        let all = reader
            .query_all(SqlStatement::new(select_sql, vec![pattern.clone()]))
            .await
            .expect("query_all with ESCAPE '\\'");
        let ids: Vec<String> = all
            .iter()
            .map(|r| r.text("id").unwrap().to_owned())
            .collect();
        assert_eq!(ids, vec!["a_b"]);

        let row = reader
            .query_row(SqlStatement::new(select_sql, vec![pattern.clone()]))
            .await
            .expect("query_row with ESCAPE '\\'")
            .expect("matching row");
        assert_eq!(row.text("id").unwrap(), "a_b");

        let scalar = reader
            .query_scalar(SqlStatement::new(select_sql, vec![pattern.clone()]))
            .await
            .expect("query_scalar with ESCAPE '\\'")
            .expect("matching scalar");
        assert_sql_value_eq(&scalar, &SqlValue::Text("a_b".to_owned()));

        let page = reader
            .query_page(
                SqlStatement::new(select_sql, vec![pattern.clone()]),
                PageRequest {
                    limit: 10,
                    offset: 0,
                },
            )
            .await
            .expect("query_page with ESCAPE '\\'");
        assert_eq!(page.len(), 1);
        assert_eq!(page[0].text("id").unwrap(), "a_b");

        let consumed = reader
            .query_consume(
                SqlStatement::new(select_sql, vec![pattern.clone()]),
                Box::new(CollectingConsumer::new()),
            )
            .await
            .expect("query_consume with ESCAPE '\\'");
        let collector = consumed
            .into_any()
            .downcast::<CollectingConsumer>()
            .expect("CollectingConsumer");
        assert_eq!(collector.rows.len(), 1);
        assert_eq!(collector.rows[0].text("id").unwrap(), "a_b");

        let count = reader
            .count(SqlStatement::new(
                "SELECT count(*) FROM {schema}.like_probe WHERE id LIKE ?1 ESCAPE '\\'",
                vec![pattern.clone()],
            ))
            .await
            .expect("count with ESCAPE '\\'");
        assert_eq!(count, 1);

        let plan = reader
            .explain(SqlStatement::new(select_sql, vec![pattern.clone()]))
            .await
            .expect("explain with ESCAPE '\\'");
        assert!(!plan.is_empty());
    }

    // Writer query, execute, and execute_batch paths (extended protocol) match only 'a_b'.
    {
        let mut writer = sql.writer().await.expect("writer");

        let consumed = writer
            .query_consume(
                SqlStatement::new(select_sql, vec![pattern.clone()]),
                Box::new(CollectingConsumer::new()),
            )
            .await
            .expect("writer.query_consume with ESCAPE '\\'");
        let collector = consumed
            .into_any()
            .downcast::<CollectingConsumer>()
            .expect("CollectingConsumer");
        assert_eq!(collector.rows.len(), 1);
        assert_eq!(collector.rows[0].text("id").unwrap(), "a_b");

        let affected = writer
            .execute(SqlStatement::new(
                "UPDATE {schema}.like_probe SET tag = 'exec' WHERE id LIKE ?1 ESCAPE '\\'",
                vec![pattern.clone()],
            ))
            .await
            .expect("execute with ESCAPE '\\'");
        assert_eq!(affected, 1);

        let after_exec: Vec<(String, String)> = writer
            .query_all(SqlStatement::new(
                "SELECT id, tag FROM {schema}.like_probe ORDER BY id",
                vec![],
            ))
            .await
            .expect("read after execute")
            .iter()
            .map(|r| {
                (
                    r.text("id").unwrap().to_owned(),
                    r.text("tag").unwrap().to_owned(),
                )
            })
            .collect();
        assert_eq!(
            after_exec,
            vec![
                ("a_b".to_owned(), "exec".to_owned()),
                ("axb".to_owned(), "init".to_owned()),
            ]
        );

        let batch_affected = writer
            .execute_batch(vec![SqlStatement::new(
                "UPDATE {schema}.like_probe SET tag = 'batch' WHERE id LIKE ?1 ESCAPE '\\'",
                vec![pattern],
            )])
            .await
            .expect("execute_batch with ESCAPE '\\'");
        assert_eq!(batch_affected, 1);

        let after_batch: Vec<(String, String)> = writer
            .query_all(SqlStatement::new(
                "SELECT id, tag FROM {schema}.like_probe ORDER BY id",
                vec![],
            ))
            .await
            .expect("read after execute_batch")
            .iter()
            .map(|r| {
                (
                    r.text("id").unwrap().to_owned(),
                    r.text("tag").unwrap().to_owned(),
                )
            })
            .collect();
        assert_eq!(
            after_batch,
            vec![
                ("a_b".to_owned(), "batch".to_owned()),
                ("axb".to_owned(), "init".to_owned()),
            ]
        );

        // Simple-protocol execute_script still refuses ordinary backslash literals pre-flight.
        let script_err = writer
            .execute_script("SELECT 1 WHERE 'a_b' LIKE 'a\\_b' ESCAPE '\\';".to_owned())
            .await
            .expect_err("execute_script must still refuse ordinary backslash literal");
        assert_backslash_refusal(script_err, "execute_script");
    }

    drop(sql);
    drop(stores);
    drop_schema(&mut admin).await;
}
