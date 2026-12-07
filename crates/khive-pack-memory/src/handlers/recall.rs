//! Handler for `memory.recall` — the main retrieval pipeline.
//! See `crates/khive-pack-memory/docs/api/recall-pipeline.md`.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use crate::recall_feedback::{on_recall_hit, on_recall_miss};

use serde_json::{json, Value};
use uuid::Uuid;

use khive_brain_core::{compute_query_class, PackTunable, ServeAttribution};
use khive_fusion::FusionStrategy;
use khive_runtime::audit_batch::{AuditBatchControl, AuditProducer, PreparedAuditRow};
use khive_runtime::presentation::{project_row_fields, validate_projection_fields};
use khive_runtime::{
    micros_to_iso, EventAttribution, KhiveRuntime, Namespace, NamespaceToken, RequestIdentity,
    Resolved, RuntimeError, SearchSource, VerbRegistry,
};
use khive_storage::types::{Direction, NeighborQuery};
use khive_storage::EdgeRelation;
use khive_types::{Details, KhiveError};

use crate::config::{CompositeFactors, RecallConfig, ScoreBreakdown};
use crate::rerank::{weighted_rerank, RerankFeatures};
use crate::scoring::{
    calculate_score, calculate_score_factors, contains_cjk, extract_entity_candidates,
    normalize_min_score, normalize_rank_fusion_scores, normalize_rrf_scores, ScoreInput,
    ScoringConfig,
};
use crate::MemoryPack;

use super::common::{
    compute_score_for_recall, deser, fuse_for_query, make_pipeline, note_has_any_tag,
    note_matches_tags, plog, plog_n, recall_candidate_count, to_json, validate_memory_type,
    RecallCandidateParams, RecallCandidateSet, RecallLegs, RecallParams, RecallStageTimings,
    TextSnippetPolicy, DEFAULT_DECAY_EPISODIC, DEFAULT_DECAY_SEMANTIC, DEFAULT_SALIENCE_EPISODIC,
    DEFAULT_SALIENCE_SEMANTIC, PROF_CID, RECALL_CALL_ID, RECALL_SLOW_THRESHOLD_MS,
};

const RECALL_PROJECTION_FIELDS: &[&str] = &[
    "id",
    "full_id",
    "name",
    "score",
    "rank_score",
    "raw_score",
    "content",
    "salience",
    "decay_factor",
    "memory_type",
    "created_at",
    "namespace",
    "tags",
    "properties",
    "hidden_incoming_edges",
    "source_id",
    "breakdown",
    "served_by_profile_id",
    "serve_attribution",
    "degraded",
    "degraded_reason",
    "truncated",
];
const RECALL_STATUS_FIELDS: &[&str] = &["degraded", "degraded_reason", "truncated"];

fn project_recall_hit(row: Value, fields: Option<&[String]>) -> Value {
    let Some(fields) = fields else {
        return row;
    };
    let markers: Vec<_> = RECALL_STATUS_FIELDS
        .iter()
        .filter_map(|key| {
            row.get(*key)
                .map(|value| ((*key).to_string(), value.clone()))
        })
        .collect();
    let mut projected = project_row_fields(row, Some(fields), &[]);
    let object = projected
        .as_object_mut()
        .expect("projection returns an object");
    // These three recall diagnostics describe actual serving conditions. Even
    // explicitly selecting an absent marker must not manufacture a null marker.
    for key in RECALL_STATUS_FIELDS {
        object.remove(*key);
    }
    object.extend(markers);
    projected
}

fn compare_rank_scores_desc(left: f32, right: f32) -> std::cmp::Ordering {
    khive_score::cmp_desc_then_id_f32(left, &(), right, &())
}

fn checked_token_budget_chars(scoring_cfg: &ScoringConfig) -> Result<usize, RuntimeError> {
    if scoring_cfg.default_token_budget == 0 {
        return Err(RuntimeError::InvalidInput(
            "memory.recall config.scoring.default_token_budget must be greater than zero"
                .to_string(),
        ));
    }
    if scoring_cfg.chars_per_token == 0 {
        return Err(RuntimeError::InvalidInput(
            "memory.recall config.scoring.chars_per_token must be greater than zero".to_string(),
        ));
    }
    scoring_cfg
        .default_token_budget
        .checked_mul(scoring_cfg.chars_per_token)
        .ok_or_else(|| {
            RuntimeError::InvalidInput(
                "memory.recall effective character budget overflows platform size".to_string(),
            )
        })
}

fn emit_slow_recall_warning(
    total_ms: u64,
    timings: &RecallStageTimings,
    result_count: usize,
    query_bytes: usize,
    ann_degraded: bool,
    budget_capped: bool,
    is_verbose: bool,
) {
    if total_ms < RECALL_SLOW_THRESHOLD_MS {
        return;
    }
    tracing::warn!(
        total_ms,
        threshold_ms = RECALL_SLOW_THRESHOLD_MS,
        embed_ms = timings.embed_ms(),
        embed_attempted = timings.embed_attempted(),
        fts_ms = timings.fts_ms(),
        fts_attempted = timings.fts_attempted(),
        ann_ms = timings.ann_ms(),
        ann_attempted = timings.ann_attempted(),
        fresh_tail_ms = timings.fresh_tail_ms(),
        fresh_tail_attempted = timings.fresh_tail_attempted(),
        hydrate_ms = timings.hydrate_ms(),
        hydrate_attempted = timings.hydrate_attempted(),
        result_count,
        query_bytes,
        ann_degraded,
        budget_capped,
        is_verbose,
        "memory.recall exceeded slow-request threshold"
    );
}

/// One retrieval round of the `include_timings` report: the round's stage
/// times plus what it gathered and how many gathered rows could survive.
fn retrieval_round_report(
    candidate_limit: u32,
    candidates: &RecallCandidateSet,
    hydrated: usize,
    eligible: usize,
    hydrate_elapsed: Duration,
) -> Value {
    let mut timings = candidates.timings;
    timings.add_hydration(hydrate_elapsed);
    let mut report = timings.stage_report();
    report["candidate_limit"] = json!(candidate_limit);
    report["text_hits"] = json!(candidates.text_hits.len());
    report["vector_hits"] = json!(candidates
        .vector_hits_per_model
        .iter()
        .map(|(_, hits)| hits.len())
        .sum::<usize>());
    report["hydrated"] = json!(hydrated);
    report["eligible"] = json!(eligible);
    report
}

fn with_response_metadata(
    response: Value,
    timings_report: Option<&Value>,
    recall_start: Instant,
    include_result_status: bool,
    limit_truncated: bool,
) -> Value {
    let mut response = if response.is_array() && (include_result_status || timings_report.is_some())
    {
        json!({ "results": response })
    } else {
        response
    };
    if let Some(envelope) = response.as_object_mut() {
        envelope.insert("limit_truncated".to_string(), json!(limit_truncated));
        if let Some(report) = timings_report {
            let mut timings = report.clone();
            timings["total_us"] =
                json!(u64::try_from(recall_start.elapsed().as_micros()).unwrap_or(u64::MAX));
            envelope.insert("timings".to_string(), timings);
        }
    }
    response
}

async fn load_brain_profile(
    registry: &VerbRegistry,
    token: &NamespaceToken,
    profile_id: &str,
) -> Result<Value, RuntimeError> {
    // Boxed so the recall future holds a pointer rather than the whole
    // dispatch future, which grows with the runtime.
    Box::pin(registry.dispatch_with_identity(
        "brain.profile",
        json!({
            "namespace": token.namespace().as_str(),
            "profile_id": profile_id,
        }),
        Some(RequestIdentity::from_token(token)),
    ))
    .await
}

fn reject_archived_brain_profile(response: &Value, profile_id: &str) -> Result<(), RuntimeError> {
    if response.get("lifecycle").and_then(Value::as_str) == Some("archived") {
        return Err(RuntimeError::InvalidInput(format!(
            "profile_id {profile_id:?} is archived and cannot serve memory.recall"
        )));
    }
    Ok(())
}

fn freshness_unmet(models: &[String]) -> RuntimeError {
    let mut failed = models.to_vec();
    failed.sort();
    failed.dedup();
    KhiveError::unavailable(format!(
        "freshness_unmet: memory.recall could not prove visibility for models {}",
        failed.join(", ")
    ))
    .with_details(Details::new_owned([
        ("reason", "freshness_unmet".to_string()),
        ("failed_models", failed.join(",")),
    ]))
    .into()
}

fn session_attempt_deadline(
    first_attempt: bool,
    wait_end: Instant,
    attempt_deadline: Instant,
) -> Instant {
    if first_attempt {
        attempt_deadline
    } else {
        attempt_deadline.min(wait_end)
    }
}

// Own the completion record so early returns and cancelled futures cannot skip it.
struct RecallProfileTotal {
    call_id: u64,
    started: Instant,
}

impl Drop for RecallProfileTotal {
    fn drop(&mut self) {
        plog(self.call_id, "total", self.started.elapsed().as_micros());
    }
}

impl MemoryPack {
    async fn collect_recall_candidates_with_session(
        &self,
        query: &str,
        token: &NamespaceToken,
        opts: RecallCandidateParams<'_>,
        wait_end: Instant,
        attempt_deadline: Instant,
    ) -> Result<super::common::RecallCandidateSet, RuntimeError> {
        if opts
            .session_fence
            .is_none_or(|fence| fence.fences.is_empty())
        {
            return self.collect_recall_candidates(query, token, opts).await;
        }
        let required_models: Vec<String> = opts
            .session_fence
            .expect("nonempty session fence checked")
            .fences
            .iter()
            .map(|fence| fence.model.clone())
            .collect();
        let fence = opts.session_fence.expect("nonempty session fence checked");
        let mut first_attempt = true;
        loop {
            // A zero wait still gets one immediate attempt. Only retries are
            // bounded by the caller's wait window as well as the request cap.
            let deadline = session_attempt_deadline(first_attempt, wait_end, attempt_deadline);
            if Instant::now() >= deadline {
                return Err(freshness_unmet(&required_models));
            }
            first_attempt = false;

            // Poll the inexpensive fence without embedding, FTS or KNN. The
            // candidate-producing read proves it again in its own snapshot.
            let probe = Box::pin(crate::ann::session_unmet_fences(&self.runtime, fence));
            let unmet = tokio::time::timeout_at(deadline.into(), probe)
                .await
                .map_err(|_| freshness_unmet(&required_models))?;
            let failed_models = if unmet.is_empty() {
                let candidate_future = Box::pin(self.collect_recall_candidates(query, token, opts));
                let candidates = tokio::time::timeout_at(deadline.into(), candidate_future)
                    .await
                    .map_err(|_| freshness_unmet(&required_models))??;
                if candidates.session_unmet_models.is_empty() {
                    return Ok(candidates);
                }
                candidates.session_unmet_models
            } else {
                unmet
            };
            khive_storage::ensure_request_read_active("memory.recall")?;
            let now = Instant::now();
            if now >= wait_end {
                return Err(freshness_unmet(&failed_models));
            }
            let pause = wait_end
                .saturating_duration_since(now)
                .min(Duration::from_millis(40));
            tokio::time::sleep(pause).await;
            khive_storage::ensure_request_read_active("memory.recall")?;
        }
    }

    /// Run one recall under its own profiler call ID. With profiling disabled no
    /// ID is taken and no record is written; otherwise every exit, cancellation
    /// included, writes exactly one `total` record.
    pub(crate) async fn handle_recall_profiled(
        &self,
        token: &NamespaceToken,
        params: Value,
        registry: &VerbRegistry,
        hard_deadline: Option<Instant>,
    ) -> Result<Value, RuntimeError> {
        // Keep the pipeline behind its own heap boundary in both profiling paths;
        // boxing only this wrapper at the deadline still embeds the pipeline here.
        if !super::common::recall_profile_enabled(&self.runtime) {
            return Box::pin(self.handle_recall(token, params, registry, hard_deadline)).await;
        }

        let call_id = RECALL_CALL_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let _total = RecallProfileTotal {
            call_id,
            started: Instant::now(),
        };
        PROF_CID
            .scope(
                call_id,
                Box::pin(self.handle_recall(token, params, registry, hard_deadline)),
            )
            .await
    }

    /// The recall pipeline. Requests reach it through
    /// [`Self::handle_recall_profiled`], which scopes the profiler call ID; a
    /// direct call records its stages under ID 0 and writes no `total`.
    pub(crate) async fn handle_recall(
        &self,
        token: &NamespaceToken,
        params: Value,
        registry: &VerbRegistry,
        hard_deadline: Option<Instant>,
    ) -> Result<Value, RuntimeError> {
        let recall_start = Instant::now();
        let p: RecallParams = deser(params)?;
        let excluded_ids = p.excluded_ids()?;
        validate_projection_fields(
            "memory.recall",
            p.fields.as_deref(),
            RECALL_PROJECTION_FIELDS,
        )?;

        // The caller's whole read set: the request's visible namespaces and the
        // default read set dispatch keeps beside an explicit `namespace`. A
        // hit's `source_id` names a record only when it is stored in this set,
        // so narrowing the request to one namespace does not hide a source the
        // caller can read.
        let read_set: Vec<Namespace> = {
            let mut set = token.visible_namespaces().to_vec();
            for ns in token.default_visible_namespaces() {
                if !set.contains(ns) {
                    set.push(ns.clone());
                }
            }
            set
        };

        // Registry dispatch already supplies an exact token for an explicit
        // namespace. Direct callers must present a token authorized for the
        // same primary namespace before its visibility is narrowed to the
        // requested arm; caller parameters may never elevate a token.
        let effective_token: NamespaceToken = match p.namespace.as_deref() {
            Some(ns_str) => {
                let ns = Namespace::parse(ns_str).map_err(|e| {
                    RuntimeError::InvalidInput(format!("invalid namespace {ns_str:?}: {e}"))
                })?;
                if &ns != token.namespace() {
                    return Err(RuntimeError::InvalidInput(
                        "memory.recall namespace does not match authorized token namespace"
                            .to_string(),
                    ));
                }
                token.with_namespace(ns)
            }
            None => token.clone(),
        };
        let token = &effective_token;
        let requested_models = p
            .embedding_model
            .as_ref()
            .map(|model| vec![model.clone()])
            .unwrap_or_else(|| self.runtime.registered_embedding_model_names());
        let visible_namespaces = token.visible_namespace_strs();
        let session_fence = crate::visibility::parse_recall_visibility(
            &self.runtime,
            p.consistency.as_ref(),
            p.visibility_token.as_ref(),
            &visible_namespaces,
            &requested_models,
        )?;
        let timeout_ms = crate::visibility::parse_timeout_ms(p.timeout_ms.as_ref())?;
        let wait_started = Instant::now();
        let wait_by_caller = wait_started + Duration::from_millis(timeout_ms);
        let request_deadline = hard_deadline.or_else(|| {
            wait_started.checked_add(Duration::from_millis(crate::pack::recall_deadline_ms(
                &self.runtime,
            )))
        });
        let wait_by_request = request_deadline
            .and_then(|deadline| deadline.checked_sub(Duration::from_secs(2)))
            .unwrap_or(wait_started);
        let session_wait_end = wait_by_caller.min(wait_by_request);

        let created_after_us = p
            .created_after
            .as_deref()
            .map(|raw| super::common::parse_recall_bound("created_after", raw))
            .transpose()?;
        let created_before_us = p
            .created_before
            .as_deref()
            .map(|raw| super::common::parse_recall_bound("created_before", raw))
            .transpose()?;
        if let (Some(after), Some(before)) = (created_after_us, created_before_us) {
            if after >= before {
                return Err(RuntimeError::InvalidInput(format!(
                    "memory.recall: created_after {:?} is not earlier than created_before {:?}; \
                     the window is empty",
                    p.created_after.as_deref().unwrap_or_default(),
                    p.created_before.as_deref().unwrap_or_default(),
                )));
            }
        }

        let label = super::common::validate_recall_label(p.label.as_deref())?;

        let prof = super::common::recall_profile_enabled(&self.runtime);
        let call_id = PROF_CID.try_with(|id| *id).unwrap_or(0);
        let mut t_stage = if prof { Some(Instant::now()) } else { None };

        let query_trimmed = p.query.trim();
        if query_trimmed.is_empty() {
            return Err(RuntimeError::InvalidInput("query must not be empty".into()));
        }
        if !crate::scoring::is_meaningful_recall_query(query_trimmed) {
            return Err(RuntimeError::InvalidInput(format!(
                "query {query_trimmed:?} does not contain enough meaningful content \
                 (must have at least 2 alphabetic or CJK characters and not consist \
                 of repeated characters)"
            )));
        }

        if let Some(mt) = &p.memory_type {
            validate_memory_type(mt)?;
        }

        if let Some(ref fs) = p.fusion_strategy {
            super::common::parse_fusion_strategy_str(fs)?;
        }

        let mut cfg = p.effective_config(self.active_config());
        super::common::apply_requested_fusion_strategy(&mut cfg, p.fusion_strategy.as_deref())?;
        cfg.validate()?;
        // Used on both the empty and non-empty completion paths.
        let is_verbose = cfg.include_breakdown || p.include_breakdown.unwrap_or(false);

        let effective_min_score: f32 = {
            let raw = if let Some(floor) = p.score_floor {
                floor as f64
            } else {
                cfg.min_score
            };
            normalize_min_score(raw).map_err(RuntimeError::from)?
        };

        // `limit` and `top_k` agree on zero: both mean no hits. A caller that
        // computes a limit which reaches zero gets an empty page, never a
        // single result smuggled in by a lower clamp.
        let limit = if let Some(k) = p.top_k {
            k.min(crate::scoring::MAX_RECALL_LIMIT)
        } else {
            p.limit
                .map(|v| v as usize)
                .unwrap_or(10)
                .min(crate::scoring::MAX_RECALL_LIMIT)
        };
        let limit_u32 = u32::try_from(limit).unwrap_or(u32::MAX);

        let mut scoring_cfg = cfg.scoring.clone().unwrap_or_default();
        scoring_cfg.apply_dos_caps();
        // Validate before retrieval so a degenerate caller-supplied budget
        // cannot masquerade as a genuine recall miss, and an oversized
        // chars-per-token value cannot wrap or panic after scoring.
        let token_budget_chars = checked_token_budget_chars(&scoring_cfg)?;

        let cjk_fts_bypass = scoring_cfg.enable_cjk_fts_bypass && contains_cjk(query_trimmed);

        let candidate_limit =
            recall_candidate_count(&cfg, limit_u32).min(scoring_cfg.max_recall_candidates as u32);

        if prof {
            if let Some(ref t) = t_stage {
                plog(call_id, "setup", t.elapsed().as_micros());
            }
            t_stage = Some(Instant::now());
        }

        // Resolve once BEFORE scoring so projection, response stamp, and ledger cannot drift.
        // Explicit unknown IDs error; unreadable bound state degrades to configured defaults.
        let mut profile_state: Option<khive_brain_core::BalancedRecallState> = None;
        // Shared-pool factor carried by the serving profile; stays 1 when no profile serves.
        let mut local_factor: f32 = 1.0;
        use khive_brain_core::profile::ConsumerProfileResolution;
        let (served_by_profile_id, serve_attribution, configured_defaults) = if let Some(ref pid) =
            p.profile_id
        {
            let resp = load_brain_profile(registry, token, pid)
                .await
                .map_err(|e| {
                    RuntimeError::InvalidInput(format!(
                        "profile_id {pid:?} is not a known profile: {e}"
                    ))
                })?;
            reject_archived_brain_profile(&resp, pid)?;
            profile_state = super::common::balanced_recall_state_from_profile_response(&resp);
            local_factor = super::common::local_factor_from_profile_response(&resp);
            (Some(pid.clone()), ServeAttribution::Profile, false)
        } else {
            match super::common::resolve_serving_profile_observed(
                &self.brain_profile,
                token,
                registry,
            )
            .await
            {
                ConsumerProfileResolution::Bound(profile_id) => {
                    match load_brain_profile(registry, token, &profile_id).await {
                        Ok(resp) => {
                            reject_archived_brain_profile(&resp, &profile_id)?;
                            profile_state =
                                super::common::balanced_recall_state_from_profile_response(&resp);
                            local_factor = super::common::local_factor_from_profile_response(&resp);
                            (Some(profile_id), ServeAttribution::Profile, false)
                        }
                        Err(e) => {
                            tracing::warn!(
                                profile_id = %profile_id,
                                error = %e,
                                "ADR-104 §1: profile record unreadable; recall scores with configured defaults and is not attributed to the profile"
                            );
                            // A profile whose record cannot be read never served this recall;
                            // stamping it would credit downstream feedback to a profile that
                            // had no effect on ranking. A readable record with a null snapshot
                            // (new profile) still stamps — that is the posterior bootstrap path.
                            (None, ServeAttribution::Unattributed, false)
                        }
                    }
                }
                ConsumerProfileResolution::NoBinding => (None, ServeAttribution::Unspecified, true),
                ConsumerProfileResolution::Unavailable => {
                    (None, ServeAttribution::Unspecified, false)
                }
            }
        };

        // A served profile scores with the configured default weights. The weights its
        // posteriors project to are computed only to report each hit's `profile_component`
        // in the breakdown; they never enter `rank_score`.
        let projected_weights = if is_verbose {
            profile_state.as_ref().and_then(|state| {
                serde_json::from_value::<RecallConfig>(self.project_config(state))
                    .ok()
                    .map(|projected| {
                        let mut weights = scoring_cfg.weights.clone();
                        weights.relevance = projected.relevance_weight as f32;
                        weights.salience = projected.salience_weight as f32;
                        weights.temporal = projected.temporal_weight as f32;
                        weights
                    })
            })
        } else {
            None
        };

        if prof {
            if let Some(ref t) = t_stage {
                plog(call_id, "profile_resolve", t.elapsed().as_micros());
            }
            t_stage = Some(Instant::now());
        }
        let effective_fts_gather = crate::config::RecallFtsGatherConfig::from_env()
            .map_err(|e| RuntimeError::InvalidInput(format!("fts_gather env parse error: {e}")))?
            .unwrap_or_else(|| cfg.fts_gather.clone());

        // Request widening policy precedes the process-wide fallback.
        let ann_overfetch_max_rounds = cfg
            .ann_overfetch_max_rounds
            .unwrap_or_else(|| super::common::ann_overfetch_max_rounds(&self.runtime));

        // Bound cold ANN readiness before degrading this vector leg to FTS-only.
        let ann_ready_timeout_ms = cfg
            .ann_ready_timeout_ms
            .unwrap_or_else(|| super::common::ann_ready_timeout_ms(&self.runtime));

        // Retrieval caps all note kinds, so re-gather after hydration when non-memory rows
        // starve eligible memories; widening remains round- and server-cap bounded.
        // The candidate future contains the complete text/vector fan-out,
        // including the 1/2/N embedding and ANN branches. Keep it behind a
        // pointer at both await sites so its state is not inlined into this
        // already-large pipeline and then into the MCP dispatch poll stack.
        let mut current_candidate_limit = candidate_limit;
        let mut recall_stage_timings = RecallStageTimings::default();
        let include_timings = p.include_timings.unwrap_or(false);
        let include_result_status = p.include_result_status.unwrap_or(false);
        let mut round_reports: Vec<Value> = Vec::new();
        // A strategy that discards an arm's hits at fusion never runs that
        // arm, in the first round or in any widening round.
        let legs = RecallLegs::for_strategy(&cfg.fuse_strategy);
        let mut candidates = Box::pin(self.collect_recall_candidates_with_session(
            query_trimmed,
            token,
            RecallCandidateParams {
                candidate_limit: current_candidate_limit,
                legs,
                embedding_model: p.embedding_model.as_deref(),
                session_fence: session_fence.as_ref(),
                cjk_fts_bypass,
                snippet_policy: TextSnippetPolicy::Omit,
                fts_gather: &effective_fts_gather,
                ann_overfetch_max_rounds,
                ann_ready_timeout_ms,
            },
            session_wait_end,
            wait_by_request,
        ))
        .await?;
        recall_stage_timings.add_retrieval_round(candidates.timings);
        let hydrate_started = Instant::now();
        let (mut memory_ids, mut notes_by_id) =
            self.load_memory_candidate_notes(token, &candidates).await?;
        memory_ids.retain(|id| !excluded_ids.contains(id));
        let hydrate_elapsed = hydrate_started.elapsed();
        recall_stage_timings.add_hydration(hydrate_elapsed);

        // Excluded IDs never satisfy widening or occupy a fusion rank.
        // Widening must count only candidates the created_at window can keep:
        // the window predicate runs post-fusion, so counting raw candidates
        // would let strong out-of-window rows satisfy the break condition and
        // starve eligible ones deeper in the corpus. Without a window or ID
        // exclusions this is exactly the candidate count.
        let in_window = |note: &khive_storage::note::Note| {
            created_after_us.is_none_or(|after| note.created_at >= after)
                && created_before_us.is_none_or(|before| note.created_at < before)
        };
        // ... and only candidates the selected fusion strategy can keep:
        // KeywordOnly discards vector-leg-only hits at fusion and VectorOnly
        // discards text-leg-only hits, so counting the hydrated union would
        // let discarded-leg rows satisfy the break condition and stop
        // widening with zero survivors even when an in-window match exists
        // one round deeper.
        let keyword_only = matches!(&cfg.fuse_strategy, FusionStrategy::KeywordOnly);
        let vector_only = matches!(&cfg.fuse_strategy, FusionStrategy::VectorOnly);
        let count_eligible = |cands: &super::common::RecallCandidateSet,
                              notes: &HashMap<Uuid, khive_storage::note::Note>|
         -> usize {
            let kept: Option<HashSet<Uuid>> = if keyword_only {
                Some(cands.text_hits.iter().map(|h| h.subject_id).collect())
            } else if vector_only {
                Some(
                    cands
                        .vector_hits_per_model
                        .iter()
                        .flat_map(|(_, hits)| hits.iter().map(|h| h.subject_id))
                        .collect(),
                )
            } else {
                None
            };
            notes
                .iter()
                .filter(|(id, n)| {
                    !excluded_ids.contains(id)
                        && in_window(n)
                        && kept.as_ref().is_none_or(|k| k.contains(id))
                })
                .count()
        };
        let mut eligible_count = count_eligible(&candidates, &notes_by_id);
        if include_timings {
            round_reports.push(retrieval_round_report(
                current_candidate_limit,
                &candidates,
                notes_by_id.len(),
                eligible_count,
                hydrate_elapsed,
            ));
        }

        for _round in 1..ann_overfetch_max_rounds {
            if eligible_count >= limit {
                break;
            }
            // Exhaustion is judged on the arms this strategy runs. A skipped
            // arm returns no hits and so already reads as exhausted; the
            // `legs` terms state the intent and change no outcome.
            let text_exhausted = candidates.text_hits.len() < current_candidate_limit as usize;
            let vector_exhausted = candidates
                .vector_hits_per_model
                .iter()
                .all(|(_, h)| h.len() < current_candidate_limit as usize);
            let corpus_exhausted =
                (!legs.text || text_exhausted) && (!legs.vector || vector_exhausted);
            if corpus_exhausted {
                break;
            }
            let widened = current_candidate_limit
                .saturating_mul(4)
                .min(scoring_cfg.max_recall_candidates as u32);
            if widened <= current_candidate_limit {
                break;
            }
            current_candidate_limit = widened;
            candidates = Box::pin(self.collect_recall_candidates_with_session(
                query_trimmed,
                token,
                RecallCandidateParams {
                    candidate_limit: current_candidate_limit,
                    legs,
                    embedding_model: p.embedding_model.as_deref(),
                    session_fence: session_fence.as_ref(),
                    cjk_fts_bypass,
                    snippet_policy: TextSnippetPolicy::Omit,
                    fts_gather: &effective_fts_gather,
                    ann_overfetch_max_rounds,
                    ann_ready_timeout_ms,
                },
                session_wait_end,
                wait_by_request,
            ))
            .await?;
            recall_stage_timings.add_retrieval_round(candidates.timings);
            let hydrate_started = Instant::now();
            (memory_ids, notes_by_id) =
                self.load_memory_candidate_notes(token, &candidates).await?;
            memory_ids.retain(|id| !excluded_ids.contains(id));
            let hydrate_elapsed = hydrate_started.elapsed();
            recall_stage_timings.add_hydration(hydrate_elapsed);
            eligible_count = count_eligible(&candidates, &notes_by_id);
            if include_timings {
                round_reports.push(retrieval_round_report(
                    current_candidate_limit,
                    &candidates,
                    notes_by_id.len(),
                    eligible_count,
                    hydrate_elapsed,
                ));
            }
        }
        let candidate_limit = current_candidate_limit;
        let mut timings_report: Option<Value> = include_timings.then(|| {
            let mut report = recall_stage_timings.stage_report();
            report["retrieval_rounds"] = json!(round_reports.len());
            report["rounds"] = Value::Array(round_reports);
            report["hidden_incoming_us"] = Value::Null;
            report
        });

        if prof {
            if let Some(ref t) = t_stage {
                plog_n(
                    call_id,
                    "candidates",
                    t.elapsed().as_micros(),
                    candidates.text_hits.len()
                        + candidates
                            .vector_hits_per_model
                            .iter()
                            .map(|(_, h)| h.len())
                            .sum::<usize>(),
                );
            }
            t_stage = Some(Instant::now());
        }

        // #836: at least one embedding model's vector leg hit the bounded
        // ANN readiness wait and was served FTS-only for this recall.
        // The text leg's short-term scan stopping at its row bound with older
        // rows unread degrades the result the same way: an older match may be
        // missing. It rides this channel with its own stamp and reason; an ANN
        // degradation in the same recall keeps its stamp and reason.
        let text_scan_stop = candidates
            .text_short_term_scan
            .filter(|scan| scan.stopped_at_bound);
        let ann_degraded = candidates.ann_degraded || text_scan_stop.is_some();
        let degraded_stamp = if candidates.ann_degraded {
            super::common::ANN_DEGRADED_REASON
        } else {
            super::common::SHORT_TERM_SCAN_DEGRADED
        };
        // #1657: the third state needs a machine-readable marker even when the
        // degraded result set is empty; keep the failure-site reason so an
        // empty degraded response can cite it verbatim (a genuine no-match
        // carries neither).
        let ann_degraded_reason: Option<String> = if candidates.ann_degraded {
            candidates.ann_degraded_reason.clone()
        } else {
            text_scan_stop.map(super::common::short_term_scan_stop_reason)
        };

        if prof {
            if let Some(ref t) = t_stage {
                plog_n(
                    call_id,
                    "hydration",
                    t.elapsed().as_micros(),
                    notes_by_id.len(),
                );
            }
            t_stage = Some(Instant::now());
        }

        let raw_vec_scores: HashMap<Uuid, f32> = {
            let mut map = HashMap::new();
            for (_, hits) in &candidates.vector_hits_per_model {
                for h in hits {
                    let score = h.score.to_f64() as f32;
                    map.entry(h.subject_id)
                        .and_modify(|s| {
                            if score > *s {
                                *s = score;
                            }
                        })
                        .or_insert(score);
                }
            }
            map
        };

        let fused = fuse_for_query(
            &candidates,
            &memory_ids,
            &cfg,
            candidate_limit as usize,
            query_trimmed,
            p.embedding_model.as_deref(),
        )?;
        if prof {
            if let Some(ref t) = t_stage {
                plog_n(call_id, "fusion", t.elapsed().as_micros(), fused.len());
            }
            t_stage = Some(Instant::now());
        }

        if fused.is_empty() {
            // Neither empty response has an eligible ID entering ranking.
            khive_storage::ensure_request_read_active("memory.recall")?;
            self.track_recall_serve(
                token,
                registry,
                RecallServeFields {
                    query_raw: query_trimmed,
                    served_by_profile_id: served_by_profile_id.as_deref(),
                    serve_attribution,
                    configured_defaults,
                    target_ids: Vec::new(),
                    latency_us: recall_start.elapsed().as_micros() as i64,
                    ann_degraded,
                    ann_degraded_reason: ann_degraded_reason.clone(),
                    label: label.as_deref(),
                },
            );
            if let Ok(mut state) = self.recall_state.lock() {
                on_recall_miss(&mut state);
            }
            emit_slow_recall_warning(
                recall_start.elapsed().as_millis() as u64,
                &recall_stage_timings,
                0,
                query_trimmed.len(),
                ann_degraded,
                false,
                is_verbose,
            );
            // #1657: an empty degraded response is a third state — surface the
            // marker here too, otherwise a bare [] is indistinguishable from a
            // genuine no-match.
            if ann_degraded {
                let reason = ann_degraded_reason
                    .unwrap_or_else(|| super::common::ANN_DEGRADED_REASON.to_string());
                khive_storage::ensure_request_read_active("memory.recall")?;
                let response = to_json(&json!({
                    "results": Vec::<Value>::new(),
                    "degraded": true,
                    // Captured at the failure site (see
                    // collect_model_ann_hits_inner / collect_model_ann_hits).
                    "degraded_reason": reason,
                }))?;
                return Ok(with_response_metadata(
                    response,
                    timings_report.as_ref(),
                    recall_start,
                    include_result_status,
                    false,
                ));
            }
            khive_storage::ensure_request_read_active("memory.recall")?;
            let response = to_json(&Vec::<Value>::new())?;
            return Ok(with_response_metadata(
                response,
                timings_report.as_ref(),
                recall_start,
                include_result_status,
                false,
            ));
        }

        let fused_pairs: Vec<(Uuid, f32)> = fused
            .iter()
            .map(|h| (h.entity_id, h.score.to_f64() as f32))
            .collect();
        let is_rrf = matches!(&cfg.fuse_strategy, FusionStrategy::Rrf { .. });
        let normalized_relevance: HashMap<Uuid, f32> = if is_rrf {
            normalize_rrf_scores(fused_pairs, &scoring_cfg)
        } else {
            normalize_rank_fusion_scores(fused_pairs, &scoring_cfg)
        };

        let source_by_id: HashMap<Uuid, SearchSource> =
            fused.iter().map(|h| (h.entity_id, h.source)).collect();

        let now_micros = chrono::Utc::now().timestamp_micros();
        let now_millis = now_micros / 1_000;

        // Any explicit list, including empty, bypasses both automatic entity sources.
        // Otherwise combine capitalized heuristics with one bounded real-entity lookup;
        // lookup failure preserves the heuristic result and never fails recall.
        let entity_names: Vec<String> = match &p.entity_names {
            Some(names) => names.iter().map(|s| s.to_lowercase()).collect(),
            None => {
                let mut candidates = extract_entity_candidates(query_trimmed);
                match self.entity_anchored_candidates(token, query_trimmed).await {
                    Ok(anchored) => {
                        for name in anchored {
                            if !candidates.contains(&name) {
                                candidates.push(name);
                            }
                        }
                    }
                    Err(e) => {
                        khive_storage::ensure_request_read_active("memory.recall")?;
                        tracing::warn!(
                            error = %e,
                            "ADR-104 §5: entity-anchored candidate lookup failed; \
                             falling back to capitalized-token extraction only"
                        );
                    }
                }
                candidates
            }
        };

        struct ScoredNote {
            id: Uuid,
            rank_score: f32,
            score: f32,
            raw_score: Option<f32>,
            breakdown: ScoreBreakdown,
            note: khive_storage::note::Note,
            resolved_memory_type: String,
            effective_salience: f64,
            effective_decay_factor: f64,
        }

        let recall_pipeline = make_pipeline(&cfg);

        let mut ranked: Vec<ScoredNote> = Vec::new();
        for hit in &fused {
            let id = hit.entity_id;
            let norm_relevance = match normalized_relevance.get(&id) {
                Some(&v) => v,
                None => continue,
            };

            if let Some(&raw) = raw_vec_scores.get(&id) {
                if raw < scoring_cfg.min_raw_relevance {
                    continue;
                }
            }

            let note = match notes_by_id.remove(&id) {
                Some(note) => note,
                None => continue,
            };
            let note_memory_type: String = note
                .properties
                .as_ref()
                .and_then(|pr| pr.get("memory_type"))
                .and_then(|v| v.as_str())
                .unwrap_or("episodic")
                .to_owned();
            if let Some(mt) = &p.memory_type {
                if note_memory_type != mt.as_str() {
                    continue;
                }
            }
            if let Some(filter_tags) = p.tags.as_ref().filter(|tags| !tags.is_empty()) {
                if !note_matches_tags(note.properties.as_ref(), filter_tags, p.tag_mode) {
                    continue;
                }
            }
            if let Some(excluded) = p.exclude_tags.as_ref().filter(|tags| !tags.is_empty()) {
                if note_has_any_tag(note.properties.as_ref(), excluded) {
                    continue;
                }
            }
            // Same predicate the widening loop counts with; one definition so
            // a boundary change cannot drift between the two paths.
            if !in_window(&note) {
                continue;
            }
            let salience = note.salience.unwrap_or(if note_memory_type == "semantic" {
                DEFAULT_SALIENCE_SEMANTIC
            } else {
                DEFAULT_SALIENCE_EPISODIC
            });
            let decay_factor = note
                .decay_factor
                .unwrap_or(if note_memory_type == "semantic" {
                    DEFAULT_DECAY_SEMANTIC
                } else {
                    DEFAULT_DECAY_EPISODIC
                });
            if salience < cfg.min_salience {
                continue;
            }

            let score_input = ScoreInput {
                salience: salience as f32,
                memory_type_str: &note_memory_type,
                content: &note.content,
                created_at_millis: note.created_at / 1_000,
                decay_factor: decay_factor as f32,
                now_millis,
                relevance_score: norm_relevance,
                entity_names: &entity_names,
            };
            let score_factors = calculate_score_factors(&score_input, &scoring_cfg);
            let rank_score = score_factors.score;

            // Reported for the breakdown only: this hit's composite under the projected weights
            // divided by its composite under the default weights, which `rank_score` used.
            let profile_component = if is_verbose {
                match &projected_weights {
                    Some(weights) => {
                        let mut projected_cfg = scoring_cfg.clone();
                        projected_cfg.weights = weights.clone();
                        let projected_score = calculate_score(&score_input, &projected_cfg);
                        if rank_score.abs() > f32::EPSILON {
                            (projected_score / rank_score) as f64
                        } else {
                            1.0
                        }
                    }
                    None => 1.0,
                }
            } else {
                1.0
            };

            // Read profile state once per recall. Apply the entity term LAST and exactly once
            // to whichever composite (default or weighted rerank) actually reaches ranking.
            let entity_posterior: Option<(f64, f64)> = profile_state
                .as_ref()
                .and_then(|s| s.entity_posteriors.get(&id))
                .map(|p| {
                    (
                        p.mean(),
                        crate::scoring::entity_evidence_mass(p.alpha(), p.beta()),
                    )
                });
            let entity_term = crate::scoring::entity_posterior_term(
                entity_posterior,
                crate::scoring::ENTITY_POSTERIOR_WEIGHT,
            );

            let age_days_f64 =
                ((now_micros - note.created_at).max(0) as f64) / (1_000_000.0 * 86_400.0);
            let (_, mut breakdown) = compute_score_for_recall(
                &cfg,
                &recall_pipeline,
                norm_relevance as f64,
                salience,
                decay_factor,
                age_days_f64,
            );
            breakdown.fused_score = hit.score.to_f64();
            // A composite whose arithmetic fell back to a zero score has no factors to report.
            breakdown.composite = score_factors.complete.then(|| CompositeFactors {
                relevance_term: score_factors.relevance_term,
                temporal_boost: score_factors.temporal_boost,
                salience_boost: score_factors.salience_boost,
                adjustment_factor: score_factors.adjustment_factor(),
            });
            breakdown.profile_component = profile_component;
            breakdown.entity_posterior_mean = entity_posterior.map(|(mean, _)| mean);
            breakdown.entity_evidence_mass = entity_posterior.map(|(_, mass)| mass);

            let source = source_by_id.get(&id).copied().unwrap_or(SearchSource::Text);
            let pre_entity_term_score = if !cfg.reranker_weights.is_empty() {
                let features = RerankFeatures {
                    relevance: norm_relevance as f64,
                    salience: breakdown.salience_decayed,
                    temporal: breakdown.temporal,
                    text_match: matches!(source, SearchSource::Text | SearchSource::Both),
                    vector_match: matches!(source, SearchSource::Vector | SearchSource::Both),
                    graph_proximity: 0.0,
                };
                weighted_rerank(&features, &cfg.reranker_weights) as f32
            } else {
                rank_score
            };
            // Rank score before the shared-pool factor. The returned `score` is taken from here,
            // so a text-only hit's `score` does not depend on the factor.
            let unscaled_score = pre_entity_term_score * entity_term;
            let unscaled_score = if unscaled_score.is_finite() {
                unscaled_score
            } else {
                0.0
            };
            // Only the shared pool (`local`) is scaled, and only when a profile serves the recall.
            let candidate_local_factor = if note.namespace == Namespace::LOCAL {
                local_factor
            } else {
                1.0
            };
            let final_score = unscaled_score * candidate_local_factor;
            breakdown.pre_entity_score = pre_entity_term_score;
            breakdown.entity_term = entity_term;
            breakdown.local_factor = candidate_local_factor;

            let raw_score_opt = raw_vec_scores.get(&id).copied();
            let absolute_relevance = raw_score_opt.unwrap_or(unscaled_score).clamp(0.0, 1.0);
            debug_assert!(
                absolute_relevance <= 1.0,
                "score violates [0,1] contract: {absolute_relevance}"
            );

            if final_score < effective_min_score {
                continue;
            }

            ranked.push(ScoredNote {
                id,
                rank_score: final_score,
                score: absolute_relevance,
                raw_score: raw_score_opt,
                breakdown,
                note,
                resolved_memory_type: note_memory_type,
                effective_salience: salience,
                effective_decay_factor: decay_factor,
            });
        }

        if prof {
            if let Some(ref t) = t_stage {
                plog_n(call_id, "scoring", t.elapsed().as_micros(), ranked.len());
            }
            t_stage = Some(Instant::now());
        }

        if scoring_cfg.mmr_penalty > 0.0 && scoring_cfg.mmr_prefix_len > 0 {
            // Choose the duplicate keeper from the full composite score, not
            // the fused retrieval order that populated `ranked`.
            ranked.sort_by(|a, b| {
                compare_rank_scores_desc(a.rank_score, b.rank_score).then(a.id.cmp(&b.id))
            });
            let prefix_len = scoring_cfg.mmr_prefix_len;
            let prefixes: Vec<String> = ranked
                .iter()
                .map(|sn| sn.note.content.chars().take(prefix_len).collect::<String>())
                .collect();

            for (candidate, duplicate) in ranked.iter_mut().zip(duplicate_prefix_flags(&prefixes)) {
                if duplicate {
                    let before_penalty = candidate.rank_score;
                    candidate.rank_score = (before_penalty - scoring_cfg.mmr_penalty).max(0.0);
                    // The amount actually subtracted: the penalty, or the whole score when the
                    // penalty would take it below zero.
                    candidate.breakdown.duplicate_penalty =
                        before_penalty.min(scoring_cfg.mmr_penalty);
                }
            }
        }

        if prof {
            if let Some(ref t) = t_stage {
                plog_n(call_id, "mmr", t.elapsed().as_micros(), ranked.len());
            }
            t_stage = Some(Instant::now());
        }

        if scoring_cfg.enable_supersedes_suppression {
            let mut superseded_by_prop: HashSet<Uuid> = HashSet::new();
            for sn in &ranked {
                if let Some(target_str) = sn
                    .note
                    .properties
                    .as_ref()
                    .and_then(|pr| pr.get("supersedes"))
                    .and_then(|v| v.as_str())
                {
                    if let Ok(uid) = target_str.parse::<Uuid>() {
                        superseded_by_prop.insert(uid);
                    } else if target_str.len() >= 8
                        && target_str
                            .bytes()
                            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f' | b'-'))
                    {
                        for sn2 in &ranked {
                            if sn2.id.as_hyphenated().to_string().starts_with(target_str) {
                                superseded_by_prop.insert(sn2.id);
                                break;
                            }
                        }
                    }
                }
            }

            let candidate_ids: Vec<Uuid> = ranked.iter().map(|sn| sn.id).collect();
            let mut superseded_by_edge: HashSet<Uuid> = HashSet::new();
            if !candidate_ids.is_empty() {
                for namespace in token.visible_namespaces() {
                    // `graph` routes by the token's primary namespace. This token is
                    // scoped to one namespace already present in the caller's read set.
                    let namespace_token = token.with_namespace(namespace.clone());
                    let graph = self.runtime.graph(&namespace_token)?;
                    superseded_by_edge.extend(
                        graph
                            .batch_neighbors(
                                &candidate_ids,
                                NeighborQuery {
                                    direction: Direction::In,
                                    relations: Some(vec![EdgeRelation::Supersedes]),
                                    limit: Some(1),
                                    min_weight: None,
                                },
                            )
                            .await?
                            .into_iter()
                            .map(|(candidate_id, _)| candidate_id),
                    );
                }
                khive_storage::ensure_request_read_active("memory.recall")?;
            }

            let superseded_ids: HashSet<Uuid> = superseded_by_prop
                .union(&superseded_by_edge)
                .copied()
                .collect();
            if !superseded_ids.is_empty() {
                ranked.retain(|sn| !superseded_ids.contains(&sn.id));
            }
        }

        if prof {
            if let Some(ref t) = t_stage {
                plog_n(call_id, "supersedes", t.elapsed().as_micros(), ranked.len());
            }
            t_stage = Some(Instant::now());
        }

        // MMR can lower a composite after the admission gate above.
        ranked.retain(|sn| sn.rank_score >= effective_min_score);
        ranked.sort_by(|a, b| {
            compare_rank_scores_desc(a.rank_score, b.rank_score).then(a.id.cmp(&b.id))
        });
        if let Some(preferred) = p.prefer_tags.as_deref().filter(|tags| !tags.is_empty()) {
            // A soft preference, applied before `limit`: memories carrying a preferred
            // tag move ahead of the rest, each group keeps its score order, and
            // nothing is dropped.
            let (mut first, rest): (Vec<_>, Vec<_>) = ranked
                .into_iter()
                .partition(|sn| note_has_any_tag(sn.note.properties.as_ref(), preferred));
            first.extend(rest);
            ranked = first;
        }
        let limit_truncated = ranked.len() > limit;
        ranked.truncate(limit);

        let pre_budget_count = ranked.len();
        let mut total_chars = 0usize;
        let mut budget_cutoff: Option<usize> = None;
        for (i, sn) in ranked.iter().enumerate() {
            let entry_chars = sn.note.content.len();
            if entry_chars > token_budget_chars.saturating_sub(total_chars) {
                budget_cutoff = Some(i);
                break;
            }
            total_chars += entry_chars;
        }
        if let Some(cut) = budget_cutoff {
            ranked.truncate(cut);
        }
        let budget_capped = ranked.len() < pre_budget_count;
        let hidden_target_ids: Vec<String> = ranked.iter().map(|hit| hit.id.to_string()).collect();
        let hidden_supersedes: std::collections::HashMap<String, u64> =
            if hidden_target_ids.is_empty() {
                std::collections::HashMap::new()
            } else {
                let namespaces: Vec<String> = effective_token
                    .visible_namespaces()
                    .iter()
                    .map(|namespace| namespace.as_str().to_string())
                    .collect();
                let relations = vec!["supersedes".to_string()];
                let hidden_started = include_timings.then(Instant::now);
                let counts = self
                    .runtime
                    .graph(&effective_token)?
                    .count_hidden_incoming_memory_edges(
                        &hidden_target_ids,
                        Some(&relations),
                        &namespaces,
                    )
                    .await?;
                if let (Some(report), Some(started)) = (timings_report.as_mut(), hidden_started) {
                    report["hidden_incoming_us"] =
                        json!(u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX));
                }
                counts
                    .into_iter()
                    .map(|(target_id, _, count)| (target_id, count))
                    .collect()
            };

        let full_content = p.full_content.unwrap_or(true);
        const PREVIEW_CHARS: usize = 200;

        // Source provenance is the memory's `annotates` edge (never a property),
        // read only when asked. The edges are read by their stored namespace, as
        // `memory.remember` reads them, not through a neighbor read: that screens
        // the target by the request's read scope, which an explicit `namespace`
        // narrows to that namespace alone. A target is named only when it is live
        // and stored in the caller's whole read set; otherwise the hit's source_id
        // is null, with no error and no count of what was withheld.
        let mut source_ids: HashMap<Uuid, Option<String>> = HashMap::new();
        if p.include_source_id.unwrap_or(false) {
            let hit_ids: Vec<Uuid> = ranked.iter().map(|sn| sn.id).collect();
            for id in &hit_ids {
                source_ids.insert(*id, None);
            }
            let mut edges = self
                .runtime
                .list_edges_from_sources(&effective_token, &hit_ids, &[EdgeRelation::Annotates])
                .await?;
            // The order a neighbour read gives: weight descending, then target.
            edges.sort_by(|a, b| {
                b.weight
                    .partial_cmp(&a.weight)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then(a.target_id.cmp(&b.target_id))
                    .then(a.id.0.cmp(&b.id.0))
            });
            let in_read_set = |namespace: &str| read_set.iter().any(|ns| ns.as_str() == namespace);
            let mut readable: HashMap<Uuid, bool> = HashMap::new();
            for edge in edges {
                if source_ids.get(&edge.source_id).is_none_or(Option::is_some) {
                    continue;
                }
                let target_readable = match readable.get(&edge.target_id) {
                    Some(known) => *known,
                    None => {
                        let known = match self
                            .runtime
                            .resolve_edge_endpoint(&effective_token, edge.target_id)
                            .await?
                        {
                            Some(Resolved::Entity(entity)) => in_read_set(&entity.namespace),
                            Some(Resolved::Note(note)) => in_read_set(&note.namespace),
                            Some(Resolved::Event(event)) => in_read_set(&event.namespace),
                            Some(Resolved::PackRecord { .. }) | None => false,
                        };
                        readable.insert(edge.target_id, known);
                        known
                    }
                };
                if target_readable {
                    source_ids.insert(edge.source_id, Some(edge.target_id.to_string()));
                }
            }
        }

        /// Stored properties and tags exactly as a recall hit reports them: the whole
        /// stored object (`{}` when none) and its `tags` array (`[]` when absent).
        fn hit_properties_and_tags(stored: Option<&Value>) -> (Value, Value) {
            let properties = match stored {
                Some(object) if object.is_object() => object.clone(),
                _ => json!({}),
            };
            let tags = match properties.get("tags") {
                Some(array) if array.is_array() => array.clone(),
                _ => json!([]),
            };
            (properties, tags)
        }

        let mut results: Vec<Value> = ranked
            .into_iter()
            .map(|sn| {
                let content_out =
                    if !full_content && sn.note.content.chars().count() > PREVIEW_CHARS {
                        let preview: String = sn.note.content.chars().take(PREVIEW_CHARS).collect();
                        format!("{preview}…")
                    } else {
                        sn.note.content.clone()
                    };
                let (hit_properties, hit_tags) =
                    hit_properties_and_tags(sn.note.properties.as_ref());
                let hidden_count = hidden_supersedes
                    .get(&sn.id.to_string())
                    .copied()
                    .unwrap_or(0);
                let mut result = json!({
                    "id": sn.id.to_string(),
                    "full_id": sn.id.to_string(),
                    "name": sn.note.name,
                    "score": sn.score,
                    "rank_score": sn.rank_score,
                    "raw_score": sn.raw_score,
                    "content": content_out,
                    "salience": sn.effective_salience,
                    "decay_factor": sn.effective_decay_factor,
                    "memory_type": sn.resolved_memory_type,
                    "created_at": micros_to_iso(sn.note.created_at),
                    "namespace": sn.note.namespace,
                    "tags": hit_tags,
                    "properties": hit_properties,
                    "hidden_incoming_edges": {
                        "total": hidden_count,
                        "by_relation": {"supersedes": hidden_count},
                    },
                });
                if let Some(source) = source_ids.get(&sn.id) {
                    result["source_id"] = json!(source);
                }
                if is_verbose {
                    let mut breakdown = sn.breakdown;
                    breakdown.namespace = sn.note.namespace.clone();
                    breakdown.weights_served = "default".to_string();
                    result["breakdown"] = json!(breakdown);
                }
                if ann_degraded {
                    // Per-result stamp keeps degradation visible without verbose output.
                    result["degraded"] = json!(degraded_stamp);
                    // #1477: additive, non-empty failure-site reason so a
                    // caller can distinguish why serving degraded (e.g. an
                    // exceptional fresh-tail skip) without breaking the
                    // load-bearing bare-array shape non-empty callers rely on.
                    if let Some(ref reason) = ann_degraded_reason {
                        result["degraded_reason"] = json!(reason);
                    }
                }
                if budget_capped {
                    // Surviving partial results retain the per-item signal so callers
                    // that inspect hits individually can still detect truncation.
                    result["truncated"] = json!(true);
                }
                result
            })
            .collect();

        // Stamp the same profile used for scoring; ledger append stays off the response path.
        if prof {
            if let Some(ref t) = t_stage {
                plog_n(
                    call_id,
                    "results_build",
                    t.elapsed().as_micros(),
                    results.len(),
                );
            }
            t_stage = Some(Instant::now());
        }

        if let Some(ref profile_id) = served_by_profile_id {
            for r in results.iter_mut() {
                r["served_by_profile_id"] = json!(profile_id);
            }
        }
        for r in results.iter_mut() {
            r["serve_attribution"] = json!(serve_attribution);
        }

        let target_ids = results
            .iter()
            .filter_map(|r| r.get("id").and_then(Value::as_str).map(str::to_string))
            .collect();
        self.track_recall_serve(
            token,
            registry,
            RecallServeFields {
                query_raw: query_trimmed,
                served_by_profile_id: served_by_profile_id.as_deref(),
                serve_attribution,
                configured_defaults,
                target_ids,
                latency_us: recall_start.elapsed().as_micros() as i64,
                ann_degraded,
                ann_degraded_reason: ann_degraded_reason.clone(),
                label: label.as_deref(),
            },
        );

        // Update recall-domain posteriors before returning.
        {
            let latency_us = recall_start.elapsed().as_micros() as i64;
            let top_id = results.first().and_then(|r| {
                r.get("id")
                    .and_then(|v| v.as_str())
                    .and_then(|s| s.parse::<Uuid>().ok())
            });
            if let Ok(mut state) = self.recall_state.lock() {
                if let Some(tid) = top_id {
                    on_recall_hit(&mut state, tid, latency_us);
                } else {
                    on_recall_miss(&mut state);
                }
            }
        }

        // Selection, serve attribution and posterior accounting use complete
        // records above. Only the returned canonical rows are projected.
        if p.fields.is_some() {
            khive_runtime::recall_hook::record_first_row(results.first());
            results = results
                .into_iter()
                .map(|row| project_recall_hit(row, p.fields.as_deref()))
                .collect();
        }

        // #30/#889: unconditional slow-request observability, mirroring the
        // knowledge.compose WARN added for #887. Fires on every completed recall
        // whose total handler time crosses the threshold, regardless of whether
        // KHIVE_RECALL_PROFILE is set, so a slow-but-completing recall leaves
        // daemon-side evidence even when nobody opted into per-stage profiling.
        emit_slow_recall_warning(
            recall_start.elapsed().as_millis() as u64,
            &recall_stage_timings,
            results.len(),
            query_trimmed.len(),
            ann_degraded,
            budget_capped,
            is_verbose,
        );

        if is_verbose && candidates.vector_hits_per_model.len() > 1 {
            // Raw global ANN diagnostics MUST use the same hydrated namespace filter as results.
            let per_model: Vec<Value> = candidates
                .vector_hits_per_model
                .iter()
                .map(|(model, hits)| {
                    let hits_json: Vec<Value> = hits
                        .iter()
                        .filter(|h| memory_ids.contains(&h.subject_id))
                        .map(|h| {
                            json!({
                                "id": h.subject_id.to_string(),
                                "score": h.score.to_f64(),
                                "rank": h.rank,
                            })
                        })
                        .collect();
                    json!({ "model": model, "hits": hits_json })
                })
                .collect();
            let truncated_for_budget = if budget_capped {
                pre_budget_count - results.len()
            } else {
                0
            };
            khive_storage::ensure_request_read_active("memory.recall")?;
            let response = to_json(&json!({
                "results": results,
                "candidates": {
                    "vector_candidates_per_model": per_model,
                },
                "budget_capped": budget_capped,
                "truncated_for_budget": truncated_for_budget,
            }))?;
            return Ok(with_response_metadata(
                response,
                timings_report.as_ref(),
                recall_start,
                include_result_status,
                limit_truncated,
            ));
        }

        if prof {
            if let Some(ref t) = t_stage {
                plog_n(call_id, "serialize", t.elapsed().as_micros(), results.len());
            }
        }

        if budget_capped && results.is_empty() {
            // Only the ambiguous case changes shape: a budget cutoff at the first
            // ranked candidate leaves no item to carry the per-result stamp, so a
            // bare [] would be indistinguishable from a genuine no-match. Non-empty
            // capped responses keep the bare-array shape (load-bearing for callers
            // that index the top-level array) with per-item truncated stamps.
            let mut envelope = json!({
                "results": results,
                "truncated": true,
            });
            // A budget cutoff must not silence a concurrent ANN degradation:
            // this branch returns before the degradation envelope below, and
            // without these fields a capped-empty degraded response would
            // read as clean-empty-but-truncated.
            if ann_degraded {
                let reason = ann_degraded_reason
                    .clone()
                    .unwrap_or_else(|| super::common::ANN_DEGRADED_REASON.to_string());
                envelope["degraded"] = json!(true);
                // Captured at the failure site (see
                // collect_model_ann_hits_inner / collect_model_ann_hits).
                envelope["degraded_reason"] = json!(reason);
            }
            khive_storage::ensure_request_read_active("memory.recall")?;
            let response = to_json(&envelope)?;
            return Ok(with_response_metadata(
                response,
                timings_report.as_ref(),
                recall_start,
                include_result_status,
                limit_truncated,
            ));
        }

        if results.is_empty() && ann_degraded {
            // #1657: mirror the budget-cap precedent — an empty degraded
            // response changes shape to {results: [], degraded: true,
            // degraded_reason} because a bare [] would be indistinguishable
            // from a genuine no-match. Non-empty degraded responses keep the
            // bare-array shape with per-item "degraded" stamps,
            // "ann_unavailable" or "short_term_scan_bound" (load-bearing for callers that index the top-level
            // array).
            let reason = ann_degraded_reason
                .unwrap_or_else(|| super::common::ANN_DEGRADED_REASON.to_string());
            khive_storage::ensure_request_read_active("memory.recall")?;
            let response = to_json(&json!({
                "results": results,
                "degraded": true,
                // Captured at the failure site (see
                // collect_model_ann_hits_inner / collect_model_ann_hits).
                "degraded_reason": reason,
            }))?;
            return Ok(with_response_metadata(
                response,
                timings_report.as_ref(),
                recall_start,
                include_result_status,
                limit_truncated,
            ));
        }

        khive_storage::ensure_request_read_active("memory.recall")?;
        let response = to_json(&results)?;
        Ok(with_response_metadata(
            response,
            timings_report.as_ref(),
            recall_start,
            include_result_status,
            limit_truncated,
        ))
    }

    fn track_recall_serve(
        &self,
        token: &NamespaceToken,
        registry: &VerbRegistry,
        fields: RecallServeFields<'_>,
    ) {
        let RecallServeFields {
            query_raw,
            served_by_profile_id,
            serve_attribution,
            configured_defaults,
            target_ids,
            latency_us,
            ann_degraded,
            ann_degraded_reason,
            label,
        } = fields;
        let label = label.map(str::to_string);
        let registry = registry.clone();
        let namespace = token.namespace().as_str().to_string();
        let query_raw = query_raw.to_string();
        let query_class = compute_query_class(&query_raw);
        let served_by_profile_id = served_by_profile_id.map(str::to_string);
        let served_at_us = chrono::Utc::now().timestamp_micros();
        let actor = format!("{}:{}", token.actor().kind, token.actor().id);
        let runtime = self.runtime.clone();
        let token = token.clone();

        khive_runtime::track_recall_ledger_task(async move {
            // The serve ledger lives in the brain pack; without it loaded
            // there is nothing to record, so skip the guaranteed-failed
            // dispatch (and its per-recall warn) entirely.
            if registry.has_verb("brain.record_serve") {
                let ledger_attribution = if configured_defaults {
                    "configured_defaults"
                } else {
                    serve_attribution.as_str()
                };
                let mut ledger_params = json!({
                    "namespace": namespace,
                    "consumer_kind": "recall",
                    "target_ids": target_ids.clone(),
                    "ordered_targets": true,
                    "query_raw": query_raw.clone(),
                    "served_at": served_at_us,
                    "serve_attribution": ledger_attribution,
                });
                if let Some(ref profile_id) = served_by_profile_id {
                    ledger_params["served_by_profile_id"] = json!(profile_id);
                }
                if let Err(error) = registry
                    .dispatch_with_identity(
                        "brain.record_serve",
                        ledger_params,
                        Some(RequestIdentity::from_token(&token)),
                    )
                    .await
                {
                    tracing::warn!(
                        error = %error,
                        "serve ledger dispatch failed; recall result is unaffected"
                    );
                }
            }

            emit_recall_executed_event(
                &runtime,
                &token,
                &registry,
                RecallExecutedFields {
                    actor,
                    served_by_profile_id,
                    serve_attribution,
                    query_raw,
                    query_class,
                    target_ids,
                    latency_us,
                    ann_degraded,
                    ann_degraded_reason,
                    label,
                },
            )
            .await;
        });
    }
}

/// Values captured at the recall response boundary for background serve
/// accounting and telemetry.
struct RecallServeFields<'a> {
    query_raw: &'a str,
    served_by_profile_id: Option<&'a str>,
    serve_attribution: ServeAttribution,
    configured_defaults: bool,
    target_ids: Vec<String>,
    latency_us: i64,
    /// #836: at least one vector leg was served FTS-only for this recall. The
    /// response envelope already distinguishes this from a genuine no-match;
    /// the event plane could not, so it is carried through here.
    ann_degraded: bool,
    /// Reason captured at the failure site, `None` when the recall was not
    /// degraded.
    ann_degraded_reason: Option<String>,
    /// The caller's validated `label`, when one was supplied.
    label: Option<&'a str>,
}

/// Fields for the best-effort `RecallExecuted` telemetry event. Grouped into a
/// struct rather than passed positionally to stay under clippy's
/// too-many-arguments threshold.
struct RecallExecutedFields {
    actor: String,
    served_by_profile_id: Option<String>,
    serve_attribution: ServeAttribution,
    query_raw: String,
    query_class: String,
    target_ids: Vec<String>,
    latency_us: i64,
    ann_degraded: bool,
    ann_degraded_reason: Option<String>,
    label: Option<String>,
}

/// Append best-effort recall telemetry without affecting the recall response.
///
/// khive#36: carries the full returned result-ID list (both `candidates` and
/// `selected` — the recall pipeline does not track a broader pre-selection
/// candidate pool at this emission boundary, so every served id is reported
/// as both), the typed result kind (`memory.recall` always serves `note`
/// substrate records), the full query text, `served_by_profile_id`, the
/// tri-state `serve_attribution`, the calling actor, and a timestamp
/// (`Event::new` stamps `created_at`).
async fn emit_recall_executed_event(
    rt: &KhiveRuntime,
    token: &NamespaceToken,
    registry: &VerbRegistry,
    fields: RecallExecutedFields,
) {
    let RecallExecutedFields {
        actor,
        served_by_profile_id,
        serve_attribution,
        query_raw,
        query_class,
        target_ids,
        latency_us,
        ann_degraded,
        ann_degraded_reason,
        label,
    } = fields;
    let batch = registry.audit_batch_handle();
    // Only the legacy no-batch route obtains a token-decorated runtime store.
    // A configured batch owns accepted rows even after its caller times out.
    let store = if batch.is_none() {
        match rt.events(token) {
            Ok(store) => Some(store),
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    namespace = token.namespace().as_str(),
                    event_kind = "recall_executed",
                    "recall_executed event store acquisition failed; recall result is unaffected"
                );
                return;
            }
        }
    } else {
        None
    };
    let result_count = target_ids.len();
    // A degraded recall that returns nothing is a different state from a
    // genuine no-match, and both serve `result_count: 0`. The response
    // envelope has carried that distinction since #1657; without these two
    // fields the event plane collapses them into one row, so a count of
    // recalls cannot tell a configuration problem from an empty corpus.
    let mut payload = json!({
        "actor": actor,
        "served_by_profile_id": served_by_profile_id,
        "serve_attribution": serve_attribution,
        "query": query_raw,
        "query_class": query_class,
        "result_kind": "note",
        "result_count": result_count,
        "candidates": target_ids.clone(),
        "selected": target_ids,
        "latency_us": latency_us,
        "degraded": ann_degraded,
    });
    if ann_degraded {
        payload["degraded_reason"] =
            json!(ann_degraded_reason
                .unwrap_or_else(|| super::common::ANN_DEGRADED_REASON.to_string()));
    }
    // The caller's call-site label: `brain.event_counts` counts recall_executed
    // rows by it in counts_by_label. Absent when the caller gave none.
    if let Some(label) = label {
        payload["label"] = json!(label);
    }
    let event = khive_storage::Event::new(
        token.namespace().as_str(),
        "memory.recall",
        khive_types::EventKind::RecallExecuted,
        khive_types::SubstrateKind::Event,
        actor,
    )
    .with_payload(payload)
    .with_duration_us(latency_us);
    if let Some(batch) = batch {
        // The registry sink is raw: attribution must come from the sealed
        // caller token rather than the identity used to build the registry.
        let row = PreparedAuditRow {
            event: EventAttribution::from_token(token).stamp(event),
            producer: AuditProducer::RecallExecuted,
        };
        if let Err(reason) = batch.submit(row).await {
            tracing::warn!(
                ?reason,
                namespace = token.namespace().as_str(),
                event_kind = "recall_executed",
                "recall_executed batch submission failed; recall result is unaffected"
            );
        }
        // Never resubmit or direct-append: a timed-out row may still commit.
        return;
    }
    if let Some(store) = store {
        if let Err(err) = store.append_event(event).await {
            tracing::warn!(
                error = %err,
                "recall_executed event append failed; recall result is unaffected"
            );
        }
    }
}

/// One set insertion per prefix; the first occurrence keeps its original score.
fn duplicate_prefix_flags(prefixes: &[String]) -> impl Iterator<Item = bool> + '_ {
    let mut seen = HashSet::with_capacity(prefixes.len());
    prefixes.iter().map(move |prefix| {
        #[cfg(test)]
        loop_3711_tests::visit();
        !seen.insert(prefix.as_str())
    })
}

#[cfg(test)]
#[path = "recall_loop_3711_tests.rs"]
mod loop_3711_tests;

#[cfg(test)]
#[path = "recall_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "recall_result_status_tests.rs"]
mod result_status_tests;

#[cfg(test)]
#[path = "recall_audit_batch_tests.rs"]
mod audit_batch_tests;

#[cfg(test)]
#[path = "recall_strategy_legs_tests.rs"]
mod strategy_legs_tests;

#[cfg(test)]
#[path = "recall_profile_tests.rs"]
mod profile_tests;
