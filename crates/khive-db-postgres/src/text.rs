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

/// Parse single-quoted lexemes out of Postgres's `tsquery::text` rendering
/// (for example `'run' & 'migrat'` -> `["run", "migrat"]`).
fn parse_tsquery_lexemes(tsq_text: &str) -> Vec<String> {
    let mut lexemes = Vec::new();
    let mut chars = tsq_text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\'' {
            continue;
        }
        let mut lexeme = String::new();
        while let Some(ch) = chars.next() {
            if ch == '\'' {
                if chars.peek() == Some(&'\'') {
                    chars.next();
                    lexeme.push('\'');
                } else {
                    break;
                }
            } else {
                lexeme.push(ch);
            }
        }
        if !lexeme.is_empty() && !lexemes.contains(&lexeme) {
            lexemes.push(lexeme);
        }
    }
    lexemes
}

fn is_non_cjk_word_char(c: char) -> bool {
    !is_cjk_char(c) && (c.is_alphanumeric() || is_combining_mark(c))
}

fn chars_eq_ci(a: char, b: char) -> bool {
    a == b || a.to_lowercase().eq(b.to_lowercase())
}

fn find_chars_ci(haystack: &[char], needle: &[char], whole_word: bool) -> Option<(usize, usize)> {
    let nlen = needle.len();
    if nlen == 0 || nlen > haystack.len() {
        return None;
    }
    for start in 0..=haystack.len() - nlen {
        let end = start + nlen;
        if whole_word {
            if start > 0 && is_non_cjk_word_char(haystack[start - 1]) {
                continue;
            }
            if end < haystack.len() && is_non_cjk_word_char(haystack[end]) {
                continue;
            }
        }
        if haystack[start..end]
            .iter()
            .zip(needle.iter())
            .all(|(&hc, &nc)| chars_eq_ci(hc, nc))
        {
            return Some((start, end));
        }
    }
    None
}

/// Whether a lowercased non-CJK word could have been stemmed by Postgres's
/// `english` dictionary into `lexeme`.
fn matches_english_lexeme(word: &str, lexeme: &str) -> bool {
    if word == lexeme || word.starts_with(lexeme) {
        return true;
    }
    let lex_len = lexeme.chars().count();
    if lex_len < 3 {
        return false;
    }
    let common = word
        .chars()
        .zip(lexeme.chars())
        .take_while(|(a, b)| a == b)
        .count();
    common >= lex_len.saturating_sub(1).max(3) && word.chars().count() >= lex_len
}

fn find_stemmed_english_span(body_chars: &[char], lexemes: &[String]) -> Option<(usize, usize)> {
    if lexemes.is_empty() {
        return None;
    }
    let mut i = 0;
    while i < body_chars.len() {
        if !is_non_cjk_word_char(body_chars[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < body_chars.len() && is_non_cjk_word_char(body_chars[i]) {
            i += 1;
        }
        let word_lower: String = body_chars[start..i]
            .iter()
            .flat_map(|c| c.to_lowercase())
            .collect();
        if lexemes
            .iter()
            .any(|lex| matches_english_lexeme(&word_lower, lex))
        {
            return Some((start, i));
        }
    }
    None
}

/// Shared by the database window and the final character-level match. Keep
/// phrase alternatives in preference order, then punctuation and CJK runs,
/// then words that may be subject to English stop words and stemming.
#[derive(Default)]
struct SnippetTerms {
    phrases: Vec<String>,
    literals: Vec<String>,
    words: Vec<String>,
}

impl SnippetTerms {
    fn new(query: &str, mode: &TextQueryMode) -> Self {
        let mut terms = Self::default();
        let mut joined = String::new();
        for segment in tokenize_segments(query) {
            match segment {
                Segment::Cjk(chars) => {
                    let text: String = chars.into_iter().collect();
                    joined.push_str(&text);
                    terms.literals.push(text);
                }
                Segment::Word(word) => {
                    joined.push_str(&word);
                    terms.words.push(word);
                }
            }
        }
        if *mode == TextQueryMode::Phrase {
            let trimmed = query.trim();
            let collapsed = trimmed.split_whitespace().collect::<Vec<_>>().join(" ");
            for text in [trimmed.to_owned(), collapsed, joined] {
                if !text.is_empty() && !terms.phrases.contains(&text) {
                    terms.phrases.push(text);
                }
            }
        }
        let punctuation = |c: char| !c.is_alphanumeric() && !is_cjk_char(c);
        for token in query.split_whitespace() {
            let trimmed = token.trim_matches(punctuation);
            if trimmed.chars().any(punctuation) {
                terms.literals.push(trimmed.to_owned());
            }
        }
        terms
    }
}

/// Locate the best matching character span in the bounded body window.
fn find_match_span(
    body_chars: &[char],
    terms: &SnippetTerms,
    english_lexemes: &[String],
    snippet_chars: usize,
) -> (usize, usize) {
    let find = |text: &str, whole| {
        let needle: Vec<char> = text.chars().collect();
        find_chars_ci(body_chars, &needle, whole)
    };
    for phrase in &terms.phrases {
        if let Some(span) = find(phrase, false) {
            return span;
        }
    }
    let mut candidates: Vec<_> = terms
        .literals
        .iter()
        .filter_map(|s| find(s, false))
        .collect();
    for word in &terms.words {
        if !english_lexemes.is_empty()
            && !english_lexemes
                .iter()
                .any(|lex| matches_english_lexeme(word, lex))
        {
            continue;
        }
        if let Some(span) = find(word, true).or_else(|| find(word, false)) {
            candidates.push(span);
        }
    }

    // Prefer a match that fits completely within `snippet_chars`; pick the
    // earliest start (breaking ties by longest span).
    if let Some(&span) = candidates
        .iter()
        .filter(|&&(s, e)| e - s <= snippet_chars)
        .min_by_key(|&&(s, e)| (s, std::cmp::Reverse(e - s)))
    {
        return span;
    }
    if let Some(&span) = candidates
        .iter()
        .min_by_key(|&&(s, e)| (s, std::cmp::Reverse(e - s)))
    {
        return span;
    }

    // 3. Fallback for stemmed English matches (e.g., query "migrations"
    // matching "migration" in body).
    if let Some(span) = find_stemmed_english_span(body_chars, english_lexemes) {
        return span;
    }

    // 4. Match occurred in title only: anchor at the start of body.
    (0, 0)
}

fn snap_window_start(
    chars: &[char],
    mut win_start: usize,
    match_start: usize,
    win_end: usize,
) -> usize {
    if win_start == 0 || win_start >= match_start {
        return win_start;
    }
    if is_non_cjk_word_char(chars[win_start - 1]) && is_non_cjk_word_char(chars[win_start]) {
        let mut cursor = win_start;
        while cursor < match_start && cursor < win_end && is_non_cjk_word_char(chars[cursor]) {
            cursor += 1;
        }
        if cursor < win_end && !is_non_cjk_word_char(chars[cursor]) {
            win_start = cursor;
        }
    }
    while win_start < match_start && win_start < win_end && chars[win_start].is_whitespace() {
        win_start += 1;
    }
    win_start
}

fn snap_window_end(
    chars: &[char],
    win_start: usize,
    match_end: usize,
    mut win_end: usize,
) -> usize {
    let total = chars.len();
    let floor = match_end.max(win_start + 1);
    if win_end >= total || win_end <= floor {
        return win_end;
    }
    if is_non_cjk_word_char(chars[win_end - 1]) && is_non_cjk_word_char(chars[win_end]) {
        let mut cursor = win_end;
        while cursor > floor && is_non_cjk_word_char(chars[cursor - 1]) {
            cursor -= 1;
        }
        if cursor > win_start && !is_non_cjk_word_char(chars[cursor - 1]) {
            win_end = cursor;
        }
    }
    while win_end > floor && chars[win_end - 1].is_whitespace() {
        win_end -= 1;
    }
    win_end
}

/// Extract a plain-text body snippet bounded to at most `snippet_chars` Unicode
/// scalar values (`char`s), never splitting a multi-byte character, adding
/// `"..."` on truncated ends when budget allows without sacrificing the match,
/// and keeping a matching term visible whenever `snippet_chars` is at least its
/// character length.
fn extract_snippet(
    body: &str,
    query: &str,
    mode: &TextQueryMode,
    english_lexemes: &[String],
    snippet_chars: usize,
) -> Option<String> {
    if snippet_chars == 0 || body.is_empty() {
        return None;
    }
    let chars: Vec<char> = body.chars().collect();
    let total = chars.len();
    if total <= snippet_chars {
        return Some(body.to_owned());
    }

    const ELLIPSIS: &str = "...";
    const ELLIPSIS_LEN: usize = 3;

    let terms = SnippetTerms::new(query, mode);
    let (m_start, m_end) = find_match_span(&chars, &terms, english_lexemes, snippet_chars);
    let m_len = m_end.saturating_sub(m_start);

    // Case 1: match fits near the start of body with trailing "..." only.
    if snippet_chars > ELLIPSIS_LEN && m_end <= snippet_chars - ELLIPSIS_LEN {
        let text_budget = snippet_chars - ELLIPSIS_LEN;
        let win_end = snap_window_end(&chars, 0, m_end, text_budget);
        let mut out = String::new();
        out.extend(&chars[0..win_end]);
        out.push_str(ELLIPSIS);
        return Some(out);
    }

    // Case 2: match fits near the end of body with leading "..." only.
    if snippet_chars > ELLIPSIS_LEN && total.saturating_sub(m_start) <= snippet_chars - ELLIPSIS_LEN
    {
        let text_budget = snippet_chars - ELLIPSIS_LEN;
        let win_start = snap_window_start(&chars, total - text_budget, m_start, total);
        let mut out = String::new();
        out.push_str(ELLIPSIS);
        out.extend(&chars[win_start..total]);
        return Some(out);
    }

    // Case 3: match sits in the middle and both "..." fit alongside it.
    if m_len.saturating_add(2 * ELLIPSIS_LEN) <= snippet_chars && snippet_chars > 2 * ELLIPSIS_LEN {
        let text_budget = snippet_chars - 2 * ELLIPSIS_LEN;
        let context = text_budget.saturating_sub(m_len);
        let before = context / 3;
        let mut win_start = m_start.saturating_sub(before);
        let mut win_end = (win_start + text_budget).min(total);
        win_start = win_end.saturating_sub(text_budget);

        win_start = snap_window_start(&chars, win_start, m_start, win_end);
        win_end = snap_window_end(&chars, win_start, m_end, win_end);

        let mut out = String::new();
        if win_start > 0 {
            out.push_str(ELLIPSIS);
        }
        out.extend(&chars[win_start..win_end]);
        if win_end < total {
            out.push_str(ELLIPSIS);
        }
        return Some(out);
    }

    // Case 4: tight bound where ellipses would crowd out the match (or
    // snippet_chars <= 3). Spend the full character budget on body text.
    let (win_start, win_end) = if m_len <= snippet_chars {
        let before = (snippet_chars - m_len) / 2;
        let start = m_start.saturating_sub(before);
        let end = (start + snippet_chars).min(total);
        (end.saturating_sub(snippet_chars), end)
    } else {
        let start = m_start.min(total.saturating_sub(snippet_chars));
        (start, (start + snippet_chars).min(total))
    };
    Some(chars[win_start..win_end].iter().collect())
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

/// The largest useful budget already covers any Postgres text datum.
/// Keep the two margins and the full window length representable as INT4.
fn snippet_budget(chars: usize) -> i32 {
    i32::try_from(chars)
        .unwrap_or(i32::MAX)
        .min(i32::MAX / 2 - 1)
}

/// Target column and snippet context selected for one search request.
enum SearchTarget {
    /// Pure ASCII queries use `search_tsv` (`english` stemming/stop words).
    English { query: String, mode: TextQueryMode },
    /// CJK, mixed CJK+Latin, and non-English queries use `search_ngram_tsv`.
    Multilingual { query: String, mode: TextQueryMode },
}

impl SearchTarget {
    fn tsv_column(&self) -> &'static str {
        match self {
            Self::English { .. } => "search_tsv",
            Self::Multilingual { .. } => "search_ngram_tsv",
        }
    }

    fn snippet_terms(&self, budget: usize) -> SnippetTerms {
        if budget == 0 {
            return SnippetTerms::default();
        }
        match self {
            Self::English { query, mode } | Self::Multilingual { query, mode } => {
                SnippetTerms::new(query, mode)
            }
        }
    }

    /// Bind needles separately from the tsquery (which may contain ngrams or
    /// stems). Only parameter numbers and fixed SQL fragments enter the text.
    /// The extra character on either side preserves the word-boundary and
    /// ellipsis decisions even when the output consumes its entire budget.
    fn snippet_select_sql<'a>(
        &self,
        terms: &'a SnippetTerms,
        budget: &'a i32,
        params: &mut Vec<(&'a (dyn ToSql + Sync), Type)>,
    ) -> String {
        if *budget == 0 {
            return "NULL::text AS snippet, NULL::text AS tsq_text".into();
        }
        let b = params.len() + 1;
        params.push((budget, Type::INT4));
        params.push((&terms.phrases, Type::TEXT_ARRAY));
        params.push((&terms.literals, Type::TEXT_ARRAY));
        params.push((&terms.words, Type::TEXT_ARRAY));
        let (stems, tsq) = match self {
            Self::English { .. } => (
                "tsvector_to_array(to_tsvector('english', word))",
                "q.tsq::text",
            ),
            Self::Multilingual { .. } => ("NULL::text[]", "NULL::text"),
        };

        // The DB still inspects a hit's text. Only the bounded original
        // characters cross the connection. Work in character coordinates:
        // a byte slice could bisect a CJK character. The title-only fallback
        // is position one. A literal longer than the whole budget can only
        // contribute its first budget characters (extract_snippet case 4).
        // Avoid normalizing every separator when the first occurrence is
        // already a word. Only an embedded match needs a second pass.
        // Stem fallback uses the common prefix from matches_english_lexeme.
        format!(
            r#"CASE WHEN d.body = '' THEN NULL
               WHEN octet_length(d.body) <= 2 * ${b} + 2 THEN d.body
               ELSE (
                 WITH hay AS MATERIALIZED (
                     SELECT lower(d.body COLLATE "default") COLLATE "C" AS folded
                 ), spaced AS MATERIALIZED (
                     SELECT ' ' || regexp_replace(folded, '[^[:alnum:]]', ' ', 'g') || ' ' AS text
                     FROM hay
                 ), words AS MATERIALIZED (
                     SELECT word, {stems} AS stems
                     FROM unnest(${words}::text[]) AS items(word)
                 ), needles AS (
                     SELECT 0 AS tier, ord, phrase AS term, false AS whole
                     FROM unnest(${phrases}::text[]) WITH ORDINALITY AS items(phrase, ord)
                     UNION ALL SELECT 1, 0, literal, false FROM unnest(${literals}::text[]) AS items(literal)
                     UNION ALL SELECT 1, 0, word, true FROM words
                         WHERE stems IS NULL OR cardinality(stems) > 0
                     UNION ALL SELECT 2, 0, left(stem, greatest(3, char_length(stem) - 1)), true
                         FROM words CROSS JOIN LATERAL unnest(stems) AS entries(stem)
                 ), hits AS MATERIALIZED (
                     SELECT tier, ord, term, whole, char_length(term) AS span,
                            strpos(folded, lower(term COLLATE "default") COLLATE "C") AS first_pos
                     FROM hay, needles
                 ), positions AS (
                     SELECT tier, ord, span,
                         CASE WHEN whole AND first_pos > 0 AND (
                                  substr(folded, first_pos - 1, 1) ~ '[[:alnum:]]'
                                  OR (tier = 1 AND substr(folded, first_pos + span, 1) ~ '[[:alnum:]]'))
                              THEN COALESCE(NULLIF(strpos((SELECT text FROM spaced),
                                  ' ' || term || CASE WHEN tier = 1 THEN ' ' ELSE '' END), 0), first_pos)
                              ELSE first_pos END AS pos
                     FROM hay, hits
                     UNION ALL SELECT 3, 0, 0, 1
                 )
                 SELECT CASE WHEN span > ${b} THEN substr(d.body, pos, ${b})
                             ELSE substr(d.body, greatest(1, pos - ${b} - 1), 2 * ${b} + 2) END
                 FROM positions WHERE pos > 0
                 ORDER BY tier, ord, (span > ${b}), pos, span DESC
                 LIMIT 1
               ) END AS snippet, {tsq} AS tsq_text"#,
            phrases = b + 1,
            literals = b + 2,
            words = b + 3,
        )
    }

    fn finalize_snippet(
        &self,
        raw_body: Option<String>,
        tsq_text: Option<&str>,
        snippet_chars: usize,
    ) -> Option<String> {
        let body = raw_body.filter(|s| !s.is_empty())?;
        match self {
            Self::English { query, mode } => {
                let lexemes = tsq_text.map(parse_tsquery_lexemes).unwrap_or_default();
                extract_snippet(&body, query, mode, &lexemes, snippet_chars)
            }
            Self::Multilingual { query, mode } => {
                extract_snippet(&body, query, mode, &[], snippet_chars)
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
                SearchTarget::Multilingual {
                    query: sanitized,
                    mode: mode.clone(),
                },
            ));
        }
        let target = SearchTarget::English {
            query: sanitized.clone(),
            mode: mode.clone(),
        };
        match mode {
            TextQueryMode::Plain => Some((
                Self::Text(sanitized),
                format!("SELECT plainto_tsquery('{TS_CONFIG}', $1) AS tsq"),
                target,
            )),
            TextQueryMode::Phrase => Some((
                Self::Text(sanitized),
                format!("SELECT phraseto_tsquery('{TS_CONFIG}', $1) AS tsq"),
                target,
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
                Some((Self::Tokens(tokens), cte, target))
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
        let tsq_text: Option<String> = row.try_get(4).map_err(&get)?;
        raw.push(RawRankedHit {
            subject_id: parse_uuid(operation, "subject_id", &id_str)?,
            raw_rank,
            title: (!title.is_empty()).then_some(title),
            snippet: target.finalize_snippet(snippet, tsq_text.as_deref(), snippet_chars),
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
    async fn search_ranked(
        &self,
        request: TextSearchRequest,
        gather_limit: Option<u32>,
    ) -> StorageResult<Vec<TextSearchHit>> {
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
        let top_k = i64::from(request.top_k);
        let gather = gather_limit.map(i64::from);
        let filter_params = request.filter.as_ref().map(FilterParams::from_filter);
        let mut params = vec![query_binding.as_param()];
        let (op, materialized, cap) = if let Some(value) = &gather {
            params.push((value, Type::INT8));
            ("search_rank_within_cap", "MATERIALIZED", "LIMIT $2")
        } else {
            ("search", "", "")
        };
        params.push((&top_k, Type::INT8));
        let limit = params.len();
        let filter_clause = filter_params
            .as_ref()
            .map(|fp| fp.append_sql("d.", limit + 1, &mut params))
            .unwrap_or_default();

        // Keep the candidate cap before ranking. Carry the complete primary
        // key through both limits, and touch the body only for returned hits.
        let terms = target.snippet_terms(request.snippet_chars);
        let budget = snippet_budget(request.snippet_chars);
        let projection = target.snippet_select_sql(&terms, &budget, &mut params);
        let body_join = if budget == 0 {
            String::new()
        } else {
            format!("JOIN {table} d USING (namespace, subject_id) CROSS JOIN q")
        };
        let sql = format!(
            "WITH q AS ({query_cte}), \
             gathered AS {materialized} (\
                 SELECT d.namespace, d.subject_id, d.title, \
                        ts_rank_cd(d.{tsv_col}, q.tsq, 1)::double precision AS raw_rank \
                 FROM {table} d, q \
                 WHERE q.tsq IS NOT NULL \
                   AND numnode(q.tsq) > 0 \
                   AND d.{tsv_col} @@ q.tsq{filter_clause} \
                 {cap}\
             ), ranked AS MATERIALIZED (\
                 SELECT * FROM gathered ORDER BY raw_rank DESC, subject_id ASC LIMIT ${limit}\
             ) \
             SELECT r.subject_id, r.raw_rank, r.title, {projection} \
             FROM ranked r {body_join} \
             ORDER BY r.raw_rank DESC, r.subject_id ASC"
        );

        let mut store = self.store().await?;
        let transaction = store.begin_read_transaction().await?;
        let rows = transaction
            .query_typed(&sql, &params)
            .await
            .map_err(failed(op))?;
        let hits = read_ranked_rows(&rows, op, &target, request.snippet_chars)?;
        transaction.commit().await.map_err(failed(op))?;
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

        let mut store = self.store().await?;
        let transaction = store.begin_read_transaction().await?;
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

        let mut store = self.store_for_write(OP).await?;
        let transaction = store.begin_write_transaction(OP).await?;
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

        let mut store = self.store_for_write(OP).await?;
        let transaction = store.begin_write_transaction(OP).await?;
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

            transaction
                .batch_execute("SAVEPOINT text_upsert_doc")
                .await
                .map_err(failed(OP))?;
            let outcome = transaction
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
                    transaction
                        .batch_execute("RELEASE SAVEPOINT text_upsert_doc")
                        .await
                        .map_err(failed(OP))?;
                    summary.affected = summary.affected.saturating_add(1);
                }
                Err(error) => {
                    let (class, retryability) = classify_batch_pg_error(&error);
                    let message = error.to_string();
                    transaction
                        .batch_execute(
                            "ROLLBACK TO SAVEPOINT text_upsert_doc; \
                             RELEASE SAVEPOINT text_upsert_doc",
                        )
                        .await
                        .map_err(failed(OP))?;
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
        let mut store = self.store_for_write(OP).await?;
        let transaction = store.begin_write_transaction(OP).await?;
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
        let mut store = self.store().await?;
        let transaction = store.begin_read_transaction().await?;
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

        let mut store = self.store().await?;
        let transaction = store.begin_read_transaction().await?;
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
        let mut store = self.store().await?;
        let transaction = store.begin_read_transaction().await?;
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
        ];

        let mut store = self.store_for_write(OP).await?;
        let transaction = store.begin_write_transaction(OP).await?;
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
            TextGatherMode::Ranked => self.search_ranked(request, None).await?,
            TextGatherMode::Unranked => self.search_unranked(request).await?,
            TextGatherMode::RankWithinCap => {
                let gather_limit = options
                    .gather_limit
                    .unwrap_or(request.top_k)
                    .max(request.top_k);
                self.search_ranked(request, Some(gather_limit)).await?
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

        let mut store = self.store().await?;
        let transaction = store.begin_read_transaction().await?;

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
    fn parse_tsquery_lexemes_extracts_quoted_stems() {
        assert_eq!(
            parse_tsquery_lexemes("'run' & 'migrat' <-> 'o''clock'"),
            vec!["run", "migrat", "o'clock"]
        );
        assert!(parse_tsquery_lexemes("").is_empty());
    }

    #[test]
    fn snippet_projection_binds_terms_and_bounds_the_window_without_overflow() {
        let (_, _, target) = QueryBinding::for_request("can't $1", &TextQueryMode::Phrase).unwrap();
        let mut params = Vec::new();
        let terms = target.snippet_terms(0);
        let empty = target.snippet_select_sql(&terms, &0, &mut params);
        assert!(params.is_empty() && !empty.contains("d.body"));
        let max = snippet_budget(usize::MAX);
        assert!(max > 0 && max.checked_mul(2).unwrap().checked_add(2).is_some());
        let terms = target.snippet_terms(16);
        let mut params: Vec<(&(dyn ToSql + Sync), Type)> = vec![(&"filter", Type::TEXT)];
        let projection = target.snippet_select_sql(&terms, &16, &mut params);
        assert_eq!(params.len(), 5);
        assert!(projection.contains("$2") && projection.contains("$5"));
        assert!(!projection.contains("can't") && !projection.contains("$1"));
    }

    const CENTER: &str = "前置背景说明文字非常长用来测试摘要窗口是否正确定位中国北京城市规划方案的核心内容以及后续执行细节";

    fn latin_fixture() -> String {
        format!(
            "{} Postgres connection pooler {}",
            "alpha bravo charlie delta ".repeat(25),
            "echo foxtrot golf hotel ".repeat(25)
        )
    }

    fn stemmed_fixture() -> String {
        format!(
            "The opening preface {} forward-only schema migration runs cleanly {}",
            "filler text here ".repeat(20),
            "trailing notes ".repeat(20)
        )
    }

    fn cjk_fixture() -> String {
        format!(
            "{}中国北京城市规划方案{}",
            "前置背景说明文字非常长用来测试摘要窗口是否正确定位".repeat(30),
            "后续执行细节以及跨区域轨道交通规划内容".repeat(30)
        )
    }

    // Run the production projection against a bound body so we can inspect
    // the bytes returned by Postgres *before* the final Rust formatting.
    // A title-only hit and an absent match both have no body anchor.
    #[tokio::test]
    async fn postgres_snippet_windows_match_whole_bodies_and_bound_wire_bytes() {
        use khive_storage::PostgresUrl;
        use TextQueryMode::{AnyTerm, Phrase, Plain};

        let Some(url) = std::env::var("KHIVE_TEST_POSTGRES_URL")
            .ok()
            .filter(|s| !s.is_empty())
        else {
            assert_ne!(
                std::env::var("KHIVE_TEST_POSTGRES_REQUIRED").as_deref(),
                Ok("1")
            );
            return;
        };
        let settings = crate::connect::settings(&PostgresUrl::parse(&url).unwrap()).unwrap();
        let client = crate::connect::connect(&settings).await.unwrap();
        let latin = latin_fixture();
        let stemmed = stemmed_fixture();
        let cjk = cjk_fixture();
        let live_latin = format!(
            "{} Postgres connection pooler runs stateless transactions {} end of document.",
            "alpha bravo charlie delta echo foxtrot ".repeat(20),
            "golf hotel india juliet kilo lima ".repeat(25)
        );
        let live_cjk = format!(
            "{}東京タワーの全文検索エンジンと日本語の索引構築手順{}末尾の補足説明。",
            "前置背景説明テキストを十分に長く並べて文字数上限の動作を検証する文章です。".repeat(20),
            "後続の運用記録と検索遅延に関する詳細な検証データを整理した内容です。".repeat(25)
        );
        let far = format!(
            "{} needle {}",
            "leading text ".repeat(10_000),
            "tail ".repeat(200)
        );
        let suffix = format!("{}終点", "前置🙂".repeat(40_000));
        let whole = format!("unpoolable {} POOL here", "filler ".repeat(80));
        let variant = format!("{} study tips", "preface ".repeat(80));
        type Case<'a> = (&'a str, &'a str, TextQueryMode, &'a [usize]);
        let entries: Vec<_> = (0..8)
            .map(|i| {
                let extra = " KV cache ".repeat(i % 3 + 1);
                format!("Rust KV systems guide {extra} document {i}")
            })
            .collect();
        let mut cases: Vec<Case<'_>> = vec![
            (&latin, "Postgres", Plain, &[1, 8, 16, 200, 1000]),
            (&whole, "pool", Plain, &[4, 20]),
            (&variant, "studies", Plain, &[20]),
            (&stemmed, "the migrations", Plain, &[32]),
            (&cjk, "北京", Plain, &[0, 1, 2, 16, 200, 1000]),
            (CENTER, "北京", Plain, &[16, 18]),
            (
                "长期基础设施建设与轨道交通方案说明",
                "北京",
                Plain,
                &[16, 18],
            ),
            (&live_latin, "Postgres", Plain, &[1, 16, 200, 1000]),
            (&live_cjk, "全文検索", Plain, &[1, 16, 200, 1000]),
            (&live_cjk, "全", Plain, &[1]),
            (
                "The quick brown fox jumps over the lazy dog.",
                "quick brown fox",
                Phrase,
                &[24],
            ),
            (
                "The quick brown fox jumps over the lazy dog.",
                "quick brown fox",
                Plain,
                &[24],
            ),
            (
                "The brown paint was quick to dry, unlike the fox.",
                "quick brown fox",
                Plain,
                &[24],
            ),
            (
                "Postgres text search works in read-only mode.",
                "read-only",
                Plain,
                &[16],
            ),
            (&far, "needle", Plain, &[0, 1, 6, 17, 101]),
            (&far, "title-only", Plain, &[16]),
            (&far, "absent", Plain, &[8]),
            (&far, "unrelated needle", AnyTerm, &[24]),
            (&suffix, "終 点", Phrase, &[1, 2, 15]),
            ("", "missing", Plain, &[16]),
        ];
        for entry in &entries {
            cases.push((entry, "KV", Plain, &[16]));
        }
        for (body, query, mode, budgets) in cases {
            let (binding, cte, target) = QueryBinding::for_request(query, &mode).unwrap();
            for &chars in budgets {
                let terms = target.snippet_terms(chars);
                let budget = snippet_budget(chars);
                let mut params: Vec<(&(dyn ToSql + Sync), Type)> =
                    vec![binding.as_param(), (&body, Type::TEXT)];
                let projection = target.snippet_select_sql(&terms, &budget, &mut params);
                let sql = format!(
                    "WITH q AS ({cte}) SELECT {projection}, \
                     to_tsvector('english', 'Title-only') @@ q.tsq FROM q, \
                     (VALUES ($2::text COLLATE \"C\")) AS d(body)"
                );
                let rows = client.query_typed(&sql, &params).await.unwrap();
                assert_eq!(rows.len(), 1);
                let raw: Option<String> = rows[0].get(0);
                let tsq: Option<String> = rows[0].get(1);
                let window = raw.as_deref().unwrap_or_default();
                if matches!(query, "title-only" | "absent") {
                    assert_eq!(rows[0].get::<_, bool>(2), query == "title-only");
                    assert!(body.starts_with(window));
                }
                assert!(window.chars().count() <= 2 * chars + 2, "{query} {chars}");
                assert!(window.len() <= 4 * (2 * chars + 2), "{query} {chars}");
                if chars == 0 {
                    assert!(raw.is_none());
                }
                assert_eq!(
                    target.finalize_snippet(raw, tsq.as_deref(), chars),
                    target.finalize_snippet(Some(body.to_owned()), tsq.as_deref(), chars),
                    "window differs from whole body for {query:?}, budget {chars}"
                );
            }
        }
    }

    #[test]
    fn extract_snippet_respects_character_bounds_on_latin_and_cjk() {
        let latin = latin_fixture();
        for bound in [1usize, 8, 16, 200, 1000] {
            let snippet = extract_snippet(
                &latin,
                "Postgres",
                &TextQueryMode::Plain,
                &["postgr".to_owned()],
                bound,
            )
            .expect("latin snippet");
            let len = snippet.chars().count();
            assert!(
                len <= bound,
                "latin snippet length {len} exceeded bound {bound}: {snippet:?}"
            );
            assert!(len >= 1);
            if bound >= "Postgres".chars().count() {
                assert!(
                    snippet.contains("Postgres"),
                    "bound {bound} must retain match: {snippet:?}"
                );
            }
        }
        // Large bound does not saturate at 64 words like ts_headline MaxWords.
        let large_latin = extract_snippet(
            &latin,
            "Postgres",
            &TextQueryMode::Plain,
            &["postgr".to_owned()],
            1000,
        )
        .unwrap();
        assert!(
            large_latin.chars().count() > 900,
            "1000-char snippet on 1200+ char body should use its budget, got {}",
            large_latin.chars().count()
        );

        // Stemmed match fallback keeps matched stem visible and ignores stop words.
        let stemmed_body = stemmed_fixture();
        let stemmed_snip = extract_snippet(
            &stemmed_body,
            "the migrations",
            &TextQueryMode::Plain,
            &["migrat".to_owned()],
            32,
        )
        .unwrap();
        assert!(stemmed_snip.chars().count() <= 32, "{stemmed_snip:?}");
        assert!(stemmed_snip.contains("migration"), "{stemmed_snip:?}");

        let cjk = cjk_fixture();
        for bound in [1usize, 2, 16, 200, 1000] {
            let snippet =
                extract_snippet(&cjk, "北京", &TextQueryMode::Plain, &[], bound).expect("cjk");
            let len = snippet.chars().count();
            assert!(
                len <= bound,
                "cjk snippet length {len} exceeded bound {bound}: {snippet:?}"
            );
            assert!(len >= 1);
            if bound >= "北京".chars().count() {
                assert!(
                    snippet.contains("北京"),
                    "bound {bound} must retain CJK match: {snippet:?}"
                );
            }
        }
        assert_eq!(
            extract_snippet(&cjk, "北京", &TextQueryMode::Plain, &[], 0),
            None
        );
        assert_eq!(
            extract_snippet("", "北京", &TextQueryMode::Plain, &[], 16),
            None
        );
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
    fn extract_snippet_centers_on_cjk_match_with_ellipses_inside_bound() {
        let body = CENTER;
        let snippet =
            extract_snippet(body, "北京", &TextQueryMode::Plain, &[], 16).expect("snippet");
        assert!(snippet.chars().count() <= 16, "{snippet}");
        assert!(snippet.contains("北京"), "{snippet}");
        assert!(snippet.starts_with("..."), "{snippet}");
        assert!(snippet.ends_with("..."), "{snippet}");
    }
}
