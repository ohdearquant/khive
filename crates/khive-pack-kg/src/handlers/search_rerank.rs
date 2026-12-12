//! Shared post-fusion entity scoring for single-runtime and coordinated search.

use std::collections::HashMap;
use std::sync::Arc;

use khive_runtime::{
    EmbeddingCosineReranker, KhiveRuntime, NamespaceToken, RankScoreKind, RuntimeError, SearchHit,
};
use khive_score::cmp_desc_then_id;

/// Replace available candidate scores with cosine in the runtime's default space.
///
/// The caller supplies its already-filtered fused candidates and retains ownership
/// of the final rank floor, time ordering and limit. Missing vectors keep their
/// incoming scores and evidence. Measured vectors report `vector` rank scores;
/// retrieval-source labels and keyword evidence remain unchanged. No caller hit
/// is changed if embedding or storage fails. Call only for explicit opt-in.
pub async fn rerank_entity_candidates(
    runtime: &KhiveRuntime,
    token: &NamespaceToken,
    query: &str,
    hits: &mut [SearchHit],
) -> Result<(), RuntimeError> {
    let reranker = EmbeddingCosineReranker::new(
        Arc::new(runtime.clone()),
        token.clone(),
        runtime.default_embedder_name(),
    )?;
    let scored = khive_storage::await_request_read_phase(
        "search.rerank",
        reranker.rerank_detailed(
            query,
            hits.iter().map(|hit| (hit.entity_id, hit.score)).collect(),
            hits.len(),
        ),
    )
    .await??;
    let scored: HashMap<_, _> = scored.into_iter().map(|hit| (hit.id, hit)).collect();
    for hit in hits.iter_mut() {
        if let Some(score) = scored.get(&hit.entity_id).filter(|hit| !hit.missing_vector) {
            hit.score = score.score;
            hit.rank_score_kind = RankScoreKind::Vector;
            hit.signals.vector_similarity = Some(score.score);
        }
    }
    hits.sort_by(|a, b| cmp_desc_then_id(a.score, &a.entity_id, b.score, &b.entity_id));
    Ok(())
}
