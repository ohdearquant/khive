# Optional cosine reranking

`search(kind="entity", query="…", rerank=true)` scores fused entity candidates
with the configured default embedding engine before applying `min_rank_score`
and `limit`. The default is false; omission and false retain the ordinary search
path and do not invoke the reranker. A nonempty query is required. Note searches
refuse `rerank=true` because this scorer reads entity vectors only.

The candidate window is `min(limit × 50, 500)`. Property, tag, source and creation
time filters still apply. `order_by="created_at"` or `"updated_at"` remains the
primary order, with cosine rank breaking timestamp ties. This remains a bounded
candidate search, not an exhaustive ordering of the corpus.

A measured vector replaces the ordering score with deterministic cosine and
sets `rank_score_kind` to `vector`; `signals.vector_similarity` holds that score.
The original retrieval-source label and keyword evidence remain. A candidate
without a vector in the selected engine and primary namespace keeps its incoming
score and evidence. Engine, embedding and storage errors fail the request rather
than returning an unreranked page. The rank floor compares the final score,
including fallback scores, and is not a calibrated relevance threshold.

Coordinated search applies the same stage after backend fusion. All
entity-serving backends must have the same default engine identity and dimensions;
an incompatible topology refuses reranking instead of comparing unrelated vector
spaces. Each candidate is scored in its owning backend. Ordinary search remains
available for such topologies without `rerank=true`.
