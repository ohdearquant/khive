//! The short-term scan: substring matching over the newest index rows for a
//! query whose every term is shorter than three characters.
//!
//! The production tokenizer is `trigram`, which indexes no term shorter than
//! three characters, so such a query matches no row through MATCH. The scan
//! reads at most a fixed number of the newest rows of the table, across every
//! namespace, and keeps the rows whose title or body contains a term. See
//! `crates/khive-db/docs/api/text.md`.

use std::collections::HashSet;

use khive_storage::types::{ShortTermScan, TextFilter, TextQueryMode};
use rusqlite::OptionalExtension;
use uuid::Uuid;

use super::{
    build_filter_clause, fold_index_text, kept_in_phrase_literal, sanitize_fts5_query,
    FTS5_TRIGRAM_MIN_SAFE_LEN,
};

/// The highest score a scan hit carries. Every MATCH hit scores at least
/// 0.05, so scan hits rank below all of them.
const SCAN_SCORE_CEILING: f64 = 0.04;

/// How the terms of a short query combine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Combine {
    /// A row matches when it contains any term (`AnyTerm`).
    Any,
    /// A row matches when it contains every term (`Plain` and `Phrase`).
    All,
}

/// The terms of a query whose every term is shorter than three characters,
/// folded to NFC and lowered in ASCII the way SQLite's `lower` lowers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ShortTerms {
    pub(super) terms: Vec<String>,
    pub(super) combine: Combine,
}

impl ShortTerms {
    /// `None` when the query has no term or any term is three characters or
    /// longer: such a query is answered by MATCH alone, and a short term in it
    /// contributes nothing.
    pub(super) fn for_query(query: &str, mode: &TextQueryMode) -> Option<Self> {
        let folded = fold_index_text(query);
        // Each term is the literal MATCH quotes for it (`build_match_expr`):
        // the whole query in Phrase mode, each whitespace token otherwise. A
        // token MATCH drops because it sanitizes to nothing is dropped here
        // too. A punctuated token such as `GB/s` is one term of four
        // characters, which MATCH answers, so the query is not short.
        let (terms, combine): (Vec<String>, Combine) = match mode {
            TextQueryMode::Phrase => (literal(&folded).into_iter().collect(), Combine::All),
            TextQueryMode::AnyTerm | TextQueryMode::Plain => {
                let terms = folded
                    .split_whitespace()
                    .filter(|token| !sanitize_fts5_query(token).is_empty())
                    .filter_map(literal)
                    .collect();
                let combine = if *mode == TextQueryMode::AnyTerm {
                    Combine::Any
                } else {
                    Combine::All
                };
                (terms, combine)
            }
        };
        if terms.is_empty()
            || terms
                .iter()
                .any(|term| term.chars().count() >= FTS5_TRIGRAM_MIN_SAFE_LEN)
        {
            return None;
        }
        let mut seen = HashSet::new();
        let terms = terms
            .into_iter()
            .map(|term| term.to_ascii_lowercase())
            .filter(|term| seen.insert(term.clone()))
            .collect();
        Some(Self { terms, combine })
    }
}

/// The text a quoted MATCH phrase holds for `text`, unescaped: the characters
/// `sanitize_fts5_phrase_literal` keeps, through the same filter. `None` when
/// nothing but whitespace survives.
fn literal(text: &str) -> Option<String> {
    let literal: String = text.chars().filter(kept_in_phrase_literal).collect();
    (!literal.trim().is_empty()).then_some(literal)
}

/// Whether the table's own definition names the trigram tokenizer. A table
/// under any other tokenizer indexes short terms, so MATCH already answers
/// them; `text_with_tokenizer` creates a table only when it is absent, so the
/// definition, not the tokenizer a caller asked for, decides.
fn is_trigram_table(conn: &rusqlite::Connection, table: &str) -> Result<bool, rusqlite::Error> {
    let sql: Option<String> = conn
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = ?1",
            [table],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    Ok(sql.is_some_and(|sql| {
        let sql = sql.to_ascii_lowercase();
        sql.find("tokenize")
            .is_some_and(|at| sql[at..].contains("trigram"))
    }))
}

/// The two limits of one scan.
pub(super) struct Bounds {
    /// The most rows the scan reads, counted across every namespace.
    pub(super) rows: u32,
    /// The most hits the scan returns.
    pub(super) wanted: usize,
}

/// One row the scan kept.
pub(super) struct ScanHit {
    pub(super) subject_id: Uuid,
    pub(super) title: Option<String>,
    pub(super) score: f64,
}

/// Read at most `bounds.rows` of the newest rows of `table` and return, newest
/// first, up to `bounds.wanted` rows that pass `filter`, contain the terms as
/// `terms.combine` says, and are not in `already`.
///
/// Scores fall strictly from [`SCAN_SCORE_CEILING`] for the newest hit and stay
/// above zero. The report's `stopped_at_bound` is true when the table holds
/// rows older than the ones read and the scan returned fewer than
/// `bounds.wanted` hits. `None` when the table is not under the trigram
/// tokenizer: the scan does not run there.
pub(super) fn scan(
    conn: &rusqlite::Connection,
    table: &str,
    terms: &ShortTerms,
    filter: Option<&TextFilter>,
    bounds: Bounds,
    already: &HashSet<Uuid>,
) -> Result<Option<(Vec<ScanHit>, ShortTermScan)>, rusqlite::Error> {
    if !is_trigram_table(conn, table)? {
        return Ok(None);
    }
    let row_bound = i64::from(bounds.rows);
    // One row past the bound says whether older rows exist.
    let available: i64 = conn.query_row(
        &format!("SELECT count(*) FROM (SELECT rowid FROM {table} ORDER BY rowid DESC LIMIT ?1)"),
        [row_bound + 1],
        |row| row.get(0),
    )?;
    let rows_examined = u32::try_from(available.min(row_bound)).unwrap_or(bounds.rows);
    let older_rows_exist = available > row_bound;

    // ?1 is the bound and ?2 the row limit; the terms follow, then the filter.
    let mut index = 3;
    let predicates: Vec<String> = terms
        .terms
        .iter()
        .map(|_| {
            let predicate = format!(
                "(instr(lower({table}.title), ?{index}) > 0 \
                 OR instr(lower({table}.body), ?{index}) > 0)"
            );
            index += 1;
            predicate
        })
        .collect();
    let joiner = match terms.combine {
        Combine::Any => " OR ",
        Combine::All => " AND ",
    };
    let (filter_clause, filter_params) = match filter {
        Some(filter) => build_filter_clause(filter, table, index),
        None => (String::new(), Vec::new()),
    };
    // The rowid floor is the bound-th newest rowid; with fewer rows than the
    // bound the subquery is NULL and every row is read.
    let sql = format!(
        "SELECT {table}.subject_id, {table}.title FROM {table} \
         WHERE {table}.rowid >= coalesce(\
         (SELECT rowid FROM {table} ORDER BY rowid DESC LIMIT 1 OFFSET ?1 - 1), \
         -9223372036854775808) \
         AND ({}){filter_clause} \
         ORDER BY {table}.rowid DESC LIMIT ?2",
        predicates.join(joiner),
    );
    let mut statement = conn.prepare(&sql)?;
    statement.raw_bind_parameter(1, row_bound)?;
    let row_limit = bounds.wanted.saturating_add(already.len());
    statement.raw_bind_parameter(2, i64::try_from(row_limit).unwrap_or(i64::MAX))?;
    for (offset, term) in terms.terms.iter().enumerate() {
        statement.raw_bind_parameter(3 + offset, term.as_str())?;
    }
    for (offset, param) in filter_params.iter().enumerate() {
        param
            .to_sql()
            .map(|value| statement.raw_bind_parameter(index + offset, value))
            .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))??;
    }

    let mut kept: Vec<(Uuid, Option<String>)> = Vec::new();
    let mut seen: HashSet<Uuid> = HashSet::new();
    let mut rows = statement.raw_query();
    while let Some(row) = rows.next()? {
        if kept.len() == bounds.wanted {
            break;
        }
        let id: String = row.get(0)?;
        let title: String = row.get(1)?;
        let subject_id = Uuid::parse_str(&id).map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(
                0,
                rusqlite::types::Type::Text,
                Box::new(error),
            )
        })?;
        if already.contains(&subject_id) || !seen.insert(subject_id) {
            continue;
        }
        kept.push((subject_id, (!title.is_empty()).then_some(title)));
    }

    let count = kept.len();
    let hits = kept
        .into_iter()
        .enumerate()
        .map(|(position, (subject_id, title))| ScanHit {
            subject_id,
            title,
            score: SCAN_SCORE_CEILING * (count - position) as f64 / count as f64,
        })
        .collect();
    let report = ShortTermScan {
        rows_examined,
        row_bound: bounds.rows,
        stopped_at_bound: older_rows_exist && count < bounds.wanted,
    };
    Ok(Some((hits, report)))
}
