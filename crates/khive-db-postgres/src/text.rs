//! [`TextSearch`] on Postgres (`tsvector` + GIN, ADR-228 R3).
//!
//! Documents live in `{schema}.text_documents`, keyed by `(namespace, subject_id)`.
//! Lexical search runs over the generated `search_tsv` column (`title` weight A,
//! `body` weight B) using the `english` text search configuration and cover-density
//! ranking (`ts_rank_cd`), normalized into `[0.05, 1.0]` to match the SQLite score
//! contract. Every query uses `query_typed` with unnamed statements inside a single
//! transaction so the store remains stateless behind a transaction-mode pooler.

use std::borrow::Cow;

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

/// Prepared query payload bound as `$1` and the CTE that turns it into `q.tsq`.
enum QueryBinding {
    Text(String),
    Tokens(Vec<String>),
}

impl QueryBinding {
    fn for_request(query: &str, mode: &TextQueryMode) -> Option<(Self, String)> {
        let sanitized = sanitize_query_input(query);
        if sanitized.trim().is_empty() {
            return None;
        }
        match mode {
            TextQueryMode::Plain => Some((
                Self::Text(sanitized),
                format!("SELECT plainto_tsquery('{TS_CONFIG}', $1) AS tsq"),
            )),
            TextQueryMode::Phrase => Some((
                Self::Text(sanitized),
                format!("SELECT phraseto_tsquery('{TS_CONFIG}', $1) AS tsq"),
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
                Some((Self::Tokens(tokens), cte))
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

fn read_ranked_rows(rows: &[Row], operation: &'static str) -> StorageResult<Vec<TextSearchHit>> {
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
            snippet: snippet.filter(|s| !s.is_empty()),
        });
    }
    Ok(normalize_ranked_hits(raw))
}

fn upsert_sql(table: &str) -> String {
    format!(
        "INSERT INTO {table} \
         (namespace, subject_id, kind, record_kind, title, body, tags, metadata, updated_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) \
         ON CONFLICT (namespace, subject_id) DO UPDATE SET \
             kind        = EXCLUDED.kind, \
             record_kind = EXCLUDED.record_kind, \
             title       = EXCLUDED.title, \
             body        = EXCLUDED.body, \
             tags        = EXCLUDED.tags, \
             metadata    = EXCLUDED.metadata, \
             updated_at  = EXCLUDED.updated_at"
    )
}

impl PostgresStores {
    async fn search_ranked(&self, request: TextSearchRequest) -> StorageResult<Vec<TextSearchHit>> {
        const OP: &str = "search";
        if request.top_k == 0 {
            return Ok(Vec::new());
        }
        let Some((query_binding, query_cte)) =
            QueryBinding::for_request(&request.query, &request.mode)
        else {
            return Ok(Vec::new());
        };
        let table = self.table(TABLE);
        let snippet_expr = snippet_sql(request.snippet_chars);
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
                    ts_rank_cd(d.search_tsv, q.tsq, 1)::double precision AS raw_rank, \
                    d.title, \
                    {snippet_expr} \
             FROM {table} d, q \
             WHERE q.tsq IS NOT NULL \
               AND numnode(q.tsq) > 0 \
               AND d.search_tsv @@ q.tsq{filter_clause} \
             ORDER BY raw_rank DESC, d.subject_id ASC \
             LIMIT $2"
        );

        let mut store = self.store().await;
        let transaction = store.read_transaction().await?;
        let rows = transaction
            .query_typed(&sql, &params)
            .await
            .map_err(failed(OP))?;
        let hits = read_ranked_rows(&rows, OP)?;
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
        let Some((query_binding, query_cte)) =
            QueryBinding::for_request(&request.query, &request.mode)
        else {
            return Ok(Vec::new());
        };
        let table = self.table(TABLE);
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
               AND d.search_tsv @@ q.tsq{filter_clause} \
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
        let Some((query_binding, query_cte)) =
            QueryBinding::for_request(&request.query, &request.mode)
        else {
            return Ok(Vec::new());
        };
        let table = self.table(TABLE);
        let snippet_expr = snippet_sql(request.snippet_chars);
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
                        ts_rank_cd(d.search_tsv, q.tsq, 1)::double precision AS raw_rank, \
                        d.title, \
                        {snippet_expr} \
                 FROM {table} d, q \
                 WHERE q.tsq IS NOT NULL \
                   AND numnode(q.tsq) > 0 \
                   AND d.search_tsv @@ q.tsq{filter_clause} \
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
        let hits = read_ranked_rows(&rows, OP)?;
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

            let mut term_params: Vec<(&(dyn ToSql + Sync), Type)> =
                vec![(&sanitized_input, Type::TEXT)];
            let term_filter_clause = filter_params
                .as_ref()
                .map(|fp| fp.append_sql("d.", 2, &mut term_params))
                .unwrap_or_default();
            let term_sql = format!(
                "WITH q AS (SELECT plainto_tsquery('{TS_CONFIG}', $1) AS tsq) \
                 SELECT q.tsq::text, \
                        numnode(q.tsq), \
                        CASE \
                            WHEN numnode(q.tsq) = 0 THEN 0::bigint \
                            ELSE (SELECT COUNT(*) FROM {table} d \
                                  WHERE d.search_tsv @@ q.tsq{term_filter_clause}) \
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
}
