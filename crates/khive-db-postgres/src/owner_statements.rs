//! Registered owner statements bound to one Postgres store and its pack-owned tables/views.
//!
//! A table owner (a pack or the host) applies its forward-only migrations through
//! [`crate::PostgresStore::apply_pack_migrations`], then registers named SQL statements with
//! [`PostgresStores::register_owner_statements`]. Registration verifies the owner's migration
//! ledger, derives the set of `{schema}.<name>` tables and views those migrations create, checks
//! every statement lexically so it cannot reference any `{schema}.<name>` outside the owner's set
//! or any other schema-qualified relation name, and renders each statement once for Postgres.

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error as StdError;
use std::fmt::Write as _;
use std::sync::Arc;

use chrono::{DateTime, NaiveDate, NaiveDateTime, NaiveTime, Utc};
use khive_storage::types::SqlColumn;
use khive_storage::{
    render_sql, validate_pack_postgres_migrations, PackPostgresMigration, SqlDialect, SqlRow,
    SqlValue, StorageCapability, StorageError, StorageResult,
};
use postgres_types::private::BytesMut;
use postgres_types::{Format, FromSql, IsNull, Kind, ToSql, Type};
use serde_json::Value as JsonValue;
use tokio_postgres::{Client, Column, Row};
use uuid::Uuid;

use crate::store::driver;
use crate::stores::PostgresStores;
use crate::write_unit::PgWriteUnit;

const REGISTER_OP: &str = "register_owner_statements";
const EXECUTE_OWNED_OP: &str = "execute_owned";
const QUERY_OWNED_OP: &str = "query_owned";

/// Opaque handle to one validated, Postgres-rendered statement registered for a table owner on a
/// specific store (database and schema identity).
#[derive(Debug, Clone)]
pub struct OwnerStatement {
    owner: Arc<str>,
    name: Arc<str>,
    store_identity: Arc<str>,
    rendered_sql: Arc<str>,
    param_count: usize,
}

impl OwnerStatement {
    /// The owner name under which this statement was registered.
    pub fn owner(&self) -> &str {
        &self.owner
    }

    /// The statement's registration name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The number of positional parameters (`?1`..`?N`) expected when running this statement.
    pub fn param_count(&self) -> usize {
        self.param_count
    }

    fn check_store(&self, expected_identity: &str, operation: &'static str) -> StorageResult<()> {
        if self.store_identity.as_ref() != expected_identity {
            return Err(StorageError::InvalidInput {
                capability: StorageCapability::Sql,
                operation: operation.into(),
                message: format!(
                    "owner statement {}.{} is bound to store {}, not {}",
                    self.owner, self.name, self.store_identity, expected_identity
                ),
            });
        }
        Ok(())
    }

    fn check_params(&self, params: &[SqlValue], operation: &'static str) -> StorageResult<()> {
        if params.len() != self.param_count {
            return Err(StorageError::InvalidInput {
                capability: StorageCapability::Sql,
                operation: operation.into(),
                message: format!(
                    "owner statement {}.{} expects {} parameter(s), got {}",
                    self.owner,
                    self.name,
                    self.param_count,
                    params.len()
                ),
            });
        }
        Ok(())
    }
}

/// The validated statement set registered for one table owner on one [`PostgresStores`].
#[derive(Debug, Clone)]
pub struct OwnerStatements {
    owner: Arc<str>,
    statements: BTreeMap<String, OwnerStatement>,
}

impl OwnerStatements {
    /// Look up one registered statement handle by name.
    pub fn get(&self, name: &str) -> Option<&OwnerStatement> {
        self.statements.get(name)
    }

    /// The owner name this set was registered for.
    pub fn owner(&self) -> &str {
        &self.owner
    }

    /// Number of registered statements in this set.
    pub fn len(&self) -> usize {
        self.statements.len()
    }

    /// Whether this set contains no statements.
    pub fn is_empty(&self) -> bool {
        self.statements.is_empty()
    }

    /// Registered statement names in sorted order.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.statements.keys().map(String::as_str)
    }
}

fn invalid_registration(message: String) -> StorageError {
    StorageError::InvalidInput {
        capability: StorageCapability::Sql,
        operation: REGISTER_OP.into(),
        message,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    Ident {
        raw: String,
        canonical: String,
        quoted: bool,
    },
    SchemaPlaceholder,
    Placeholder(u32),
    Dot,
    Comma,
    LParen,
    RParen,
    Semicolon,
    Literal,
    Other,
}

impl Token {
    fn unquoted_kw(&self) -> Option<&str> {
        match self {
            Token::Ident {
                canonical,
                quoted: false,
                ..
            } => Some(canonical.as_str()),
            _ => None,
        }
    }
}

fn is_escape_string_quote(bytes: &[u8], quote_offset: usize) -> bool {
    if quote_offset == 0 || !matches!(bytes[quote_offset - 1], b'E' | b'e') {
        return false;
    }
    if quote_offset >= 2 {
        let prev = bytes[quote_offset - 2];
        if prev.is_ascii_alphanumeric() || prev == b'_' || prev == b'$' || prev >= 0x80 {
            return false;
        }
    }
    true
}

fn match_dollar_quote_tag(sql: &str, start: usize) -> Option<usize> {
    let bytes = sql.as_bytes();
    if bytes.get(start) != Some(&b'$') {
        return None;
    }
    if start > 0 {
        let prev = bytes[start - 1];
        if prev.is_ascii_alphanumeric() || prev == b'_' || prev >= 0x80 {
            return None;
        }
    }
    let mut pos = start + 1;
    if bytes.get(pos) == Some(&b'$') {
        return Some(pos + 1);
    }
    let mut chars = sql[pos..].chars();
    let first = chars.next()?;
    if !(first.is_alphabetic() || first == '_') {
        return None;
    }
    pos += first.len_utf8();
    for ch in chars {
        if ch == '$' {
            return Some(pos + 1);
        }
        if ch.is_alphanumeric() || ch == '_' {
            pos += ch.len_utf8();
        } else {
            return None;
        }
    }
    None
}

fn is_ident_start(ch: char) -> bool {
    ch.is_ascii_alphabetic() || ch == '_' || (!ch.is_ascii() && ch.is_alphabetic())
}

fn is_ident_continue(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_' || ch == '$' || (!ch.is_ascii() && ch.is_alphanumeric())
}

/// Lex SQL using the same literal, quoted-identifier, comment, and dollar-quote rules as
/// [`khive_storage::render_sql`].
fn tokenize_sql(sql: &str, context: &str) -> StorageResult<Vec<Token>> {
    let bytes = sql.as_bytes();
    let len = bytes.len();
    let mut tokens = Vec::new();
    let mut i = 0;

    while i < len {
        let byte = bytes[i];
        if byte.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        match byte {
            b'\'' => {
                let start = i;
                let escape_string = is_escape_string_quote(bytes, start);
                i += 1;
                loop {
                    if i >= len {
                        return Err(invalid_registration(format!(
                            "{context}: unterminated single-quoted string literal at byte {start}"
                        )));
                    }
                    if escape_string && bytes[i] == b'\\' {
                        i += 1;
                        if let Some(ch) = sql[i..].chars().next() {
                            i += ch.len_utf8();
                        }
                    } else if bytes[i] == b'\'' {
                        if bytes.get(i + 1) == Some(&b'\'') {
                            i += 2;
                        } else {
                            i += 1;
                            break;
                        }
                    } else {
                        i += 1;
                    }
                }
                tokens.push(Token::Literal);
            }
            b'"' => {
                let start = i;
                i += 1;
                let mut canonical = String::new();
                loop {
                    if i >= len {
                        return Err(invalid_registration(format!(
                            "{context}: unterminated double-quoted identifier at byte {start}"
                        )));
                    }
                    if bytes[i] == b'"' {
                        if bytes.get(i + 1) == Some(&b'"') {
                            canonical.push('"');
                            i += 2;
                        } else {
                            i += 1;
                            break;
                        }
                    } else {
                        let ch = sql[i..].chars().next().expect("valid UTF-8 slice");
                        canonical.push(ch);
                        i += ch.len_utf8();
                    }
                }
                tokens.push(Token::Ident {
                    raw: sql[start..i].to_owned(),
                    canonical,
                    quoted: true,
                });
            }
            b'-' if bytes.get(i + 1) == Some(&b'-') => {
                i += 2;
                while i < len && bytes[i] != b'\n' {
                    i += 1;
                }
                if i < len && bytes[i] == b'\n' {
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                let start = i;
                i += 2;
                let mut depth = 1usize;
                while depth > 0 {
                    if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                        depth += 1;
                        i += 2;
                    } else if i + 1 < len && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                        depth -= 1;
                        i += 2;
                    } else if i >= len {
                        return Err(invalid_registration(format!(
                            "{context}: unterminated block comment at byte {start}"
                        )));
                    } else {
                        i += 1;
                    }
                }
            }
            b'$' => {
                if let Some(tag_end) = match_dollar_quote_tag(sql, i) {
                    let delim = &sql[i..tag_end];
                    let Some(rel_close) = sql[tag_end..].find(delim) else {
                        return Err(invalid_registration(format!(
                            "{context}: unterminated dollar-quoted literal at byte {i}"
                        )));
                    };
                    i = tag_end + rel_close + delim.len();
                    tokens.push(Token::Literal);
                } else {
                    i += 1;
                    tokens.push(Token::Other);
                }
            }
            b'{' if sql[i..].starts_with("{schema}") => {
                i += "{schema}".len();
                tokens.push(Token::SchemaPlaceholder);
            }
            b'?' => {
                let start = i;
                let mut j = i + 1;
                while j < len && bytes[j].is_ascii_digit() {
                    j += 1;
                }
                if j == i + 1 {
                    return Err(invalid_registration(format!(
                        "{context}: bare '?' placeholder without a parameter number at byte {start}"
                    )));
                }
                let index: u32 = sql[i + 1..j].parse().map_err(|_| {
                    invalid_registration(format!(
                        "{context}: placeholder number overflows u32 at byte {start}"
                    ))
                })?;
                if index == 0 {
                    return Err(invalid_registration(format!(
                        "{context}: placeholder '?0' is invalid; parameter numbers start at 1 (at byte {start})"
                    )));
                }
                i = j;
                tokens.push(Token::Placeholder(index));
            }
            b'.' => {
                i += 1;
                tokens.push(Token::Dot);
            }
            b',' => {
                i += 1;
                tokens.push(Token::Comma);
            }
            b'(' => {
                i += 1;
                tokens.push(Token::LParen);
            }
            b')' => {
                i += 1;
                tokens.push(Token::RParen);
            }
            b';' => {
                i += 1;
                tokens.push(Token::Semicolon);
            }
            _ => {
                let ch = sql[i..].chars().next().expect("valid UTF-8 slice");
                if is_ident_start(ch) {
                    let start = i;
                    i += ch.len_utf8();
                    while i < len {
                        let next = sql[i..].chars().next().expect("valid UTF-8 slice");
                        if is_ident_continue(next) {
                            i += next.len_utf8();
                        } else {
                            break;
                        }
                    }
                    // Consume the prefix of `E'...'` / `e'...'` as part of the literal rather than
                    // emitting a stray identifier token before the string.
                    if matches!(&sql[start..i], "E" | "e") && bytes.get(i) == Some(&b'\'') {
                        continue;
                    }
                    let raw = &sql[start..i];
                    tokens.push(Token::Ident {
                        raw: raw.to_owned(),
                        canonical: raw.to_ascii_lowercase(),
                        quoted: false,
                    });
                } else {
                    i += ch.len_utf8();
                    tokens.push(Token::Other);
                }
            }
        }
    }

    Ok(tokens)
}

/// Derive the canonical names of tables and views created on `{schema}.<name>` by `migrations`.
///
/// Recognizes `CREATE [UNLOGGED] TABLE [IF NOT EXISTS] {schema}.<name>`,
/// `CREATE [OR REPLACE] [RECURSIVE] VIEW [IF NOT EXISTS] {schema}.<name>`, and
/// `CREATE MATERIALIZED VIEW [IF NOT EXISTS] {schema}.<name>` outside comments, string literals,
/// and dollar-quoted bodies.
pub(crate) fn derive_owned_relations(
    owner: &str,
    migrations: &[PackPostgresMigration],
) -> StorageResult<BTreeSet<String>> {
    let mut relations = BTreeSet::new();
    for migration in migrations {
        let context = format!(
            "owner {owner} migration {} ({})",
            migration.version, migration.name
        );
        let tokens = tokenize_sql(migration.text, &context)?;
        let len = tokens.len();
        let mut i = 0;
        while i < len {
            if tokens[i].unquoted_kw() == Some("create") {
                if let Some((canonical, next_index)) = match_create_relation(&tokens, i) {
                    relations.insert(canonical);
                    i = next_index;
                    continue;
                }
            }
            i += 1;
        }
    }
    Ok(relations)
}

fn match_create_relation(tokens: &[Token], start: usize) -> Option<(String, usize)> {
    let mut j = start + 1;
    let kw = |idx: usize| tokens.get(idx).and_then(Token::unquoted_kw);

    let or_replace = if kw(j) == Some("or") && kw(j + 1) == Some("replace") {
        j += 2;
        true
    } else {
        false
    };

    let unlogged = if !or_replace && kw(j) == Some("unlogged") {
        j += 1;
        true
    } else {
        false
    };

    let materialized = if !or_replace && !unlogged && kw(j) == Some("materialized") {
        j += 1;
        true
    } else {
        false
    };

    let recursive = if !unlogged && !materialized && kw(j) == Some("recursive") {
        j += 1;
        true
    } else {
        false
    };

    match kw(j) {
        Some("table") if !or_replace && !materialized && !recursive => {
            j += 1;
        }
        Some("view") if !unlogged => {
            j += 1;
        }
        _ => return None,
    }

    if kw(j) == Some("if") && kw(j + 1) == Some("not") && kw(j + 2) == Some("exists") {
        j += 3;
    }

    if matches!(tokens.get(j), Some(Token::SchemaPlaceholder))
        && matches!(tokens.get(j + 1), Some(Token::Dot))
    {
        if let Some(Token::Ident { canonical, .. }) = tokens.get(j + 2) {
            return Some((canonical.clone(), j + 3));
        }
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParenContext {
    Normal,
    NonFromExpr,
}

/// Validate that `sql` references no `{schema}.<name>` outside `owned` and no other
/// schema-qualified relation name, and return the statement's positional parameter count.
// A keyword arm whose condition fails must stop there: a match guard would fall through to the
// later keyword arms instead.
#[allow(clippy::collapsible_match)]
pub(crate) fn validate_owner_statement(
    owner: &str,
    name: &str,
    sql: &str,
    owned: &BTreeSet<String>,
) -> StorageResult<usize> {
    let context = format!("owner statement {name:?}");
    let tokens = tokenize_sql(sql, &context)?;

    let mut max_placeholder = 0u32;
    let mut paren_stack: Vec<ParenContext> = Vec::new();
    let mut from_depths: Vec<usize> = Vec::new();
    let mut expect_relation = false;
    let mut prev_kw: Option<&str> = None;
    let mut prev_was_dot = false;

    let mut i = 0;
    while i < tokens.len() {
        match &tokens[i] {
            Token::Placeholder(index) => {
                max_placeholder = max_placeholder.max(*index);
                expect_relation = false;
                prev_kw = None;
                prev_was_dot = false;
                i += 1;
            }
            Token::SchemaPlaceholder => {
                if !matches!(tokens.get(i + 1), Some(Token::Dot)) {
                    return Err(invalid_registration(format!(
                        "owner statement {name:?} contains '{{schema}}' without a trailing '.'"
                    )));
                }
                let Some(Token::Ident { raw, canonical, .. }) = tokens.get(i + 2) else {
                    return Err(invalid_registration(format!(
                        "owner statement {name:?} has no relation name after '{{schema}}.'"
                    )));
                };
                if !owned.contains(canonical) {
                    return Err(invalid_registration(format!(
                        "owner statement {name:?} references {{schema}}.{raw}, which is not created by owner {owner:?}'s migrations"
                    )));
                }
                i += 3;
                // `{schema}.<owned_relation>.<column>` is a column reference on an owned relation.
                if matches!(tokens.get(i), Some(Token::Dot))
                    && matches!(tokens.get(i + 1), Some(Token::Ident { .. }))
                {
                    i += 2;
                }
                expect_relation = false;
                prev_kw = None;
                prev_was_dot = false;
            }
            Token::LParen => {
                let ctx = if matches!(
                    prev_kw,
                    Some("extract" | "trim" | "substring" | "overlay" | "position")
                ) {
                    ParenContext::NonFromExpr
                } else {
                    ParenContext::Normal
                };
                paren_stack.push(ctx);
                // Keep `expect_relation` across `(` for parenthesized joins such as
                // `FROM (other.t JOIN ...)`, but clear it when the parens open a subquery.
                if expect_relation {
                    let starts_subquery = matches!(
                        tokens.get(i + 1).and_then(Token::unquoted_kw),
                        Some("select" | "with" | "values")
                    );
                    if starts_subquery {
                        expect_relation = false;
                    }
                }
                prev_kw = None;
                prev_was_dot = false;
                i += 1;
            }
            Token::RParen => {
                paren_stack.pop();
                while from_depths
                    .last()
                    .is_some_and(|&depth| depth > paren_stack.len())
                {
                    from_depths.pop();
                }
                expect_relation = false;
                prev_kw = None;
                prev_was_dot = false;
                i += 1;
            }
            Token::Semicolon => {
                from_depths.clear();
                expect_relation = false;
                prev_kw = None;
                prev_was_dot = false;
                i += 1;
            }
            Token::Comma => {
                if from_depths.last() == Some(&paren_stack.len()) {
                    expect_relation = true;
                }
                prev_kw = None;
                prev_was_dot = false;
                i += 1;
            }
            Token::Dot => {
                prev_kw = None;
                prev_was_dot = true;
                i += 1;
            }
            Token::Ident { raw, .. } => {
                let kw = tokens[i].unquoted_kw();

                // Any three-part qualified name (`schema.relation.column` or
                // `catalog.schema.relation`) outside `{schema}.<owned>` names another schema.
                if !prev_was_dot
                    && matches!(tokens.get(i + 1), Some(Token::Dot))
                    && matches!(tokens.get(i + 2), Some(Token::Ident { .. }))
                    && matches!(tokens.get(i + 3), Some(Token::Dot))
                    && matches!(tokens.get(i + 4), Some(Token::Ident { .. }))
                {
                    let Token::Ident { raw: second, .. } = &tokens[i + 2] else {
                        unreachable!()
                    };
                    let Token::Ident { raw: third, .. } = &tokens[i + 4] else {
                        unreachable!()
                    };
                    return Err(invalid_registration(format!(
                        "owner statement {name:?} references schema-qualified relation {raw}.{second}.{third} outside owner {owner:?}'s schema"
                    )));
                }

                if expect_relation {
                    if !prev_was_dot
                        && matches!(
                            kw,
                            Some(
                                "only"
                                    | "lateral"
                                    | "if"
                                    | "not"
                                    | "exists"
                                    | "table"
                                    | "view"
                                    | "materialized"
                                    | "concurrently"
                            )
                        )
                    {
                        prev_kw = kw;
                        prev_was_dot = false;
                        i += 1;
                        continue;
                    }
                    if matches!(tokens.get(i + 1), Some(Token::Dot)) {
                        if let Some(Token::Ident { raw: rel_raw, .. }) = tokens.get(i + 2) {
                            return Err(invalid_registration(format!(
                                "owner statement {name:?} references schema-qualified relation {raw}.{rel_raw} outside owner {owner:?}'s schema"
                            )));
                        }
                    }
                    expect_relation = false;
                    prev_kw = kw;
                    prev_was_dot = false;
                    i += 1;
                    continue;
                }

                if !prev_was_dot {
                    match kw {
                        Some("from") => {
                            let is_distinct_from = prev_kw == Some("distinct");
                            let in_non_from_expr =
                                paren_stack.last() == Some(&ParenContext::NonFromExpr);
                            if !is_distinct_from && !in_non_from_expr {
                                if from_depths.last() != Some(&paren_stack.len()) {
                                    from_depths.push(paren_stack.len());
                                }
                                expect_relation = true;
                            }
                        }
                        Some("join") => {
                            expect_relation = true;
                        }
                        Some("into") => {
                            if paren_stack.last() != Some(&ParenContext::NonFromExpr) {
                                expect_relation = true;
                            }
                        }
                        Some("update") => {
                            if !matches!(prev_kw, Some("do" | "for" | "key")) {
                                expect_relation = true;
                            }
                        }
                        Some("using") => {
                            // `JOIN ... USING (col1, col2)` is followed by `(`; `DELETE ... USING`
                            // and `MERGE ... USING` introduce relation references.
                            if !matches!(tokens.get(i + 1), Some(Token::LParen)) {
                                if from_depths.last() != Some(&paren_stack.len()) {
                                    from_depths.push(paren_stack.len());
                                }
                                expect_relation = true;
                            }
                        }
                        Some("truncate" | "lock" | "copy" | "table" | "view") => {
                            expect_relation = true;
                        }
                        Some(
                            "where" | "group" | "having" | "window" | "order" | "limit" | "offset"
                            | "fetch" | "for" | "union" | "intersect" | "except" | "set"
                            | "returning" | "values" | "select",
                        ) if from_depths.last() == Some(&paren_stack.len()) => {
                            from_depths.pop();
                        }
                        _ => {}
                    }
                }

                prev_kw = if prev_was_dot { None } else { kw };
                prev_was_dot = false;
                i += 1;
            }
            Token::Literal | Token::Other => {
                expect_relation = false;
                prev_kw = None;
                prev_was_dot = false;
                i += 1;
            }
        }
    }

    Ok(max_placeholder as usize)
}

/// Wrapper that encodes a [`SqlValue`] for `tokio_postgres::Client::query_typed`,
/// `query_typed_raw`, and `execute_typed`.
#[derive(Debug)]
pub(crate) struct SqlParam<'a>(pub(crate) &'a SqlValue);

fn unspecified_pg_type() -> Type {
    // OID 0 instructs Postgres's Parse message to infer the parameter type from SQL context.
    Type::new(String::new(), 0, Kind::Simple, String::new())
}

impl SqlParam<'_> {
    pub(crate) fn pg_type(&self) -> Type {
        match self.0 {
            SqlValue::Null => unspecified_pg_type(),
            SqlValue::Bool(_) => Type::BOOL,
            SqlValue::Integer(_) => Type::INT8,
            SqlValue::Float(_) => Type::FLOAT8,
            SqlValue::Text(_) => Type::TEXT,
            SqlValue::Blob(_) => Type::BYTEA,
            SqlValue::Json(_) => Type::JSONB,
            SqlValue::Uuid(_) => Type::UUID,
            SqlValue::Timestamp(_) => Type::TIMESTAMPTZ,
        }
    }
}

impl ToSql for SqlParam<'_> {
    fn to_sql(
        &self,
        ty: &Type,
        out: &mut BytesMut,
    ) -> Result<IsNull, Box<dyn StdError + Sync + Send>> {
        match self.0 {
            SqlValue::Null => Ok(IsNull::Yes),
            SqlValue::Bool(v) => v.to_sql(ty, out),
            SqlValue::Integer(v) => v.to_sql(ty, out),
            SqlValue::Float(v) => v.to_sql(ty, out),
            SqlValue::Text(v) => v.to_sql(ty, out),
            SqlValue::Blob(v) => v.to_sql(ty, out),
            SqlValue::Json(v) => v.to_sql(ty, out),
            SqlValue::Uuid(v) => v.to_sql(ty, out),
            SqlValue::Timestamp(v) => v.to_sql(ty, out),
        }
    }

    fn accepts(ty: &Type) -> bool {
        ty.oid() == 0
            || matches!(
                *ty,
                Type::BOOL
                    | Type::INT8
                    | Type::FLOAT8
                    | Type::TEXT
                    | Type::BYTEA
                    | Type::JSON
                    | Type::JSONB
                    | Type::UUID
                    | Type::TIMESTAMPTZ
            )
    }

    fn to_sql_checked(
        &self,
        ty: &Type,
        out: &mut BytesMut,
    ) -> Result<IsNull, Box<dyn StdError + Sync + Send>> {
        if !Self::accepts(ty) {
            return Err(format!("unsupported parameter type {}", ty.name()).into());
        }
        self.to_sql(ty, out)
    }

    fn encode_format(&self, ty: &Type) -> Format {
        match self.0 {
            SqlValue::Null => Format::Binary,
            SqlValue::Bool(v) => v.encode_format(ty),
            SqlValue::Integer(v) => v.encode_format(ty),
            SqlValue::Float(v) => v.encode_format(ty),
            SqlValue::Text(v) => v.encode_format(ty),
            SqlValue::Blob(v) => v.encode_format(ty),
            SqlValue::Json(v) => v.encode_format(ty),
            SqlValue::Uuid(v) => v.encode_format(ty),
            SqlValue::Timestamp(v) => v.encode_format(ty),
        }
    }
}

const PG_NUMERIC_POS: u16 = 0x0000;
const PG_NUMERIC_NEG: u16 = 0x4000;

/// Lossless decoded representation of a Postgres binary `NUMERIC` value.
#[derive(Debug, Clone, Copy, PartialEq)]
enum PgNumeric {
    Integer(i64),
    Float(f64),
    Unsupported,
}

fn decode_numeric_wire(raw: &[u8]) -> Result<PgNumeric, Box<dyn StdError + Sync + Send>> {
    if raw.len() < 8 {
        return Err("truncated Postgres NUMERIC payload".into());
    }
    let ndigits = u16::from_be_bytes([raw[0], raw[1]]);
    let weight = i16::from_be_bytes([raw[2], raw[3]]);
    let sign = u16::from_be_bytes([raw[4], raw[5]]);
    let dscale = u16::from_be_bytes([raw[6], raw[7]]);

    let expected_len = 8 + usize::from(ndigits) * 2;
    if raw.len() != expected_len {
        return Err("malformed Postgres NUMERIC length".into());
    }

    let negative = match sign {
        PG_NUMERIC_POS => false,
        PG_NUMERIC_NEG => true,
        // NaN (0xC000), +Infinity (0xD000), -Infinity (0xF000), or any unknown special sign.
        _ => return Ok(PgNumeric::Unsupported),
    };

    let mut digits = Vec::with_capacity(usize::from(ndigits));
    let (digit_chunks, remainder) = raw[8..].as_chunks::<2>();
    debug_assert!(remainder.is_empty());
    for chunk in digit_chunks {
        let digit = u16::from_be_bytes(*chunk);
        if digit >= 10_000 {
            return Err("invalid base-10000 digit in Postgres NUMERIC".into());
        }
        digits.push(digit);
    }

    let Some(start) = digits.iter().position(|&d| d != 0) else {
        return Ok(if dscale == 0 {
            PgNumeric::Integer(0)
        } else {
            PgNumeric::Float(0.0)
        });
    };
    let end = digits
        .iter()
        .rposition(|&d| d != 0)
        .expect("non-zero digit found above")
        + 1;
    let sig = &digits[start..end];
    let sig_weight = i32::from(weight) - i32::try_from(start).unwrap_or(i32::MAX);
    let last_place = sig_weight - (i32::try_from(sig.len()).unwrap_or(i32::MAX) - 1);

    if dscale == 0 && last_place >= 0 {
        // Every i64 has at most 19 decimal digits (base-10000 weight <= 4).
        if sig_weight > 4 {
            return Ok(PgNumeric::Unsupported);
        }
        let mut mag: i128 = 0;
        for &d in sig {
            mag = mag * 10_000 + i128::from(d);
        }
        for _ in 0..last_place {
            mag = mag.saturating_mul(10_000);
        }
        let signed = if negative { -mag } else { mag };
        return Ok(match i64::try_from(signed) {
            Ok(v) => PgNumeric::Integer(v),
            Err(_) => PgNumeric::Unsupported,
        });
    }

    // Finite f64 shortest decimal text lies within [5e-324, ~1.8e308] (base-10000 place in
    // [-82, 77]). Reject values outside this range before allocating any string.
    if sig_weight > 77 || last_place < -82 {
        return Ok(PgNumeric::Unsupported);
    }

    let mut text = String::new();
    if negative {
        text.push('-');
    }
    if sig_weight < 0 {
        text.push('0');
    } else {
        let int_groups = usize::try_from(sig_weight).expect("non-negative weight") + 1;
        for idx in 0..int_groups {
            let d = sig.get(idx).copied().unwrap_or(0);
            if idx == 0 {
                let _ = write!(text, "{d}");
            } else {
                let _ = write!(text, "{d:04}");
            }
        }
    }

    if last_place < 0 {
        text.push('.');
        if sig_weight < -1 {
            for _ in 0..(-sig_weight - 1) {
                text.push_str("0000");
            }
        }
        let frac_start = if sig_weight < 0 {
            0
        } else {
            usize::try_from(sig_weight).expect("non-negative weight") + 1
        };
        for &d in &sig[frac_start..] {
            let _ = write!(text, "{d:04}");
        }
        while text.ends_with('0') {
            text.pop();
        }
    }

    match text.parse::<f64>() {
        Ok(value) if value.is_finite() && value.to_string() == text => Ok(PgNumeric::Float(value)),
        _ => Ok(PgNumeric::Unsupported),
    }
}

impl<'a> FromSql<'a> for PgNumeric {
    fn from_sql(_ty: &Type, raw: &'a [u8]) -> Result<Self, Box<dyn StdError + Sync + Send>> {
        decode_numeric_wire(raw)
    }

    fn accepts(ty: &Type) -> bool {
        *ty == Type::NUMERIC
    }
}

/// Decodes a Postgres 0- or 1-dimensional array while distinguishing multi-dimensional arrays so
/// they fail with `StorageError::Unsupported` instead of a generic driver error.
enum PgArray<T> {
    OneDim(Vec<Option<T>>),
    MultiDim,
}

impl<'a, T> FromSql<'a> for PgArray<T>
where
    Vec<Option<T>>: FromSql<'a>,
{
    fn from_sql(ty: &Type, raw: &'a [u8]) -> Result<Self, Box<dyn StdError + Sync + Send>> {
        if raw.len() >= 4 {
            let ndim = i32::from_be_bytes([raw[0], raw[1], raw[2], raw[3]]);
            if ndim > 1 {
                return Ok(Self::MultiDim);
            }
        }
        Ok(Self::OneDim(Vec::<Option<T>>::from_sql(ty, raw)?))
    }

    fn accepts(ty: &Type) -> bool {
        <Vec<Option<T>> as FromSql<'a>>::accepts(ty)
    }
}

fn unsupported_pg_column(col: &Column, operation: &'static str) -> StorageError {
    StorageError::Unsupported {
        capability: StorageCapability::Sql,
        operation: operation.into(),
        message: format!(
            "column {:?} has unsupported Postgres type {}",
            col.name(),
            col.type_().name()
        ),
    }
}

pub(crate) fn decode_pg_value_with(
    row: &Row,
    idx: usize,
    operation: &'static str,
    map_err: &dyn Fn(tokio_postgres::Error) -> StorageError,
) -> StorageResult<SqlValue> {
    let col = &row.columns()[idx];
    let ty = col.type_();
    match *ty {
        Type::BOOL => Ok(row
            .try_get::<_, Option<bool>>(idx)
            .map_err(map_err)?
            .map_or(SqlValue::Null, SqlValue::Bool)),
        Type::INT2 => Ok(row
            .try_get::<_, Option<i16>>(idx)
            .map_err(map_err)?
            .map_or(SqlValue::Null, |v| SqlValue::Integer(i64::from(v)))),
        Type::INT4 => Ok(row
            .try_get::<_, Option<i32>>(idx)
            .map_err(map_err)?
            .map_or(SqlValue::Null, |v| SqlValue::Integer(i64::from(v)))),
        Type::INT8 => Ok(row
            .try_get::<_, Option<i64>>(idx)
            .map_err(map_err)?
            .map_or(SqlValue::Null, SqlValue::Integer)),
        Type::OID => Ok(row
            .try_get::<_, Option<u32>>(idx)
            .map_err(map_err)?
            .map_or(SqlValue::Null, |v| SqlValue::Integer(i64::from(v)))),
        Type::FLOAT4 => Ok(row
            .try_get::<_, Option<f32>>(idx)
            .map_err(map_err)?
            .map_or(SqlValue::Null, |v| SqlValue::Float(f64::from(v)))),
        Type::FLOAT8 => Ok(row
            .try_get::<_, Option<f64>>(idx)
            .map_err(map_err)?
            .map_or(SqlValue::Null, SqlValue::Float)),
        Type::NUMERIC => match row.try_get::<_, Option<PgNumeric>>(idx).map_err(map_err)? {
            None => Ok(SqlValue::Null),
            Some(PgNumeric::Integer(v)) => Ok(SqlValue::Integer(v)),
            Some(PgNumeric::Float(v)) => Ok(SqlValue::Float(v)),
            Some(PgNumeric::Unsupported) => Err(unsupported_pg_column(col, operation)),
        },
        Type::TEXT | Type::VARCHAR | Type::BPCHAR | Type::NAME | Type::UNKNOWN => Ok(row
            .try_get::<_, Option<String>>(idx)
            .map_err(map_err)?
            .map_or(SqlValue::Null, SqlValue::Text)),
        Type::DATE => Ok(row
            .try_get::<_, Option<NaiveDate>>(idx)
            .map_err(map_err)?
            .map_or(SqlValue::Null, |v| SqlValue::Text(v.to_string()))),
        Type::TIME => Ok(row
            .try_get::<_, Option<NaiveTime>>(idx)
            .map_err(map_err)?
            .map_or(SqlValue::Null, |v| SqlValue::Text(v.to_string()))),
        Type::BYTEA => Ok(row
            .try_get::<_, Option<Vec<u8>>>(idx)
            .map_err(map_err)?
            .map_or(SqlValue::Null, SqlValue::Blob)),
        Type::JSON | Type::JSONB => Ok(row
            .try_get::<_, Option<JsonValue>>(idx)
            .map_err(map_err)?
            .map_or(SqlValue::Null, SqlValue::Json)),
        Type::TEXT_ARRAY => match row
            .try_get::<_, Option<PgArray<String>>>(idx)
            .map_err(map_err)?
        {
            None => Ok(SqlValue::Null),
            Some(PgArray::OneDim(items)) => Ok(SqlValue::Json(JsonValue::Array(
                items
                    .into_iter()
                    .map(|item| item.map_or(JsonValue::Null, JsonValue::String))
                    .collect(),
            ))),
            Some(PgArray::MultiDim) => Err(unsupported_pg_column(col, operation)),
        },
        Type::INT8_ARRAY => match row
            .try_get::<_, Option<PgArray<i64>>>(idx)
            .map_err(map_err)?
        {
            None => Ok(SqlValue::Null),
            Some(PgArray::OneDim(items)) => Ok(SqlValue::Json(JsonValue::Array(
                items
                    .into_iter()
                    .map(|item| item.map_or(JsonValue::Null, |n| JsonValue::Number(n.into())))
                    .collect(),
            ))),
            Some(PgArray::MultiDim) => Err(unsupported_pg_column(col, operation)),
        },
        Type::UUID_ARRAY => match row
            .try_get::<_, Option<PgArray<Uuid>>>(idx)
            .map_err(map_err)?
        {
            None => Ok(SqlValue::Null),
            Some(PgArray::OneDim(items)) => Ok(SqlValue::Json(JsonValue::Array(
                items
                    .into_iter()
                    .map(|item| item.map_or(JsonValue::Null, |u| JsonValue::String(u.to_string())))
                    .collect(),
            ))),
            Some(PgArray::MultiDim) => Err(unsupported_pg_column(col, operation)),
        },
        Type::UUID => Ok(row
            .try_get::<_, Option<Uuid>>(idx)
            .map_err(map_err)?
            .map_or(SqlValue::Null, SqlValue::Uuid)),
        Type::TIMESTAMPTZ => Ok(row
            .try_get::<_, Option<DateTime<Utc>>>(idx)
            .map_err(map_err)?
            .map_or(SqlValue::Null, SqlValue::Timestamp)),
        Type::TIMESTAMP => Ok(row
            .try_get::<_, Option<NaiveDateTime>>(idx)
            .map_err(map_err)?
            .map_or(SqlValue::Null, |v| SqlValue::Timestamp(v.and_utc()))),
        _ => Err(unsupported_pg_column(col, operation)),
    }
}

pub(crate) fn decode_row_with(
    row: &Row,
    operation: &'static str,
    map_err: &dyn Fn(tokio_postgres::Error) -> StorageError,
) -> StorageResult<SqlRow> {
    let mut columns = Vec::with_capacity(row.len());
    for idx in 0..row.len() {
        columns.push(SqlColumn {
            name: row.columns()[idx].name().to_owned(),
            value: decode_pg_value_with(row, idx, operation, map_err)?,
        });
    }
    Ok(SqlRow { columns })
}

fn decode_row(row: &Row, operation: &'static str) -> StorageResult<SqlRow> {
    decode_row_with(row, operation, &driver(operation))
}

async fn run_execute_owned(
    client: &Client,
    statement: &OwnerStatement,
    params: &[SqlValue],
) -> StorageResult<u64> {
    let bound: Vec<SqlParam<'_>> = params.iter().map(SqlParam).collect();
    let typed: Vec<(&(dyn ToSql + Sync), Type)> = bound
        .iter()
        .map(|param| (param as &(dyn ToSql + Sync), param.pg_type()))
        .collect();
    client
        .execute_typed(&statement.rendered_sql, &typed)
        .await
        .map_err(driver(EXECUTE_OWNED_OP))
}

async fn run_query_owned(
    client: &Client,
    statement: &OwnerStatement,
    params: &[SqlValue],
    operation: &'static str,
) -> StorageResult<Vec<SqlRow>> {
    let bound: Vec<SqlParam<'_>> = params.iter().map(SqlParam).collect();
    let typed: Vec<(&(dyn ToSql + Sync), Type)> = bound
        .iter()
        .map(|param| (param as &(dyn ToSql + Sync), param.pg_type()))
        .collect();
    let rows = client
        .query_typed(&statement.rendered_sql, &typed)
        .await
        .map_err(driver(operation))?;
    rows.iter()
        .map(|row| decode_row(row, operation))
        .collect::<StorageResult<Vec<_>>>()
}

impl PostgresStores {
    /// Verify `owner`'s applied migrations in this schema, derive the tables and views those
    /// migrations create, validate and render each `(name, sql)` statement once for Postgres, and
    /// return handles bound to this store's database and schema identity.
    pub async fn register_owner_statements(
        &self,
        owner: &str,
        migrations: &[PackPostgresMigration],
        statements: &[(&str, &str)],
    ) -> StorageResult<OwnerStatements> {
        if owner.trim().is_empty() {
            return Err(invalid_registration(
                "owner name must not be empty".to_owned(),
            ));
        }
        validate_pack_postgres_migrations(migrations)
            .map_err(|error| invalid_registration(format!("owner {owner}: {error}")))?;

        {
            let mut store = self.store().await?;
            store.verify_pack_migrations(owner, migrations).await?;
        }

        let owned_relations = derive_owned_relations(owner, migrations)?;
        let owner_arc: Arc<str> = owner.into();
        let identity_arc: Arc<str> = self.identity().into();
        let mut registered = BTreeMap::new();

        for &(name, sql) in statements {
            if name.trim().is_empty() {
                return Err(invalid_registration(
                    "owner statement name must not be empty".to_owned(),
                ));
            }
            if registered.contains_key(name) {
                return Err(invalid_registration(format!(
                    "duplicate owner statement name {name:?} for owner {owner:?}"
                )));
            }
            if sql.trim().is_empty() {
                return Err(invalid_registration(format!(
                    "owner statement {name:?} has empty SQL text"
                )));
            }

            let param_count = validate_owner_statement(owner, name, sql, &owned_relations)?;
            let rendered = render_sql(sql, SqlDialect::Postgres, Some(self.schema_name()))
                .map_err(|error| {
                    invalid_registration(format!("owner statement {name:?}: {error}"))
                })?;

            registered.insert(
                name.to_owned(),
                OwnerStatement {
                    owner: Arc::clone(&owner_arc),
                    name: name.into(),
                    store_identity: Arc::clone(&identity_arc),
                    rendered_sql: rendered.into(),
                    param_count,
                },
            );
        }

        Ok(OwnerStatements {
            owner: owner_arc,
            statements: registered,
        })
    }

    /// Run a registered owner statement in its own `READ ONLY` transaction with
    /// `SET LOCAL search_path = pg_catalog`.
    pub async fn query_owned(
        &self,
        statement: &OwnerStatement,
        params: &[SqlValue],
    ) -> StorageResult<Vec<SqlRow>> {
        statement.check_store(self.identity(), QUERY_OWNED_OP)?;
        statement.check_params(params, QUERY_OWNED_OP)?;

        let mut store = self.store().await?;
        let transaction = store.begin_read_transaction().await?;
        transaction
            .batch_execute("SET LOCAL search_path = pg_catalog")
            .await
            .map_err(driver(QUERY_OWNED_OP))?;
        let rows = run_query_owned(transaction.client(), statement, params, QUERY_OWNED_OP).await?;
        transaction.commit().await.map_err(driver(QUERY_OWNED_OP))?;
        Ok(rows)
    }
}

impl PgWriteUnit<'_> {
    /// Execute a registered owner statement inside this write unit's open transaction, returning
    /// the number of rows affected.
    pub async fn execute_owned(
        &self,
        statement: &OwnerStatement,
        params: &[SqlValue],
    ) -> StorageResult<u64> {
        statement.check_store(self.stores().identity(), EXECUTE_OWNED_OP)?;
        statement.check_params(params, EXECUTE_OWNED_OP)?;

        let mut guard = self.lock_tx().await;
        let tx = guard.tx(EXECUTE_OWNED_OP)?;
        run_execute_owned(tx.client(), statement, params).await
    }

    /// Execute a registered owner query inside this write unit's open transaction.
    pub async fn query_owned(
        &self,
        statement: &OwnerStatement,
        params: &[SqlValue],
    ) -> StorageResult<Vec<SqlRow>> {
        statement.check_store(self.stores().identity(), QUERY_OWNED_OP)?;
        statement.check_params(params, QUERY_OWNED_OP)?;

        let mut guard = self.lock_tx().await;
        let tx = guard.tx(QUERY_OWNED_OP)?;
        run_query_owned(tx.client(), statement, params, QUERY_OWNED_OP).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIGRATIONS: &[PackPostgresMigration] = &[
        PackPostgresMigration {
            version: 1,
            name: "init",
            text: "\
                -- CREATE TABLE {schema}.commented_out (id BIGINT);
                /* CREATE TABLE {schema}.block_commented (id BIGINT);
                   /* nested CREATE VIEW {schema}.nested_comment AS SELECT 1; */
                */
                CREATE TABLE {schema}.alpha_items (
                    id TEXT PRIMARY KEY,
                    label TEXT NOT NULL DEFAULT 'CREATE TABLE {schema}.in_string (id INT)'
                );
                CREATE TABLE IF NOT EXISTS {schema}.\"MixedCase\" (id BIGINT PRIMARY KEY);
                CREATE OR REPLACE VIEW {schema}.alpha_view AS
                    SELECT id, label FROM {schema}.alpha_items;
                CREATE MATERIALIZED VIEW IF NOT EXISTS {schema}.alpha_mv AS
                    SELECT id FROM {schema}.alpha_items;
                CREATE OR REPLACE FUNCTION {schema}.alpha_fn() RETURNS trigger
                LANGUAGE plpgsql AS $$
                BEGIN
                    -- CREATE TABLE {schema}.in_dollar_quote (id INT);
                    PERFORM 'CREATE TABLE {schema}.also_in_dollar (id INT)';
                    RETURN NEW;
                END;
                $$;",
        },
        PackPostgresMigration {
            version: 2,
            name: "unlogged",
            text: "CREATE UNLOGGED TABLE IF NOT EXISTS {schema}.alpha_cache (k TEXT PRIMARY KEY);",
        },
    ];

    #[test]
    fn derive_owned_relations_extracts_tables_views_and_ignores_literals_and_comments() {
        let owned = derive_owned_relations("alpha", MIGRATIONS).expect("derive");
        let expected: BTreeSet<String> = [
            "alpha_items",
            "MixedCase",
            "alpha_view",
            "alpha_mv",
            "alpha_cache",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        assert_eq!(owned, expected);
    }

    #[test]
    fn validate_accepts_owned_tables_aliases_distinct_from_and_extract() {
        let owned = derive_owned_relations("alpha", MIGRATIONS).expect("derive");
        let sql = "\
            SELECT t.id, EXTRACT(EPOCH FROM t.created_at) AS ts \
            FROM {schema}.alpha_items AS t \
            JOIN {schema}.alpha_view v ON v.id = t.id \
            WHERE t.label IS NOT DISTINCT FROM v.label AND t.id = ?1 \
              AND t.label <> 'FROM other_schema.fake' \
              AND t.label <> $$FROM other_schema.dollar$$";
        let params = validate_owner_statement("alpha", "read_item", sql, &owned).expect("valid");
        assert_eq!(params, 1);

        let upsert = "\
            INSERT INTO {schema}.alpha_items (id, label) VALUES (?1, ?2) \
            ON CONFLICT (id) DO UPDATE SET label = excluded.label \
            RETURNING {schema}.alpha_items.id";
        let params =
            validate_owner_statement("alpha", "upsert_item", upsert, &owned).expect("valid");
        assert_eq!(params, 2);
    }

    #[test]
    fn validate_refuses_unowned_table_in_same_schema_naming_statement_and_table() {
        let owned = derive_owned_relations("alpha", MIGRATIONS).expect("derive");
        let err = validate_owner_statement(
            "alpha",
            "sneaky_read",
            "SELECT * FROM {schema}.beta_events WHERE id = ?1",
            &owned,
        )
        .expect_err("must refuse");
        let msg = err.to_string();
        assert!(msg.contains("sneaky_read"), "{msg}");
        assert!(msg.contains("beta_events"), "{msg}");
    }

    #[test]
    fn validate_refuses_other_schema_in_from_join_comma_subquery_and_dml() {
        let owned = derive_owned_relations("alpha", MIGRATIONS).expect("derive");
        let cases = [
            ("from_other", "SELECT * FROM other_schema.secret", "other_schema.secret"),
            (
                "join_other",
                "SELECT a.id FROM {schema}.alpha_items a JOIN public.entities e ON e.id = a.id",
                "public.entities",
            ),
            (
                "comma_other",
                "SELECT a.id FROM {schema}.alpha_items a, pg_catalog.pg_class c",
                "pg_catalog.pg_class",
            ),
            (
                "subquery_other",
                "SELECT a.id FROM {schema}.alpha_items a WHERE EXISTS (SELECT 1 FROM information_schema.tables)",
                "information_schema.tables",
            ),
            (
                "update_other",
                "UPDATE other_schema.secret SET x = ?1",
                "other_schema.secret",
            ),
            (
                "insert_other",
                "INSERT INTO \"other_schema\".\"secret\" (id) VALUES (?1)",
                "\"other_schema\".\"secret\"",
            ),
            (
                "delete_using_other",
                "DELETE FROM {schema}.alpha_items USING other_schema.secret WHERE id = ?1",
                "other_schema.secret",
            ),
            (
                "table_shorthand",
                "TABLE other_schema.secret",
                "other_schema.secret",
            ),
            (
                "three_part",
                "SELECT other_schema.secret.id FROM {schema}.alpha_items",
                "other_schema.secret.id",
            ),
            (
                "parenthesized_join",
                "SELECT a.id FROM (other_schema.secret a JOIN {schema}.alpha_items b ON a.id = b.id)",
                "other_schema.secret",
            ),
        ];

        for (stmt_name, sql, offending) in cases {
            let err = validate_owner_statement("alpha", stmt_name, sql, &owned)
                .expect_err(&format!("must refuse {stmt_name}"));
            let msg = err.to_string();
            assert!(msg.contains(stmt_name), "{stmt_name}: {msg}");
            assert!(msg.contains(offending), "{stmt_name}: {msg}");
        }
    }

    #[test]
    fn validate_allows_unqualified_table_so_runtime_search_path_rejects_it() {
        let owned = derive_owned_relations("alpha", MIGRATIONS).expect("derive");
        let params = validate_owner_statement(
            "alpha",
            "unqualified",
            "SELECT count(*) FROM alpha_items",
            &owned,
        )
        .expect("unqualified names are deferred to search_path");
        assert_eq!(params, 0);
    }

    #[test]
    fn param_count_tracks_highest_placeholder_index() {
        let owned = derive_owned_relations("alpha", MIGRATIONS).expect("derive");
        let sql = "SELECT id FROM {schema}.alpha_items WHERE label = ?2 OR id = ?1 OR label = ?1";
        let params = validate_owner_statement("alpha", "reused", sql, &owned).expect("valid");
        assert_eq!(params, 2);
    }

    fn encode_numeric_wire(weight: i16, sign: u16, dscale: u16, digits: &[u16]) -> Vec<u8> {
        let mut buf = Vec::with_capacity(8 + digits.len() * 2);
        buf.extend_from_slice(&u16::try_from(digits.len()).unwrap().to_be_bytes());
        buf.extend_from_slice(&weight.to_be_bytes());
        buf.extend_from_slice(&sign.to_be_bytes());
        buf.extend_from_slice(&dscale.to_be_bytes());
        for &d in digits {
            buf.extend_from_slice(&d.to_be_bytes());
        }
        buf
    }

    #[test]
    fn decode_numeric_wire_handles_integers_exact_floats_and_refuses_lossy_values() {
        // Zero without and with fractional scale.
        assert_eq!(
            decode_numeric_wire(&encode_numeric_wire(0, PG_NUMERIC_POS, 0, &[])).unwrap(),
            PgNumeric::Integer(0)
        );
        assert_eq!(
            decode_numeric_wire(&encode_numeric_wire(0, PG_NUMERIC_POS, 4, &[])).unwrap(),
            PgNumeric::Float(0.0)
        );

        // Positive, negative, and boundary i64 integers.
        assert_eq!(
            decode_numeric_wire(&encode_numeric_wire(0, PG_NUMERIC_POS, 0, &[42])).unwrap(),
            PgNumeric::Integer(42)
        );
        assert_eq!(
            decode_numeric_wire(&encode_numeric_wire(0, PG_NUMERIC_NEG, 0, &[42])).unwrap(),
            PgNumeric::Integer(-42)
        );
        // i64::MAX = 9_223_372_036_854_775_807
        assert_eq!(
            decode_numeric_wire(&encode_numeric_wire(
                4,
                PG_NUMERIC_POS,
                0,
                &[922, 3372, 368, 5477, 5807]
            ))
            .unwrap(),
            PgNumeric::Integer(i64::MAX)
        );
        // i64::MIN = -9_223_372_036_854_775_808
        assert_eq!(
            decode_numeric_wire(&encode_numeric_wire(
                4,
                PG_NUMERIC_NEG,
                0,
                &[922, 3372, 368, 5477, 5808]
            ))
            .unwrap(),
            PgNumeric::Integer(i64::MIN)
        );
        // i64::MAX + 1 refuses.
        assert_eq!(
            decode_numeric_wire(&encode_numeric_wire(
                4,
                PG_NUMERIC_POS,
                0,
                &[922, 3372, 368, 5477, 5808]
            ))
            .unwrap(),
            PgNumeric::Unsupported
        );
        // i64::MIN - 1 refuses.
        assert_eq!(
            decode_numeric_wire(&encode_numeric_wire(
                4,
                PG_NUMERIC_NEG,
                0,
                &[922, 3372, 368, 5477, 5809]
            ))
            .unwrap(),
            PgNumeric::Unsupported
        );

        // Fractional values that round-trip through f64 (including trailing zeros from AVG).
        assert_eq!(
            decode_numeric_wire(&encode_numeric_wire(0, PG_NUMERIC_POS, 16, &[1, 5000])).unwrap(),
            PgNumeric::Float(1.5)
        );
        assert_eq!(
            decode_numeric_wire(&encode_numeric_wire(0, PG_NUMERIC_POS, 16, &[15])).unwrap(),
            PgNumeric::Float(15.0)
        );
        assert_eq!(
            decode_numeric_wire(&encode_numeric_wire(-1, PG_NUMERIC_NEG, 4, &[5])).unwrap(),
            PgNumeric::Float(-0.0005)
        );
        assert_eq!(
            decode_numeric_wire(&encode_numeric_wire(-2, PG_NUMERIC_POS, 5, &[5000])).unwrap(),
            PgNumeric::Float(0.00005)
        );

        // Lossy high-precision decimal refuses.
        assert_eq!(
            decode_numeric_wire(&encode_numeric_wire(
                4,
                PG_NUMERIC_POS,
                6,
                &[1234, 5678, 9012, 3456, 7890, 1234, 5600]
            ))
            .unwrap(),
            PgNumeric::Unsupported
        );

        // Special NUMERIC signs (NaN, +Infinity, -Infinity) refuse.
        for special in [0xC000u16, 0xD000, 0xF000] {
            assert_eq!(
                decode_numeric_wire(&encode_numeric_wire(0, special, 0, &[])).unwrap(),
                PgNumeric::Unsupported
            );
        }
    }
}
