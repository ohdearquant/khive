//! Opt-in D9 retrieval. A saved canonical baseline is never reconstructed on fallback.
use khive_retrieval::query_variants::{merge_query_variants, VariantRankedList};
use khive_runtime::{ExpansionCharge, ExpansionScope, QueryExpansionRequest};
use tokio_util::sync::CancellationToken;

use super::super::{
    matching,
    scoring::{load_candidates_from_atoms, Candidate},
};
use super::*;

mod ann;
pub(crate) mod work;

pub(super) struct OriginalTrace {
    pub(super) raw_query: String,
    pub(super) lexical_ids: Vec<Uuid>,
    pub(super) ann_ids: Vec<Uuid>,
    pub(super) hits: Vec<ScoredHit>,
    pub(super) lexical_state: LexicalCandidateState,
}

pub(super) fn ids(hits: &[ScoredHit]) -> Vec<Uuid> {
    hits.iter()
        .filter_map(|hit| Uuid::parse_str(&hit.id).ok())
        .collect()
}

struct VariantTrace {
    variant_id: u8,
    hits: Vec<ScoredHit>,
    ranked_ids: Vec<Uuid>,
    lexical_ids: Vec<Uuid>,
    ann_ids: Vec<Uuid>,
}

impl VariantTrace {
    fn ranked(&self) -> VariantRankedList<'_> {
        VariantRankedList {
            variant_id: self.variant_id,
            ranked_ids: &self.ranked_ids,
            lexical_ids: &self.lexical_ids,
            ann_ids: &self.ann_ids,
        }
    }
}

pub(super) async fn expand(
    runtime: &KhiveRuntime,
    token: &NamespaceToken,
    params: Value,
    ann: &vamana::SharedAnn,
    baseline: Value,
    trace: Option<OriginalTrace>,
) -> Result<Value, RuntimeError> {
    let p: SearchParams = deser(params)?;
    // D9 needs one final original+candidate batch. Do not override a caller's
    // disabled rerank or initialize a provider for a lane that cannot finish.
    if !p.rerank.unwrap_or(true) || runtime.default_embedder_name().is_empty() {
        return Ok(baseline);
    }
    let Some(trace) = trace else {
        return Ok(baseline);
    };
    let original_query = trace.raw_query.clone();
    let rt = runtime.clone();
    let token = token.clone();
    let ann = ann.clone();
    let expanded = runtime
        .with_query_expansion(
            QueryExpansionRequest {
                original_query: &original_query,
                parent_deadline: None,
                parent_cancel: CancellationToken::new(),
            },
            move |scope| {
                // Keep the retrieval frame behind a heap boundary inside the
                // supervisor's task-local deadline and settlement scopes.
                Box::pin(async move {
                    let limits = scope.limits.clone();
                    work::scope(
                        &limits,
                        scope.deadline,
                        scope.cancel.clone(),
                        Box::pin(expanded(&rt, &token, &ann, p, trace, scope)),
                    )
                    .await
                })
            },
        )
        .await;
    match expanded {
        Ok(Some(value)) => Ok(value),
        Ok(None) => Ok(baseline),
        Err(_) => Err(khive_storage::StorageError::Timeout {
            operation: "knowledge.search".into(),
        }
        .into()),
    }
}

async fn expanded(
    runtime: &KhiveRuntime,
    token: &NamespaceToken,
    ann: &vamana::SharedAnn,
    p: SearchParams,
    original: OriginalTrace,
    scope: ExpansionScope,
) -> Option<Value> {
    let variants = scope.variants.variants();
    let generated = variants.len().checked_sub(1)?;
    if generated == 0 {
        return None;
    }
    // Reserve the entire n query + one final batch budget before any generated
    // retrieval. No generated lane may borrow the final scoring call.
    work::charge(ExpansionCharge::EmbeddingCalls, generated.checked_add(1)?).ok()?;
    let limits = scope.limits.variant_limits().ok()?;
    let statuses = status_values(p.status.as_ref());
    let explicit_exclude = p
        .exclude_status
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty());
    let excludes = if !statuses.is_empty() {
        vec![]
    } else if let Some(exclude) = explicit_exclude {
        vec![exclude]
    } else if p.include_drafts.unwrap_or(false) {
        vec!["deprecated"]
    } else {
        vec!["draft", "deprecated"]
    };
    let weights = Weights::from_opts(&p);
    let ns = token.namespace().as_str();
    let term_budget = FtsTermBudget::new();
    let ctx = SearchCtx {
        runtime,
        ns,
        role: p.role.as_deref(),
        type_filter: p.kind.as_deref(),
        min_score: p.min_score.unwrap_or(0.0).min(0.0) as f32,
        w: &weights,
        fetch_limit: 100,
        statuses: &statuses,
        exclude_statuses: &excludes,
        term_budget: &term_budget,
    };
    let mut traces = vec![VariantTrace {
        variant_id: 0,
        ranked_ids: ids(&original.hits),
        hits: original.hits,
        lexical_ids: original.lexical_ids,
        ann_ids: original.ann_ids,
    }];
    for (index, variant) in variants.iter().skip(1).enumerate() {
        work::begin_variant(
            work::quota(scope.limits.extra_fts_rows, generated, index),
            work::quota(scope.limits.extra_ann_raw_candidates, generated, index),
        );
        let atoms = super::lexical::fetch_expansion_fts_candidates(&ctx, &variant.text)
            .await
            .ok()?;
        if !work::active() {
            return None;
        }
        let candidates = load_candidates_from_atoms(&atoms, ctx.type_filter);
        let mut hits = super::search_core::score_candidates(
            &ctx,
            &variant.text,
            &candidates,
            LexicalCandidateState::Matched,
        );
        let lexical_ids = ids(&hits);
        work::charge(ExpansionCharge::EmbeddingCalls, 0).ok()?;
        let query = runtime.embed_query(&variant.text).await.ok()?;
        if !work::active() {
            return None;
        }
        let ann_hits = ann::retrieve(&ctx, ann, &query).await?;
        let ann_ids = ids(&ann_hits);
        if !ann_hits.is_empty() {
            fuse_ann_hits(&mut hits, &ann_hits, ctx.min_score);
        }
        filter_hits_by_status(&mut hits, &statuses, &excludes);
        filter_hits_by_type(&mut hits, ctx.type_filter);
        traces.push(VariantTrace {
            variant_id: variant.id,
            ranked_ids: ids(&hits),
            hits,
            lexical_ids,
            ann_ids,
        });
    }
    let ranked: Vec<_> = traces.iter().map(VariantTrace::ranked).collect();
    let admitted = merge_query_variants(&scope.variants, &ranked, &limits).ok()??;
    let mut by_id: HashMap<Uuid, ScoredHit> = HashMap::new();
    for trace in &traces {
        for hit in &trace.hits {
            let id = Uuid::parse_str(&hit.id).ok()?;
            by_id
                .entry(id)
                .and_modify(|old| old.provenance.merge_sources(hit.provenance))
                .or_insert_with(|| hit.clone());
        }
    }
    let selected: Vec<ScoredHit> = admitted
        .iter()
        .map(|hit| by_id.remove(&hit.id))
        .collect::<Option<_>>()?;
    let candidates: Vec<_> = selected.iter().map(candidate).collect();
    let mut hits = super::search_core::score_candidates(
        &SearchCtx {
            fetch_limit: scope.limits.max_fused_candidates,
            ..ctx
        },
        &original.raw_query,
        &candidates,
        LexicalCandidateState::Matched,
    );
    let sources: HashMap<_, _> = selected
        .iter()
        .map(|hit| (&hit.id, hit.provenance))
        .collect();
    for hit in &mut hits {
        hit.provenance = *sources.get(&hit.id)?;
    }
    if hits.is_empty() {
        return None;
    }
    let texts: Vec<_> = hits
        .iter()
        .map(|hit| {
            hit.atom_embed_text.clone().unwrap_or_else(|| {
                atom_embed_text_fields(
                    &hit.name,
                    hit.content.as_deref().unwrap_or(""),
                    hit.tags.as_deref().unwrap_or("[]"),
                )
            })
        })
        .collect();
    work::charge(ExpansionCharge::EmbeddingCalls, 0).ok()?;
    // A fresh cache forces the single batch to contain original query at index
    // zero followed by every candidate, <=128 inputs by the validated cap.
    let cosines = embed_cosine_scores(
        runtime,
        &original.raw_query,
        &mut QueryEmbeddingCache::default(),
        &texts,
    )
    .await
    .ok()??;
    super::rerank::blend_and_rank(&mut hits, cosines, p.rerank_alpha.unwrap_or(0.7) as f32);
    let mut out = super::finish::finish_search(
        runtime,
        ns,
        hits,
        super::finish::SearchFinish {
            allow_deprecated: deprecated_allowed_by_status_policy(&statuses, &excludes),
            min_score: p.min_score.unwrap_or(0.0) as f32,
            limit: p.limit.unwrap_or(10).clamp(1, 100),
            lexical_state: original.lexical_state,
            terms_truncated: term_budget.truncated(),
            rerank_provenance: Some(json!({"stored_vector_lookup": false,
            "candidates": texts.len(), "from_stored": 0, "embedded_fallback": texts.len()})),
            ann_unavailable: false,
            lexical_timeouts: Vec::new(),
            hydration_failures: 0,
        },
    )
    .await
    .ok()?;
    if !work::active() {
        return None;
    }
    let attribution: HashMap<_, _> = admitted
        .into_iter()
        .map(|hit| (hit.id, hit.variant_attribution))
        .collect();
    for result in out.get_mut("results")?.as_array_mut()? {
        let id = Uuid::parse_str(result.get("id")?.as_str()?).ok()?;
        result["variant_attribution"] = serde_json::to_value(attribution.get(&id)?).ok()?;
    }
    out["query_expansion"] =
        json!({"generator":scope.identity,"variants":scope.variants.variants()});
    Some(out)
}

fn candidate(hit: &ScoredHit) -> Candidate {
    Candidate {
        id: hit.id.clone(),
        slug: hit.slug.clone(),
        name_raw: hit.name.clone(),
        content_raw: hit.content.clone(),
        tags_raw: hit.tags.clone(),
        atom_embed_text: hit.atom_embed_text.clone(),
        status_raw: hit.status.clone(),
        finalized: hit.finalized,
        is_domain: hit.is_domain,
        name: matching::tokenize_field(&hit.name),
        tags: matching::tokenize_field(hit.tags.as_deref().unwrap_or("")),
        content: matching::tokenize_field(hit.content.as_deref().unwrap_or("")),
    }
}
