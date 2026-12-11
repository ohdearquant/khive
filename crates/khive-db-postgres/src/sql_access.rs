//! [`SqlAccess`], [`SqlReader`], and [`SqlWriter`] over a pooled Postgres store (ADR-228).
//!
//! Reachable via [`PostgresStores::sql_access`] or directly through `impl SqlAccess for
//! PostgresStores`. Every statement is rendered with [`khive_storage::render_sql`] for
//! [`SqlDialect::Postgres`] and the store's schema so pack SQL written with `{schema}.` and
//! 1-based `?N` placeholders runs unchanged, while already Postgres-shaped statements pass
//! through as defined by the renderer.
//!
//! # Parameter and result value mapping
//!
//! All nine [`SqlValue`] variants map losslessly both ways using unnamed one-shot typed queries
//! (`query_typed` / `query_typed_raw` / `execute_typed`), keeping no session state across
//! transactions so every call works through a transaction-mode connection pooler:
//!
//! | `SqlValue` variant | Bound Postgres parameter type | Decoded Postgres result types |
//! |---|---|---|
//! | `Null` | OID `0` (inferred from SQL context) | `NULL` of any supported type |
//! | `Bool(bool)` | `BOOL` | `BOOL` |
//! | `Integer(i64)` | `INT8` (`BIGINT`) | `INT2`, `INT4`, `INT8`, `OID`, `NUMERIC` (no fractional digits, fits in `i64`) |
//! | `Float(f64)` | `FLOAT8` (`DOUBLE PRECISION`) | `FLOAT4`, `FLOAT8`, `NUMERIC` (with fractional scale whose canonical decimal text round-trips through `f64`) |
//! | `Text(String)` | `TEXT` | `TEXT`, `VARCHAR`, `BPCHAR`, `NAME`, `UNKNOWN`, `DATE` (ISO `YYYY-MM-DD`), `TIME` (ISO `HH:MM:SS[.ffffff]`) |
//! | `Blob(Vec<u8>)` | `BYTEA` | `BYTEA` |
//! | `Json(Value)` | `JSONB` | `JSON`, `JSONB`, 1D `TEXT[]`, 1D `INT8[]`, 1D `UUID[]` (decoded as JSON arrays) |
//! | `Uuid(Uuid)` | `UUID` | `UUID` |
//! | `Timestamp(DateTime<Utc>)` | `TIMESTAMPTZ` | `TIMESTAMPTZ`, `TIMESTAMP` (UTC) |
//!
//! Additional result-decoding rules:
//! - `BOOL` columns decode directly to [`SqlValue::Bool`] (`true` / `false`), not to integers `0`/`1`.
//! - `NUMERIC` results (including Postgres `SUM` over `BIGINT` and `AVG` aggregates): a finite
//!   `NUMERIC` with no fractional digits (`dscale == 0`) that fits in `i64` decodes to
//!   [`SqlValue::Integer`]; a finite `NUMERIC` with fractional scale whose canonical decimal text
//!   (with trailing fractional zeros removed) parses to a finite `f64` and formats back to the
//!   exact same text decodes to [`SqlValue::Float`]; overflowing integers, precision-losing
//!   decimals, and `NaN`/`Infinity` fail with [`StorageError::Unsupported`].
//! - `DATE` decodes to [`SqlValue::Text`] in ISO-8601 `YYYY-MM-DD` form; `TIME` decodes to
//!   [`SqlValue::Text`] in ISO-8601 `HH:MM:SS` (or `HH:MM:SS.fff[fff]`) form.
//! - One-dimensional (including empty) `TEXT[]`, `INT8[]`, and `UUID[]` arrays decode to
//!   [`SqlValue::Json`] arrays (with `NULL` elements as JSON `null` and UUIDs as canonical text);
//!   multi-dimensional arrays and other array element types fail with [`StorageError::Unsupported`].
//!
//! Result columns of Postgres types that have no lossless rule (such as `INTERVAL`, `INET`,
//! `INT4[]`, multi-dimensional arrays, precision-losing `NUMERIC`, or custom types) fail with
//! [`StorageError::Unsupported`] naming the column and Postgres type. No silent lossy conversion
//! is ever performed.
//!
//! # Error mapping
//!
//! Postgres errors are mapped onto the same [`StorageError`] variants that the SQLite bridge
//! produces, with sanitized messages that never include parameter values, `DETAIL` payloads, or
//! connection URLs:
//!
//! | Condition / Postgres SQLSTATE | `StorageError` variant | Notes |
//! |---|---|---|
//! | Unique violation (`23505`) | `Driver` (`Sql`) | Message starts with `UNIQUE constraint failed`; satisfies [`StorageError::is_unique_constraint_violation`] on `execute` |
//! | Foreign key violation (`23503`) | `Driver` (`Sql`) | Message starts with `FOREIGN KEY constraint failed` |
//! | Not-null violation (`23502`) | `Driver` (`Sql`) | Message starts with `NOT NULL constraint failed` |
//! | Check violation (`23514`) | `Driver` (`Sql`) | Message starts with `CHECK constraint failed` |
//! | Syntax error (`42601`) | `Driver` (`Sql`) | Sanitized `SQL syntax error (SQLSTATE 42601)` |
//! | Missing table (`42P01`) | `Driver` (`Sql`) | Sanitized `no such table (SQLSTATE 42P01)` |
//! | Missing column (`42703`) | `Driver` (`Sql`) | Sanitized `no such column (SQLSTATE 42703)` |
//! | Read-only transaction (`25006`) | `Driver` (`Sql`) | Sanitized `read-only SQL transaction (SQLSTATE 25006)` |
//! | Serialization / deadlock / lock unavailable (`40001`, `40P01`, `55P03`) | `Transaction` | Retryable transaction failure |
//! | Invalid transaction state (`25P01`, `25P02`) | `Transaction` | No active or aborted transaction |
//! | Query canceled (`57014`) | `Timeout` | Statement cancellation |
//! | Other SQLSTATE or driver I/O error | `Driver` (`Sql`) | Sanitized SQLSTATE or generic driver message |
//! | SQL render error / tx control in `execute_batch` or `query_consume` | `InvalidInput` (`Sql`) | Rejected before executing |
//! | Read-only store on `writer()` / `atomic_unit()` | `Unsupported` (`Sql`) | Refused by name before waiting on the write gate |
//! | `copy_database` / `execute_script_top_level` | `Unsupported` (`Sql`) | [`Maintenance`] file-operation refusal |
//! | Write gate / pool checkout timeout | `Pool` | Bounded by `PostgresStores` checkout timeout |
//! | Untaken or lost writer claim | `Conflict` (`Sql`) | Same claim check as [`PostgresStores::write_unit`] |

use std::any::Any;
use std::error::Error as StdError;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use async_trait::async_trait;
use futures::{pin_mut, TryStreamExt};
use khive_storage::{
    render_sql, AtomicUnitOp, DatabaseCopy, PageRequest, SqlAccess, SqlDialect, SqlReader, SqlRow,
    SqlRowConsumer, SqlStatement, SqlValue, SqlWriter, StorageCapability, StorageError,
    StorageResult, TopLevelMaintenance,
};
use tokio_postgres::error::{DbError, SqlState};
use tokio_postgres::types::{ToSql, Type};
use tokio_postgres::Client;

use crate::owner_statements::{decode_row_with, SqlParam};
use crate::pool::PooledStore;
use crate::store::Maintenance;
use crate::stores::{PooledWriteStore, PostgresStores};
use crate::writer_claim::begin_claimed_write_transaction;

/// SQL statement heads that are transaction control, matching SQLite's `execute_batch` contract.
const TRANSACTION_CONTROL_KEYWORDS: [&str; 7] = [
    "BEGIN",
    "START",
    "COMMIT",
    "END",
    "ROLLBACK",
    "SAVEPOINT",
    "RELEASE",
];

const BATCH_SAVEPOINT: &str = "khive_execute_batch";

/// Sanitized Postgres SQL error wrapper that never includes parameter values, `DETAIL` payloads,
/// or connection URLs in either [`fmt::Display`] or [`fmt::Debug`].
#[derive(Debug)]
struct PgSqlError {
    message: String,
}

impl fmt::Display for PgSqlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl StdError for PgSqlError {}

fn format_object_suffix(db: &DbError, include_column: bool) -> String {
    match (
        db.table(),
        if include_column {
            db.column()
        } else {
            db.constraint()
        },
    ) {
        (Some(table), Some(detail_name)) => format!(": {table}.{detail_name}"),
        (Some(table), None) => format!(": {table}"),
        (None, Some(detail_name)) => format!(": {detail_name}"),
        (None, None) => String::new(),
    }
}

/// Map a `tokio_postgres::Error` to the matching [`StorageError`] without exposing parameter
/// values or connection URLs.
pub(crate) fn map_pg_error(error: tokio_postgres::Error, operation: &'static str) -> StorageError {
    if let Some(db) = error.as_db_error() {
        let state = db.code();
        let code = state.code();
        return match *state {
            SqlState::UNIQUE_VIOLATION => {
                let suffix = format_object_suffix(db, false);
                StorageError::driver(
                    StorageCapability::Sql,
                    operation,
                    PgSqlError {
                        message: format!("UNIQUE constraint failed{suffix} (SQLSTATE {code})"),
                    },
                )
            }
            SqlState::FOREIGN_KEY_VIOLATION => {
                let suffix = format_object_suffix(db, false);
                StorageError::driver(
                    StorageCapability::Sql,
                    operation,
                    PgSqlError {
                        message: format!("FOREIGN KEY constraint failed{suffix} (SQLSTATE {code})"),
                    },
                )
            }
            SqlState::NOT_NULL_VIOLATION => {
                let suffix = format_object_suffix(db, true);
                StorageError::driver(
                    StorageCapability::Sql,
                    operation,
                    PgSqlError {
                        message: format!("NOT NULL constraint failed{suffix} (SQLSTATE {code})"),
                    },
                )
            }
            SqlState::CHECK_VIOLATION => {
                let suffix = format_object_suffix(db, false);
                StorageError::driver(
                    StorageCapability::Sql,
                    operation,
                    PgSqlError {
                        message: format!("CHECK constraint failed{suffix} (SQLSTATE {code})"),
                    },
                )
            }
            SqlState::SYNTAX_ERROR => StorageError::driver(
                StorageCapability::Sql,
                operation,
                PgSqlError {
                    message: format!("SQL syntax error (SQLSTATE {code})"),
                },
            ),
            SqlState::UNDEFINED_TABLE => StorageError::driver(
                StorageCapability::Sql,
                operation,
                PgSqlError {
                    message: format!("no such table (SQLSTATE {code})"),
                },
            ),
            SqlState::UNDEFINED_COLUMN => StorageError::driver(
                StorageCapability::Sql,
                operation,
                PgSqlError {
                    message: format!("no such column (SQLSTATE {code})"),
                },
            ),
            SqlState::READ_ONLY_SQL_TRANSACTION => StorageError::driver(
                StorageCapability::Sql,
                operation,
                PgSqlError {
                    message: format!("read-only SQL transaction (SQLSTATE {code})"),
                },
            ),
            SqlState::T_R_SERIALIZATION_FAILURE
            | SqlState::T_R_DEADLOCK_DETECTED
            | SqlState::LOCK_NOT_AVAILABLE => StorageError::Transaction {
                operation: operation.into(),
                message: format!("postgres transaction conflict (SQLSTATE {code})"),
            },
            SqlState::NO_ACTIVE_SQL_TRANSACTION => StorageError::Transaction {
                operation: operation.into(),
                message: format!("no active SQL transaction (SQLSTATE {code})"),
            },
            SqlState::IN_FAILED_SQL_TRANSACTION => StorageError::Transaction {
                operation: operation.into(),
                message: format!("current SQL transaction is aborted (SQLSTATE {code})"),
            },
            SqlState::QUERY_CANCELED => StorageError::Timeout {
                operation: operation.into(),
            },
            _ => {
                let suffix = format_object_suffix(db, false);
                StorageError::driver(
                    StorageCapability::Sql,
                    operation,
                    PgSqlError {
                        message: format!("postgres error{suffix} (SQLSTATE {code})"),
                    },
                )
            }
        };
    }

    let message = if error.is_closed() {
        "postgres connection closed".to_owned()
    } else {
        "postgres driver error".to_owned()
    };
    StorageError::driver(StorageCapability::Sql, operation, PgSqlError { message })
}

fn render_pg_sql(sql: &str, schema_name: &str, operation: &'static str) -> StorageResult<String> {
    render_sql(sql, SqlDialect::Postgres, Some(schema_name)).map_err(|error| {
        StorageError::InvalidInput {
            capability: StorageCapability::Sql,
            operation: operation.into(),
            message: error.to_string(),
        }
    })
}

/// Skip leading whitespace, UTF-8 BOMs, empty statements (`;`), line comments, and (possibly
/// nested) block comments before an executable statement.
fn skip_sql_empty_prefix(mut rest: &[u8]) -> &[u8] {
    loop {
        let mut idx = 0;
        while idx < rest.len() && rest[idx].is_ascii_whitespace() {
            idx += 1;
        }
        rest = &rest[idx..];
        if let Some(tail) = rest.strip_prefix(b"\xEF\xBB\xBF") {
            rest = tail;
            continue;
        }
        if let Some(tail) = rest.strip_prefix(b";") {
            rest = tail;
            continue;
        }
        if let Some(tail) = rest.strip_prefix(b"--") {
            let mut idx = 0;
            while idx < tail.len() && tail[idx] != b'\n' {
                idx += 1;
            }
            rest = if idx < tail.len() {
                &tail[idx + 1..]
            } else {
                &[]
            };
            continue;
        }
        if let Some(tail) = rest.strip_prefix(b"/*") {
            let mut idx = 0;
            let mut depth = 1usize;
            while depth > 0 && idx + 1 < tail.len() {
                if tail[idx] == b'/' && tail[idx + 1] == b'*' {
                    depth += 1;
                    idx += 2;
                } else if tail[idx] == b'*' && tail[idx + 1] == b'/' {
                    depth -= 1;
                    idx += 2;
                } else {
                    idx += 1;
                }
            }
            rest = if depth == 0 { &tail[idx..] } else { &[] };
            continue;
        }
        break;
    }
    rest
}

/// Return one ASCII identifier token after whitespace, BOM, and comment trivia (stopping at `;`).
fn next_sql_token(mut rest: &[u8]) -> Option<(&[u8], &[u8])> {
    loop {
        let mut idx = 0;
        while idx < rest.len() && rest[idx].is_ascii_whitespace() {
            idx += 1;
        }
        rest = &rest[idx..];
        if let Some(tail) = rest.strip_prefix(b"\xEF\xBB\xBF") {
            rest = tail;
            continue;
        }
        if let Some(tail) = rest.strip_prefix(b"--") {
            let mut idx = 0;
            while idx < tail.len() && tail[idx] != b'\n' {
                idx += 1;
            }
            rest = if idx < tail.len() {
                &tail[idx + 1..]
            } else {
                &[]
            };
            continue;
        }
        if let Some(tail) = rest.strip_prefix(b"/*") {
            let mut idx = 0;
            let mut depth = 1usize;
            while depth > 0 && idx + 1 < tail.len() {
                if tail[idx] == b'/' && tail[idx + 1] == b'*' {
                    depth += 1;
                    idx += 2;
                } else if tail[idx] == b'*' && tail[idx + 1] == b'/' {
                    depth -= 1;
                    idx += 2;
                } else {
                    idx += 1;
                }
            }
            rest = if depth == 0 { &tail[idx..] } else { &[] };
            continue;
        }
        break;
    }

    let len = rest
        .iter()
        .take_while(|byte| byte.is_ascii_alphanumeric() || **byte == b'_')
        .count();
    (len != 0).then_some((&rest[..len], &rest[len..]))
}

fn transaction_control_parts(sql: &str) -> Option<(&'static str, &[u8])> {
    let rest = skip_sql_empty_prefix(sql.as_bytes());
    TRANSACTION_CONTROL_KEYWORDS
        .iter()
        .copied()
        .find_map(|keyword| {
            let kw = keyword.as_bytes();
            if rest.len() < kw.len() || !rest[..kw.len()].eq_ignore_ascii_case(kw) {
                return None;
            }
            let boundary = match rest.get(kw.len()) {
                Some(next) => !(next.is_ascii_alphanumeric() || *next == b'_'),
                None => true,
            };
            boundary.then_some((keyword, &rest[kw.len()..]))
        })
}

fn transaction_control_head(sql: &str) -> Option<&'static str> {
    transaction_control_parts(sql).map(|(keyword, _)| keyword)
}

/// Reject transaction-control statements in `statements` with the same [`StorageError::InvalidInput`]
/// contract as SQLite's `execute_batch`.
fn reject_transaction_control_statements(
    statements: &[SqlStatement],
    operation: &'static str,
) -> StorageResult<()> {
    for (index, statement) in statements.iter().enumerate() {
        if let Some(keyword) = transaction_control_head(&statement.sql) {
            return Err(StorageError::InvalidInput {
                capability: StorageCapability::Sql,
                operation: operation.into(),
                message: format!(
                    "statement at index {index} is transaction control ({keyword}); \
                     execute_batch owns the BEGIN/COMMIT boundary for the whole \
                     batch — remove transaction-control statements from the batch"
                ),
            });
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WriterTxControl {
    Begin,
    Commit,
    Rollback,
    Savepoint,
}

fn invalid_tx_control(operation: &'static str, message: impl Into<String>) -> StorageError {
    StorageError::InvalidInput {
        capability: StorageCapability::Sql,
        operation: operation.into(),
        message: message.into(),
    }
}

/// Classify a transaction-control statement submitted to [`SqlWriter::execute`].
///
/// Top-level `BEGIN` / `START TRANSACTION`, `COMMIT` / `END`, and `ROLLBACK` are validated so no
/// trailing executable statement can be smuggled after the keyword. `SAVEPOINT`, `RELEASE`, and
/// `ROLLBACK [WORK|TRANSACTION] TO ...` are classified as [`WriterTxControl::Savepoint`] and run
/// via the extended query protocol inside the active transaction.
fn classify_writer_tx_control(
    sql: &str,
    operation: &'static str,
) -> StorageResult<Option<WriterTxControl>> {
    let Some((keyword, tail)) = transaction_control_parts(sql) else {
        return Ok(None);
    };
    match keyword {
        "BEGIN" => {
            let mut rest = tail;
            let mut saw_mode = false;
            let mut saw_tx = false;
            while let Some((token, next)) = next_sql_token(rest) {
                if !saw_mode
                    && !saw_tx
                    && (token.eq_ignore_ascii_case(b"DEFERRED")
                        || token.eq_ignore_ascii_case(b"IMMEDIATE")
                        || token.eq_ignore_ascii_case(b"EXCLUSIVE"))
                {
                    saw_mode = true;
                } else if !saw_tx
                    && (token.eq_ignore_ascii_case(b"TRANSACTION")
                        || token.eq_ignore_ascii_case(b"WORK"))
                {
                    saw_tx = true;
                } else {
                    return Err(invalid_tx_control(
                        operation,
                        "unsupported trailing tokens in BEGIN statement",
                    ));
                }
                rest = next;
            }
            if !skip_sql_empty_prefix(rest).is_empty() {
                return Err(invalid_tx_control(
                    operation,
                    "trailing SQL is not permitted after BEGIN",
                ));
            }
            Ok(Some(WriterTxControl::Begin))
        }
        "START" => {
            let Some((token, rest)) = next_sql_token(tail) else {
                return Err(invalid_tx_control(
                    operation,
                    "expected TRANSACTION after START",
                ));
            };
            if !token.eq_ignore_ascii_case(b"TRANSACTION")
                || next_sql_token(rest).is_some()
                || !skip_sql_empty_prefix(rest).is_empty()
            {
                return Err(invalid_tx_control(
                    operation,
                    "only bare START TRANSACTION is supported through execute",
                ));
            }
            Ok(Some(WriterTxControl::Begin))
        }
        "COMMIT" | "END" => {
            let rest = match next_sql_token(tail) {
                Some((token, next))
                    if token.eq_ignore_ascii_case(b"TRANSACTION")
                        || token.eq_ignore_ascii_case(b"WORK") =>
                {
                    next
                }
                Some(_) => {
                    return Err(invalid_tx_control(
                        operation,
                        format!("unsupported trailing tokens in {keyword} statement"),
                    ));
                }
                None => tail,
            };
            if next_sql_token(rest).is_some() || !skip_sql_empty_prefix(rest).is_empty() {
                return Err(invalid_tx_control(
                    operation,
                    format!("trailing SQL is not permitted after {keyword}"),
                ));
            }
            Ok(Some(WriterTxControl::Commit))
        }
        "ROLLBACK" => {
            let rest = match next_sql_token(tail) {
                Some((token, _)) if token.eq_ignore_ascii_case(b"TO") => {
                    return Ok(Some(WriterTxControl::Savepoint));
                }
                Some((token, next))
                    if token.eq_ignore_ascii_case(b"TRANSACTION")
                        || token.eq_ignore_ascii_case(b"WORK") =>
                {
                    if let Some((after, _)) = next_sql_token(next) {
                        if after.eq_ignore_ascii_case(b"TO") {
                            return Ok(Some(WriterTxControl::Savepoint));
                        }
                        return Err(invalid_tx_control(
                            operation,
                            "unsupported trailing tokens in ROLLBACK statement",
                        ));
                    }
                    next
                }
                Some(_) => {
                    return Err(invalid_tx_control(
                        operation,
                        "unsupported trailing tokens in ROLLBACK statement",
                    ));
                }
                None => tail,
            };
            if !skip_sql_empty_prefix(rest).is_empty() {
                return Err(invalid_tx_control(
                    operation,
                    "trailing SQL is not permitted after ROLLBACK",
                ));
            }
            Ok(Some(WriterTxControl::Rollback))
        }
        "SAVEPOINT" | "RELEASE" => Ok(Some(WriterTxControl::Savepoint)),
        _ => unreachable!("all keywords in TRANSACTION_CONTROL_KEYWORDS are handled"),
    }
}

async fn run_query_row_on_client(
    client: &Client,
    rendered_sql: &str,
    params: &[SqlValue],
    operation: &'static str,
) -> StorageResult<Option<SqlRow>> {
    let bound: Vec<SqlParam<'_>> = params.iter().map(SqlParam).collect();
    let typed = bound.iter().map(|p| (p, p.pg_type()));
    let stream = client
        .query_typed_raw(rendered_sql, typed)
        .await
        .map_err(|err| map_pg_error(err, operation))?;
    pin_mut!(stream);
    let map_err = |err| map_pg_error(err, operation);
    match stream.try_next().await.map_err(&map_err)? {
        Some(row) => Ok(Some(decode_row_with(&row, operation, &map_err)?)),
        None => Ok(None),
    }
}

async fn run_query_all_on_client(
    client: &Client,
    rendered_sql: &str,
    params: &[SqlValue],
    operation: &'static str,
) -> StorageResult<Vec<SqlRow>> {
    let bound: Vec<SqlParam<'_>> = params.iter().map(SqlParam).collect();
    let typed: Vec<(&(dyn ToSql + Sync), Type)> = bound
        .iter()
        .map(|param| (param as &(dyn ToSql + Sync), param.pg_type()))
        .collect();
    let map_err = |err| map_pg_error(err, operation);
    let rows = client
        .query_typed(rendered_sql, &typed)
        .await
        .map_err(&map_err)?;
    rows.iter()
        .map(|row| decode_row_with(row, operation, &map_err))
        .collect()
}

async fn run_query_page_on_client(
    client: &Client,
    rendered_sql: &str,
    params: &[SqlValue],
    page: PageRequest,
    operation: &'static str,
) -> StorageResult<Vec<SqlRow>> {
    let bound: Vec<SqlParam<'_>> = params.iter().map(SqlParam).collect();
    let typed = bound.iter().map(|p| (p, p.pg_type()));
    let map_err = |err| map_pg_error(err, operation);
    let stream = client
        .query_typed_raw(rendered_sql, typed)
        .await
        .map_err(&map_err)?;
    if page.limit == 0 {
        return Ok(Vec::new());
    }
    pin_mut!(stream);
    let mut rows = Vec::new();
    let mut offset = page.offset;
    let mut remaining = u64::from(page.limit);
    while remaining > 0 {
        let Some(row) = stream.try_next().await.map_err(&map_err)? else {
            break;
        };
        if offset > 0 {
            offset -= 1;
            continue;
        }
        rows.push(decode_row_with(&row, operation, &map_err)?);
        remaining -= 1;
    }
    Ok(rows)
}

async fn run_query_consume_on_client(
    client: &Client,
    rendered_sql: &str,
    params: &[SqlValue],
    mut consumer: Box<dyn SqlRowConsumer>,
    operation: &'static str,
) -> StorageResult<Box<dyn SqlRowConsumer>> {
    let bound: Vec<SqlParam<'_>> = params.iter().map(SqlParam).collect();
    let typed = bound.iter().map(|p| (p, p.pg_type()));
    let map_err = |err| map_pg_error(err, operation);
    let stream = client
        .query_typed_raw(rendered_sql, typed)
        .await
        .map_err(&map_err)?;
    pin_mut!(stream);
    while let Some(row) = stream.try_next().await.map_err(&map_err)? {
        let sql_row = decode_row_with(&row, operation, &map_err)?;
        consumer.push_row(sql_row)?;
    }
    Ok(consumer)
}

async fn run_execute_on_client(
    client: &Client,
    rendered_sql: &str,
    params: &[SqlValue],
    operation: &'static str,
) -> StorageResult<u64> {
    let bound: Vec<SqlParam<'_>> = params.iter().map(SqlParam).collect();
    let typed: Vec<(&(dyn ToSql + Sync), Type)> = bound
        .iter()
        .map(|param| (param as &(dyn ToSql + Sync), param.pg_type()))
        .collect();
    client
        .execute_typed(rendered_sql, &typed)
        .await
        .map_err(|err| map_pg_error(err, operation))
}

async fn finish_read_tx<T>(
    tx: tokio_postgres::Transaction<'_>,
    result: StorageResult<T>,
    operation: &'static str,
) -> StorageResult<T> {
    match result {
        Ok(value) => {
            tx.commit()
                .await
                .map_err(|err| map_pg_error(err, operation))?;
            Ok(value)
        }
        Err(err) => {
            let _ = tx.rollback().await;
            Err(err)
        }
    }
}

/// Pooled read-only SQL reader over a Postgres store. Returns its connection to the pool on drop.
struct PostgresSqlReader {
    store: PooledStore,
    schema_name: Arc<str>,
}

#[async_trait]
impl SqlReader for PostgresSqlReader {
    async fn query_row(&mut self, statement: SqlStatement) -> StorageResult<Option<SqlRow>> {
        let rendered = render_pg_sql(&statement.sql, &self.schema_name, "query_row")?;
        let tx = self.store.read_transaction().await?;
        let result =
            run_query_row_on_client(tx.client(), &rendered, &statement.params, "query_row").await;
        finish_read_tx(tx, result, "query_row").await
    }

    async fn query_all(&mut self, statement: SqlStatement) -> StorageResult<Vec<SqlRow>> {
        let rendered = render_pg_sql(&statement.sql, &self.schema_name, "query_all")?;
        let tx = self.store.read_transaction().await?;
        let result =
            run_query_all_on_client(tx.client(), &rendered, &statement.params, "query_all").await;
        finish_read_tx(tx, result, "query_all").await
    }

    async fn query_consume(
        &mut self,
        statement: SqlStatement,
        consumer: Box<dyn SqlRowConsumer>,
    ) -> StorageResult<Box<dyn SqlRowConsumer>> {
        if let Some(keyword) = transaction_control_head(&statement.sql) {
            return Err(StorageError::InvalidInput {
                capability: StorageCapability::Sql,
                operation: "query_consume".into(),
                message: format!(
                    "row consumption does not execute transaction control ({keyword})"
                ),
            });
        }
        let rendered = render_pg_sql(&statement.sql, &self.schema_name, "query_consume")?;
        let tx = self.store.read_transaction().await?;
        let result = run_query_consume_on_client(
            tx.client(),
            &rendered,
            &statement.params,
            consumer,
            "query_consume",
        )
        .await;
        finish_read_tx(tx, result, "query_consume").await
    }

    async fn query_page(
        &mut self,
        statement: SqlStatement,
        page: PageRequest,
    ) -> StorageResult<Vec<SqlRow>> {
        let rendered = render_pg_sql(&statement.sql, &self.schema_name, "query_page")?;
        let tx = self.store.read_transaction().await?;
        let result = run_query_page_on_client(
            tx.client(),
            &rendered,
            &statement.params,
            page,
            "query_page",
        )
        .await;
        finish_read_tx(tx, result, "query_page").await
    }

    async fn query_scalar(&mut self, statement: SqlStatement) -> StorageResult<Option<SqlValue>> {
        let row = self.query_row(statement).await?;
        Ok(row.and_then(|r| r.columns.into_iter().next().map(|c| c.value)))
    }

    async fn explain(&mut self, statement: SqlStatement) -> StorageResult<Vec<SqlRow>> {
        let rendered = render_pg_sql(&statement.sql, &self.schema_name, "explain")?;
        let explain_sql = format!("EXPLAIN {rendered}");
        let tx = self.store.read_transaction().await?;
        let result =
            run_query_all_on_client(tx.client(), &explain_sql, &statement.params, "explain").await;
        finish_read_tx(tx, result, "explain").await
    }
}

/// Write-capable SQL connection over a Postgres store.
///
/// Holds the handle's per-handle write gate and one pooled connection until dropped. If dropped
/// while an explicit transaction is open, marks the connection abandoned and rolls back cleanly
/// before returning the connection to the pool and releasing the write gate.
struct PostgresSqlWriter {
    held: Option<PooledWriteStore>,
    stores: PostgresStores,
    schema_name: Arc<str>,
    in_explicit_tx: bool,
    atomic_unit_owned: bool,
}

impl PostgresSqlWriter {
    fn held_mut(&mut self, operation: &'static str) -> StorageResult<&mut PooledWriteStore> {
        self.held.as_mut().ok_or_else(|| StorageError::Pool {
            operation: operation.into(),
            message: "writer connection was discarded after a failed rollback".to_owned(),
        })
    }

    /// Roll back an open explicit transaction on this writer; if rollback itself fails, discard
    /// the connection and release the write gate so the dirty connection is never reused.
    async fn rollback_open_tx_best_effort(&mut self) {
        self.in_explicit_tx = false;
        let rollback_ok = match self.held.as_ref() {
            Some(held) => held.client().batch_execute("ROLLBACK").await.is_ok(),
            None => true,
        };
        if !rollback_ok {
            if let Some(held) = self.held.take() {
                let (store, _write_gate) = held.into_parts();
                store.mark_abandoned_transaction();
                store.discard();
                drop(_write_gate);
            }
        }
    }

    async fn begin_explicit_tx(&mut self, operation: &'static str) -> StorageResult<()> {
        if self.held.is_none() {
            return Err(StorageError::Pool {
                operation: operation.into(),
                message: "writer connection was discarded after a failed rollback".to_owned(),
            });
        }
        self.in_explicit_tx = true;
        let result = {
            let held = self.held.as_ref().expect("held writer checked above");
            begin_claimed_write_transaction(
                self.stores.writer_claim(),
                held,
                self.stores.quoted_schema(),
                "START TRANSACTION ISOLATION LEVEL READ COMMITTED, READ WRITE",
                operation,
                |err| map_pg_error(err, operation),
            )
            .await
        };
        match result {
            Ok(()) => Ok(()),
            Err(error) => {
                self.in_explicit_tx = false;
                if self
                    .held
                    .as_ref()
                    .is_some_and(|held| held.has_abandoned_transaction())
                {
                    if let Some(held) = self.held.take() {
                        let (store, _write_gate) = held.into_parts();
                        store.discard();
                        drop(_write_gate);
                    }
                }
                Err(error)
            }
        }
    }

    async fn commit_explicit_tx(&mut self, operation: &'static str) -> StorageResult<()> {
        let held = self.held_mut(operation)?;
        let result = held.client().batch_execute("COMMIT").await;
        match result {
            Ok(()) => {
                self.in_explicit_tx = false;
                Ok(())
            }
            Err(err) => {
                self.rollback_open_tx_best_effort().await;
                Err(map_pg_error(err, operation))
            }
        }
    }

    async fn rollback_explicit_tx(&mut self, operation: &'static str) -> StorageResult<()> {
        let held = self.held_mut(operation)?;
        let result = held.client().batch_execute("ROLLBACK").await;
        self.in_explicit_tx = false;
        if let Err(err) = result {
            if let Some(held) = self.held.take() {
                let (store, _write_gate) = held.into_parts();
                store.mark_abandoned_transaction();
                store.discard();
                drop(_write_gate);
            }
            return Err(map_pg_error(err, operation));
        }
        Ok(())
    }
}

impl Drop for PostgresSqlWriter {
    fn drop(&mut self) {
        if self.in_explicit_tx {
            if let Some(held) = self.held.take() {
                let (store, _write_gate) = held.into_parts();
                // Marked first: if no runtime is current, or the spawned task never runs, the pool
                // heals (or discards) this connection before handing it to the next caller.
                store.mark_abandoned_transaction();
                if let Ok(handle) = tokio::runtime::Handle::try_current() {
                    handle.spawn(async move {
                        if !store.roll_back_abandoned_transaction().await {
                            store.discard();
                        } else {
                            drop(store);
                        }
                        drop(_write_gate);
                    });
                }
            }
        }
    }
}

#[async_trait]
impl SqlReader for PostgresSqlWriter {
    async fn query_row(&mut self, statement: SqlStatement) -> StorageResult<Option<SqlRow>> {
        let rendered = render_pg_sql(&statement.sql, &self.schema_name, "writer.query_row")?;
        if self.in_explicit_tx {
            let held = self.held_mut("writer.query_row")?;
            return run_query_row_on_client(
                held.client(),
                &rendered,
                &statement.params,
                "writer.query_row",
            )
            .await;
        }
        let held = self.held_mut("writer.query_row")?;
        let tx = held.read_transaction().await?;
        let result = run_query_row_on_client(
            tx.client(),
            &rendered,
            &statement.params,
            "writer.query_row",
        )
        .await;
        finish_read_tx(tx, result, "writer.query_row").await
    }

    async fn query_all(&mut self, statement: SqlStatement) -> StorageResult<Vec<SqlRow>> {
        let rendered = render_pg_sql(&statement.sql, &self.schema_name, "writer.query_all")?;
        if self.in_explicit_tx {
            let held = self.held_mut("writer.query_all")?;
            return run_query_all_on_client(
                held.client(),
                &rendered,
                &statement.params,
                "writer.query_all",
            )
            .await;
        }
        let held = self.held_mut("writer.query_all")?;
        let tx = held.read_transaction().await?;
        let result = run_query_all_on_client(
            tx.client(),
            &rendered,
            &statement.params,
            "writer.query_all",
        )
        .await;
        finish_read_tx(tx, result, "writer.query_all").await
    }

    async fn query_consume(
        &mut self,
        statement: SqlStatement,
        consumer: Box<dyn SqlRowConsumer>,
    ) -> StorageResult<Box<dyn SqlRowConsumer>> {
        if let Some(keyword) = transaction_control_head(&statement.sql) {
            return Err(StorageError::InvalidInput {
                capability: StorageCapability::Sql,
                operation: "writer.query_consume".into(),
                message: format!(
                    "row consumption does not execute transaction control ({keyword})"
                ),
            });
        }
        let rendered = render_pg_sql(&statement.sql, &self.schema_name, "writer.query_consume")?;
        if self.in_explicit_tx {
            let held = self.held_mut("writer.query_consume")?;
            return run_query_consume_on_client(
                held.client(),
                &rendered,
                &statement.params,
                consumer,
                "writer.query_consume",
            )
            .await;
        }
        let held = self.held_mut("writer.query_consume")?;
        let tx = held.read_transaction().await?;
        let result = run_query_consume_on_client(
            tx.client(),
            &rendered,
            &statement.params,
            consumer,
            "writer.query_consume",
        )
        .await;
        finish_read_tx(tx, result, "writer.query_consume").await
    }

    async fn query_page(
        &mut self,
        statement: SqlStatement,
        page: PageRequest,
    ) -> StorageResult<Vec<SqlRow>> {
        let rendered = render_pg_sql(&statement.sql, &self.schema_name, "writer.query_page")?;
        if self.in_explicit_tx {
            let held = self.held_mut("writer.query_page")?;
            return run_query_page_on_client(
                held.client(),
                &rendered,
                &statement.params,
                page,
                "writer.query_page",
            )
            .await;
        }
        let held = self.held_mut("writer.query_page")?;
        let tx = held.read_transaction().await?;
        let result = run_query_page_on_client(
            tx.client(),
            &rendered,
            &statement.params,
            page,
            "writer.query_page",
        )
        .await;
        finish_read_tx(tx, result, "writer.query_page").await
    }

    async fn query_scalar(&mut self, statement: SqlStatement) -> StorageResult<Option<SqlValue>> {
        let row = SqlReader::query_row(self, statement).await?;
        Ok(row.and_then(|r| r.columns.into_iter().next().map(|c| c.value)))
    }

    async fn explain(&mut self, statement: SqlStatement) -> StorageResult<Vec<SqlRow>> {
        let rendered = render_pg_sql(&statement.sql, &self.schema_name, "writer.explain")?;
        let explain_sql = format!("EXPLAIN {rendered}");
        if self.in_explicit_tx {
            let held = self.held_mut("writer.explain")?;
            return run_query_all_on_client(
                held.client(),
                &explain_sql,
                &statement.params,
                "writer.explain",
            )
            .await;
        }
        let held = self.held_mut("writer.explain")?;
        let tx = held.read_transaction().await?;
        let result = run_query_all_on_client(
            tx.client(),
            &explain_sql,
            &statement.params,
            "writer.explain",
        )
        .await;
        finish_read_tx(tx, result, "writer.explain").await
    }
}

#[async_trait]
impl SqlWriter for PostgresSqlWriter {
    async fn execute(&mut self, statement: SqlStatement) -> StorageResult<u64> {
        if let Some(control) = classify_writer_tx_control(&statement.sql, "execute")? {
            if self.atomic_unit_owned && control != WriterTxControl::Savepoint {
                return Err(invalid_tx_control(
                    "execute",
                    "atomic_unit owns the transaction boundary; bare BEGIN/COMMIT/ROLLBACK is not permitted",
                ));
            }
            match control {
                WriterTxControl::Begin => {
                    if !statement.params.is_empty() {
                        return Err(invalid_tx_control(
                            "execute",
                            "BEGIN does not accept parameters",
                        ));
                    }
                    if self.in_explicit_tx {
                        return Err(StorageError::Transaction {
                            operation: "execute".into(),
                            message: "a transaction is already active on this writer".to_owned(),
                        });
                    }
                    self.begin_explicit_tx("execute").await?;
                    return Ok(0);
                }
                WriterTxControl::Commit => {
                    if !statement.params.is_empty() {
                        return Err(invalid_tx_control(
                            "execute",
                            "COMMIT does not accept parameters",
                        ));
                    }
                    if !self.in_explicit_tx {
                        return Err(StorageError::Transaction {
                            operation: "execute".into(),
                            message: "no active transaction on this writer".to_owned(),
                        });
                    }
                    self.commit_explicit_tx("execute").await?;
                    return Ok(0);
                }
                WriterTxControl::Rollback => {
                    if !statement.params.is_empty() {
                        return Err(invalid_tx_control(
                            "execute",
                            "ROLLBACK does not accept parameters",
                        ));
                    }
                    if !self.in_explicit_tx {
                        return Err(StorageError::Transaction {
                            operation: "execute".into(),
                            message: "no active transaction on this writer".to_owned(),
                        });
                    }
                    self.rollback_explicit_tx("execute").await?;
                    return Ok(0);
                }
                WriterTxControl::Savepoint => {
                    if !self.in_explicit_tx {
                        return Err(StorageError::Transaction {
                            operation: "execute".into(),
                            message: "savepoint control requires an active transaction".to_owned(),
                        });
                    }
                    let rendered = render_pg_sql(&statement.sql, &self.schema_name, "execute")?;
                    let held = self.held_mut("execute")?;
                    return run_execute_on_client(
                        held.client(),
                        &rendered,
                        &statement.params,
                        "execute",
                    )
                    .await;
                }
            }
        }

        let rendered = render_pg_sql(&statement.sql, &self.schema_name, "execute")?;
        if self.in_explicit_tx {
            let held = self.held_mut("execute")?;
            return run_execute_on_client(held.client(), &rendered, &statement.params, "execute")
                .await;
        }

        let held = self.held_mut("execute")?;
        let tx = held.write_transaction("execute").await?;
        let result =
            run_execute_on_client(tx.client(), &rendered, &statement.params, "execute").await;
        match result {
            Ok(affected) => {
                tx.commit()
                    .await
                    .map_err(|err| map_pg_error(err, "execute"))?;
                Ok(affected)
            }
            Err(err) => {
                let _ = tx.rollback().await;
                Err(err)
            }
        }
    }

    async fn execute_batch(&mut self, statements: Vec<SqlStatement>) -> StorageResult<u64> {
        reject_transaction_control_statements(&statements, "execute_batch")?;

        let mut rendered = Vec::with_capacity(statements.len());
        for stmt in &statements {
            rendered.push(render_pg_sql(
                &stmt.sql,
                &self.schema_name,
                "execute_batch",
            )?);
        }

        if self.in_explicit_tx {
            let held = self.held_mut("execute_batch")?;
            let client = held.client();
            client
                .batch_execute(&format!("SAVEPOINT {BATCH_SAVEPOINT}"))
                .await
                .map_err(|err| map_pg_error(err, "execute_batch"))?;
            let mut total = 0u64;
            for (sql, stmt) in rendered.iter().zip(&statements) {
                match run_execute_on_client(client, sql, &stmt.params, "execute_batch").await {
                    Ok(affected) => total += affected,
                    Err(err) => {
                        let _ = client
                            .batch_execute(&format!(
                                "ROLLBACK TO SAVEPOINT {BATCH_SAVEPOINT}; \
                                 RELEASE SAVEPOINT {BATCH_SAVEPOINT}"
                            ))
                            .await;
                        return Err(err);
                    }
                }
            }
            client
                .batch_execute(&format!("RELEASE SAVEPOINT {BATCH_SAVEPOINT}"))
                .await
                .map_err(|err| map_pg_error(err, "execute_batch"))?;
            return Ok(total);
        }

        let held = self.held_mut("execute_batch")?;
        let tx = held.write_transaction("execute_batch").await?;
        let mut total = 0u64;
        for (sql, stmt) in rendered.iter().zip(&statements) {
            match run_execute_on_client(tx.client(), sql, &stmt.params, "execute_batch").await {
                Ok(affected) => total += affected,
                Err(err) => {
                    let _ = tx.rollback().await;
                    return Err(err);
                }
            }
        }
        tx.commit()
            .await
            .map_err(|err| map_pg_error(err, "execute_batch"))?;
        Ok(total)
    }

    async fn execute_script(&mut self, script: String) -> StorageResult<()> {
        let rendered = render_pg_sql(&script, &self.schema_name, "execute_script")?;
        if self.in_explicit_tx {
            let held = self.held_mut("execute_script")?;
            return held
                .client()
                .batch_execute(&rendered)
                .await
                .map_err(|err| map_pg_error(err, "execute_script"));
        }
        let held = self.held_mut("execute_script")?;
        let tx = held.write_transaction("execute_script").await?;
        match tx.batch_execute(&rendered).await {
            Ok(()) => tx
                .commit()
                .await
                .map_err(|err| map_pg_error(err, "execute_script")),
            Err(err) => {
                let _ = tx.rollback().await;
                Err(map_pg_error(err, "execute_script"))
            }
        }
    }

    async fn execute_script_top_level(
        &mut self,
        maintenance: TopLevelMaintenance,
    ) -> StorageResult<()> {
        match maintenance {
            TopLevelMaintenance::Vacuum => Err(Maintenance::VacuumCapacity.refusal()),
            TopLevelMaintenance::WalCheckpointTruncate => Err(Maintenance::Checkpoint.refusal()),
        }
    }
}

impl PostgresStores {
    /// Return a [`SqlAccess`] handle backed by this store's pool, write gate, and writer claim.
    pub fn sql_access(&self) -> Arc<dyn SqlAccess> {
        Arc::new(self.clone())
    }
}

#[async_trait]
impl SqlAccess for PostgresStores {
    fn dialect(&self) -> SqlDialect {
        SqlDialect::Postgres
    }

    fn database_path(&self) -> Option<PathBuf> {
        None
    }

    async fn copy_database(
        &self,
        _destination: &Path,
        _deadline: Instant,
    ) -> StorageResult<DatabaseCopy> {
        Err(Maintenance::CopyDatabase.refusal())
    }

    async fn reader(&self) -> StorageResult<Box<dyn SqlReader>> {
        let store = self.store().await?;
        Ok(Box::new(PostgresSqlReader {
            store,
            schema_name: self.schema_name_arc(),
        }))
    }

    async fn writer(&self) -> StorageResult<Box<dyn SqlWriter>> {
        let held = self.store_for_write("writer").await?;
        Ok(Box::new(PostgresSqlWriter {
            held: Some(held),
            stores: self.clone(),
            schema_name: self.schema_name_arc(),
            in_explicit_tx: false,
            atomic_unit_owned: false,
        }))
    }

    async fn atomic_unit(&self, op: AtomicUnitOp) -> StorageResult<Box<dyn Any + Send>> {
        let held = self.store_for_write("atomic_unit").await?;
        let mut writer = PostgresSqlWriter {
            held: Some(held),
            stores: self.clone(),
            schema_name: self.schema_name_arc(),
            in_explicit_tx: false,
            atomic_unit_owned: true,
        };
        writer.begin_explicit_tx("atomic_unit").await?;
        match op(&mut writer).await {
            Ok(outcome) => {
                writer.commit_explicit_tx("atomic_unit").await?;
                Ok(outcome)
            }
            Err(err) => {
                writer.rollback_open_tx_best_effort().await;
                Err(err)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_transaction_control_matches_sqlite_keywords_and_skips_trivia() {
        for (sql, expected) in [
            ("BEGIN", "BEGIN"),
            ("  -- leading comment\nBEGIN IMMEDIATE", "BEGIN"),
            ("/* outer /* nested */ */ ;;; start transaction", "START"),
            ("\u{feff}commit", "COMMIT"),
            ("END TRANSACTION", "END"),
            ("rollback", "ROLLBACK"),
            ("SAVEPOINT sp1", "SAVEPOINT"),
            ("RELEASE sp1", "RELEASE"),
        ] {
            let err = reject_transaction_control_statements(
                &[
                    SqlStatement::new("SELECT 1", vec![]),
                    SqlStatement::new(sql, vec![]),
                ],
                "execute_batch",
            )
            .expect_err(&format!("must reject {sql:?}"));
            match err {
                StorageError::InvalidInput {
                    capability,
                    operation,
                    message,
                } => {
                    assert_eq!(capability, StorageCapability::Sql);
                    assert_eq!(operation, "execute_batch");
                    assert!(message.contains("index 1"), "{message}");
                    assert!(message.contains(expected), "{message}");
                }
                other => panic!("expected InvalidInput for {sql:?}, got {other:?}"),
            }
        }

        // Identifiers merely starting with a keyword must pass.
        reject_transaction_control_statements(
            &[
                SqlStatement::new("SELECT begin_at, commit_sha FROM {schema}.items", vec![]),
                SqlStatement::new("INSERT INTO {schema}.endpoints (id) VALUES (?1)", vec![]),
            ],
            "execute_batch",
        )
        .expect("non-keyword identifiers must pass");
    }

    #[test]
    fn classify_writer_tx_control_accepts_valid_forms_and_rejects_smuggled_tails() {
        assert_eq!(
            classify_writer_tx_control("BEGIN", "execute").unwrap(),
            Some(WriterTxControl::Begin)
        );
        assert_eq!(
            classify_writer_tx_control("BEGIN IMMEDIATE;", "execute").unwrap(),
            Some(WriterTxControl::Begin)
        );
        assert_eq!(
            classify_writer_tx_control("BEGIN DEFERRED TRANSACTION", "execute").unwrap(),
            Some(WriterTxControl::Begin)
        );
        assert_eq!(
            classify_writer_tx_control("START TRANSACTION", "execute").unwrap(),
            Some(WriterTxControl::Begin)
        );
        assert_eq!(
            classify_writer_tx_control("COMMIT", "execute").unwrap(),
            Some(WriterTxControl::Commit)
        );
        assert_eq!(
            classify_writer_tx_control("END TRANSACTION", "execute").unwrap(),
            Some(WriterTxControl::Commit)
        );
        assert_eq!(
            classify_writer_tx_control("ROLLBACK", "execute").unwrap(),
            Some(WriterTxControl::Rollback)
        );
        assert_eq!(
            classify_writer_tx_control("ROLLBACK WORK", "execute").unwrap(),
            Some(WriterTxControl::Rollback)
        );
        assert_eq!(
            classify_writer_tx_control("ROLLBACK TO SAVEPOINT sp1", "execute").unwrap(),
            Some(WriterTxControl::Savepoint)
        );
        assert_eq!(
            classify_writer_tx_control("ROLLBACK TRANSACTION TO sp1", "execute").unwrap(),
            Some(WriterTxControl::Savepoint)
        );
        assert_eq!(
            classify_writer_tx_control("SAVEPOINT sp1", "execute").unwrap(),
            Some(WriterTxControl::Savepoint)
        );
        assert_eq!(
            classify_writer_tx_control("RELEASE SAVEPOINT sp1", "execute").unwrap(),
            Some(WriterTxControl::Savepoint)
        );
        assert_eq!(
            classify_writer_tx_control("INSERT INTO {schema}.t VALUES (?1)", "execute").unwrap(),
            None
        );

        for smuggled in [
            "BEGIN; DROP TABLE x",
            "COMMIT; DELETE FROM x",
            "ROLLBACK; DELETE FROM x",
            "START TRANSACTION; SELECT 1",
            "BEGIN READ WRITE",
            "START",
        ] {
            assert!(
                matches!(
                    classify_writer_tx_control(smuggled, "execute"),
                    Err(StorageError::InvalidInput { .. })
                ),
                "expected InvalidInput for {smuggled:?}"
            );
        }
    }
}
