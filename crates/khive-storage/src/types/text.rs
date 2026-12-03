//! Full-text search types: documents, queries, results, and index metadata.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use khive_types::SubstrateKind;

/// Controls how BM25 candidate rows are gathered before final ranking.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TextGatherMode {
    /// Current behavior: ORDER BY rank LIMIT top_k.
    #[default]
    Ranked,
    /// Cheap gather without BM25 ranking; uniform text score 1.0.
    Unranked,
    /// Gather gather_limit rowids without ranking, then BM25-rank only that subset.
    RankWithinCap,
}

/// Options that tune the two-stage gather + rank strategy for text search.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct TextSearchOptions {
    pub gather_mode: TextGatherMode,
    /// Row limit for the cheap first-stage gather in RankWithinCap mode.
    /// Must be >= top_k. When None, defaults to top_k (no breadth reduction).
    pub gather_limit: Option<u32>,
}

impl Default for TextSearchOptions {
    fn default() -> Self {
        Self {
            gather_mode: TextGatherMode::Ranked,
            gather_limit: None,
        }
    }
}

/// Default number of newest index rows a short-term scan reads.
pub const DEFAULT_SHORT_TERM_SCAN_ROWS: u32 = 20_000;

/// The largest row bound a short-term scan may be configured with. A larger
/// bound is refused, not clamped.
pub const MAX_SHORT_TERM_SCAN_ROWS: u32 = 100_000;

/// What the short-term scan did for one search.
///
/// A trigram index has no posting for a term shorter than three characters,
/// so a query whose every term is that short is answered by reading the
/// newest index rows and keeping those that contain a term as a substring.
/// The scan reads at most `row_bound` rows, counted across every namespace in
/// the table, because the namespace column is not indexed and a bound on one
/// namespace's rows would not bound the rows read.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ShortTermScan {
    /// Rows the scan read: `row_bound`, or every row when the table holds fewer.
    pub rows_examined: u32,
    /// The bound the scan ran under.
    pub row_bound: u32,
    /// True when the table holds rows older than the bound and the scan found
    /// fewer hits than it was asked for. A matching row may then exist among
    /// the rows the scan did not read, so an empty or short result is not
    /// evidence that no such row exists.
    pub stopped_at_bound: bool,
}

/// Hits from one search, with how they were gathered.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TextSearchReport {
    pub hits: Vec<TextSearchHit>,
    /// Present when the backend ran a short-term scan for this search.
    pub short_term_scan: Option<ShortTermScan>,
}

/// Request to compute per-term document frequency and IDF statistics.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TextTermStatsRequest {
    pub terms: Vec<String>,
    pub filter: Option<TextFilter>,
}

/// Per-term document frequency and IDF statistics.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TextTermStats {
    pub term: String,
    pub sanitized_term: String,
    pub document_frequency: u64,
    pub document_count: u64,
    /// Robertson-Walker IDF: $\ln\!\left(\frac{N - df + 0.5}{df + 0.5} + 1\right)$
    pub inverse_document_frequency: f64,
}

/// A text document to be indexed for full-text search.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TextDocument {
    pub subject_id: Uuid,
    pub kind: SubstrateKind,
    /// Granular kind of the indexed record (`memory`, `task`, `concept`, ...).
    ///
    /// This is distinct from [`Self::kind`], which identifies only the
    /// substrate. Backends may index this classifier so corpus-scoped searches
    /// can prune before ranking instead of filtering a shared posting list.
    #[serde(default)]
    pub record_kind: Option<String>,
    pub namespace: String,
    pub title: Option<String>,
    pub body: String,
    pub tags: Vec<String>,
    pub metadata: Option<Value>,
    pub updated_at: DateTime<Utc>,
}

/// Filter to restrict text search results to a specific set of documents.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TextFilter {
    pub ids: Vec<Uuid>,
    pub kinds: Vec<SubstrateKind>,
    /// Exact granular record kinds. Backends with an indexed classifier push
    /// this restriction into candidate retrieval and retain an exact row
    /// predicate as the correctness backstop.
    #[serde(default)]
    pub record_kinds: Vec<String>,
    pub namespaces: Vec<String>,
}

/// Controls how the query string is parsed and matched against the FTS index.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TextQueryMode {
    Plain,
    Phrase,
    /// OR-join: each whitespace-separated token is matched independently.
    /// Semantically equivalent to N Plain probes joined by OR but in one query.
    AnyTerm,
}

/// Raw deserialization target for [`TextSearchRequest`].
#[derive(Deserialize)]
struct TextSearchRequestRaw {
    query: String,
    mode: TextQueryMode,
    filter: Option<TextFilter>,
    top_k: u32,
    snippet_chars: usize,
}

impl TryFrom<TextSearchRequestRaw> for TextSearchRequest {
    type Error = String;

    fn try_from(raw: TextSearchRequestRaw) -> Result<Self, Self::Error> {
        if raw.top_k == 0 {
            return Err("TextSearchRequest: top_k must be > 0".into());
        }
        Ok(Self {
            query: raw.query,
            mode: raw.mode,
            filter: raw.filter,
            top_k: raw.top_k,
            snippet_chars: raw.snippet_chars,
        })
    }
}

/// Parameters for a full-text similarity search. Deserialization rejects top_k = 0.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(try_from = "TextSearchRequestRaw")]
pub struct TextSearchRequest {
    pub query: String,
    pub mode: TextQueryMode,
    pub filter: Option<TextFilter>,
    pub top_k: u32,
    pub snippet_chars: usize,
}

/// A single ranked result from a full-text search.
///
/// FTS5 short-token ordering can reorder eligible rows without narrowing the query.
/// Eligible bare query tokens of one or two ASCII alphanumeric characters match
/// whole runs without ASCII case sensitivity, once per distinct token across title
/// and body. Common short words can tie a discriminating numeral, retaining the
/// old order.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TextSearchHit {
    pub subject_id: Uuid,
    /// Normalized text score, non-increasing in returned order.
    ///
    /// When short-token ordering moves a returned row, the scores retain the
    /// legacy BM25-normalized distribution over exactly the final selected rows
    /// and are assigned by position. A row's score then need not be derived from
    /// its own BM25 value. Unranked results retain uniform scores of 1.0.
    pub score: khive_score::DeterministicScore,
    /// One-based position in the returned results, including after reordering.
    pub rank: u32,
    pub title: Option<String>,
    pub snippet: Option<String>,
}

/// Metadata and health summary for a text index backend.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TextIndexStats {
    pub document_count: u64,
    pub needs_rebuild: bool,
    pub last_rebuild_at: Option<DateTime<Utc>>,
}

/// Controls which entries are included in an index rebuild operation.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IndexRebuildScope {
    Full,
    Entities(Vec<Uuid>),
}
