use std::sync::Arc;

use khive_score::DeterministicScore;
use khive_storage::{
    StorageCapability, StorageError, VectorMetadataFilter, VectorSearchHit, VectorSearchRequest,
    VectorStore, VectorStoreCapabilities,
};
use khive_types::SubstrateKind;
use uuid::Uuid;

use crate::{KhiveRuntime, NamespaceToken, RuntimeError, RuntimeResult};

struct PreparedVectorSearch {
    engine: String,
    embedding: Vec<f32>,
    filtered_store: Option<Arc<dyn VectorStore>>,
}

#[cfg(test)]
tokio::task_local! {
    pub(super) static ENTITY_FILTER_STORE_DOUBLE: Arc<dyn VectorStore>;
}

#[cfg(test)]
tokio::task_local! {
    pub(super) static ENTITY_FILTER_CAPABILITIES_DOUBLE: VectorStoreCapabilities;
}

impl KhiveRuntime {
    /// The vector stage of hybrid entity search, scoped to the primary namespace.
    /// Entity kind and type selectors restrict the candidate window on supported stores.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn hybrid_vector_stage(
        &self,
        token: &NamespaceToken,
        query_text: &str,
        query_vector: Option<Vec<f32>>,
        candidates: u32,
        filter: Option<VectorMetadataFilter>,
        vector_similarity_floor: Option<f64>,
        tolerate_vector_error: bool,
    ) -> RuntimeResult<(Vec<VectorSearchHit>, Option<String>)> {
        khive_storage::await_request_read_phase("hybrid_search.vector", async {
            let mut vector_error: Option<String> = None;
            let requires_entity_filter = filter.as_ref().is_some_and(|filter| !filter.is_empty());
            let run_vector = query_vector.is_some() || !self.default_embedder_name().is_empty();
            let mut profile = if run_vector {
                super::search_profile::span(super::search_profile::Stage::Vector)
            } else {
                None
            };
            let mut vector_hits = if run_vector {
                crate::search_audit::record(crate::search_audit::SearchArm::Vector);
                match self
                    .vector_search_with_filter(
                        token,
                        query_vector,
                        Some(query_text),
                        candidates,
                        Some(SubstrateKind::Entity),
                        filter,
                    )
                    .await
                {
                    Ok(hits) => hits,
                    Err(e)
                        if tolerate_vector_error
                            && !(requires_entity_filter && is_vector_unsupported(&e)) =>
                    {
                        khive_storage::ensure_request_read_active("hybrid_search.vector")?;
                        vector_error = Some(e.to_string());
                        Vec::new()
                    }
                    Err(e) => return Err(e),
                }
            } else {
                Vec::new()
            };
            if let Some(cosine_floor) = vector_similarity_floor {
                // Vector store scores use canonical cosine similarity (`1 - distance`),
                // so the caller's raw-cosine floor is already on the comparison scale.
                let score_floor = DeterministicScore::from_f64(cosine_floor);
                vector_hits.retain(|hit| hit.score >= score_floor);
            }
            if vector_error.is_none() {
                super::search_profile::complete(&mut profile);
            }
            Ok((vector_hits, vector_error))
        })
        .await?
    }

    /// Search one configured embedding space using a raw vector or query text.
    ///
    /// This compatibility API selects the configured default (the first configured
    /// peer). It never infers a space from vector dimensions or falls through to
    /// another engine. Use [`Self::vector_search_in`] to name the space explicitly.
    pub async fn vector_search(
        &self,
        token: &NamespaceToken,
        query_embedding: Option<Vec<f32>>,
        query_text: Option<&str>,
        top_k: u32,
        kind: Option<SubstrateKind>,
    ) -> RuntimeResult<Vec<VectorSearchHit>> {
        self.vector_search_with_filter(token, query_embedding, query_text, top_k, kind, None)
            .await
    }

    fn default_vector_search_engine(
        &self,
        query_embedding: Option<&[f32]>,
        query_text: Option<&str>,
    ) -> RuntimeResult<&str> {
        validate_query_input(query_embedding, query_text)?;
        let mut profile =
            super::search_profile::span(super::search_profile::Stage::ModelResolution);
        let engine = self.require_default_embedder()?;
        super::search_profile::complete(&mut profile);
        Ok(engine)
    }

    async fn vector_search_with_filter(
        &self,
        token: &NamespaceToken,
        query_embedding: Option<Vec<f32>>,
        query_text: Option<&str>,
        top_k: u32,
        kind: Option<SubstrateKind>,
        filter: Option<VectorMetadataFilter>,
    ) -> RuntimeResult<Vec<VectorSearchHit>> {
        let engine = self.default_vector_search_engine(query_embedding.as_deref(), query_text)?;
        self.vector_search_in_with_filter(
            token,
            engine,
            query_embedding,
            query_text,
            top_k,
            kind,
            filter,
        )
        .await
    }

    /// Search exactly the named engine's space, even when another engine has the
    /// same dimensions. Built-in aliases resolve to their canonical model name.
    ///
    /// A supplied vector avoids embedding. Otherwise the named query embedder is
    /// invoked with the caller's token. Unknown/excluded engines, wrong dimensions
    /// and nonfinite coordinates refuse even when `top_k` is zero.
    /// Entity queries exclude knowledge-atom vectors before their candidate window.
    // REASON: preserve vector_search's arguments while adding an explicit engine identity.
    #[allow(clippy::too_many_arguments)]
    pub async fn vector_search_in(
        &self,
        token: &NamespaceToken,
        engine: &str,
        query_embedding: Option<Vec<f32>>,
        query_text: Option<&str>,
        top_k: u32,
        kind: Option<SubstrateKind>,
    ) -> RuntimeResult<Vec<VectorSearchHit>> {
        self.vector_search_in_with_filter(
            token,
            engine,
            query_embedding,
            query_text,
            top_k,
            kind,
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn vector_search_in_with_filter(
        &self,
        token: &NamespaceToken,
        engine: &str,
        query_embedding: Option<Vec<f32>>,
        query_text: Option<&str>,
        top_k: u32,
        kind: Option<SubstrateKind>,
        filter: Option<VectorMetadataFilter>,
    ) -> RuntimeResult<Vec<VectorSearchHit>> {
        let requires_entity_filter = filter.as_ref().is_some_and(|filter| !filter.is_empty());
        let PreparedVectorSearch {
            engine,
            embedding,
            filtered_store,
        } = self
            .prepare_vector_search_embedding(
                token,
                engine,
                query_embedding,
                query_text,
                requires_entity_filter,
            )
            .await?;
        let hits = {
            let mut profile =
                super::search_profile::span(super::search_profile::Stage::VectorStore);
            let request = VectorSearchRequest {
                query_vectors: vec![embedding],
                top_k,
                namespace: Some(token.namespace().as_str().to_owned()),
                kind,
                embedding_model: None,
                filter,
                backend_hints: entity_vector_backend_hints(kind),
            };
            let hits = if let Some(store) = filtered_store {
                store
                    .search_with_filter(&request, &VectorMetadataFilter::default())
                    .await
            } else {
                self.vectors_for_model(token, &engine)?
                    .search(request)
                    .await
            };
            if hits.is_ok() {
                super::search_profile::complete(&mut profile);
            }
            hits
        };
        crate::usage::count(crate::usage::UsageUnit::VectorPasses, 1);
        hits.map_err(RuntimeError::from)
    }

    pub(super) async fn prepare_per_kind_query_embedding(
        &self,
        token: &NamespaceToken,
        query_vector: Option<Vec<f32>>,
        query_text: &str,
    ) -> RuntimeResult<Option<Vec<f32>>> {
        if query_vector.is_none() && self.default_embedder_name().is_empty() {
            return Ok(None);
        }
        khive_storage::await_request_read_phase("hybrid_search.vector", async {
            let engine =
                self.default_vector_search_engine(query_vector.as_deref(), Some(query_text))?;
            let prepared = self
                .prepare_vector_search_embedding(
                    token,
                    engine,
                    query_vector,
                    Some(query_text),
                    true,
                )
                .await?;
            Ok(Some(prepared.embedding))
        })
        .await?
    }

    async fn prepare_vector_search_embedding(
        &self,
        token: &NamespaceToken,
        engine: &str,
        query_embedding: Option<Vec<f32>>,
        query_text: Option<&str>,
        requires_entity_filter: bool,
    ) -> RuntimeResult<PreparedVectorSearch> {
        validate_query_input(query_embedding.as_deref(), query_text)?;
        let (engine, dimensions) = {
            let mut profile =
                super::search_profile::span(super::search_profile::Stage::ModelMetadata);
            let metadata = self.vector_model_metadata(engine)?;
            super::search_profile::complete(&mut profile);
            metadata
        };
        if let Some(vector) = query_embedding.as_deref() {
            validate_vector(&engine, dimensions, vector, "vec_search")?;
        }
        // Establish support before an embedder error can enter outcome-only tolerance.
        let filtered_store = if requires_entity_filter {
            let store = self.vectors_for_model(token, &engine)?;
            #[cfg(test)]
            let store = ENTITY_FILTER_STORE_DOUBLE
                .try_with(Arc::clone)
                .unwrap_or(store);
            let capabilities = store.capabilities();
            #[cfg(test)]
            let capabilities_override = ENTITY_FILTER_CAPABILITIES_DOUBLE
                .try_with(Clone::clone)
                .ok();
            #[cfg(test)]
            let capabilities = capabilities_override.as_ref().unwrap_or(capabilities);
            require_entity_filter(capabilities)?;
            Some(store)
        } else {
            None
        };
        let embedding = match query_embedding {
            Some(vector) => vector,
            None => {
                let mut profile =
                    super::search_profile::span(super::search_profile::Stage::Embedding);
                let text = query_text.ok_or_else(missing_query)?;
                let embedding = self
                    .embed_query_with_model_for_token(token, &engine, text)
                    .await?;
                super::search_profile::complete(&mut profile);
                validate_vector(&engine, dimensions, &embedding, "vec_search")?;
                embedding
            }
        };
        Ok(PreparedVectorSearch {
            engine,
            embedding,
            filtered_store,
        })
    }

    /// Exact entity KNN in the configured default (first configured peer) space.
    /// Use [`Self::knn_in`] when the query vector belongs to a named engine.
    pub async fn knn(
        &self,
        token: &NamespaceToken,
        query_vector: Vec<f32>,
        top_k: u32,
    ) -> RuntimeResult<Vec<VectorSearchHit>> {
        let engine = self.require_default_embedder()?;
        self.knn_in(token, engine, query_vector, top_k).await
    }

    /// Exact entity KNN in the named engine's space and token namespace.
    /// Unknown/excluded names and invalid vectors refuse before search, including
    /// zero-result requests. No embedding service is instantiated for this API.
    /// Knowledge-atom vectors do not consume the entity candidate window.
    pub async fn knn_in(
        &self,
        token: &NamespaceToken,
        engine: &str,
        query_vector: Vec<f32>,
        top_k: u32,
    ) -> RuntimeResult<Vec<VectorSearchHit>> {
        let (engine, dimensions) = self.vector_model_metadata(engine)?;
        validate_vector(&engine, dimensions, &query_vector, "vec_search")?;
        Ok(self
            .vectors_for_model(token, &engine)?
            .search(VectorSearchRequest {
                query_vectors: vec![query_vector],
                top_k,
                namespace: Some(token.namespace().as_str().to_owned()),
                kind: Some(SubstrateKind::Entity),
                embedding_model: None,
                filter: None,
                backend_hints: entity_vector_backend_hints(Some(SubstrateKind::Entity)),
            })
            .await?)
    }

    /// Score only the supplied entity candidates in the configured default
    /// (first configured peer) space. Use [`Self::rerank_in`] for a named space.
    pub async fn rerank(
        &self,
        token: &NamespaceToken,
        query_vector: &[f32],
        candidate_ids: &[Uuid],
        top_k: u32,
    ) -> RuntimeResult<Vec<VectorSearchHit>> {
        let engine = self.require_default_embedder()?;
        self.rerank_in(token, engine, query_vector, candidate_ids, top_k)
            .await
    }

    /// Score only the supplied entity candidates in the named engine's space.
    ///
    /// Missing or out-of-scope vectors are omitted; equal scores use ascending
    /// IDs and duplicate IDs yield one hit. The result limit applies after all
    /// candidates are scored. Unsupported storage propagates its capability error
    /// without falling back to namespace-wide search. Engine identity, dimensions
    /// and finite coordinates are checked even for empty candidates or zero limit.
    pub async fn rerank_in(
        &self,
        token: &NamespaceToken,
        engine: &str,
        query_vector: &[f32],
        candidate_ids: &[Uuid],
        top_k: u32,
    ) -> RuntimeResult<Vec<VectorSearchHit>> {
        let (engine, dimensions) = self.vector_model_metadata(engine)?;
        validate_vector(&engine, dimensions, query_vector, "score_candidates")?;
        let mut hits = self
            .vectors_for_model(token, &engine)?
            .score_candidates(query_vector, candidate_ids, Some(SubstrateKind::Entity))
            .await?;
        hits.truncate(top_k as usize);
        Ok(hits)
    }
}

fn require_entity_filter(capabilities: &VectorStoreCapabilities) -> RuntimeResult<()> {
    if !capabilities.supports_entity_filter {
        return Err(StorageError::Unsupported {
            capability: StorageCapability::Vectors,
            operation: "search_with_filter".into(),
            message: "authoritative entity vector filtering is unavailable on this backend".into(),
        }
        .into());
    }
    Ok(())
}

fn is_vector_unsupported(error: &RuntimeError) -> bool {
    matches!(
        error,
        RuntimeError::Storage(StorageError::Unsupported {
            capability: StorageCapability::Vectors,
            ..
        })
    )
}

// Atom vectors share the entity substrate tag but belong to knowledge retrieval.
// The fixed private SQLite hint excludes them before KNN cuts its candidate window.
fn entity_vector_backend_hints(kind: Option<SubstrateKind>) -> Option<serde_json::Value> {
    (kind == Some(SubstrateKind::Entity))
        .then(|| serde_json::json!({ "exclude_knowledge_atoms": true }))
}

fn missing_query() -> RuntimeError {
    RuntimeError::InvalidInput("vector search requires query_embedding or query_text".into())
}

fn validate_query_input(vector: Option<&[f32]>, text: Option<&str>) -> RuntimeResult<()> {
    if vector.is_none() {
        let text = text.ok_or_else(missing_query)?;
        if text.trim().is_empty() {
            return Err(RuntimeError::InvalidInput(
                "query_text must not be empty".into(),
            ));
        }
    }
    Ok(())
}

fn validate_vector(
    engine: &str,
    dimensions: usize,
    vector: &[f32],
    operation: &'static str,
) -> RuntimeResult<()> {
    let message = if vector.len() != dimensions {
        Some(format!(
            "engine '{engine}' query has {} dims, expected {dimensions}",
            vector.len()
        ))
    } else {
        vector
            .iter()
            .position(|coordinate| !coordinate.is_finite())
            .map(|index| {
                format!("engine '{engine}' query has a nonfinite coordinate at index {index}")
            })
    };
    if let Some(message) = message {
        return Err(StorageError::InvalidInput {
            capability: StorageCapability::Vectors,
            operation: operation.into(),
            message,
        }
        .into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entity_capability_is_independent_of_legacy_generic_filtering() {
        for supports_filter in [false, true] {
            for supports_entity_filter in [false, true] {
                let capabilities = VectorStoreCapabilities {
                    supports_filter,
                    supports_entity_filter,
                    supports_batch_search: false,
                    supports_quantization: false,
                    supports_update: false,
                    supports_orphan_sweep: false,
                    supports_vector_read: false,
                    supports_multi_field: false,
                    max_dimensions: None,
                    index_kinds: Vec::new(),
                };
                match require_entity_filter(&capabilities) {
                    Ok(()) => assert!(supports_entity_filter),
                    Err(error) => {
                        assert!(!supports_entity_filter);
                        assert!(is_vector_unsupported(&error));
                    }
                }
            }
        }
    }
}
