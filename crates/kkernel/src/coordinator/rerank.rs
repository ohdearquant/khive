//! Optional cosine scoring after backend fusion, before the final floor and cut.

use std::collections::HashMap;

use khive_pack_kg::handlers::{rerank_entity_candidates, ValidatedSearchRequest};
use khive_runtime::error::SearchReadSubstrate;
use khive_runtime::{BackendId, Namespace, RuntimeError, RuntimeResult, SearchHit};
use khive_score::cmp_desc_then_id;
use khive_types::SubstrateKind;

use super::{ensure_search_active, SubstrateCoordinator};

impl SubstrateCoordinator {
    pub(super) fn validate_rerank_spaces(
        &self,
        request: &ValidatedSearchRequest,
    ) -> RuntimeResult<()> {
        if !request.rerank() {
            return Ok(());
        }
        // Cosines from different named spaces cannot be compared. Validate the
        // complete participating entity topology before resolving any provider,
        // including the empty-result case. Note-only backends are irrelevant.
        let mut space = None;
        for entry in self
            .registry()
            .iter()
            .filter(|entry| entry.serves(SubstrateKind::Entity))
        {
            let current = entry
                .runtime
                .vector_model_metadata(entry.runtime.default_embedder_name())?;
            if space.as_ref().is_some_and(|previous| previous != &current) {
                return Err(RuntimeError::InvalidInput(
                    "rerank requires the same default embedding engine and dimensions on every entity backend".into(),
                ));
            }
            space = Some(current);
        }
        if space.is_none() {
            return Err(RuntimeError::Unconfigured("entity rerank backend".into()));
        }
        Ok(())
    }

    pub(super) async fn rerank_search_hits(
        &self,
        request: &ValidatedSearchRequest,
        namespace: &Namespace,
        extra_visible: &[Namespace],
        hits: &mut Vec<SearchHit>,
    ) -> RuntimeResult<()> {
        if !request.rerank() {
            return Ok(());
        }
        ensure_search_active()?;
        let mut groups: HashMap<BackendId, Vec<SearchHit>> = HashMap::new();
        let mut unlocated = Vec::new();
        for hit in hits.iter() {
            ensure_search_active()?;
            match self
                .locate_for_search(hit.entity_id, namespace, SearchReadSubstrate::Entity)
                .await?
            {
                Some(backend) => groups.entry(backend).or_default().push(hit.clone()),
                // Retain the existing hydration behavior for a concurrently
                // removed record; no guessed vector score is supplied.
                None => unlocated.push(hit.clone()),
            }
        }
        let mut scored = unlocated;
        for entry in self.registry().iter() {
            let Some(mut candidates) = groups.remove(&entry.id) else {
                continue;
            };
            ensure_search_active()?;
            let contextualize = |error: RuntimeError| {
                error.with_search_read_context(entry.id.clone(), SearchReadSubstrate::Entity)
            };
            let token = entry
                .runtime
                .authorize_with_visibility(namespace.clone(), extra_visible.to_vec())
                .map_err(contextualize)?;
            rerank_entity_candidates(&entry.runtime, &token, request.query(), &mut candidates)
                .await
                .map_err(contextualize)?;
            scored.extend(candidates);
        }
        ensure_search_active()?;
        scored.sort_by(|a, b| cmp_desc_then_id(a.score, &a.entity_id, b.score, &b.entity_id));
        *hits = scored;
        Ok(())
    }
}
