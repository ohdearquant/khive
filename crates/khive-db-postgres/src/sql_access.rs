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
//! | SQL render error / tx control in `execute_batch`, `execute_script`, or `query_consume` | `InvalidInput` (`Sql`) | Rejected before executing |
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
use crate::store::{GuardedTransaction, Maintenance};
use crate::stores::{PooledWriteStore, PostgresStores};
use crate::writer_claim::begin_claimed_write_transaction;

const BATCH_SAVEPOINT: &str = "khive_execute_batch";

const AMBIGUOUS_BACKSLASH_LITERAL_ERR: &str =
    "ordinary single-quoted string literal contains a backslash, which is ambiguous when \
     standard_conforming_strings is off; write the literal as an E'...' string or without the \
     backslash";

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

/// Return whether the `'` at `quote_offset` opens a Postgres escape string (`E'...'` or
/// `e'...'`) whose prefix is not part of a longer identifier.
fn is_escape_string_quote(bytes: &[u8], quote_offset: usize) -> bool {
    if quote_offset == 0 || !matches!(bytes[quote_offset - 1], b'E' | b'e') {
        return false;
    }
    let prefix_pos = quote_offset - 1;
    if prefix_pos >= 3 && &bytes[prefix_pos - 3..prefix_pos] == b"\xEF\xBB\xBF" {
        return true;
    }
    if prefix_pos > 0 {
        let prev = bytes[prefix_pos - 1];
        if prev.is_ascii_alphanumeric() || prev == b'_' || prev == b'$' || prev >= 0x80 {
            return false;
        }
    }
    true
}

/// If `sql[start..]` begins a Postgres dollar-quote delimiter (`$$` or `$tag$`), return the byte
/// offset immediately after the closing `$`.
///
/// Called at token boundaries (identifiers containing `$` such as `a$b` are consumed as whole
/// words before this check), matching Postgres's `dolq_start` / `dolq_cont` character classes.
fn match_dollar_quote_tag(sql: &str, start: usize) -> Option<usize> {
    let bytes = sql.as_bytes();
    if bytes.get(start) != Some(&b'$') {
        return None;
    }
    let mut pos = start + 1;
    if bytes.get(pos) == Some(&b'$') {
        return Some(pos + 1);
    }
    let mut chars = sql[pos..].chars();
    let first = chars.next()?;
    if !(first.is_ascii_alphabetic() || first == '_' || (!first.is_ascii() && first != '\u{feff}'))
    {
        return None;
    }
    pos += first.len_utf8();
    for ch in chars {
        if ch == '$' {
            return Some(pos + 1);
        }
        if ch.is_ascii_alphanumeric() || ch == '_' || (!ch.is_ascii() && ch != '\u{feff}') {
            pos += ch.len_utf8();
        } else {
            return None;
        }
    }
    None
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SqlToken<'a> {
    Word(&'a [u8]),
    Semicolon,
    Literal,
    Punct(u8),
}

/// Single lexical scanner over UTF-8 SQL text shared by `execute`, `execute_batch`,
/// `execute_script`, and `query_consume`.
///
/// Skips ASCII whitespace, UTF-8 BOMs, `--` line comments, nested `/* ... */` block comments,
/// single-quoted strings (`'...'` and Postgres `E'...'`/`e'...'` escape strings), double-quoted
/// identifiers (`"..."`), and Postgres dollar-quoted bodies (`$$...$$` and `$tag$...$tag$`).
///
/// When created with [`SqlScanner::for_simple_protocol`] (used by `execute_script`, which sends
/// multi-statement SQL via `batch_execute`), ordinary (non-`E`) single-quoted strings containing
/// `\` are refused because their closing quote depends on the session's
/// `standard_conforming_strings` setting and a mis-scanned literal could hide a subsequent
/// transaction-control statement. When created with [`SqlScanner::for_extended_protocol`] (used by
/// single-statement extended-protocol paths `execute`, `execute_batch`, and `query_consume`),
/// ordinary backslash literals such as `LIKE ... ESCAPE '\'` are allowed because Postgres itself
/// rejects multiple commands in a single extended-protocol statement.
#[derive(Clone, Copy)]
struct SqlScanner<'a> {
    sql: &'a str,
    bytes: &'a [u8],
    pos: usize,
    reject_ordinary_backslash: bool,
}

impl<'a> SqlScanner<'a> {
    fn for_simple_protocol(sql: &'a str) -> Self {
        Self {
            sql,
            bytes: sql.as_bytes(),
            pos: 0,
            reject_ordinary_backslash: true,
        }
    }

    fn for_extended_protocol(sql: &'a str) -> Self {
        Self {
            sql,
            bytes: sql.as_bytes(),
            pos: 0,
            reject_ordinary_backslash: false,
        }
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    /// Skip ASCII whitespace, UTF-8 BOMs, `--` line comments, and nested `/* ... */` block
    /// comments. Fails if a block comment reaches EOF without closing.
    fn skip_trivia(&mut self) -> Result<(), &'static str> {
        let len = self.bytes.len();
        loop {
            while self.pos < len && self.bytes[self.pos].is_ascii_whitespace() {
                self.pos += 1;
            }
            if self.bytes[self.pos..].starts_with(b"\xEF\xBB\xBF") {
                self.pos += 3;
                continue;
            }
            if self.bytes[self.pos..].starts_with(b"--") {
                self.pos += 2;
                while self.pos < len && self.bytes[self.pos] != b'\n' {
                    self.pos += 1;
                }
                if self.pos < len {
                    self.pos += 1;
                }
                continue;
            }
            if self.bytes[self.pos..].starts_with(b"/*") {
                self.pos += 2;
                let mut depth = 1usize;
                while depth > 0 {
                    if self.pos + 1 < len
                        && self.bytes[self.pos] == b'/'
                        && self.bytes[self.pos + 1] == b'*'
                    {
                        depth += 1;
                        self.pos += 2;
                    } else if self.pos + 1 < len
                        && self.bytes[self.pos] == b'*'
                        && self.bytes[self.pos + 1] == b'/'
                    {
                        depth -= 1;
                        self.pos += 2;
                    } else if self.pos >= len {
                        return Err("unterminated block comment");
                    } else {
                        self.pos += 1;
                    }
                }
                continue;
            }
            break;
        }
        Ok(())
    }

    /// Skip trivia and empty statements (`;`) before an executable statement or trailing EOF.
    fn skip_empty_prefix(&mut self) -> Result<(), &'static str> {
        loop {
            self.skip_trivia()?;
            if self.bytes.get(self.pos) == Some(&b';') {
                self.pos += 1;
                continue;
            }
            break;
        }
        Ok(())
    }

    fn consume_word(&mut self) -> Option<&'a [u8]> {
        let start = self.pos;
        let starts_with_digit = self.bytes.get(start).is_some_and(u8::is_ascii_digit);
        while self.pos < self.bytes.len() {
            if self.bytes[self.pos..].starts_with(b"\xEF\xBB\xBF") {
                break;
            }
            let b = self.bytes[self.pos];
            if b.is_ascii_alphanumeric()
                || b == b'_'
                || (!starts_with_digit && self.pos > start && b == b'$')
            {
                self.pos += 1;
            } else if b >= 0x80 {
                let Some(ch) = self.sql[self.pos..].chars().next() else {
                    break;
                };
                if ch.is_alphanumeric() {
                    self.pos += ch.len_utf8();
                } else {
                    break;
                }
            } else {
                break;
            }
        }
        (self.pos > start).then_some(&self.bytes[start..self.pos])
    }

    /// Return one identifier/keyword token after whitespace, BOM, and comment trivia (stopping at
    /// `;` and punctuation).
    fn next_word(&mut self) -> Result<Option<&'a [u8]>, &'static str> {
        self.skip_trivia()?;
        Ok(self.consume_word())
    }

    fn skip_single_quoted(&mut self) -> Result<(), &'static str> {
        let escape_string = is_escape_string_quote(self.bytes, self.pos);
        self.pos += 1;
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == b'\\' {
                if escape_string {
                    self.pos += 1;
                    if let Some(ch) = self.sql[self.pos..].chars().next() {
                        self.pos += ch.len_utf8();
                    } else {
                        return Err("unterminated single-quoted string literal");
                    }
                } else if self.reject_ordinary_backslash {
                    return Err(AMBIGUOUS_BACKSLASH_LITERAL_ERR);
                } else {
                    self.pos += 1;
                }
            } else if b == b'\'' {
                if self.bytes.get(self.pos + 1) == Some(&b'\'') {
                    self.pos += 2;
                } else {
                    self.pos += 1;
                    return Ok(());
                }
            } else {
                self.pos += 1;
            }
        }
        Err("unterminated single-quoted string literal")
    }

    fn skip_double_quoted(&mut self) -> Result<(), &'static str> {
        self.pos += 1;
        while self.pos < self.bytes.len() {
            if self.bytes[self.pos] == b'"' {
                if self.bytes.get(self.pos + 1) == Some(&b'"') {
                    self.pos += 2;
                } else {
                    self.pos += 1;
                    return Ok(());
                }
            } else {
                self.pos += 1;
            }
        }
        Err("unterminated double-quoted identifier")
    }

    fn try_skip_dollar_quoted(&mut self) -> Result<bool, &'static str> {
        let Some(tag_end) = match_dollar_quote_tag(self.sql, self.pos) else {
            return Ok(false);
        };
        let delim = &self.sql[self.pos..tag_end];
        let Some(rel_close) = self.sql[tag_end..].find(delim) else {
            return Err("unterminated dollar-quoted literal");
        };
        self.pos = tag_end + rel_close + delim.len();
        Ok(true)
    }

    /// Return the next lexical token after skipping trivia.
    fn next_token(&mut self) -> Result<Option<SqlToken<'a>>, &'static str> {
        self.skip_trivia()?;
        if self.is_eof() {
            return Ok(None);
        }
        match self.bytes[self.pos] {
            b';' => {
                self.pos += 1;
                Ok(Some(SqlToken::Semicolon))
            }
            b'\'' => {
                self.skip_single_quoted()?;
                Ok(Some(SqlToken::Literal))
            }
            b'"' => {
                self.skip_double_quoted()?;
                Ok(Some(SqlToken::Literal))
            }
            b'$' => {
                if self.try_skip_dollar_quoted()? {
                    Ok(Some(SqlToken::Literal))
                } else {
                    self.pos += 1;
                    Ok(Some(SqlToken::Punct(b'$')))
                }
            }
            _ => {
                if let Some(word) = self.consume_word() {
                    Ok(Some(SqlToken::Word(word)))
                } else {
                    let b = self.bytes[self.pos];
                    let advance = self.sql[self.pos..]
                        .chars()
                        .next()
                        .map_or(1, char::len_utf8);
                    self.pos += advance;
                    Ok(Some(SqlToken::Punct(b)))
                }
            }
        }
    }
}

/// Normalised kind of a top-level Postgres transaction-control statement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TxControlKind {
    Begin,
    Commit,
    Rollback,
    RollbackToSavepoint,
    Savepoint,
    Release,
    PrepareTransaction,
    CommitPrepared,
    RollbackPrepared,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TxControlStatement {
    kind: TxControlKind,
    keyword: &'static str,
}

/// Recognise a top-level transaction-control statement head from its first identifier token and
/// the scanner positioned immediately after that token.
///
/// Advances `scanner` past secondary head keywords consumed by the match (`START TRANSACTION`,
/// `ROLLBACK [WORK|TRANSACTION] TO`, `PREPARE TRANSACTION`, `COMMIT PREPARED`,
/// `ROLLBACK PREPARED`). Shared by `execute`, `execute_batch`, `execute_script`, and
/// `query_consume`.
fn recognize_tx_control(
    first: &[u8],
    scanner: &mut SqlScanner<'_>,
) -> Result<Option<TxControlStatement>, &'static str> {
    if first.eq_ignore_ascii_case(b"BEGIN") {
        return Ok(Some(TxControlStatement {
            kind: TxControlKind::Begin,
            keyword: "BEGIN",
        }));
    }
    if first.eq_ignore_ascii_case(b"START") {
        let mut peek = *scanner;
        return match peek.next_token()? {
            Some(SqlToken::Word(next)) if next.eq_ignore_ascii_case(b"TRANSACTION") => {
                *scanner = peek;
                Ok(Some(TxControlStatement {
                    kind: TxControlKind::Begin,
                    keyword: "START TRANSACTION",
                }))
            }
            _ => Err("expected TRANSACTION after START"),
        };
    }
    if first.eq_ignore_ascii_case(b"COMMIT") {
        let mut peek = *scanner;
        return match peek.next_token()? {
            Some(SqlToken::Word(next)) if next.eq_ignore_ascii_case(b"PREPARED") => {
                *scanner = peek;
                Ok(Some(TxControlStatement {
                    kind: TxControlKind::CommitPrepared,
                    keyword: "COMMIT PREPARED",
                }))
            }
            _ => Ok(Some(TxControlStatement {
                kind: TxControlKind::Commit,
                keyword: "COMMIT",
            })),
        };
    }
    if first.eq_ignore_ascii_case(b"END") {
        return Ok(Some(TxControlStatement {
            kind: TxControlKind::Commit,
            keyword: "END",
        }));
    }
    if first.eq_ignore_ascii_case(b"ROLLBACK") {
        let mut peek = *scanner;
        return match peek.next_token()? {
            Some(SqlToken::Word(next)) if next.eq_ignore_ascii_case(b"PREPARED") => {
                *scanner = peek;
                Ok(Some(TxControlStatement {
                    kind: TxControlKind::RollbackPrepared,
                    keyword: "ROLLBACK PREPARED",
                }))
            }
            Some(SqlToken::Word(next)) if next.eq_ignore_ascii_case(b"TO") => {
                *scanner = peek;
                Ok(Some(TxControlStatement {
                    kind: TxControlKind::RollbackToSavepoint,
                    keyword: "ROLLBACK TO",
                }))
            }
            Some(SqlToken::Word(next))
                if next.eq_ignore_ascii_case(b"WORK")
                    || next.eq_ignore_ascii_case(b"TRANSACTION") =>
            {
                let mut after_peek = peek;
                match after_peek.next_token()? {
                    Some(SqlToken::Word(after)) if after.eq_ignore_ascii_case(b"TO") => {
                        *scanner = after_peek;
                        Ok(Some(TxControlStatement {
                            kind: TxControlKind::RollbackToSavepoint,
                            keyword: "ROLLBACK TO",
                        }))
                    }
                    _ => Ok(Some(TxControlStatement {
                        kind: TxControlKind::Rollback,
                        keyword: "ROLLBACK",
                    })),
                }
            }
            _ => Ok(Some(TxControlStatement {
                kind: TxControlKind::Rollback,
                keyword: "ROLLBACK",
            })),
        };
    }
    if first.eq_ignore_ascii_case(b"ABORT") {
        return Ok(Some(TxControlStatement {
            kind: TxControlKind::Rollback,
            keyword: "ABORT",
        }));
    }
    if first.eq_ignore_ascii_case(b"SAVEPOINT") {
        return Ok(Some(TxControlStatement {
            kind: TxControlKind::Savepoint,
            keyword: "SAVEPOINT",
        }));
    }
    if first.eq_ignore_ascii_case(b"RELEASE") {
        return Ok(Some(TxControlStatement {
            kind: TxControlKind::Release,
            keyword: "RELEASE",
        }));
    }
    if first.eq_ignore_ascii_case(b"PREPARE") {
        let mut peek = *scanner;
        return match peek.next_token()? {
            Some(SqlToken::Word(next)) if next.eq_ignore_ascii_case(b"TRANSACTION") => {
                *scanner = peek;
                Ok(Some(TxControlStatement {
                    kind: TxControlKind::PrepareTransaction,
                    keyword: "PREPARE TRANSACTION",
                }))
            }
            _ => Ok(None),
        };
    }
    Ok(None)
}

/// Finish scanning the current statement up to the next `;` or EOF, refusing unterminated comments
/// or literals, `BEGIN ATOMIC` blocks, and (when scanning for the simple query protocol) ordinary
/// single-quoted literals containing backslashes.
fn scan_statement_body(
    scanner: &mut SqlScanner<'_>,
    mut prev_was_begin: bool,
    mut prev_was_dot: bool,
) -> Result<(), &'static str> {
    loop {
        match scanner.next_token()? {
            None | Some(SqlToken::Semicolon) => return Ok(()),
            Some(SqlToken::Word(word)) => {
                if prev_was_begin && word.eq_ignore_ascii_case(b"ATOMIC") {
                    return Err(
                        "BEGIN ATOMIC blocks are refused; use a dollar-quoted function body \
                         instead",
                    );
                }
                prev_was_begin = !prev_was_dot && word.eq_ignore_ascii_case(b"BEGIN");
                prev_was_dot = false;
            }
            Some(SqlToken::Punct(b'.')) => {
                prev_was_begin = false;
                prev_was_dot = true;
            }
            Some(SqlToken::Literal | SqlToken::Punct(_)) => {
                prev_was_begin = false;
                prev_was_dot = false;
            }
        }
    }
}

/// Scan every top-level statement from `scanner`'s current position and return the first
/// recognised transaction-control statement, if any.
fn find_tx_control_from(
    scanner: &mut SqlScanner<'_>,
) -> Result<Option<TxControlStatement>, &'static str> {
    loop {
        scanner.skip_empty_prefix()?;
        if scanner.is_eof() {
            return Ok(None);
        }

        let mut prev_was_begin = false;
        let mut prev_was_dot = false;
        match scanner.next_token()? {
            None => return Ok(None),
            Some(SqlToken::Semicolon) => continue,
            Some(SqlToken::Word(word)) => {
                if let Some(tx) = recognize_tx_control(word, scanner)? {
                    return Ok(Some(tx));
                }
                prev_was_begin = word.eq_ignore_ascii_case(b"BEGIN");
            }
            Some(SqlToken::Punct(b'.')) => {
                prev_was_dot = true;
            }
            Some(SqlToken::Literal | SqlToken::Punct(_)) => {}
        }

        scan_statement_body(scanner, prev_was_begin, prev_was_dot)?;
    }
}

/// Refuse any script containing a transaction-control statement before sending anything to the
/// server.
///
/// Scans every top-level statement in `script` after skipping whitespace, UTF-8 BOMs, line
/// comments, nested block comments, single-quoted strings (including `E'...'` escape strings),
/// double-quoted identifiers, and Postgres dollar-quoted bodies (`$$...$$`, `$tag$...$tag$`).
///
/// Refusal on undecidable syntax is deliberate: ordinary (non-`E`) single-quoted string literals
/// containing a backslash (whose escaping depends on `standard_conforming_strings`), SQL-standard
/// `BEGIN ATOMIC ... END` function or procedure bodies, and unterminated comments or literals
/// cannot be delimited safely without a full session-aware SQL parser, so they are refused rather
/// than allowed through. Write backslash-bearing literals as `E'...'` strings or bind them as
/// parameters, and use dollar-quoted bodies (`$$...$$` or `$tag$...$tag$`) for `DO` blocks and
/// procedural functions.
fn reject_script_transaction_control(script: &str, operation: &'static str) -> StorageResult<()> {
    let mut scanner = SqlScanner::for_simple_protocol(script);
    let found = find_tx_control_from(&mut scanner).map_err(|reason| {
        invalid_tx_control(
            operation,
            format!("cannot scan script for transaction control: {reason}"),
        )
    })?;
    if let Some(tx) = found {
        return Err(invalid_tx_control(
            operation,
            format!(
                "execute_script does not allow transaction-control statement \
                 ({}); the writer owns the transaction boundary on Postgres",
                tx.keyword
            ),
        ));
    }
    Ok(())
}

/// Reject transaction-control statements in `statements` with the same [`StorageError::InvalidInput`]
/// contract as SQLite's `execute_batch`.
///
/// Each statement is sent individually via `execute_typed` (extended query protocol), where
/// Postgres also refuses a second command in the same string. Ordinary single-quoted literals
/// containing backslashes (such as `LIKE ... ESCAPE '\'`) are therefore allowed, while head and
/// trailing transaction-control refusal stay active.
fn reject_transaction_control_statements(
    statements: &[SqlStatement],
    operation: &'static str,
) -> StorageResult<()> {
    for (index, statement) in statements.iter().enumerate() {
        let mut scanner = SqlScanner::for_extended_protocol(&statement.sql);
        let found = find_tx_control_from(&mut scanner).map_err(|reason| {
            invalid_tx_control(
                operation,
                format!("cannot scan statement at index {index} for transaction control: {reason}"),
            )
        })?;
        if let Some(tx) = found {
            return Err(StorageError::InvalidInput {
                capability: StorageCapability::Sql,
                operation: operation.into(),
                message: format!(
                    "statement at index {index} is transaction control ({}); \
                     execute_batch owns the BEGIN/COMMIT boundary for the whole \
                     batch — remove transaction-control statements from the batch",
                    tx.keyword
                ),
            });
        }
    }
    Ok(())
}

/// Reject transaction-control statements submitted to `query_consume`.
///
/// `query_consume` sends the statement via `query_typed_raw` (extended query protocol), where
/// Postgres also refuses a second command in the same string. Ordinary single-quoted literals
/// containing backslashes (such as `LIKE ... ESCAPE '\'`) are therefore allowed, while head and
/// trailing transaction-control refusal stay active.
fn reject_query_consume_tx_control(sql: &str, operation: &'static str) -> StorageResult<()> {
    let mut scanner = SqlScanner::for_extended_protocol(sql);
    let found = find_tx_control_from(&mut scanner).map_err(|reason| {
        invalid_tx_control(
            operation,
            format!("cannot scan statement for transaction control: {reason}"),
        )
    })?;
    if let Some(tx) = found {
        return Err(StorageError::InvalidInput {
            capability: StorageCapability::Sql,
            operation: operation.into(),
            message: format!(
                "row consumption does not execute transaction control ({})",
                tx.keyword
            ),
        });
    }
    Ok(())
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
/// Uses the shared [`recognize_tx_control`] recogniser. Top-level `BEGIN` / `START TRANSACTION`,
/// `COMMIT` / `END`, and `ROLLBACK` / `ABORT` are validated so no trailing executable statement
/// can be smuggled after the keyword (their caller text is never sent to the server). `SAVEPOINT`,
/// `RELEASE`, `ROLLBACK [WORK|TRANSACTION] TO`, and ordinary statements are sent via
/// `execute_typed` (extended query protocol), where the Postgres server also refuses a second
/// command in the same string. `PREPARE TRANSACTION`, `COMMIT PREPARED`, and `ROLLBACK PREPARED`
/// are returned so the caller refuses them by name in every state. Ordinary single-quoted literals
/// containing backslashes (such as `LIKE ... ESCAPE '\'`) are allowed on this extended-protocol
/// path while head recognition and trailing transaction-control refusal remain in place.
fn classify_writer_tx_control(
    sql: &str,
    operation: &'static str,
) -> StorageResult<Option<TxControlStatement>> {
    let mut scanner = SqlScanner::for_extended_protocol(sql);
    let scan_err = |reason: &'static str| invalid_tx_control(operation, reason);
    scanner.skip_empty_prefix().map_err(scan_err)?;
    if scanner.is_eof() {
        return Ok(None);
    }

    let mut prev_was_begin = false;
    let mut prev_was_dot = false;
    let head = match scanner.next_token().map_err(scan_err)? {
        None => return Ok(None),
        Some(SqlToken::Semicolon) => None,
        Some(SqlToken::Word(word)) => {
            prev_was_begin = word.eq_ignore_ascii_case(b"BEGIN");
            recognize_tx_control(word, &mut scanner).map_err(scan_err)?
        }
        Some(SqlToken::Punct(b'.')) => {
            prev_was_dot = true;
            None
        }
        Some(SqlToken::Literal | SqlToken::Punct(_)) => None,
    };

    let Some(tx) = head else {
        scan_statement_body(&mut scanner, prev_was_begin, prev_was_dot).map_err(scan_err)?;
        if let Some(trailing) = find_tx_control_from(&mut scanner).map_err(scan_err)? {
            return Err(invalid_tx_control(
                operation,
                format!(
                    "trailing transaction-control statement ({}) is not permitted in execute",
                    trailing.keyword
                ),
            ));
        }
        return Ok(None);
    };

    match tx.kind {
        TxControlKind::Begin => {
            if tx.keyword == "START TRANSACTION" {
                scanner.skip_empty_prefix().map_err(scan_err)?;
                if !scanner.is_eof() {
                    return Err(invalid_tx_control(
                        operation,
                        "only bare START TRANSACTION is supported through execute",
                    ));
                }
            } else {
                let mut saw_mode = false;
                let mut saw_tx = false;
                while let Some(token) = scanner.next_word().map_err(scan_err)? {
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
                }
                scanner.skip_empty_prefix().map_err(scan_err)?;
                if !scanner.is_eof() {
                    return Err(invalid_tx_control(
                        operation,
                        "trailing SQL is not permitted after BEGIN",
                    ));
                }
            }
            Ok(Some(tx))
        }
        TxControlKind::Commit | TxControlKind::Rollback => {
            if let Some(token) = scanner.next_word().map_err(scan_err)? {
                if !(token.eq_ignore_ascii_case(b"TRANSACTION")
                    || token.eq_ignore_ascii_case(b"WORK"))
                {
                    return Err(invalid_tx_control(
                        operation,
                        format!("unsupported trailing tokens in {} statement", tx.keyword),
                    ));
                }
            }
            if scanner.next_word().map_err(scan_err)?.is_some() {
                return Err(invalid_tx_control(
                    operation,
                    format!("trailing SQL is not permitted after {}", tx.keyword),
                ));
            }
            scanner.skip_empty_prefix().map_err(scan_err)?;
            if !scanner.is_eof() {
                return Err(invalid_tx_control(
                    operation,
                    format!("trailing SQL is not permitted after {}", tx.keyword),
                ));
            }
            Ok(Some(tx))
        }
        TxControlKind::Savepoint | TxControlKind::Release | TxControlKind::RollbackToSavepoint => {
            scan_statement_body(&mut scanner, false, false).map_err(scan_err)?;
            if let Some(trailing) = find_tx_control_from(&mut scanner).map_err(scan_err)? {
                return Err(invalid_tx_control(
                    operation,
                    format!(
                        "trailing transaction-control statement ({}) is not permitted after {}",
                        trailing.keyword, tx.keyword
                    ),
                ));
            }
            Ok(Some(tx))
        }
        TxControlKind::PrepareTransaction
        | TxControlKind::CommitPrepared
        | TxControlKind::RollbackPrepared => Ok(Some(tx)),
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

async fn finish_guarded_tx<T>(
    tx: GuardedTransaction<'_>,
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
        let tx = self.store.begin_read_transaction().await?;
        let result =
            run_query_row_on_client(tx.client(), &rendered, &statement.params, "query_row").await;
        finish_guarded_tx(tx, result, "query_row").await
    }

    async fn query_all(&mut self, statement: SqlStatement) -> StorageResult<Vec<SqlRow>> {
        let rendered = render_pg_sql(&statement.sql, &self.schema_name, "query_all")?;
        let tx = self.store.begin_read_transaction().await?;
        let result =
            run_query_all_on_client(tx.client(), &rendered, &statement.params, "query_all").await;
        finish_guarded_tx(tx, result, "query_all").await
    }

    async fn query_consume(
        &mut self,
        statement: SqlStatement,
        consumer: Box<dyn SqlRowConsumer>,
    ) -> StorageResult<Box<dyn SqlRowConsumer>> {
        reject_query_consume_tx_control(&statement.sql, "query_consume")?;
        let rendered = render_pg_sql(&statement.sql, &self.schema_name, "query_consume")?;
        let tx = self.store.begin_read_transaction().await?;
        let result = run_query_consume_on_client(
            tx.client(),
            &rendered,
            &statement.params,
            consumer,
            "query_consume",
        )
        .await;
        finish_guarded_tx(tx, result, "query_consume").await
    }

    async fn query_page(
        &mut self,
        statement: SqlStatement,
        page: PageRequest,
    ) -> StorageResult<Vec<SqlRow>> {
        let rendered = render_pg_sql(&statement.sql, &self.schema_name, "query_page")?;
        let tx = self.store.begin_read_transaction().await?;
        let result = run_query_page_on_client(
            tx.client(),
            &rendered,
            &statement.params,
            page,
            "query_page",
        )
        .await;
        finish_guarded_tx(tx, result, "query_page").await
    }

    async fn query_scalar(&mut self, statement: SqlStatement) -> StorageResult<Option<SqlValue>> {
        let row = self.query_row(statement).await?;
        Ok(row.and_then(|r| r.columns.into_iter().next().map(|c| c.value)))
    }

    async fn explain(&mut self, statement: SqlStatement) -> StorageResult<Vec<SqlRow>> {
        let rendered = render_pg_sql(&statement.sql, &self.schema_name, "explain")?;
        let explain_sql = format!("EXPLAIN {rendered}");
        let tx = self.store.begin_read_transaction().await?;
        let result =
            run_query_all_on_client(tx.client(), &explain_sql, &statement.params, "explain").await;
        finish_guarded_tx(tx, result, "explain").await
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
        let rollback_ok = match self.held.as_ref() {
            Some(held) => {
                held.mark_abandoned_transaction();
                held.roll_back_abandoned_transaction().await
            }
            None => true,
        };
        self.in_explicit_tx = false;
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
        held.mark_abandoned_transaction();
        let result = held.client().batch_execute("COMMIT").await;
        match result {
            Ok(()) => {
                held.clear_abandoned_transaction();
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
        held.mark_abandoned_transaction();
        let result = held.client().batch_execute("ROLLBACK").await;
        match result {
            Ok(()) => {
                held.clear_abandoned_transaction();
                self.in_explicit_tx = false;
                Ok(())
            }
            Err(err) => {
                self.in_explicit_tx = false;
                if let Some(held) = self.held.take() {
                    let (store, _write_gate) = held.into_parts();
                    store.mark_abandoned_transaction();
                    store.discard();
                    drop(_write_gate);
                }
                Err(map_pg_error(err, operation))
            }
        }
    }

    /// Commit an `atomic_unit`-owned transaction, consuming the writer and keeping `held` intact
    /// across awaits so dropping this future mid-`COMMIT` returns the connection to the pool
    /// marked abandoned before releasing the write gate.
    async fn commit_owned_tx(mut self, operation: &'static str) -> StorageResult<()> {
        self.in_explicit_tx = false;
        let held = self.held.take().ok_or_else(|| StorageError::Pool {
            operation: operation.into(),
            message: "writer connection was discarded after a failed rollback".to_owned(),
        })?;
        held.mark_abandoned_transaction();
        match held.client().batch_execute("COMMIT").await {
            Ok(()) => {
                held.clear_abandoned_transaction();
                drop(held);
                Ok(())
            }
            Err(err) => {
                if !held.roll_back_abandoned_transaction().await {
                    let (store, _write_gate) = held.into_parts();
                    store.discard();
                    drop(_write_gate);
                } else {
                    drop(held);
                }
                Err(map_pg_error(err, operation))
            }
        }
    }

    /// Roll back an `atomic_unit`-owned transaction, consuming the writer and keeping `held`
    /// intact across awaits so dropping this future mid-`ROLLBACK` returns the connection to the
    /// pool marked abandoned before releasing the write gate.
    async fn rollback_owned_tx(mut self) {
        self.in_explicit_tx = false;
        if let Some(held) = self.held.take() {
            held.mark_abandoned_transaction();
            if !held.roll_back_abandoned_transaction().await {
                let (store, _write_gate) = held.into_parts();
                store.discard();
                drop(_write_gate);
            } else {
                drop(held);
            }
        }
    }
}

impl Drop for PostgresSqlWriter {
    fn drop(&mut self) {
        if self.in_explicit_tx {
            if let Some(held) = self.held.take() {
                // Marked first: if no runtime is current, or the spawned task never runs or is
                // cancelled mid-rollback, the pool heals (or discards) this connection before
                // handing it to the next caller. Keep `held` intact across awaits so `store`
                // always drops before `_write_gate`.
                held.mark_abandoned_transaction();
                if let Ok(handle) = tokio::runtime::Handle::try_current() {
                    handle.spawn(async move {
                        if !held.roll_back_abandoned_transaction().await {
                            let (store, _write_gate) = held.into_parts();
                            store.discard();
                            drop(_write_gate);
                        } else {
                            drop(held);
                        }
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
        let tx = held.begin_read_transaction().await?;
        let result = run_query_row_on_client(
            tx.client(),
            &rendered,
            &statement.params,
            "writer.query_row",
        )
        .await;
        finish_guarded_tx(tx, result, "writer.query_row").await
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
        let tx = held.begin_read_transaction().await?;
        let result = run_query_all_on_client(
            tx.client(),
            &rendered,
            &statement.params,
            "writer.query_all",
        )
        .await;
        finish_guarded_tx(tx, result, "writer.query_all").await
    }

    async fn query_consume(
        &mut self,
        statement: SqlStatement,
        consumer: Box<dyn SqlRowConsumer>,
    ) -> StorageResult<Box<dyn SqlRowConsumer>> {
        reject_query_consume_tx_control(&statement.sql, "writer.query_consume")?;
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
        let tx = held.begin_read_transaction().await?;
        let result = run_query_consume_on_client(
            tx.client(),
            &rendered,
            &statement.params,
            consumer,
            "writer.query_consume",
        )
        .await;
        finish_guarded_tx(tx, result, "writer.query_consume").await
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
        let tx = held.begin_read_transaction().await?;
        let result = run_query_page_on_client(
            tx.client(),
            &rendered,
            &statement.params,
            page,
            "writer.query_page",
        )
        .await;
        finish_guarded_tx(tx, result, "writer.query_page").await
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
        let tx = held.begin_read_transaction().await?;
        let result = run_query_all_on_client(
            tx.client(),
            &explain_sql,
            &statement.params,
            "writer.explain",
        )
        .await;
        finish_guarded_tx(tx, result, "writer.explain").await
    }
}

#[async_trait]
impl SqlWriter for PostgresSqlWriter {
    async fn execute(&mut self, statement: SqlStatement) -> StorageResult<u64> {
        if let Some(control) = classify_writer_tx_control(&statement.sql, "execute")? {
            match control.kind {
                TxControlKind::PrepareTransaction
                | TxControlKind::CommitPrepared
                | TxControlKind::RollbackPrepared => {
                    return Err(invalid_tx_control(
                        "execute",
                        format!(
                            "{} is not permitted on a Postgres writer; a prepared transaction \
                             outlives the connection and writer-claim check",
                            control.keyword
                        ),
                    ));
                }
                TxControlKind::Begin => {
                    if self.atomic_unit_owned {
                        return Err(invalid_tx_control(
                            "execute",
                            "atomic_unit owns the transaction boundary; bare BEGIN/COMMIT/ROLLBACK is not permitted",
                        ));
                    }
                    if !statement.params.is_empty() {
                        return Err(invalid_tx_control(
                            "execute",
                            format!("{} does not accept parameters", control.keyword),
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
                TxControlKind::Commit => {
                    if self.atomic_unit_owned {
                        return Err(invalid_tx_control(
                            "execute",
                            "atomic_unit owns the transaction boundary; bare BEGIN/COMMIT/ROLLBACK is not permitted",
                        ));
                    }
                    if !statement.params.is_empty() {
                        return Err(invalid_tx_control(
                            "execute",
                            format!("{} does not accept parameters", control.keyword),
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
                TxControlKind::Rollback => {
                    if self.atomic_unit_owned {
                        return Err(invalid_tx_control(
                            "execute",
                            "atomic_unit owns the transaction boundary; bare BEGIN/COMMIT/ROLLBACK is not permitted",
                        ));
                    }
                    if !statement.params.is_empty() {
                        return Err(invalid_tx_control(
                            "execute",
                            format!("{} does not accept parameters", control.keyword),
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
                TxControlKind::Savepoint
                | TxControlKind::Release
                | TxControlKind::RollbackToSavepoint => {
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
        let tx = held.begin_write_transaction("execute").await?;
        let result =
            run_execute_on_client(tx.client(), &rendered, &statement.params, "execute").await;
        finish_guarded_tx(tx, result, "execute").await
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
        let tx = held.begin_write_transaction("execute_batch").await?;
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

    /// Execute a multi-statement SQL script inside the writer-owned transaction.
    ///
    /// Refuses, before sending anything to the server, any script containing a transaction-control
    /// statement (`BEGIN`, `START TRANSACTION`, `COMMIT`, `END`, `ROLLBACK` including
    /// `ROLLBACK TO`, `ABORT`, `SAVEPOINT`, `RELEASE`, `PREPARE TRANSACTION`, `COMMIT PREPARED`,
    /// `ROLLBACK PREPARED`) in every writer state (inside an explicit transaction, inside an
    /// atomic unit, and at top level). The refusal is [`StorageError::InvalidInput`] with
    /// capability `Sql`, operation `execute_script`, and a message naming the statement keyword.
    ///
    /// # Difference from SQLite
    ///
    /// On SQLite, a top-level `execute_script` may carry its own `BEGIN`/`COMMIT` transaction. On
    /// Postgres it may not, because the writer's transaction carries the writer-claim check;
    /// letting a script end that transaction would allow subsequent statements to run outside
    /// rollback and outside the writer-claim check.
    ///
    /// # Deliberately conservative lexical scan
    ///
    /// The pre-flight scan skips line comments, nested block comments, single-quoted strings
    /// (including `E'...'` escape strings), double-quoted identifiers, and dollar-quoted bodies
    /// (`$$...$$`, `$tag$...$tag$`), so `DO $$ BEGIN ... END $$;` blocks and dollar-quoted
    /// `CREATE FUNCTION ... AS $$ BEGIN ... END $$` bodies pass. Where the lexical scan cannot
    /// decide safely (including ordinary (non-`E`) single-quoted literals containing a backslash
    /// (whose escaping depends on `standard_conforming_strings`), SQL-standard
    /// `BEGIN ATOMIC ... END` function bodies, and unterminated comments or literals) it
    /// deliberately refuses rather than guessing. Write backslash-bearing literals as `E'...'`
    /// strings or without the backslash.
    async fn execute_script(&mut self, script: String) -> StorageResult<()> {
        reject_script_transaction_control(&script, "execute_script")?;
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
        let tx = held.begin_write_transaction("execute_script").await?;
        let result = tx
            .batch_execute(&rendered)
            .await
            .map_err(|err| map_pg_error(err, "execute_script"));
        finish_guarded_tx(tx, result, "execute_script").await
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

    /// The binding's server, database and schema ([`PostgresStores::identity`]), never a
    /// password, a query parameter or the pool the handle came from.
    fn store_identity(&self) -> Option<String> {
        Some(self.identity().to_owned())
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
        if let Err(error) = begin_claimed_write_transaction(
            self.writer_claim(),
            &held,
            self.quoted_schema(),
            "START TRANSACTION ISOLATION LEVEL READ COMMITTED, READ WRITE",
            "atomic_unit",
            |err| map_pg_error(err, "atomic_unit"),
        )
        .await
        {
            if held.has_abandoned_transaction() {
                let (store, _write_gate) = held.into_parts();
                store.discard();
                drop(_write_gate);
            } else {
                drop(held);
            }
            return Err(error);
        }
        let mut writer = PostgresSqlWriter {
            held: Some(held),
            stores: self.clone(),
            schema_name: self.schema_name_arc(),
            in_explicit_tx: true,
            atomic_unit_owned: true,
        };
        match op(&mut writer).await {
            Ok(outcome) => {
                writer.commit_owned_tx("atomic_unit").await?;
                Ok(outcome)
            }
            Err(err) => {
                writer.rollback_owned_tx().await;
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
            (
                "/* outer /* nested */ */ ;;; start transaction",
                "START TRANSACTION",
            ),
            ("\u{feff}commit", "COMMIT"),
            ("END TRANSACTION", "END"),
            ("rollback", "ROLLBACK"),
            ("ROLLBACK TO SAVEPOINT sp1", "ROLLBACK TO"),
            ("  -- c\nabort", "ABORT"),
            ("SAVEPOINT sp1", "SAVEPOINT"),
            ("RELEASE sp1", "RELEASE"),
            ("PREPARE TRANSACTION 'gid_1'", "PREPARE TRANSACTION"),
            ("COMMIT PREPARED 'gid_1'", "COMMIT PREPARED"),
            ("ROLLBACK PREPARED 'gid_1'", "ROLLBACK PREPARED"),
            ("SELECT E'x\\'; y'; COMMIT;", "COMMIT"),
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

        // Identifiers merely starting with a keyword and safe quoted literals must pass.
        reject_transaction_control_statements(
            &[
                SqlStatement::new("SELECT begin_at, commit_sha FROM {schema}.items", vec![]),
                SqlStatement::new("INSERT INTO {schema}.endpoints (id) VALUES (?1)", vec![]),
                SqlStatement::new("SELECT 'it''s; COMMIT; fine'", vec![]),
            ],
            "execute_batch",
        )
        .expect("non-keyword identifiers must pass");
    }

    #[test]
    fn classify_writer_tx_control_accepts_valid_forms_and_rejects_smuggled_tails() {
        assert_eq!(
            classify_writer_tx_control("BEGIN", "execute")
                .unwrap()
                .map(|tx| tx.kind),
            Some(TxControlKind::Begin)
        );
        assert_eq!(
            classify_writer_tx_control("BEGIN IMMEDIATE;", "execute")
                .unwrap()
                .map(|tx| tx.kind),
            Some(TxControlKind::Begin)
        );
        assert_eq!(
            classify_writer_tx_control("BEGIN DEFERRED TRANSACTION", "execute")
                .unwrap()
                .map(|tx| tx.kind),
            Some(TxControlKind::Begin)
        );
        assert_eq!(
            classify_writer_tx_control("START TRANSACTION", "execute")
                .unwrap()
                .map(|tx| tx.kind),
            Some(TxControlKind::Begin)
        );
        assert_eq!(
            classify_writer_tx_control("  -- lead\n start /* c */ transaction;", "execute")
                .unwrap()
                .map(|tx| tx.kind),
            Some(TxControlKind::Begin)
        );
        assert_eq!(
            classify_writer_tx_control("COMMIT", "execute")
                .unwrap()
                .map(|tx| tx.kind),
            Some(TxControlKind::Commit)
        );
        assert_eq!(
            classify_writer_tx_control("END TRANSACTION", "execute")
                .unwrap()
                .map(|tx| tx.kind),
            Some(TxControlKind::Commit)
        );
        assert_eq!(
            classify_writer_tx_control("/* c */ end", "execute")
                .unwrap()
                .map(|tx| tx.kind),
            Some(TxControlKind::Commit)
        );
        assert_eq!(
            classify_writer_tx_control("ROLLBACK", "execute")
                .unwrap()
                .map(|tx| tx.kind),
            Some(TxControlKind::Rollback)
        );
        assert_eq!(
            classify_writer_tx_control("ROLLBACK WORK", "execute")
                .unwrap()
                .map(|tx| tx.kind),
            Some(TxControlKind::Rollback)
        );
        assert_eq!(
            classify_writer_tx_control("ABORT", "execute")
                .unwrap()
                .map(|tx| tx.kind),
            Some(TxControlKind::Rollback)
        );
        assert_eq!(
            classify_writer_tx_control("  -- lead\n abort transaction;", "execute")
                .unwrap()
                .map(|tx| tx.kind),
            Some(TxControlKind::Rollback)
        );
        assert_eq!(
            classify_writer_tx_control("ROLLBACK TO SAVEPOINT sp1", "execute")
                .unwrap()
                .map(|tx| tx.kind),
            Some(TxControlKind::RollbackToSavepoint)
        );
        assert_eq!(
            classify_writer_tx_control("ROLLBACK TRANSACTION TO sp1", "execute")
                .unwrap()
                .map(|tx| tx.kind),
            Some(TxControlKind::RollbackToSavepoint)
        );
        assert_eq!(
            classify_writer_tx_control("SAVEPOINT sp1", "execute")
                .unwrap()
                .map(|tx| tx.kind),
            Some(TxControlKind::Savepoint)
        );
        assert_eq!(
            classify_writer_tx_control("RELEASE SAVEPOINT sp1", "execute")
                .unwrap()
                .map(|tx| tx.kind),
            Some(TxControlKind::Release)
        );
        assert_eq!(
            classify_writer_tx_control("PREPARE TRANSACTION 'gid_1'", "execute")
                .unwrap()
                .map(|tx| tx.kind),
            Some(TxControlKind::PrepareTransaction)
        );
        assert_eq!(
            classify_writer_tx_control("COMMIT PREPARED 'gid_1'", "execute")
                .unwrap()
                .map(|tx| tx.kind),
            Some(TxControlKind::CommitPrepared)
        );
        assert_eq!(
            classify_writer_tx_control("ROLLBACK PREPARED 'gid_1'", "execute")
                .unwrap()
                .map(|tx| tx.kind),
            Some(TxControlKind::RollbackPrepared)
        );
        assert_eq!(
            classify_writer_tx_control("INSERT INTO {schema}.t VALUES (?1)", "execute").unwrap(),
            None
        );
        assert_eq!(
            classify_writer_tx_control("PREPARE plan_a (int) AS SELECT $1", "execute").unwrap(),
            None
        );

        for smuggled in [
            "BEGIN; DROP TABLE x",
            "COMMIT; DELETE FROM x",
            "END; DELETE FROM x",
            "END AND CHAIN",
            "ROLLBACK; DELETE FROM x",
            "ABORT; DELETE FROM x",
            "ABORT AND CHAIN",
            "START TRANSACTION; SELECT 1",
            "START TRANSACTION READ ONLY",
            "BEGIN READ WRITE",
            "START",
            "SAVEPOINT sp1; COMMIT",
            "SELECT E'x\\'; y'; COMMIT;",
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

    #[test]
    fn ordinary_single_quoted_backslash_is_refused_only_on_simple_protocol() {
        let sneaky = "SELECT 'x\\'; blah'; COMMIT; UPDATE t SET v = 'bad'; -- '";
        let like_escape = "SELECT 1 WHERE 'a_b' LIKE ?1 ESCAPE '\\'";

        let assert_backslash_refusal = |err: StorageError, expected_op: &str| match err {
            StorageError::InvalidInput {
                capability,
                operation,
                message,
            } => {
                assert_eq!(capability, StorageCapability::Sql);
                assert_eq!(operation, expected_op);
                assert!(
                    message.contains("backslash") && message.contains("E'...'"),
                    "expected backslash + E'...' guidance, got: {message}"
                );
            }
            other => panic!("expected InvalidInput({expected_op}), got {other:?}"),
        };

        // Simple-protocol execute_script refuses any ordinary single-quoted literal containing `\`.
        assert_backslash_refusal(
            reject_script_transaction_control(sneaky, "execute_script")
                .expect_err("execute_script must refuse ordinary string with backslash"),
            "execute_script",
        );
        assert_backslash_refusal(
            reject_script_transaction_control(like_escape, "execute_script")
                .expect_err("execute_script must refuse LIKE ESCAPE '\\'"),
            "execute_script",
        );

        // Extended-protocol classifiers allow LIKE ... ESCAPE '\' because the server executes at
        // most one command per extended-protocol Parse message.
        assert_eq!(
            classify_writer_tx_control(like_escape, "execute")
                .expect("execute must allow LIKE ESCAPE '\\'"),
            None
        );
        reject_transaction_control_statements(
            &[SqlStatement::new(like_escape, vec![])],
            "execute_batch",
        )
        .expect("execute_batch must allow LIKE ESCAPE '\\'");
        reject_query_consume_tx_control(like_escape, "query_consume")
            .expect("query_consume must allow LIKE ESCAPE '\\'");

        // E'...' followed by a real COMMIT must be refused specifically for the COMMIT everywhere.
        let escaped_then_commit = "SELECT E'x\\'; y'; COMMIT;";
        for (res, op) in [
            (
                reject_script_transaction_control(escaped_then_commit, "execute_script"),
                "execute_script",
            ),
            (
                classify_writer_tx_control(escaped_then_commit, "execute").map(|_| ()),
                "execute",
            ),
            (
                reject_transaction_control_statements(
                    &[SqlStatement::new(escaped_then_commit, vec![])],
                    "execute_batch",
                ),
                "execute_batch",
            ),
            (
                reject_query_consume_tx_control(escaped_then_commit, "query_consume"),
                "query_consume",
            ),
        ] {
            match res.expect_err(&format!("{op} must refuse COMMIT after E'...'")) {
                StorageError::InvalidInput {
                    capability,
                    operation,
                    message,
                } => {
                    assert_eq!(capability, StorageCapability::Sql);
                    assert_eq!(operation, op);
                    assert!(
                        message.contains("COMMIT") && !message.contains("backslash"),
                        "expected COMMIT refusal for {op}, got: {message}"
                    );
                }
                other => panic!("expected InvalidInput({op}), got {other:?}"),
            }
        }

        // Ordinary string with a doubled quote and no backslash still passes everywhere.
        let doubled_quote = "SELECT 'it''s; COMMIT; fine';";
        reject_script_transaction_control(doubled_quote, "execute_script")
            .expect("doubled quote without backslash must pass execute_script");
        assert_eq!(
            classify_writer_tx_control(doubled_quote, "execute")
                .expect("doubled quote without backslash must pass execute"),
            None
        );
        reject_transaction_control_statements(
            &[SqlStatement::new(doubled_quote, vec![])],
            "execute_batch",
        )
        .expect("doubled quote without backslash must pass execute_batch");
        reject_query_consume_tx_control(doubled_quote, "query_consume")
            .expect("doubled quote without backslash must pass query_consume");

        // Double-quoted identifiers and dollar-quoted literals are unaffected by
        // standard_conforming_strings: backslashes inside them are literal, never escapes.
        for safe in [
            "SELECT \"col\\name\" FROM t;",
            "SELECT $$x\\'; COMMIT;$$;",
            "SELECT $tag$x\\'; ROLLBACK;$tag$;",
        ] {
            reject_script_transaction_control(safe, "execute_script")
                .unwrap_or_else(|err| panic!("must allow {safe:?}, got {err:?}"));
        }
        // Conversely, a backslash before closing `"` or `$$` does NOT escape the delimiter.
        for unescaped_close in ["SELECT \"x\\\"; COMMIT;", "SELECT $$x\\$$; COMMIT;"] {
            let err = reject_script_transaction_control(unescaped_close, "execute_script")
                .expect_err(&format!("must catch COMMIT in {unescaped_close:?}"));
            match err {
                StorageError::InvalidInput { message, .. } => {
                    assert!(
                        message.contains("COMMIT"),
                        "expected COMMIT refusal for {unescaped_close:?}, got {message}"
                    );
                }
                other => panic!("expected InvalidInput, got {other:?}"),
            }
        }
    }

    #[test]
    fn reject_script_transaction_control_catches_all_keywords_and_trivia() {
        for (script, expected) in [
            ("BEGIN; SELECT 1;", "BEGIN"),
            ("SELECT 1; begin work;", "BEGIN"),
            ("START TRANSACTION; SELECT 1;", "START TRANSACTION"),
            (
                "  -- lead\n StArT /* nested /* c */ */ TrAnSaCtIoN;",
                "START TRANSACTION",
            ),
            ("COMMIT; INSERT INTO t VALUES (1);", "COMMIT"),
            ("\u{feff}commit;", "COMMIT"),
            ("SELECT 1; END;", "END"),
            ("END TRANSACTION;", "END"),
            ("ROLLBACK;", "ROLLBACK"),
            ("SELECT 1; rollback to sp1;", "ROLLBACK TO"),
            ("ROLLBACK WORK TO SAVEPOINT sp1;", "ROLLBACK TO"),
            ("ABORT;", "ABORT"),
            ("SELECT 1; aBoRt transaction;", "ABORT"),
            ("SAVEPOINT sp1;", "SAVEPOINT"),
            ("RELEASE SAVEPOINT sp1;", "RELEASE"),
            ("RELEASE sp1;", "RELEASE"),
            ("PREPARE TRANSACTION 'gid_1';", "PREPARE TRANSACTION"),
            (
                "SELECT 1; prepare /* c */ transaction 'g';",
                "PREPARE TRANSACTION",
            ),
            ("COMMIT PREPARED 'gid_1';", "COMMIT PREPARED"),
            ("ROLLBACK PREPARED 'gid_1';", "ROLLBACK PREPARED"),
            ("SELECT E'trailing backslash \\\\'; COMMIT;", "COMMIT"),
            ("SELECT 'std backslash \\'; COMMIT;", "backslash"),
            ("SELECT $tag$ body $tag$; COMMIT;", "COMMIT"),
            ("SELECT $1; COMMIT;", "COMMIT"),
            ("SELECT $1$$body$$; COMMIT;", "COMMIT"),
            ("SELECT a$b FROM t; COMMIT;", "COMMIT"),
            (
                "CREATE FUNCTION f() RETURNS int LANGUAGE SQL BEGIN ATOMIC SELECT 1; END;",
                "BEGIN ATOMIC",
            ),
            (
                "CREATE FUNCTION f() RETURNS void LANGUAGE SQL BEGIN ATOMIC END;",
                "BEGIN ATOMIC",
            ),
        ] {
            let err = reject_script_transaction_control(script, "execute_script")
                .expect_err(&format!("must refuse {script:?}"));
            match err {
                StorageError::InvalidInput {
                    capability,
                    operation,
                    message,
                } => {
                    assert_eq!(capability, StorageCapability::Sql);
                    assert_eq!(operation, "execute_script");
                    assert!(
                        message.contains(expected),
                        "expected {expected:?} in message for {script:?}, got {message}"
                    );
                }
                other => panic!("expected InvalidInput for {script:?}, got {other:?}"),
            }
        }

        // Unterminated constructs cannot be scanned safely and must refuse.
        for unterminated in [
            "SELECT 1; /* unterminated",
            "SELECT 'unterminated",
            "SELECT E'escaped quote \\'",
            "SELECT \"unterminated",
            "DO $$ BEGIN PERFORM 1; END;",
            "DO $tag$ BEGIN PERFORM 1; END; $other$",
        ] {
            let err = reject_script_transaction_control(unterminated, "execute_script")
                .expect_err(&format!("must refuse unterminated {unterminated:?}"));
            assert!(
                matches!(
                    err,
                    StorageError::InvalidInput {
                        capability: StorageCapability::Sql,
                        ref operation,
                        ..
                    } if operation == "execute_script"
                ),
                "expected InvalidInput(execute_script) for {unterminated:?}, got {err:?}"
            );
        }
    }

    #[test]
    fn reject_script_transaction_control_allows_safe_sql_and_quoted_bodies() {
        for script in [
            "",
            "   ; ; -- COMMIT\n /* BEGIN /* ROLLBACK */ END */",
            "SELECT 'COMMIT; ROLLBACK; BEGIN;', 'it''s COMMIT; time';",
            "SELECT E'escaped \\' ; COMMIT; ROLLBACK; still text';",
            "SELECT \"COMMIT\", \"BEGIN\" FROM \"END\";",
            "DO $$ BEGIN PERFORM 1; END; $$;",
            "DO $body$ BEGIN PERFORM 1; END; $body$;",
            "CREATE FUNCTION f(x BIGINT) RETURNS BIGINT LANGUAGE plpgsql AS $$ BEGIN RETURN x + 1; END; $$;",
            "CREATE FUNCTION f(x BIGINT) RETURNS BIGINT LANGUAGE plpgsql AS $fn$ BEGIN RETURN x + 1; END; $fn$;",
            "SELECT CASE WHEN true THEN 1 ELSE 0 END;",
            "PREPARE plan_a (int) AS SELECT $1;",
            "SELECT begin_at, commit_sha, abort_flag, end_time FROM t;",
        ] {
            reject_script_transaction_control(script, "execute_script")
                .unwrap_or_else(|err| panic!("must allow {script:?}, got {err:?}"));
        }
    }
}
