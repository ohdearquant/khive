//! Offline retrieval-quality evaluation for the knowledge corpus.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::Utc;
use khive_runtime::{KhiveRuntime, NamespaceToken, RuntimeError};
use khive_storage::types::SqlValue;
use khive_storage::SqlAccess;
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

use super::util::sql_err;
use super::{vamana, KnowledgeHandlers};
use crate::queries::{self, Query};

const EVAL_K: usize = 5;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EvalRetrievalParams {
    query_set: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct QuerySetFile {
    #[serde(default)]
    queries: Vec<QuerySetEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct QuerySetEntry {
    #[serde(default)]
    query: Option<String>,
    #[serde(default)]
    expected_slugs: Option<Vec<String>>,
}

#[derive(Debug)]
struct ValidatedQuery {
    query: String,
    expected_slugs: HashSet<String>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct QueryMetrics {
    precision_at_5: f64,
    recall_at_5: f64,
    mrr: f64,
}

/// One answer for every way a query set can fail to open, so the error does not
/// say whether the path exists, is a directory, or is unreadable.
fn cannot_open(path: &Path) -> RuntimeError {
    RuntimeError::InvalidInput(format!(
        "knowledge.eval_retrieval: cannot open query set {}",
        path.display()
    ))
}

/// The parser's own message can quote the file (a value, a key, the offending
/// line), so a parse failure is reported by position only.
fn parse_error(path: &Path, contents: &str, error: &toml::de::Error) -> RuntimeError {
    let position = error
        .span()
        .and_then(|span| contents.get(..span.start))
        .map(|before| {
            let line = before.matches('\n').count() + 1;
            let column = before
                .rsplit('\n')
                .next()
                .map_or(0, |tail| tail.chars().count())
                + 1;
            format!(" at line {line}, column {column}")
        })
        .unwrap_or_default();
    RuntimeError::InvalidInput(format!(
        "knowledge.eval_retrieval: query set {} is not a valid query set{position}",
        path.display()
    ))
}

fn parse_query_set(path: &Path, contents: &str) -> Result<Vec<ValidatedQuery>, RuntimeError> {
    let parsed: QuerySetFile =
        toml::from_str(contents).map_err(|error| parse_error(path, contents, &error))?;
    if parsed.queries.is_empty() {
        return Err(RuntimeError::InvalidInput(format!(
            "knowledge.eval_retrieval: query set {} contains no queries",
            path.display()
        )));
    }

    parsed
        .queries
        .into_iter()
        .enumerate()
        .map(|(index, entry)| {
            let query = entry.query.unwrap_or_default().trim().to_string();
            if query.is_empty() {
                return Err(RuntimeError::InvalidInput(format!(
                    "knowledge.eval_retrieval: query set {} entry [{index}] has empty query text",
                    path.display()
                )));
            }
            let expected_slugs = entry.expected_slugs.unwrap_or_default();
            if expected_slugs.is_empty() {
                return Err(RuntimeError::InvalidInput(format!(
                    "knowledge.eval_retrieval: query set {} entry [{index}] has empty expected_slugs",
                    path.display()
                )));
            }
            let expected_slugs: HashSet<String> = expected_slugs
                .into_iter()
                .map(|slug| slug.trim().to_string())
                .collect();
            if expected_slugs.iter().any(String::is_empty) {
                return Err(RuntimeError::InvalidInput(format!(
                    "knowledge.eval_retrieval: query set {} entry [{index}] contains an empty expected slug",
                    path.display()
                )));
            }
            Ok(ValidatedQuery {
                query,
                expected_slugs,
            })
        })
        .collect()
}

fn score_query(expected_slugs: &HashSet<String>, returned_slugs: &[String]) -> QueryMetrics {
    let mut top_five = returned_slugs.iter().take(EVAL_K);
    let returned_set: HashSet<&str> = top_five.clone().map(String::as_str).collect();
    let hits = expected_slugs
        .iter()
        .filter(|slug| returned_set.contains(slug.as_str()))
        .count();
    let mrr = top_five
        .position(|slug| expected_slugs.contains(slug))
        .map(|position| 1.0 / (position + 1) as f64)
        .unwrap_or(0.0);
    QueryMetrics {
        precision_at_5: hits as f64 / EVAL_K as f64,
        recall_at_5: hits as f64 / expected_slugs.len() as f64,
        mrr,
    }
}

impl KnowledgeHandlers {
    #[allow(dead_code)]
    pub(crate) async fn eval_retrieval(
        runtime: &KhiveRuntime,
        token: &NamespaceToken,
        params: Value,
        ann: &vamana::SharedAnn,
    ) -> Result<Value, RuntimeError> {
        Self::eval_retrieval_with_sql(runtime, token, params, ann, runtime.sql()).await
    }

    pub(crate) async fn eval_retrieval_with_sql(
        runtime: &KhiveRuntime,
        token: &NamespaceToken,
        params: Value,
        ann: &vamana::SharedAnn,
        sql: Arc<dyn SqlAccess>,
    ) -> Result<Value, RuntimeError> {
        let dialect = sql.dialect();
        queries::refuse_unsupported_on_postgres(
            dialect,
            "knowledge.eval_retrieval",
            "knowledge.eval_retrieval requires knowledge.search (SQLite FTS5 / Vamana ANN), which is not yet supported on Postgres",
        )?;
        let p: EvalRetrievalParams = serde_json::from_value(params).map_err(|error| {
            RuntimeError::InvalidInput(format!("knowledge.eval_retrieval: invalid params: {error}"))
        })?;
        if p.query_set.trim().is_empty() {
            return Err(RuntimeError::InvalidInput(
                "knowledge.eval_retrieval: query_set must not be empty".into(),
            ));
        }

        let requested_query_set = PathBuf::from(p.query_set.trim());
        if !requested_query_set.is_absolute() {
            return Err(RuntimeError::InvalidInput(format!(
                "knowledge.eval_retrieval: query_set must be an absolute path, got {}",
                requested_query_set.display()
            )));
        }
        let query_set = tokio::fs::canonicalize(&requested_query_set)
            .await
            .map_err(|_| cannot_open(&requested_query_set))?;
        let persisted_query_set = query_set
            .to_str()
            .ok_or_else(|| cannot_open(&requested_query_set))?
            .to_owned();
        let contents = tokio::fs::read_to_string(&query_set)
            .await
            .map_err(|_| cannot_open(&requested_query_set))?;
        let queries = parse_query_set(&requested_query_set, &contents)?;

        let mut precision_at_5 = 0.0;
        let mut recall_at_5 = 0.0;
        let mut mrr = 0.0;
        for query in &queries {
            let response = Self::search(
                runtime,
                token,
                json!({
                    "query": query.query.as_str(),
                    "type": "atom",
                    "limit": EVAL_K,
                    "include_drafts": true,
                }),
                ann,
            )
            .await?;
            let results = response
                .get("results")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    RuntimeError::Internal(
                        "knowledge.eval_retrieval: search response omitted results".into(),
                    )
                })?;
            let returned_slugs: Vec<String> = results
                .iter()
                .map(|result| {
                    result
                        .get("slug")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                        .ok_or_else(|| {
                            RuntimeError::Internal(
                                "knowledge.eval_retrieval: search result omitted slug".into(),
                            )
                        })
                })
                .collect::<Result<_, _>>()?;
            let metrics = score_query(&query.expected_slugs, &returned_slugs);
            precision_at_5 += metrics.precision_at_5;
            recall_at_5 += metrics.recall_at_5;
            mrr += metrics.mrr;
        }

        let total_queries = queries.len() as i64;
        let denominator = total_queries as f64;
        precision_at_5 /= denominator;
        recall_at_5 /= denominator;
        mrr /= denominator;

        let run_id = Uuid::new_v4().to_string();
        let run_at = Utc::now().timestamp_millis();
        let namespace = token.namespace().as_str().to_string();
        let mut writer = sql
            .writer()
            .await
            .map_err(|error| sql_err("eval_retrieval writer", error))?;
        writer
            .execute(queries::statement_labelled(
                Query::EvalRunInsert,
                dialect,
                vec![
                    SqlValue::Text(run_id.clone()),
                    SqlValue::Text(namespace),
                    SqlValue::Integer(run_at),
                    SqlValue::Text(persisted_query_set),
                    SqlValue::Integer(total_queries),
                    SqlValue::Float(precision_at_5),
                    SqlValue::Float(recall_at_5),
                    SqlValue::Float(mrr),
                ],
                "knowledge.eval_retrieval.persist",
            ))
            .await
            .map_err(|error| sql_err("eval_retrieval insert", error))?;

        Ok(json!({
            "run_id": run_id,
            "total_queries": total_queries,
            "precision_at_5": precision_at_5,
            "recall_at_5": recall_at_5,
            "mrr": mrr,
        }))
    }
}

#[cfg(test)]
#[path = "eval_tests.rs"]
mod tests;
