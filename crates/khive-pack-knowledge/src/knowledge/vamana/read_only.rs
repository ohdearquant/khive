//! Stable, already-loaded ANN reads for opt-in query expansion.
use super::{
    ann_registry, force_rebuild_required, search_loaded_with_seq, AnnKey, KhiveRuntime, SharedAnn,
    SqlStatement, SqlValue, Uuid, ANN_CONSUMER,
};

/// Refuse the expansion leg rather than warming, repairing registry state, or
/// reading an unbounded newer tail. The original search keeps its normal policy.
pub(crate) async fn search_loaded_read_only(
    runtime: &KhiveRuntime,
    ann: &SharedAnn,
    key: &AnnKey,
    query: &[f32],
    k: usize,
) -> Option<Vec<(Uuid, f32)>> {
    if force_rebuild_required(ann, key) {
        return None;
    }
    let (hits, watermark) = search_loaded_with_seq(ann, key, query, k).await?;
    let watermark = i64::try_from(watermark).ok()?;
    let minimum = ann_registry::min_watermark_subquery(1, 2);
    let sql = runtime.sql();
    let mut reader = sql.reader().await.ok()?;
    let row = reader
        .query_row(SqlStatement {
            sql: khive_runtime::sql!("knowledge_query_expansion_ann_guard")
                .replace("/* min_watermark_subquery */ NULL", &minimum),
            params: vec![
                SqlValue::Text(key.namespace.clone()),
                SqlValue::Text(key.model.clone()),
                SqlValue::Integer(watermark),
                SqlValue::Text(ANN_CONSUMER.to_owned()),
            ],
            label: Some("knowledge.query_expansion.ann_guard".into()),
        })
        .await
        .ok()??;
    let own = match row.get("own") {
        Some(SqlValue::Integer(n)) => *n,
        _ => return None,
    };
    let floor = match row.get("floor") {
        Some(SqlValue::Integer(n)) => *n,
        _ => return None,
    };
    if own < 0
        || floor < 0
        || floor > watermark
        || !matches!(row.get("newer"), Some(SqlValue::Integer(0)))
        || force_rebuild_required(ann, key)
    {
        return None;
    }
    Some(hits)
}
