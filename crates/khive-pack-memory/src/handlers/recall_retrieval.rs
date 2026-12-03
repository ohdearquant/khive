//! Per-input collection and bounded candidate admission for recall.

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use khive_fusion::{reciprocal_rank_fusion, FusionStrategy, DEFAULT_RRF_K};
use khive_runtime::{NamespaceToken, RuntimeError, SearchSource};
use khive_storage::note::Note;
use serde_json::{json, Value};
use uuid::Uuid;

use super::super::common::{
    fuse_for_query, note_has_any_tag, note_matches_tags, plog_n, RecallCandidateParams,
    RecallCandidateSet, RecallParams, RecallStageTimings, DEFAULT_SALIENCE_EPISODIC,
    DEFAULT_SALIENCE_SEMANTIC,
};
use super::{filter_recall_candidate_streams, retrieval_round_report};
use crate::config::RecallConfig;
use crate::scoring::{
    contains_cjk, extract_entity_candidates, normalize_rank_fusion_scores, normalize_rrf_scores,
    ScoringConfig,
};
use crate::MemoryPack;

pub(super) struct RecallQueryOccurrence {
    pub(super) query_index: usize,
    pub(super) normalized_relevance: f32,
    pub(super) raw_score: Option<f32>,
    pub(super) fused_score: f64,
    pub(super) source: SearchSource,
}

pub(super) struct AdmittedRecallNote {
    pub(super) note: Note,
    pub(super) occurrences: Vec<RecallQueryOccurrence>,
}

pub(super) struct RecallRetrieval {
    pub(super) admitted_notes: Vec<AdmittedRecallNote>,
    pub(super) fused_count: usize,
    pub(super) ann_degraded: bool,
    pub(super) ann_degraded_reason: Option<String>,
    pub(super) degraded_stamp: &'static str,
    pub(super) recall_stage_timings: RecallStageTimings,
    pub(super) timings_report: Option<Value>,
    pub(super) per_model: Option<Vec<Value>>,
}

pub(super) struct RecallRetrievalOptions<'a> {
    pub(super) work_deadline: super::RecallWorkDeadline,
    pub(super) candidates: RecallCandidateParams<'a>,
    pub(super) params: &'a RecallParams,
    pub(super) config: &'a RecallConfig,
    pub(super) scoring: &'a ScoringConfig,
    pub(super) excluded_ids: &'a HashSet<Uuid>,
    pub(super) created_after_us: Option<i64>,
    pub(super) created_before_us: Option<i64>,
    pub(super) session_wait_end: Instant,
    pub(super) wait_by_request: Instant,
    pub(super) limit: usize,
    pub(super) include_timings: bool,
    pub(super) is_verbose: bool,
    pub(super) profile_call_id: Option<u64>,
}

struct GatheredInput {
    candidates: RecallCandidateSet,
    memory_ids: HashSet<Uuid>,
    notes_by_id: HashMap<Uuid, Note>,
    candidate_limit: u32,
    hydration_us: u128,
}

impl RecallRetrievalOptions<'_> {
    fn in_window(&self, note: &Note) -> bool {
        self.created_after_us
            .is_none_or(|after| note.created_at >= after)
            && self
                .created_before_us
                .is_none_or(|before| note.created_at < before)
    }

    fn count_widening_eligible(
        &self,
        candidates: &RecallCandidateSet,
        notes: &HashMap<Uuid, Note>,
    ) -> usize {
        // Preserve the established widening signal for each query.
        let kept: Option<HashSet<Uuid>> = match &self.config.fuse_strategy {
            FusionStrategy::KeywordOnly => Some(
                candidates
                    .text_hits
                    .iter()
                    .map(|hit| hit.subject_id)
                    .collect(),
            ),
            FusionStrategy::VectorOnly => Some(
                candidates
                    .vector_hits_per_model
                    .iter()
                    .flat_map(|(_, hits)| hits.iter().map(|hit| hit.subject_id))
                    .collect(),
            ),
            _ => None,
        };
        notes
            .iter()
            .filter(|(id, note)| {
                self.in_window(note) && kept.as_ref().is_none_or(|k| k.contains(id))
            })
            .count()
    }

    fn admits_occurrence(&self, note: &Note, raw_score: Option<f32>) -> bool {
        let memory_type = note
            .properties
            .as_ref()
            .and_then(|properties| properties.get("memory_type"))
            .and_then(Value::as_str)
            .unwrap_or("episodic");
        let salience = note.salience.unwrap_or(if memory_type == "semantic" {
            DEFAULT_SALIENCE_SEMANTIC
        } else {
            DEFAULT_SALIENCE_EPISODIC
        });
        if raw_score.is_some_and(|score| score < self.scoring.min_raw_relevance)
            || salience < self.config.min_salience
        {
            return false;
        }
        self.params
            .memory_type
            .as_deref()
            .is_none_or(|kind| memory_type == kind)
            && self
                .params
                .tags
                .as_ref()
                .filter(|tags| !tags.is_empty())
                .is_none_or(|tags| {
                    note_matches_tags(note.properties.as_ref(), tags, self.params.tag_mode)
                })
            && self
                .params
                .exclude_tags
                .as_ref()
                .filter(|tags| !tags.is_empty())
                .is_none_or(|tags| !note_has_any_tag(note.properties.as_ref(), tags))
            && self.in_window(note)
    }
}

impl MemoryPack {
    async fn gather_recall_input(
        &self,
        token: &NamespaceToken,
        query: &str,
        options: &RecallRetrievalOptions<'_>,
        timings: &mut RecallStageTimings,
        round_reports: &mut Vec<Value>,
    ) -> Result<GatheredInput, RuntimeError> {
        let mut params = options.candidates;
        params.cjk_fts_bypass = options.scoring.enable_cjk_fts_bypass && contains_cjk(query);
        let mut round = 1;
        let mut hydration_us = 0;
        loop {
            options.work_deadline.check()?;
            let mut candidates = Box::pin(self.collect_recall_candidates_with_session(
                query,
                token,
                params,
                options.session_wait_end,
                options.wait_by_request,
            ))
            .await?;
            let raw_saturated = filter_recall_candidate_streams(
                &mut candidates,
                options.excluded_ids,
                params.candidate_limit,
                params.legs,
            );
            timings.add_retrieval_round(candidates.timings);
            let hydrate_started = Instant::now();
            let (memory_ids, notes_by_id) =
                self.load_memory_candidate_notes(token, &candidates).await?;
            let hydrate_elapsed = hydrate_started.elapsed();
            timings.add_hydration(hydrate_elapsed);
            hydration_us += hydrate_elapsed.as_micros();
            let eligible = options.count_widening_eligible(&candidates, &notes_by_id);
            if options.include_timings {
                round_reports.push(retrieval_round_report(
                    params.candidate_limit,
                    &candidates,
                    notes_by_id.len(),
                    eligible,
                    hydrate_elapsed,
                ));
            }
            let widened = params
                .candidate_limit
                .saturating_mul(4)
                .min(options.scoring.max_recall_candidates as u32);
            if round >= params.ann_overfetch_max_rounds
                || eligible >= options.limit
                || !raw_saturated
                || widened <= params.candidate_limit
            {
                return Ok(GatheredInput {
                    candidates,
                    memory_ids,
                    notes_by_id,
                    candidate_limit: params.candidate_limit,
                    hydration_us,
                });
            }
            params.candidate_limit = widened;
            round += 1;
        }
    }

    pub(super) async fn retrieve_recall_inputs(
        &self,
        token: &NamespaceToken,
        queries: &[&str],
        options: RecallRetrievalOptions<'_>,
    ) -> Result<RecallRetrieval, RuntimeError> {
        let mut notes = HashMap::<Uuid, AdmittedRecallNote>::new();
        let mut ranked_inputs = Vec::with_capacity(queries.len());
        let mut round_reports = Vec::new();
        let mut recall_stage_timings = RecallStageTimings::default();
        let mut fused_count = 0;
        let mut raw_candidate_count = 0;
        let mut hydrated_count = 0;
        let mut candidate_us = 0;
        let mut hydration_us = 0;
        let mut fusion_us = 0;
        let mut ann_degraded = false;
        let mut ann_degraded_reason = None;
        let mut text_scan_stop = None;
        let mut per_model = None;
        let multi = queries.len() > 1;

        for (query_index, query) in queries.iter().copied().enumerate() {
            let gather_started = options.profile_call_id.map(|_| Instant::now());
            let GatheredInput {
                candidates,
                memory_ids,
                mut notes_by_id,
                candidate_limit,
                hydration_us: input_hydration_us,
            } = Box::pin(self.gather_recall_input(
                token,
                query,
                &options,
                &mut recall_stage_timings,
                &mut round_reports,
            ))
            .await?;
            if let Some(started) = gather_started {
                candidate_us += started.elapsed().as_micros();
                hydration_us += input_hydration_us;
            }
            ann_degraded |= candidates.ann_degraded;
            if ann_degraded_reason.is_none() {
                ann_degraded_reason = candidates.ann_degraded_reason.clone();
            }
            // A text leg whose short-term scan stopped at its row bound with
            // older rows unread may be missing an older match.
            if text_scan_stop.is_none() {
                text_scan_stop = candidates
                    .text_short_term_scan
                    .filter(|scan| scan.stopped_at_bound);
            }
            raw_candidate_count += candidates.text_hits.len()
                + candidates
                    .vector_hits_per_model
                    .iter()
                    .map(|(_, hits)| hits.len())
                    .sum::<usize>();
            hydrated_count += notes_by_id.len();
            if !multi && options.is_verbose && candidates.vector_hits_per_model.len() > 1 {
                per_model = Some(vector_model_diagnostics(&candidates, &memory_ids));
            }

            let fusion_started = options.profile_call_id.map(|_| Instant::now());
            let fused = fuse_for_query(
                &candidates,
                &memory_ids,
                options.config,
                candidate_limit as usize,
                query,
                options.candidates.embedding_model,
            )?;
            fused_count += fused.len();
            let pairs = fused
                .iter()
                .map(|hit| (hit.entity_id, hit.score.to_f64() as f32))
                .collect();
            let normalized = if matches!(&options.config.fuse_strategy, FusionStrategy::Rrf { .. })
            {
                normalize_rrf_scores(pairs, options.scoring)
            } else {
                normalize_rank_fusion_scores(pairs, options.scoring)
            };
            // Preserve the scalar map's last source for a repeated passthrough ID.
            let scalar_sources: HashMap<_, _> = if multi {
                HashMap::new()
            } else {
                fused
                    .iter()
                    .map(|hit| (hit.entity_id, hit.source))
                    .collect()
            };
            let raw_scores = raw_vector_scores(&candidates);
            let mut ranked_input = Vec::with_capacity(fused.len());
            for hit in fused {
                let id = hit.entity_id;
                let Some(&normalized_relevance) = normalized.get(&id) else {
                    continue;
                };
                let Some(note) = notes_by_id.remove(&id) else {
                    continue;
                };
                let raw_score = raw_scores.get(&id).copied();
                if !options.admits_occurrence(&note, raw_score) {
                    continue;
                }
                ranked_input.push((id, hit.score));
                notes
                    .entry(id)
                    .or_insert_with(|| AdmittedRecallNote {
                        note,
                        occurrences: Vec::new(),
                    })
                    .occurrences
                    .push(RecallQueryOccurrence {
                        query_index,
                        normalized_relevance,
                        raw_score,
                        fused_score: hit.score.to_f64(),
                        source: scalar_sources.get(&id).copied().unwrap_or(hit.source),
                    });
            }
            ranked_inputs.push(ranked_input);
            if let Some(started) = fusion_started {
                fusion_us += started.elapsed().as_micros();
            }
        }

        // All input lists are normalized independently. Outer RRF selects IDs only.
        let outer_started = options.profile_call_id.map(|_| Instant::now());
        let ranked = if multi {
            reciprocal_rank_fusion(ranked_inputs, DEFAULT_RRF_K)
        } else {
            ranked_inputs.into_iter().next().unwrap_or_default()
        };
        let admission_cap = if multi {
            options.scoring.max_recall_candidates
        } else {
            ranked.len()
        };
        let admitted_notes = ranked
            .into_iter()
            .take(admission_cap)
            .filter_map(|(id, _)| notes.remove(&id))
            .collect();

        if let (Some(call_id), Some(started)) = (options.profile_call_id, outer_started) {
            fusion_us += started.elapsed().as_micros();
            // Candidate gathering includes its hydration, as it did for scalar recall.
            plog_n(call_id, "candidates", candidate_us, raw_candidate_count);
            plog_n(call_id, "hydration", hydration_us, hydrated_count);
            plog_n(call_id, "fusion", fusion_us, fused_count);
        }

        let timings_report = options.include_timings.then(|| {
            let mut report = recall_stage_timings.stage_report();
            report["retrieval_rounds"] = json!(round_reports.len());
            report["rounds"] = Value::Array(round_reports);
            report["hidden_incoming_us"] = Value::Null;
            report
        });
        // An ANN degradation keeps its own stamp and reason; a short-term scan
        // stop rides the same channel with its own stamp and reason.
        let degraded_stamp = if ann_degraded {
            super::super::common::ANN_DEGRADED_REASON
        } else {
            super::super::common::SHORT_TERM_SCAN_DEGRADED
        };
        if !ann_degraded {
            ann_degraded_reason =
                text_scan_stop.map(super::super::common::short_term_scan_stop_reason);
        }
        let ann_degraded = ann_degraded || text_scan_stop.is_some();
        Ok(RecallRetrieval {
            admitted_notes,
            fused_count,
            ann_degraded,
            ann_degraded_reason,
            degraded_stamp,
            recall_stage_timings,
            timings_report,
            per_model,
        })
    }

    pub(super) async fn recall_entity_names_by_query(
        &self,
        token: &NamespaceToken,
        queries: &[&str],
        explicit: Option<&[String]>,
        work_deadline: super::RecallWorkDeadline,
    ) -> Result<Vec<Vec<String>>, RuntimeError> {
        if let Some(names) = explicit {
            let names = names
                .iter()
                .map(|name| name.to_lowercase())
                .collect::<Vec<_>>();
            return Ok(vec![names; queries.len()]);
        }
        let mut all = Vec::with_capacity(queries.len());
        for query in queries {
            work_deadline.check()?;
            let mut names = extract_entity_candidates(query);
            match self.entity_anchored_candidates(token, query).await {
                Ok(anchored) => {
                    for name in anchored {
                        if !names.contains(&name) {
                            names.push(name);
                        }
                    }
                }
                Err(error) => {
                    work_deadline.check()?;
                    tracing::warn!(
                        error = %error,
                        "ADR-104 §5: entity-anchored candidate lookup failed; \
                         falling back to capitalized-token extraction only"
                    );
                }
            }
            all.push(names);
        }
        Ok(all)
    }
}

fn raw_vector_scores(candidates: &RecallCandidateSet) -> HashMap<Uuid, f32> {
    let mut scores = HashMap::new();
    for (_, hits) in &candidates.vector_hits_per_model {
        for hit in hits {
            let score = hit.score.to_f64() as f32;
            scores
                .entry(hit.subject_id)
                .and_modify(|prior| {
                    if score > *prior {
                        *prior = score;
                    }
                })
                .or_insert(score);
        }
    }
    scores
}

fn vector_model_diagnostics(
    candidates: &RecallCandidateSet,
    memory_ids: &HashSet<Uuid>,
) -> Vec<Value> {
    candidates
        .vector_hits_per_model
        .iter()
        .map(|(model, hits)| {
            let hits_json: Vec<Value> = hits
                .iter()
                .filter(|hit| memory_ids.contains(&hit.subject_id))
                .map(|hit| {
                    json!({
                        "id": hit.subject_id.to_string(),
                        "score": hit.score.to_f64(),
                        "rank": hit.rank,
                    })
                })
                .collect();
            json!({ "model": model, "hits": hits_json })
        })
        .collect()
}
