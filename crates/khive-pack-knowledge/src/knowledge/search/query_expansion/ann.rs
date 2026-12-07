//! The ordinary eligibility/refill rule over a read-only, already-loaded ANN source.
use super::super::*;
use super::work;
use khive_runtime::ExpansionCharge;

pub(super) async fn retrieve(
    ctx: &SearchCtx<'_>,
    ann: &vamana::SharedAnn,
    query: &[f32],
) -> Option<Vec<ScoredHit>> {
    let key = vamana::AnnKey::new(ctx.ns, ctx.runtime.default_embedder_name());
    let target = ctx.fetch_limit.max(20);
    let mut requested = target;
    loop {
        let k = work::ann_window(requested).ok()?;
        work::charge(ExpansionCharge::NamespaceBackendCalls, 1).ok()?;
        let raw = vamana::search_loaded_read_only(ctx.runtime, ann, &key, query, k).await?;
        let exhausted = raw.len() < k;
        let mut seen = HashSet::new();
        let mut hits: Vec<_> = raw
            .into_iter()
            .filter(|(id, _)| seen.insert(*id))
            .map(|(id, score)| ScoredHit {
                id: id.to_string(),
                slug: String::new(),
                name: String::new(),
                content: None,
                tags: None,
                atom_embed_text: None,
                finalized: false,
                is_domain: false,
                status: None,
                score,
                provenance: ScoreProvenance::ann(),
            })
            .collect();
        let mut stale = HashSet::new();
        let failed = super::super::hydration::hydrate_empty_hits_recording(
            ctx.runtime,
            ctx.ns,
            &mut hits,
            &mut stale,
        )
        .await;
        if failed != 0 || !work::active() {
            return None;
        }
        filter_hits_by_status(&mut hits, ctx.statuses, ctx.exclude_statuses);
        filter_hits_by_type(&mut hits, ctx.type_filter);
        if hits.len() >= target || exhausted {
            hits.truncate(target);
            return Some(hits);
        }
        requested = requested.checked_mul(2)?;
    }
}
