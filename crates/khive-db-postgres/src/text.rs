//! [`TextSearch`] on Postgres (`tsvector` + GIN, ADR-228 R3).
//!
//! Documents live in `{schema}.text_documents`, keyed by `(namespace, subject_id)`.
//! Two GIN-indexed `tsvector` columns are maintained per document (`title` weight A,
//! `body` weight B):
//! - `search_tsv`: Postgres `english` text search configuration (Snowball stemming
//!   and English stop words) over CJK/Latin boundary-separated text so English
//!   queries match both English and mixed CJK+Latin documents.
//! - `search_ngram_tsv`: language-neutral positional unigram+bigram CJK and
//!   lowercased simple-token `tsvector`, serving unspaced CJK substrings, mixed
//!   CJK+Latin queries, and non-English scripts across `Plain`, `Phrase`, and
//!   `AnyTerm` modes.
//!
//! Cover-density ranking (`ts_rank_cd`) is normalized into `[0.05, 1.0]` to match
//! the SQLite score contract. Every query uses `query_typed` with unnamed statements
//! inside a single transaction so the store remains stateless behind a
//! transaction-mode pooler.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt::Write as _;

use async_trait::async_trait;
use chrono::{DateTime, TimeZone, Utc};
use icu_normalizer::ComposingNormalizerBorrowed;
use khive_score::DeterministicScore;
use khive_storage::types::DEFAULT_SHORT_TERM_SCAN_ROWS;
use khive_storage::{
    BatchWriteErrorClass, BatchWriteRetryability, BatchWriteSummary, IndexRebuildScope,
    StorageCapability, StorageError, StorageResult, SubstrateKind, TextDocument, TextFilter,
    TextGatherMode, TextIndexStats, TextQueryMode, TextSearch, TextSearchHit, TextSearchOptions,
    TextSearchReport, TextSearchRequest, TextTermStats, TextTermStatsRequest,
};
use tokio_postgres::error::SqlState;
use tokio_postgres::types::{ToSql, Type};
use tokio_postgres::Row;
use uuid::Uuid;

use crate::stores::PostgresStores;

const CAPABILITY: StorageCapability = StorageCapability::Text;
const TABLE: &str = "text_documents";
const TS_CONFIG: &str = "english";
/// Postgres `tsvector` position cap (`MAXENTRYPOS` in `tsearch/ts_type.h`).
const MAX_TSVECTOR_POS: u16 = 16_383;
/// Postgres `tsvector` per-lexeme position list cap (`MAXPOSITIONS`).
const MAX_POSITIONS_PER_LEXEME: usize = 256;
/// Safe byte ceiling below Postgres's 2046-byte per-lexeme limit.
const MAX_LEXEME_BYTES: usize = 2_000;
/// Safe serialized ceiling below Postgres's 1 MiB `tsvector` limit.
const MAX_TSVECTOR_BYTES: usize = 768 * 1024;

fn failed(operation: &'static str) -> impl Fn(tokio_postgres::Error) -> StorageError {
    move |error| StorageError::driver(CAPABILITY, operation, error)
}

fn undecodable(
    operation: &'static str,
    column: &str,
    error: impl std::fmt::Display,
) -> StorageError {
    StorageError::driver(
        CAPABILITY,
        operation,
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("{TABLE}.{column}: {error}"),
        ),
    )
}

fn parse_uuid(operation: &'static str, column: &str, text: &str) -> StorageResult<Uuid> {
    Uuid::parse_str(text).map_err(|error| undecodable(operation, column, error))
}

/// Fold text to Unicode Normalization Form C so canonically equivalent
/// spellings index and query as the same characters, matching the SQLite text
/// store.
fn fold_index_text(text: &str) -> Cow<'_, str> {
    ComposingNormalizerBorrowed::new_nfc().normalize(text)
}

/// Strip NUL bytes from a query string before handing it to Postgres `TEXT`
/// parameters (matching the SQLite query sanitizer's NUL removal).
fn sanitize_query_input(query: &str) -> String {
    let folded = fold_index_text(query);
    if folded.contains('\0') {
        folded.chars().filter(|&c| c != '\0').collect()
    } else {
        folded.into_owned()
    }
}

/// Returns `true` for CJK ideographs, Japanese Hiragana/Katakana (including
/// prolonged sound mark `ー` and iteration marks `々`/`〆`/`〇`), Korean Hangul,
/// and Bopomofo. Excludes CJK punctuation such as middle dot `・` (`U+30FB`) and
/// ideographic space `　` (`U+3000`) so they act as separators.
fn is_cjk_char(c: char) -> bool {
    matches!(
        c as u32,
        0x1100..=0x11FF   // Hangul Jamo
        | 0x2E80..=0x2EFF // CJK Radicals Supplement
        | 0x2F00..=0x2FDF // Kangxi Radicals
        | 0x3005..=0x3007 // 々 (iteration), 〆 (closing), 〇 (ideographic zero)
        | 0x303B          // 〻 (vertical iteration)
        | 0x3040..=0x309F // Hiragana
        | 0x30A1..=0x30FA // Katakana (excludes ゠ U+30A0 and ・ U+30FB)
        | 0x30FC..=0x30FF // Katakana prolonged sound mark ー, ヽ, ヾ, ヿ
        | 0x3100..=0x312F // Bopomofo
        | 0x3130..=0x318F // Hangul Compatibility Jamo
        | 0x31A0..=0x31BF // Bopomofo Extended
        | 0x31F0..=0x31FF // Katakana Phonetic Extensions
        | 0x3400..=0x4DBF // CJK Unified Ideographs Extension A
        | 0x4E00..=0x9FFF // CJK Unified Ideographs
        | 0xA960..=0xA97F // Hangul Jamo Extended-A
        | 0xAC00..=0xD7AF // Hangul Syllables
        | 0xD7B0..=0xD7FF // Hangul Jamo Extended-B
        | 0xF900..=0xFAFF // CJK Compatibility Ideographs
        | 0xFF66..=0xFF9F // Halfwidth Katakana (including ｰ, ﾞ, ﾟ)
        | 0x20000..=0x2A6DF // CJK Unified Ideographs Extension B
        | 0x2A700..=0x2B73F // Extension C
        | 0x2B740..=0x2B81F // Extension D
        | 0x2B820..=0x2CEAF // Extension E
        | 0x2CEB0..=0x2EBEF // Extension F
        | 0x2EBF0..=0x2EE5F // Extension I
        | 0x2F800..=0x2FA1F // CJK Compatibility Ideographs Supplement
        | 0x30000..=0x3134F // Extension G
        | 0x31350..=0x323AF // Extension H
    )
}

/// Combining and spacing vowel/diacritic marks that remain attached to their
/// base word in scripts such as Arabic, Hebrew, Devanagari, and Thai.
fn is_combining_mark(c: char) -> bool {
    matches!(
        c as u32,
        0x0300..=0x036F   // Combining Diacritical Marks
        | 0x0591..=0x05BD // Hebrew accents/points
        | 0x05BF
        | 0x05C1..=0x05C2
        | 0x05C4..=0x05C5
        | 0x05C7
        | 0x0610..=0x061A // Arabic signs
        | 0x064B..=0x065F // Arabic harakat
        | 0x0670
        | 0x0900..=0x0903 // Devanagari marks
        | 0x093A..=0x094F
        | 0x0951..=0x0957
        | 0x0962..=0x0963
        | 0x0E31          // Thai vowel/tone marks
        | 0x0E34..=0x0E3A
        | 0x0E47..=0x0E4E
        | 0x3099..=0x309A // Combining Kana voiced marks
        | 0xFE00..=0xFE0F // Variation Selectors
    )
}

/// Route queries containing CJK characters or non-ASCII letters to the
/// language-neutral `search_ngram_tsv` index; keep pure ASCII queries on the
/// `english` `search_tsv` index so English stemming and stop-word behavior do
/// not regress.
fn needs_multilingual_path(text: &str) -> bool {
    text.chars()
        .any(|c| is_cjk_char(c) || (!c.is_ascii() && c.is_alphabetic()))
}

/// Insert an ASCII space at CJK <-> non-CJK alphanumeric boundaries before
/// handing text to Postgres's `english` parser, which otherwise fuses mixed
/// strings like `東京とPostgresの連携` into one token. Pure non-CJK text is
/// returned borrowed without modification.
fn split_cjk_latin_boundaries(text: &str) -> Cow<'_, str> {
    if !text.chars().any(is_cjk_char) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len() + 16);
    let mut prev: Option<char> = None;
    for c in text.chars() {
        if let Some(p) = prev {
            let p_cjk = is_cjk_char(p);
            let c_cjk = is_cjk_char(c);
            let p_non_cjk_alnum = !p_cjk && p.is_alphanumeric();
            let c_non_cjk_alnum = !c_cjk && c.is_alphanumeric();
            if (p_cjk && c_non_cjk_alnum) || (p_non_cjk_alnum && c_cjk) {
                out.push(' ');
            }
        }
        out.push(c);
        prev = Some(c);
    }
    Cow::Owned(out)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Segment {
    Cjk(Vec<char>),
    Word(String),
}

fn truncate_to_bytes(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Split NFC-folded text into contiguous CJK runs and lowercased non-CJK word
/// tokens, separating on whitespace, punctuation, and CJK/non-CJK boundaries.
fn tokenize_segments(text: &str) -> Vec<Segment> {
    let mut segments = Vec::new();
    let mut cjk_buf: Vec<char> = Vec::new();
    let mut word_buf = String::new();

    let flush_cjk = |buf: &mut Vec<char>, out: &mut Vec<Segment>| {
        if !buf.is_empty() {
            out.push(Segment::Cjk(std::mem::take(buf)));
        }
    };
    let flush_word = |buf: &mut String, out: &mut Vec<Segment>| {
        if !buf.is_empty() {
            let lowered = buf.to_lowercase();
            let trimmed = truncate_to_bytes(&lowered, MAX_LEXEME_BYTES);
            if !trimmed.is_empty() {
                out.push(Segment::Word(trimmed.to_owned()));
            }
            buf.clear();
        }
    };

    for c in text.chars() {
        if c == '\0' {
            flush_cjk(&mut cjk_buf, &mut segments);
            flush_word(&mut word_buf, &mut segments);
        } else if is_cjk_char(c) {
            flush_word(&mut word_buf, &mut segments);
            cjk_buf.push(c);
        } else if c.is_alphanumeric() {
            flush_cjk(&mut cjk_buf, &mut segments);
            word_buf.push(c);
        } else if is_combining_mark(c) && !word_buf.is_empty() {
            word_buf.push(c);
        } else {
            flush_cjk(&mut cjk_buf, &mut segments);
            flush_word(&mut word_buf, &mut segments);
        }
    }
    flush_cjk(&mut cjk_buf, &mut segments);
    flush_word(&mut word_buf, &mut segments);
    segments
}

fn push_escaped_ts_lexeme(out: &mut String, lexeme: &str) {
    out.push('\'');
    for c in lexeme.chars() {
        match c {
            '\'' => out.push_str("''"),
            '\\' => out.push_str("\\\\"),
            '\0' => {}
            _ => out.push(c),
        }
    }
    out.push('\'');
}

fn add_posting(
    postings: &mut BTreeMap<String, Vec<(u16, char)>>,
    lexeme: String,
    pos: u16,
    weight: char,
) {
    let list = postings.entry(lexeme).or_default();
    if list.len() >= MAX_POSITIONS_PER_LEXEME {
        return;
    }
    if list.last().is_some_and(|&(p, w)| p == pos && w == weight) {
        return;
    }
    list.push((pos, weight));
}

fn index_field_into_postings(
    text: &str,
    start_pos: u32,
    weight: char,
    postings: &mut BTreeMap<String, Vec<(u16, char)>>,
) -> u32 {
    let mut cursor = start_pos;
    for segment in tokenize_segments(text) {
        match segment {
            Segment::Word(word) => {
                let pos = cursor.min(u32::from(MAX_TSVECTOR_POS)) as u16;
                add_posting(postings, word, pos, weight);
                cursor = cursor.saturating_add(1);
            }
            Segment::Cjk(chars) => {
                for i in 0..chars.len() {
                    let pos = cursor.min(u32::from(MAX_TSVECTOR_POS)) as u16;
                    add_posting(postings, chars[i].to_string(), pos, weight);
                    if i + 1 < chars.len() {
                        let mut bigram =
                            String::with_capacity(chars[i].len_utf8() + chars[i + 1].len_utf8());
                        bigram.push(chars[i]);
                        bigram.push(chars[i + 1]);
                        add_posting(postings, bigram, pos, weight);
                    }
                    cursor = cursor.saturating_add(1);
                }
            }
        }
    }
    cursor
}

/// Build the serialized Postgres `tsvector` literal for `search_ngram_tsv`:
/// `title` at weight `A`, `body` at weight `B` (separated by a 1-position gap
/// so phrase queries never bridge across the title/body boundary).
///
/// Every CJK run emits unigrams and overlapping bigrams at the same character
/// position (`c_i` and `c_i c_{i+1}` at `p + i`), while non-CJK words occupy
/// one position each as lowercased simple tokens.
fn build_ngram_tsvector(title: &str, body: &str) -> String {
    let mut postings: BTreeMap<String, Vec<(u16, char)>> = BTreeMap::new();
    let after_title = index_field_into_postings(title, 1, 'A', &mut postings);
    let body_start = if after_title > 1 {
        after_title.saturating_add(1)
    } else {
        1
    };
    let _ = index_field_into_postings(body, body_start, 'B', &mut postings);

    let mut out = String::new();
    for (lexeme, positions) in postings {
        let before_len = out.len();
        if !out.is_empty() {
            out.push(' ');
        }
        push_escaped_ts_lexeme(&mut out, &lexeme);
        out.push(':');
        for (idx, (pos, weight)) in positions.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            let _ = write!(out, "{pos}{weight}");
        }
        if out.len() > MAX_TSVECTOR_BYTES {
            out.truncate(before_len);
            break;
        }
    }
    out
}

/// Emit an adjacency `tsquery` expression for an ordered slice of segments.
///
/// A non-CJK word or 1-char CJK run occupies 1 position; an L-char CJK run
/// (`L >= 2`) emits `L - 1` consecutive bigrams spanning `L` positions, so the
/// distance from its last bigram to a following segment is `<2>`.
fn build_ngram_phrase_expr(segments: &[Segment]) -> Option<String> {
    let mut out = String::new();
    let mut cursor: u32 = 0;
    let mut last_emitted_pos: Option<u32> = None;

    let mut emit = |lexeme: &str, pos: u32| {
        if let Some(prev) = last_emitted_pos {
            let dist = pos.saturating_sub(prev);
            if dist <= 1 {
                out.push_str(" <-> ");
            } else {
                let _ = write!(out, " <{dist}> ");
            }
        }
        push_escaped_ts_lexeme(&mut out, lexeme);
        last_emitted_pos = Some(pos);
    };

    for segment in segments {
        match segment {
            Segment::Word(word) => {
                emit(word, cursor);
                cursor = cursor.saturating_add(1);
            }
            Segment::Cjk(chars) => {
                if chars.len() == 1 {
                    let mut buf = [0u8; 4];
                    emit(chars[0].encode_utf8(&mut buf), cursor);
                    cursor = cursor.saturating_add(1);
                } else {
                    let mut bigram = String::with_capacity(8);
                    for i in 0..chars.len() - 1 {
                        bigram.clear();
                        bigram.push(chars[i]);
                        bigram.push(chars[i + 1]);
                        emit(&bigram, cursor.saturating_add(i as u32));
                    }
                    cursor = cursor.saturating_add(chars.len() as u32);
                }
            }
        }
    }

    (!out.is_empty()).then_some(out)
}

/// Build a Postgres `tsquery` expression targeting `search_ngram_tsv` for
/// `Plain`, `Phrase`, and `AnyTerm` modes.
fn build_ngram_tsquery(query: &str, mode: &TextQueryMode) -> Option<String> {
    match mode {
        TextQueryMode::Phrase => {
            let segments = tokenize_segments(query);
            build_ngram_phrase_expr(&segments)
        }
        TextQueryMode::Plain | TextQueryMode::AnyTerm => {
            let joiner = if *mode == TextQueryMode::AnyTerm {
                " | "
            } else {
                " & "
            };
            let clauses: Vec<String> = query
                .split_whitespace()
                .filter_map(|token| {
                    let segments = tokenize_segments(token);
                    build_ngram_phrase_expr(&segments).map(|expr| format!("({expr})"))
                })
                .collect();
            (!clauses.is_empty()).then(|| clauses.join(joiner))
        }
    }
}

/// Extract a bounded plain-text snippet around the first query match in `body`
/// for the multilingual/CJK search path, avoiding `ts_headline`'s inability to
/// split unspaced CJK runs.
fn extract_multilingual_snippet(body: &str, query: &str, snippet_chars: usize) -> Option<String> {
    if snippet_chars == 0 || body.is_empty() {
        return None;
    }
    let body_chars: Vec<char> = body.chars().collect();
    let window = snippet_chars.max(8);
    if body_chars.len() <= window {
        return Some(body.to_owned());
    }

    let mut needles: Vec<Vec<char>> = tokenize_segments(query)
        .into_iter()
        .map(|seg| match seg {
            Segment::Cjk(chars) => chars,
            Segment::Word(word) => word.chars().collect(),
        })
        .filter(|n| !n.is_empty())
        .collect();
    needles.sort_by_key(|n| std::cmp::Reverse(n.len()));

    let match_pos = needles
        .iter()
        .filter_map(|needle| {
            let nlen = needle.len();
            if nlen > body_chars.len() {
                return None;
            }
            (0..=body_chars.len() - nlen).find(|&start| {
                body_chars[start..start + nlen]
                    .iter()
                    .zip(needle.iter())
                    .all(|(bc, nc)| bc.to_lowercase().eq(nc.to_lowercase()))
            })
        })
        .min()
        .unwrap_or(0);

    let start = match_pos.saturating_sub(window / 3);
    let end = (start + window).min(body_chars.len());
    let start = end.saturating_sub(window);

    let mut snippet = String::new();
    if start > 0 {
        snippet.push_str("...");
    }
    snippet.extend(&body_chars[start..end]);
    if end < body_chars.len() {
        snippet.push_str("...");
    }
    Some(snippet)
}

fn dt_to_micros(dt: &DateTime<Utc>) -> i64 {
    dt.timestamp_micros()
}

fn micros_to_dt(micros: i64) -> DateTime<Utc> {
    Utc.timestamp_micros(micros)
        .single()
        .unwrap_or_else(Utc::now)
}

fn tags_to_json(tags: &[String]) -> String {
    serde_json::to_string(tags).unwrap_or_else(|_| "[]".to_owned())
}

fn read_count(rows: &[Row], operation: &'static str) -> StorageResult<u64> {
    let count: i64 = match rows.first() {
        Some(row) => row.try_get(0).map_err(failed(operation))?,
        None => 0,
    };
    u64::try_from(count).map_err(|error| undecodable(operation, "count", error))
}

/// Robertson-Walker BM25 IDF: `ln(((N - df + 0.5) / (df + 0.5)) + 1)`.
fn bm25_idf(df: u64, document_count: u64) -> f64 {
    let n = document_count as f64;
    let f = df as f64;
    ((n - f + 0.5) / (f + 0.5) + 1.0).ln()
}

fn classify_batch_pg_error(
    error: &tokio_postgres::Error,
) -> (BatchWriteErrorClass, BatchWriteRetryability) {
    let Some(code) = error.code() else {
        return (
            BatchWriteErrorClass::Driver,
            BatchWriteRetryability::Unknown,
        );
    };
    if *code == SqlState::UNIQUE_VIOLATION {
        return (
            BatchWriteErrorClass::Conflict,
            BatchWriteRetryability::Permanent,
        );
    }
    if *code == SqlState::T_R_SERIALIZATION_FAILURE || *code == SqlState::T_R_DEADLOCK_DETECTED {
        return (
            BatchWriteErrorClass::Serialization,
            BatchWriteRetryability::Transient,
        );
    }
    if *code == SqlState::LOCK_NOT_AVAILABLE {
        return (
            BatchWriteErrorClass::Busy,
            BatchWriteRetryability::Transient,
        );
    }
    if *code == SqlState::QUERY_CANCELED {
        return (
            BatchWriteErrorClass::Cancelled,
            BatchWriteRetryability::Transient,
        );
    }
    match code.code().get(..2) {
        Some("22") => (
            BatchWriteErrorClass::InvalidInput,
            BatchWriteRetryability::Permanent,
        ),
        Some("23") => (
            BatchWriteErrorClass::Constraint,
            BatchWriteRetryability::Permanent,
        ),
        _ => (
            BatchWriteErrorClass::Driver,
            BatchWriteRetryability::Unknown,
        ),
    }
}

/// Owned filter parameter vectors ready to bind as `TEXT[]`.
struct FilterParams {
    ids: Option<Vec<String>>,
    kinds: Option<Vec<String>>,
    record_kinds: Option<Vec<String>>,
    namespaces: Option<Vec<String>>,
}

impl FilterParams {
    fn from_filter(filter: &TextFilter) -> Self {
        Self {
            ids: (!filter.ids.is_empty()).then(|| filter.ids.iter().map(Uuid::to_string).collect()),
            kinds: (!filter.kinds.is_empty())
                .then(|| filter.kinds.iter().map(|k| k.name().to_owned()).collect()),
            record_kinds: (!filter.record_kinds.is_empty()).then(|| filter.record_kinds.clone()),
            namespaces: (!filter.namespaces.is_empty()).then(|| filter.namespaces.clone()),
        }
    }

    fn append_sql<'a>(
        &'a self,
        alias: &str,
        start_idx: usize,
        out_params: &mut Vec<(&'a (dyn ToSql + Sync), Type)>,
    ) -> String {
        let mut conditions = Vec::new();
        let mut idx = start_idx;
        if let Some(ref ids) = self.ids {
            conditions.push(format!("{alias}subject_id = ANY(${idx})"));
            out_params.push((ids, Type::TEXT_ARRAY));
            idx += 1;
        }
        if let Some(ref kinds) = self.kinds {
            conditions.push(format!("{alias}kind = ANY(${idx})"));
            out_params.push((kinds, Type::TEXT_ARRAY));
            idx += 1;
        }
        if let Some(ref record_kinds) = self.record_kinds {
            conditions.push(format!("{alias}record_kind = ANY(${idx})"));
            out_params.push((record_kinds, Type::TEXT_ARRAY));
            idx += 1;
        }
        if let Some(ref namespaces) = self.namespaces {
            conditions.push(format!("{alias}namespace = ANY(${idx})"));
            out_params.push((namespaces, Type::TEXT_ARRAY));
        }
        if conditions.is_empty() {
            String::new()
        } else {
            format!(" AND {}", conditions.join(" AND "))
        }
    }
}

/// Target column and snippet strategy selected for one search request.
enum SearchTarget {
    /// Pure ASCII queries use `search_tsv` (`english` stemming/stop words) and
    /// Postgres `ts_headline`.
    English,
    /// CJK, mixed CJK+Latin, and non-English queries use `search_ngram_tsv`
    /// and character-bounded snippet extraction.
    Multilingual { query: String },
}

impl SearchTarget {
    fn tsv_column(&self) -> &'static str {
        match self {
            Self::English => "search_tsv",
            Self::Multilingual { .. } => "search_ngram_tsv",
        }
    }

    fn snippet_select_sql(&self, snippet_chars: usize) -> String {
        if snippet_chars == 0 {
            return "NULL::text AS snippet".to_owned();
        }
        match self {
            Self::English => snippet_sql(snippet_chars),
            Self::Multilingual { .. } => {
                "CASE WHEN d.body = '' THEN NULL ELSE d.body END AS snippet".to_owned()
            }
        }
    }

    fn finalize_snippet(&self, raw: Option<String>, snippet_chars: usize) -> Option<String> {
        let text = raw.filter(|s| !s.is_empty())?;
        match self {
            Self::English => Some(text),
            Self::Multilingual { query } => {
                extract_multilingual_snippet(&text, query, snippet_chars)
            }
        }
    }
}

/// Prepared query payload bound as `$1`, the CTE that turns it into `q.tsq`,
/// and the target `tsvector` column.
enum QueryBinding {
    Text(String),
    Tokens(Vec<String>),
}

impl QueryBinding {
    fn for_request(query: &str, mode: &TextQueryMode) -> Option<(Self, String, SearchTarget)> {
        let sanitized = sanitize_query_input(query);
        if sanitized.trim().is_empty() {
            return None;
        }
        if needs_multilingual_path(&sanitized) {
            let tsq = build_ngram_tsquery(&sanitized, mode)?;
            return Some((
                Self::Text(tsq),
                "SELECT $1::tsquery AS tsq".to_owned(),
                SearchTarget::Multilingual { query: sanitized },
            ));
        }
        match mode {
            TextQueryMode::Plain => Some((
                Self::Text(sanitized),
                format!("SELECT plainto_tsquery('{TS_CONFIG}', $1) AS tsq"),
                SearchTarget::English,
            )),
            TextQueryMode::Phrase => Some((
                Self::Text(sanitized),
                format!("SELECT phraseto_tsquery('{TS_CONFIG}', $1) AS tsq"),
                SearchTarget::English,
            )),
            TextQueryMode::AnyTerm => {
                let tokens: Vec<String> = sanitized
                    .split_whitespace()
                    .map(ToOwned::to_owned)
                    .collect();
                if tokens.is_empty() {
                    return None;
                }
                let cte = format!(
                    "SELECT (\
                     SELECT string_agg('(' || part::text || ')', ' | ')::tsquery \
                     FROM (SELECT plainto_tsquery('{TS_CONFIG}', tok) AS part \
                           FROM unnest($1::text[]) AS tok) t \
                     WHERE numnode(part) > 0\
                     ) AS tsq"
                );
                Some((Self::Tokens(tokens), cte, SearchTarget::English))
            }
        }
    }

    fn as_param(&self) -> (&(dyn ToSql + Sync), Type) {
        match self {
            Self::Text(text) => (text, Type::TEXT),
            Self::Tokens(tokens) => (tokens, Type::TEXT_ARRAY),
        }
    }
}

/// SQL expression producing a plain-text body snippet or `NULL` when snippets
/// are disabled (`snippet_chars == 0`).
fn snippet_sql(snippet_chars: usize) -> String {
    if snippet_chars == 0 {
        return "NULL::text AS snippet".to_owned();
    }
    let max_words = snippet_chars.clamp(2, 64);
    let min_words = (max_words / 2).max(1);
    format!(
        "CASE WHEN d.body = '' THEN NULL \
         ELSE ts_headline('{TS_CONFIG}', d.body, q.tsq, \
         'StartSel=\"\", StopSel=\"\", FragmentDelimiter=..., MaxFragments=0, \
          MinWords={min_words}, MaxWords={max_words}') END AS snippet"
    )
}

struct RawRankedHit {
    subject_id: Uuid,
    raw_rank: f64,
    title: Option<String>,
    snippet: Option<String>,
}

/// Normalize cover-density scores (higher is better) into `[0.05, 1.0]`,
/// matching the SQLite text store's score distribution and 1-based ranking.
fn normalize_ranked_hits(hits: Vec<RawRankedHit>) -> Vec<TextSearchHit> {
    let min_rank = hits
        .iter()
        .map(|h| h.raw_rank)
        .fold(f64::INFINITY, f64::min);
    let max_rank = hits
        .iter()
        .map(|h| h.raw_rank)
        .fold(f64::NEG_INFINITY, f64::max);
    let range = max_rank - min_rank;

    hits.into_iter()
        .enumerate()
        .map(|(idx, hit)| {
            let score = if range.abs() < 1e-12 {
                1.0
            } else {
                let t = (hit.raw_rank - min_rank) / range;
                0.05 + 0.95 * t
            };
            TextSearchHit {
                subject_id: hit.subject_id,
                score: DeterministicScore::from_f64(score),
                rank: idx as u32 + 1,
                title: hit.title,
                snippet: hit.snippet,
            }
        })
        .collect()
}

fn read_document(row: &Row, operation: &'static str) -> StorageResult<TextDocument> {
    let get = failed(operation);
    let id_str: String = row.try_get(0).map_err(&get)?;
    let kind_str: String = row.try_get(1).map_err(&get)?;
    let record_kind: Option<String> = row.try_get(2).map_err(&get)?;
    let namespace: String = row.try_get(3).map_err(&get)?;
    let title: String = row.try_get(4).map_err(&get)?;
    let body: String = row.try_get(5).map_err(&get)?;
    let tags_json: String = row.try_get(6).map_err(&get)?;
    let metadata_json: Option<String> = row.try_get(7).map_err(&get)?;
    let updated_at_micros: i64 = row.try_get(8).map_err(&get)?;

    let subject_id = parse_uuid(operation, "subject_id", &id_str)?;
    let kind = kind_str
        .parse::<SubstrateKind>()
        .map_err(|error| undecodable(operation, "kind", error))?;
    let tags: Vec<String> =
        serde_json::from_str(&tags_json).map_err(|error| undecodable(operation, "tags", error))?;
    let metadata = metadata_json
        .map(|text| {
            serde_json::from_str(&text).map_err(|error| undecodable(operation, "metadata", error))
        })
        .transpose()?;

    Ok(TextDocument {
        subject_id,
        kind,
        record_kind,
        namespace,
        title: (!title.is_empty()).then_some(title),
        body,
        tags,
        metadata,
        updated_at: micros_to_dt(updated_at_micros),
    })
}

fn read_ranked_rows(
    rows: &[Row],
    operation: &'static str,
    target: &SearchTarget,
    snippet_chars: usize,
) -> StorageResult<Vec<TextSearchHit>> {
    let get = failed(operation);
    let mut raw = Vec::with_capacity(rows.len());
    for row in rows {
        let id_str: String = row.try_get(0).map_err(&get)?;
        let raw_rank: f64 = row.try_get(1).map_err(&get)?;
        let title: String = row.try_get(2).map_err(&get)?;
        let snippet: Option<String> = row.try_get(3).map_err(&get)?;
        raw.push(RawRankedHit {
            subject_id: parse_uuid(operation, "subject_id", &id_str)?,
            raw_rank,
            title: (!title.is_empty()).then_some(title),
            snippet: target.finalize_snippet(snippet, snippet_chars),
        });
    }
    Ok(normalize_ranked_hits(raw))
}

fn upsert_sql(table: &str) -> String {
    format!(
        "INSERT INTO {table} \
         (namespace, subject_id, kind, record_kind, title, body, tags, metadata, updated_at, \
          search_tsv, search_ngram_tsv) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, \
                 setweight(to_tsvector('{TS_CONFIG}', $10), 'A') || \
                 setweight(to_tsvector('{TS_CONFIG}', $11), 'B'), \
                 $12::tsvector) \
         ON CONFLICT (namespace, subject_id) DO UPDATE SET \
             kind             = EXCLUDED.kind, \
             record_kind      = EXCLUDED.record_kind, \
             title            = EXCLUDED.title, \
             body             = EXCLUDED.body, \
             tags             = EXCLUDED.tags, \
             metadata         = EXCLUDED.metadata, \
             updated_at       = EXCLUDED.updated_at, \
             search_tsv       = EXCLUDED.search_tsv, \
             search_ngram_tsv = EXCLUDED.search_ngram_tsv"
    )
}

impl PostgresStores {
    async fn search_ranked(&self, request: TextSearchRequest) -> StorageResult<Vec<TextSearchHit>> {
        const OP: &str = "search";
        if request.top_k == 0 {
            return Ok(Vec::new());
        }
        let Some((query_binding, query_cte, target)) =
            QueryBinding::for_request(&request.query, &request.mode)
        else {
            return Ok(Vec::new());
        };
        let table = self.table(TABLE);
        let tsv_col = target.tsv_column();
        let snippet_expr = target.snippet_select_sql(request.snippet_chars);
        let limit = i64::from(request.top_k);
        let filter_params = request.filter.as_ref().map(FilterParams::from_filter);

        let mut params: Vec<(&(dyn ToSql + Sync), Type)> =
            vec![query_binding.as_param(), (&limit, Type::INT8)];
        let filter_clause = filter_params
            .as_ref()
            .map(|fp| fp.append_sql("d.", 3, &mut params))
            .unwrap_or_default();

        let sql = format!(
            "WITH q AS ({query_cte}) \
             SELECT d.subject_id, \
                    ts_rank_cd(d.{tsv_col}, q.tsq, 1)::double precision AS raw_rank, \
                    d.title, \
                    {snippet_expr} \
             FROM {table} d, q \
             WHERE q.tsq IS NOT NULL \
               AND numnode(q.tsq) > 0 \
               AND d.{tsv_col} @@ q.tsq{filter_clause} \
             ORDER BY raw_rank DESC, d.subject_id ASC \
             LIMIT $2"
        );

        let mut store = self.store().await;
        let transaction = store.read_transaction().await?;
        let rows = transaction
            .query_typed(&sql, &params)
            .await
            .map_err(failed(OP))?;
        let hits = read_ranked_rows(&rows, OP, &target, request.snippet_chars)?;
        transaction.commit().await.map_err(failed(OP))?;
        Ok(hits)
    }

    async fn search_unranked(
        &self,
        request: TextSearchRequest,
    ) -> StorageResult<Vec<TextSearchHit>> {
        const OP: &str = "search_unranked";
        if request.top_k == 0 {
            return Ok(Vec::new());
        }
        let Some((query_binding, query_cte, target)) =
            QueryBinding::for_request(&request.query, &request.mode)
        else {
            return Ok(Vec::new());
        };
        let table = self.table(TABLE);
        let tsv_col = target.tsv_column();
        let limit = i64::from(request.top_k);
        let filter_params = request.filter.as_ref().map(FilterParams::from_filter);

        let mut params: Vec<(&(dyn ToSql + Sync), Type)> =
            vec![query_binding.as_param(), (&limit, Type::INT8)];
        let filter_clause = filter_params
            .as_ref()
            .map(|fp| fp.append_sql("d.", 3, &mut params))
            .unwrap_or_default();

        let sql = format!(
            "WITH q AS ({query_cte}) \
             SELECT d.subject_id, d.title \
             FROM {table} d, q \
             WHERE q.tsq IS NOT NULL \
               AND numnode(q.tsq) > 0 \
               AND d.{tsv_col} @@ q.tsq{filter_clause} \
             LIMIT $2"
        );

        let mut store = self.store().await;
        let transaction = store.read_transaction().await?;
        let rows = transaction
            .query_typed(&sql, &params)
            .await
            .map_err(failed(OP))?;
        let get = failed(OP);
        let mut hits = Vec::with_capacity(rows.len());
        for (idx, row) in rows.iter().enumerate() {
            let id_str: String = row.try_get(0).map_err(&get)?;
            let title: String = row.try_get(1).map_err(&get)?;
            hits.push(TextSearchHit {
                subject_id: parse_uuid(OP, "subject_id", &id_str)?,
                score: DeterministicScore::from_f64(1.0),
                rank: idx as u32 + 1,
                title: (!title.is_empty()).then_some(title),
                snippet: None,
            });
        }
        transaction.commit().await.map_err(failed(OP))?;
        Ok(hits)
    }

    async fn search_rank_within_cap(
        &self,
        request: TextSearchRequest,
        gather_limit: u32,
    ) -> StorageResult<Vec<TextSearchHit>> {
        const OP: &str = "search_rank_within_cap";
        if request.top_k == 0 {
            return Ok(Vec::new());
        }
        let Some((query_binding, query_cte, target)) =
            QueryBinding::for_request(&request.query, &request.mode)
        else {
            return Ok(Vec::new());
        };
        let table = self.table(TABLE);
        let tsv_col = target.tsv_column();
        let snippet_expr = target.snippet_select_sql(request.snippet_chars);
        let gather = i64::from(gather_limit.max(request.top_k));
        let top_k = i64::from(request.top_k);
        let filter_params = request.filter.as_ref().map(FilterParams::from_filter);

        let mut params: Vec<(&(dyn ToSql + Sync), Type)> = vec![
            query_binding.as_param(),
            (&gather, Type::INT8),
            (&top_k, Type::INT8),
        ];
        let filter_clause = filter_params
            .as_ref()
            .map(|fp| fp.append_sql("d.", 4, &mut params))
            .unwrap_or_default();

        let sql = format!(
            "WITH q AS ({query_cte}), \
             gathered AS MATERIALIZED (\
                 SELECT d.subject_id, \
                        ts_rank_cd(d.{tsv_col}, q.tsq, 1)::double precision AS raw_rank, \
                        d.title, \
                        {snippet_expr} \
                 FROM {table} d, q \
                 WHERE q.tsq IS NOT NULL \
                   AND numnode(q.tsq) > 0 \
                   AND d.{tsv_col} @@ q.tsq{filter_clause} \
                 LIMIT $2\
             ) \
             SELECT subject_id, raw_rank, title, snippet \
             FROM gathered \
             ORDER BY raw_rank DESC, subject_id ASC \
             LIMIT $3"
        );

        let mut store = self.store().await;
        let transaction = store.read_transaction().await?;
        let rows = transaction
            .query_typed(&sql, &params)
            .await
            .map_err(failed(OP))?;
        let hits = read_ranked_rows(&rows, OP, &target, request.snippet_chars)?;
        transaction.commit().await.map_err(failed(OP))?;
        Ok(hits)
    }
}

#[async_trait]
impl TextSearch for PostgresStores {
    async fn upsert_document(&self, document: TextDocument) -> StorageResult<()> {
        const OP: &str = "upsert_document";
        let sql = upsert_sql(&self.table(TABLE));
        let id = document.subject_id.to_string();
        let kind = document.kind.name().to_owned();
        let title = fold_index_text(document.title.as_deref().unwrap_or_default()).into_owned();
        let body = fold_index_text(&document.body).into_owned();
        let title_en = split_cjk_latin_boundaries(&title);
        let body_en = split_cjk_latin_boundaries(&body);
        let ngram_tsv = build_ngram_tsvector(&title, &body);
        let tags = tags_to_json(&document.tags);
        let metadata = document.metadata.as_ref().map(|v| v.to_string());
        let updated_at = dt_to_micros(&document.updated_at);

        let mut store = self.store().await;
        let transaction = store.write_transaction(OP).await?;
        transaction
            .query_typed(
                &sql,
                &[
                    (&document.namespace, Type::TEXT),
                    (&id, Type::TEXT),
                    (&kind, Type::TEXT),
                    (&document.record_kind, Type::TEXT),
                    (&title, Type::TEXT),
                    (&body, Type::TEXT),
                    (&tags, Type::TEXT),
                    (&metadata, Type::TEXT),
                    (&updated_at, Type::INT8),
                    (&title_en.as_ref(), Type::TEXT),
                    (&body_en.as_ref(), Type::TEXT),
                    (&ngram_tsv, Type::TEXT),
                ],
            )
            .await
            .map_err(failed(OP))?;
        transaction.commit().await.map_err(failed(OP))?;
        Ok(())
    }

    async fn upsert_documents(
        &self,
        documents: Vec<TextDocument>,
    ) -> StorageResult<BatchWriteSummary> {
        const OP: &str = "upsert_documents";
        let attempted = documents.len() as u64;
        let sql = upsert_sql(&self.table(TABLE));

        let mut store = self.store().await;
        let mut transaction = store.write_transaction(OP).await?;
        let mut summary = BatchWriteSummary {
            attempted,
            ..BatchWriteSummary::default()
        };

        for (index, doc) in documents.into_iter().enumerate() {
            let id = doc.subject_id.to_string();
            let kind = doc.kind.name().to_owned();
            let title = fold_index_text(doc.title.as_deref().unwrap_or_default()).into_owned();
            let body = fold_index_text(&doc.body).into_owned();
            let title_en = split_cjk_latin_boundaries(&title);
            let body_en = split_cjk_latin_boundaries(&body);
            let ngram_tsv = build_ngram_tsvector(&title, &body);
            let tags = tags_to_json(&doc.tags);
            let metadata = doc.metadata.as_ref().map(|v| v.to_string());
            let updated_at = dt_to_micros(&doc.updated_at);

            let sp = transaction
                .savepoint("text_upsert_doc")
                .await
                .map_err(failed(OP))?;
            let outcome = sp
                .query_typed(
                    &sql,
                    &[
                        (&doc.namespace, Type::TEXT),
                        (&id, Type::TEXT),
                        (&kind, Type::TEXT),
                        (&doc.record_kind, Type::TEXT),
                        (&title, Type::TEXT),
                        (&body, Type::TEXT),
                        (&tags, Type::TEXT),
                        (&metadata, Type::TEXT),
                        (&updated_at, Type::INT8),
                        (&title_en.as_ref(), Type::TEXT),
                        (&body_en.as_ref(), Type::TEXT),
                        (&ngram_tsv, Type::TEXT),
                    ],
                )
                .await;
            match outcome {
                Ok(_) => {
                    sp.commit().await.map_err(failed(OP))?;
                    summary.affected = summary.affected.saturating_add(1);
                }
                Err(error) => {
                    let (class, retryability) = classify_batch_pg_error(&error);
                    let message = error.to_string();
                    sp.rollback().await.map_err(failed(OP))?;
                    summary.record_failure(index, Some(id), class, retryability, message);
                }
            }
        }

        transaction.commit().await.map_err(failed(OP))?;
        Ok(summary)
    }

    async fn delete_document(&self, namespace: &str, subject_id: Uuid) -> StorageResult<bool> {
        const OP: &str = "delete_document";
        let sql = format!(
            "DELETE FROM {} WHERE namespace = $1 AND subject_id = $2 RETURNING 1",
            self.table(TABLE)
        );
        let id = subject_id.to_string();
        let mut store = self.store().await;
        let transaction = store.write_transaction(OP).await?;
        let rows = transaction
            .query_typed(&sql, &[(&namespace, Type::TEXT), (&id, Type::TEXT)])
            .await
            .map_err(failed(OP))?;
        let deleted = !rows.is_empty();
        transaction.commit().await.map_err(failed(OP))?;
        Ok(deleted)
    }

    async fn get_document(
        &self,
        namespace: &str,
        subject_id: Uuid,
    ) -> StorageResult<Option<TextDocument>> {
        const OP: &str = "get_document";
        let sql = format!(
            "SELECT subject_id, kind, record_kind, namespace, title, body, tags, \
                    metadata, updated_at \
             FROM {} WHERE namespace = $1 AND subject_id = $2",
            self.table(TABLE)
        );
        let id = subject_id.to_string();
        let mut store = self.store().await;
        let transaction = store.read_transaction().await?;
        let rows = transaction
            .query_typed(&sql, &[(&namespace, Type::TEXT), (&id, Type::TEXT)])
            .await
            .map_err(failed(OP))?;
        let doc = rows.first().map(|row| read_document(row, OP)).transpose()?;
        transaction.commit().await.map_err(failed(OP))?;
        Ok(doc)
    }

    async fn search(&self, request: TextSearchRequest) -> StorageResult<Vec<TextSearchHit>> {
        self.search_report(
            request,
            TextSearchOptions::default(),
            DEFAULT_SHORT_TERM_SCAN_ROWS,
        )
        .await
        .map(|report| report.hits)
    }

    async fn count(&self, filter: TextFilter) -> StorageResult<u64> {
        const OP: &str = "count";
        let table = self.table(TABLE);
        let filter_params = FilterParams::from_filter(&filter);
        let mut params: Vec<(&(dyn ToSql + Sync), Type)> = Vec::new();
        let clause = filter_params.append_sql("", 1, &mut params);
        let sql = if clause.is_empty() {
            format!("SELECT COUNT(*) FROM {table}")
        } else {
            let where_part = clause.trim_start_matches(" AND ");
            format!("SELECT COUNT(*) FROM {table} WHERE {where_part}")
        };

        let mut store = self.store().await;
        let transaction = store.read_transaction().await?;
        let rows = transaction
            .query_typed(&sql, &params)
            .await
            .map_err(failed(OP))?;
        let count = read_count(&rows, OP)?;
        transaction.commit().await.map_err(failed(OP))?;
        Ok(count)
    }

    async fn stats(&self) -> StorageResult<TextIndexStats> {
        const OP: &str = "stats";
        let sql = format!("SELECT COUNT(*) FROM {}", self.table(TABLE));
        let mut store = self.store().await;
        let transaction = store.read_transaction().await?;
        let rows = transaction
            .query_typed(&sql, &[])
            .await
            .map_err(failed(OP))?;
        let document_count = read_count(&rows, OP)?;
        transaction.commit().await.map_err(failed(OP))?;
        Ok(TextIndexStats {
            document_count,
            needs_rebuild: false,
            last_rebuild_at: None,
        })
    }

    async fn rebuild(&self, scope: IndexRebuildScope) -> StorageResult<TextIndexStats> {
        const OP: &str = "rebuild";
        let table = self.table(TABLE);
        let indexes = [
            self.table("idx_text_documents_search_tsv"),
            self.table("idx_text_documents_search_ngram_tsv"),
            self.table("idx_text_documents_title_trgm"),
            self.table("idx_text_documents_body_trgm"),
        ];

        let mut store = self.store().await;
        let transaction = store.write_transaction(OP).await?;
        if let IndexRebuildScope::Entities(ids) = scope {
            if !ids.is_empty() {
                let id_strings: Vec<String> = ids.into_iter().map(|id| id.to_string()).collect();
                let touch_sql = format!(
                    "UPDATE {table} SET updated_at = updated_at WHERE subject_id = ANY($1)"
                );
                transaction
                    .query_typed(&touch_sql, &[(&id_strings, Type::TEXT_ARRAY)])
                    .await
                    .map_err(failed(OP))?;
            }
        }
        for index in &indexes {
            transaction
                .query_typed(
                    "SELECT pg_catalog.gin_clean_pending_list($1::regclass)",
                    &[(index, Type::TEXT)],
                )
                .await
                .map_err(failed(OP))?;
        }
        let count_sql = format!("SELECT COUNT(*) FROM {table}");
        let rows = transaction
            .query_typed(&count_sql, &[])
            .await
            .map_err(failed(OP))?;
        let document_count = read_count(&rows, OP)?;
        transaction.commit().await.map_err(failed(OP))?;
        Ok(TextIndexStats {
            document_count,
            needs_rebuild: false,
            last_rebuild_at: Some(Utc::now()),
        })
    }

    async fn search_with_options(
        &self,
        request: TextSearchRequest,
        options: TextSearchOptions,
    ) -> StorageResult<Vec<TextSearchHit>> {
        self.search_report(request, options, DEFAULT_SHORT_TERM_SCAN_ROWS)
            .await
            .map(|report| report.hits)
    }

    async fn search_report(
        &self,
        request: TextSearchRequest,
        options: TextSearchOptions,
        _short_term_scan_rows: u32,
    ) -> StorageResult<TextSearchReport> {
        let hits = match options.gather_mode {
            TextGatherMode::Ranked => self.search_ranked(request).await?,
            TextGatherMode::Unranked => self.search_unranked(request).await?,
            TextGatherMode::RankWithinCap => {
                let gather_limit = options
                    .gather_limit
                    .unwrap_or(request.top_k)
                    .max(request.top_k);
                self.search_rank_within_cap(request, gather_limit).await?
            }
        };
        // Postgres `tsvector` indexes short tokens directly without a trigram
        // three-character floor, so no post-index short-term scan runs.
        Ok(TextSearchReport {
            hits,
            short_term_scan: None,
        })
    }

    async fn term_stats(&self, request: TextTermStatsRequest) -> StorageResult<Vec<TextTermStats>> {
        const OP: &str = "term_stats";
        if request.terms.is_empty() {
            return Ok(Vec::new());
        }
        let table = self.table(TABLE);
        let filter_params = request.filter.as_ref().map(FilterParams::from_filter);

        let mut store = self.store().await;
        let transaction = store.read_transaction().await?;

        let mut count_params: Vec<(&(dyn ToSql + Sync), Type)> = Vec::new();
        let count_clause = filter_params
            .as_ref()
            .map(|fp| fp.append_sql("", 1, &mut count_params))
            .unwrap_or_default();
        let count_sql = if count_clause.is_empty() {
            format!("SELECT COUNT(*) FROM {table}")
        } else {
            let where_part = count_clause.trim_start_matches(" AND ");
            format!("SELECT COUNT(*) FROM {table} WHERE {where_part}")
        };
        let count_rows = transaction
            .query_typed(&count_sql, &count_params)
            .await
            .map_err(failed(OP))?;
        let document_count = read_count(&count_rows, OP)?;

        let mut results = Vec::with_capacity(request.terms.len());
        for term in &request.terms {
            let sanitized_input = sanitize_query_input(term);
            if sanitized_input.trim().is_empty() {
                results.push(TextTermStats {
                    term: term.clone(),
                    sanitized_term: String::new(),
                    document_frequency: 0,
                    document_count,
                    inverse_document_frequency: 0.0,
                });
                continue;
            }

            let (bound_query, query_cte, tsv_col) = if needs_multilingual_path(&sanitized_input) {
                let Some(tsq) = build_ngram_tsquery(&sanitized_input, &TextQueryMode::Plain) else {
                    results.push(TextTermStats {
                        term: term.clone(),
                        sanitized_term: String::new(),
                        document_frequency: 0,
                        document_count,
                        inverse_document_frequency: 0.0,
                    });
                    continue;
                };
                (
                    tsq,
                    "SELECT $1::tsquery AS tsq".to_owned(),
                    "search_ngram_tsv",
                )
            } else {
                (
                    sanitized_input,
                    format!("SELECT plainto_tsquery('{TS_CONFIG}', $1) AS tsq"),
                    "search_tsv",
                )
            };

            let mut term_params: Vec<(&(dyn ToSql + Sync), Type)> =
                vec![(&bound_query, Type::TEXT)];
            let term_filter_clause = filter_params
                .as_ref()
                .map(|fp| fp.append_sql("d.", 2, &mut term_params))
                .unwrap_or_default();
            let term_sql = format!(
                "WITH q AS ({query_cte}) \
                 SELECT q.tsq::text, \
                        numnode(q.tsq), \
                        CASE \
                            WHEN numnode(q.tsq) = 0 THEN 0::bigint \
                            ELSE (SELECT COUNT(*) FROM {table} d \
                                  WHERE d.{tsv_col} @@ q.tsq{term_filter_clause}) \
                        END \
                 FROM q"
            );
            let rows = transaction
                .query_typed(&term_sql, &term_params)
                .await
                .map_err(failed(OP))?;
            let get = failed(OP);
            let row = rows
                .first()
                .ok_or_else(|| undecodable(OP, "term_stats", "empty query result"))?;
            let sanitized_term: String = row.try_get(0).map_err(&get)?;
            let nodes: i32 = row.try_get(1).map_err(&get)?;
            let df_raw: i64 = row.try_get(2).map_err(&get)?;
            let df = u64::try_from(df_raw).map_err(|error| undecodable(OP, "df", error))?;

            let idf = if nodes == 0 {
                0.0
            } else {
                bm25_idf(df, document_count)
            };
            results.push(TextTermStats {
                term: term.clone(),
                sanitized_term: if nodes == 0 {
                    String::new()
                } else {
                    sanitized_term
                },
                document_frequency: df,
                document_count,
                inverse_document_frequency: idf,
            });
        }

        transaction.commit().await.map_err(failed(OP))?;
        Ok(results)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_ranked_hits_maps_range_into_legacy_bounds() {
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();
        let c = Uuid::new_v4();
        let hits = normalize_ranked_hits(vec![
            RawRankedHit {
                subject_id: a,
                raw_rank: 0.9,
                title: Some("A".to_owned()),
                snippet: None,
            },
            RawRankedHit {
                subject_id: b,
                raw_rank: 0.5,
                title: None,
                snippet: Some("mid".to_owned()),
            },
            RawRankedHit {
                subject_id: c,
                raw_rank: 0.1,
                title: None,
                snippet: None,
            },
        ]);
        assert_eq!(hits.len(), 3);
        assert_eq!(hits[0].rank, 1);
        assert_eq!(hits[1].rank, 2);
        assert_eq!(hits[2].rank, 3);
        assert_eq!(hits[0].score, DeterministicScore::from_f64(1.0));
        assert_eq!(hits[1].score, DeterministicScore::from_f64(0.525));
        assert_eq!(hits[2].score, DeterministicScore::from_f64(0.05));
    }

    #[test]
    fn normalize_ranked_hits_scores_single_and_tied_hits_at_one() {
        let single = normalize_ranked_hits(vec![RawRankedHit {
            subject_id: Uuid::new_v4(),
            raw_rank: 0.25,
            title: None,
            snippet: None,
        }]);
        assert!((single[0].score.to_f64() - 1.0).abs() < 1e-12);

        let tied = normalize_ranked_hits(vec![
            RawRankedHit {
                subject_id: Uuid::new_v4(),
                raw_rank: 0.4,
                title: None,
                snippet: None,
            },
            RawRankedHit {
                subject_id: Uuid::new_v4(),
                raw_rank: 0.4,
                title: None,
                snippet: None,
            },
        ]);
        assert!((tied[0].score.to_f64() - 1.0).abs() < 1e-12);
        assert!((tied[1].score.to_f64() - 1.0).abs() < 1e-12);
    }

    #[test]
    fn sanitize_query_input_folds_nfc_and_strips_nul() {
        assert_eq!(sanitize_query_input("cafe\u{301}"), "caf\u{E9}");
        assert_eq!(
            sanitize_query_input("\u{F963}\u{4EAC}\u{57CE}"),
            "\u{5317}\u{4EAC}\u{57CE}"
        );
        assert_eq!(sanitize_query_input("ab\0cd"), "abcd");
    }

    #[test]
    fn query_binding_short_circuits_blank_queries() {
        for mode in [
            TextQueryMode::Plain,
            TextQueryMode::Phrase,
            TextQueryMode::AnyTerm,
        ] {
            assert!(QueryBinding::for_request("   \t\n ", &mode).is_none());
            assert!(QueryBinding::for_request("\0", &mode).is_none());
        }
    }

    #[test]
    fn snippet_sql_omits_ts_headline_when_zero_and_clamps_bounds() {
        assert_eq!(snippet_sql(0), "NULL::text AS snippet");
        let small = snippet_sql(1);
        assert!(small.contains("MinWords=1, MaxWords=2"), "{small}");
        let large = snippet_sql(1000);
        assert!(large.contains("MinWords=32, MaxWords=64"), "{large}");
    }

    #[test]
    fn bm25_idf_ranks_rarer_terms_higher() {
        assert!(bm25_idf(2, 100) > bm25_idf(50, 100));
        assert!(bm25_idf(0, 10) > 0.0);
    }

    #[test]
    fn split_cjk_latin_boundaries_leaves_ascii_untouched_and_separates_mixed_runs() {
        let ascii = "khive-pack-memory 900 GB/s Postgres";
        assert!(matches!(
            split_cjk_latin_boundaries(ascii),
            Cow::Borrowed(_)
        ));
        assert_eq!(split_cjk_latin_boundaries(ascii), ascii);
        assert_eq!(
            split_cjk_latin_boundaries("東京とPostgresの連携"),
            "東京と Postgres の連携"
        );
        assert_eq!(
            split_cjk_latin_boundaries("KVキャッシュ量子化"),
            "KV キャッシュ量子化"
        );
        assert_eq!(
            split_cjk_latin_boundaries("한국어SQLite테스트"),
            "한국어 SQLite 테스트"
        );
        assert_eq!(
            split_cjk_latin_boundaries("khive-pack-memory設計"),
            "khive-pack-memory 設計"
        );
    }

    #[test]
    fn ngram_tsvector_and_tsquery_preserve_positions_across_cjk_and_mixed_boundaries() {
        let tsv = build_ngram_tsvector("東京", "中国北京城市规划");
        assert!(tsv.contains("'東':1A"), "{tsv}");
        assert!(tsv.contains("'東京':1A"), "{tsv}");
        assert!(tsv.contains("'京':2A"), "{tsv}");
        // Body starts at 4 (gap at 3) so phrases do not bridge title -> body.
        assert!(tsv.contains("'中':4B"), "{tsv}");
        assert!(tsv.contains("'北京':6B"), "{tsv}");

        assert_eq!(
            build_ngram_tsquery("北京", &TextQueryMode::Plain).as_deref(),
            Some("('北京')")
        );
        assert_eq!(
            build_ngram_tsquery("北京城", &TextQueryMode::Plain).as_deref(),
            Some("('北京' <-> '京城')")
        );
        assert_eq!(
            build_ngram_tsquery("東京とPostgres", &TextQueryMode::Phrase).as_deref(),
            Some("'東京' <-> '京と' <2> 'postgres'")
        );
        assert_eq!(
            build_ngram_tsquery("한국어 검색 엔진", &TextQueryMode::Phrase).as_deref(),
            Some("'한국' <-> '국어' <2> '검색' <2> '엔진'")
        );
        assert_eq!(
            build_ngram_tsquery("北京 東京", &TextQueryMode::AnyTerm).as_deref(),
            Some("('北京') | ('東京')")
        );
    }

    #[test]
    fn needs_multilingual_path_distinguishes_ascii_english_from_non_english() {
        assert!(!needs_multilingual_path("postgres connection pooler"));
        assert!(!needs_multilingual_path(
            "don\u{2019}t stop \u{2014} 900 GB/s"
        ));
        assert!(needs_multilingual_path("北京"));
        assert!(needs_multilingual_path("東京 Postgres"));
        assert!(needs_multilingual_path("한국어 검색"));
        assert!(needs_multilingual_path("bases de données"));
        assert!(needs_multilingual_path("поиск данных"));
        assert!(needs_multilingual_path("البحث النصي"));
    }

    #[test]
    fn extract_multilingual_snippet_centers_on_cjk_match_within_budget() {
        let body = "前置背景说明文字非常长用来测试摘要窗口是否正确定位中国北京城市规划方案的核心内容以及后续执行细节";
        let snippet = extract_multilingual_snippet(body, "北京", 16).expect("snippet");
        assert!(snippet.contains("北京"), "{snippet}");
        assert!(snippet.starts_with("..."), "{snippet}");
        assert!(snippet.ends_with("..."), "{snippet}");
        assert_eq!(extract_multilingual_snippet(body, "北京", 0), None);
        assert_eq!(extract_multilingual_snippet("", "北京", 16), None);
    }
}
