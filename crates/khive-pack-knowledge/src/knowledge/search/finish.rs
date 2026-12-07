//! The existing Knowledge final policy and canonical response assembly.
use super::*;

pub(super) struct SearchFinish {
    pub(super) allow_deprecated: bool,
    pub(super) min_score: f32,
    pub(super) limit: usize,
    pub(super) lexical_state: LexicalCandidateState,
    pub(super) terms_truncated: bool,
    pub(super) rerank_provenance: Option<Value>,
    pub(super) ann_unavailable: bool,
    pub(super) lexical_timeouts: Vec<LexicalTimeout>,
    pub(super) hydration_failures: usize,
}

pub(super) async fn finish_search(
    runtime: &KhiveRuntime,
    ns: &str,
    mut hits: Vec<ScoredHit>,
    settings: SearchFinish,
) -> Result<Value, RuntimeError> {
    let SearchFinish {
        allow_deprecated,
        min_score,
        limit,
        lexical_state,
        terms_truncated,
        rerank_provenance,
        ann_unavailable,
        lexical_timeouts,
        hydration_failures,
    } = settings;
    apply_status_multipliers(&mut hits, allow_deprecated);
    let (atom_weights, atom_weights_unavailable) =
        apply_atom_weights(runtime.sql().as_ref(), ns, &mut hits).await;
    enforce_min_score_floor(&mut hits, min_score);
    hits.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.slug.cmp(&b.slug))
    });
    hits.truncate(limit);

    let atom_ids: Vec<String> = hits
        .iter()
        .filter(|hit| !hit.is_domain)
        .map(|hit| hit.id.clone())
        .collect();
    let mut body_lines_timed_out = false;
    let body_line_counts = if khive_storage::request_read_is_cancelled() {
        None
    } else {
        if !atom_ids.is_empty() {
            query_expansion::work::charge(
                khive_runtime::ExpansionCharge::NamespaceBackendCalls,
                1,
            )?;
            query_expansion::work::charge(
                khive_runtime::ExpansionCharge::RowHydrations,
                atom_ids.len(),
            )?;
        }
        match load_atom_body_line_counts(runtime, ns, &atom_ids).await? {
            Some(counts) => Some(counts),
            None => {
                body_lines_timed_out = true;
                None
            }
        }
    };

    let results: Vec<Value> = hits
        .iter()
        .map(|h| {
            let atom_weight = if h.is_domain {
                1.0
            } else {
                Uuid::parse_str(&h.id)
                    .ok()
                    .and_then(|id| atom_weights.get(&id).copied())
                    .unwrap_or(1.0)
            };
            let body_lines = if h.is_domain {
                None
            } else {
                body_line_counts
                    .as_ref()
                    .and_then(|counts| counts.get(&h.id).copied())
            };
            json!({
                "id": h.id,
                "slug": h.slug,
                "name": h.name,
                "content": h.content,
                "body_lines": body_lines,
                "tags": h.tags,
                "status": h.status,
                "finalized": h.finalized,
                "kind": if h.is_domain { "domain" } else { "atom" },
                "score": h.score,
                "atom_weight": atom_weight,
                "score_provenance": h.provenance.to_json(),
            })
        })
        .collect();
    let count = results.len();

    let mut out = json!({
        "results": results,
        "total": count,
        "candidate_provenance": {
            "lexical": lexical_state.as_str(),
            "fallback": candidate_fallback(&hits),
            "terms_truncated": terms_truncated,
        },
    });
    if let Some(provenance) = rerank_provenance {
        out["rerank_provenance"] = provenance;
    }
    if ann_unavailable {
        out["ann_unavailable"] = json!(true);
    }
    attach_lexical_timeout_degradation(&mut out, &lexical_timeouts);
    if body_lines_timed_out {
        attach_body_lines_timeout_degradation(&mut out);
    }
    attach_hydration_degradation(&mut out, hydration_failures);
    if let Some(reason) = atom_weights_unavailable {
        if !out.get("degraded").is_some_and(Value::is_object) {
            out["degraded"] = json!({});
        }
        out["degraded"]["atom_weights_unavailable"] = json!(reason);
    }
    // The lexical stage's own budget no longer implies the request
    // deadline is spent (issue #1930 Amendment 2), so this last check
    // re-reads the live ambient deadline rather than the stage-local
    // flags: skip only when the request has actually stopped, never a
    // verb-level error for a degradation already reported above.
    if !khive_storage::request_read_is_cancelled() {
        khive_storage::ensure_request_read_active("knowledge.search")?;
    }
    Ok(out)
}

pub(super) async fn apply_atom_weights(
    sql: &dyn khive_storage::SqlAccess,
    namespace: &str,
    hits: &mut [super::ScoredHit],
) -> (HashMap<Uuid, f32>, Option<&'static str>) {
    use khive_retrieval::persist::PersistError;
    use khive_storage::{RequestReadStopReason, StorageError};

    let atom_ids: Vec<_> = hits
        .iter()
        .filter(|hit| !hit.is_domain)
        .filter_map(|hit| Uuid::parse_str(&hit.id).ok())
        .collect();
    if atom_ids.is_empty() {
        return (HashMap::new(), None);
    }
    if query_expansion::work::charge(khive_runtime::ExpansionCharge::NamespaceBackendCalls, 1)
        .and_then(|()| {
            query_expansion::work::charge(
                khive_runtime::ExpansionCharge::RowHydrations,
                atom_ids.len(),
            )
        })
        .is_err()
    {
        return (HashMap::new(), Some("timeout"));
    }
    let outcome = query_expansion::work::read_phase(
        "knowledge.atom_weights",
        khive_retrieval::weights::batch_load_weights(sql, namespace, &atom_ids),
    )
    .await;
    let weights = match outcome {
        Ok(Ok(weights)) => weights,
        refused => {
            let reason = match khive_storage::capture_request_read_context().stop_reason() {
                Some(RequestReadStopReason::Cancelled) => "cancelled",
                Some(RequestReadStopReason::Deadline) => "timeout",
                None => match refused {
                    Err(StorageError::Timeout { .. } | StorageError::AdmissionTimeout { .. })
                    | Ok(Err(PersistError::Storage(
                        StorageError::Timeout { .. } | StorageError::AdmissionTimeout { .. },
                    ))) => "timeout",
                    _ => "storage",
                },
            };
            return (HashMap::new(), Some(reason));
        }
    };
    for hit in hits.iter_mut().filter(|hit| !hit.is_domain) {
        let weight = Uuid::parse_str(&hit.id)
            .ok()
            .and_then(|id| weights.get(&id).copied())
            .unwrap_or(1.0);
        hit.score *= weight;
    }
    (weights, None)
}
