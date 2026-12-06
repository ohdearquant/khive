//! Shared types, utilities, and pipeline helpers for the memory verb handlers.
//! See `crates/khive-pack-memory/docs/api/recall-pipeline.md`.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::AtomicU64;
use std::task::Poll;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

use khive_brain_core::{LOCAL_FACTOR_MAX, LOCAL_FACTOR_MIN};
use khive_fusion::FusionStrategy;
use khive_retrieval::hybrid::{
    combine_best_ranked_evidence, fuse_labelled_scored, HitLabel, HybridConfig,
};
use khive_runtime::secret_gate::{mask_for_redaction_surface, RedactionSurface};
use khive_runtime::{
    fts_text_leg_or_err, MemoryRecallPipeline, NamespaceToken, NoteCandidate, RuntimeError,
    SearchHit, SearchSource, VerbRegistry,
};
use khive_score::DeterministicScore;
use khive_storage::types::{
    PageRequest, ShortTermScan, TextFilter, TextQueryMode, TextSearchHit, TextSearchOptions,
    TextSearchRequest, VectorSearchHit, VectorSearchRequest,
};
use khive_storage::EntityFilter;
use khive_types::SubstrateKind;

use super::query_ir_adapter as query_ir;
use crate::ann::{self, AnnKey};
use crate::config::{
    is_english_only_embedding_model, RecallConfig, ScoreBreakdown, WeightedContributions,
};
use crate::query_cache::QueryEmbeddingCache;
use crate::MemoryPack;
use khive_retrieval::hybrid::executor::{finish_collect, CollectionPlan};
use khive_retrieval::QueryNode;

/// Test-only per-model retrieval failpoints for exercising `collect_model_ann_hits`'
/// engine-failure isolation (ADR-031) without a real ANN or sqlite-vec outage.
#[cfg(test)]
pub(super) mod retrieval_failpoints {
    use std::collections::{HashMap, HashSet};
    use std::sync::{Arc, Mutex, OnceLock};

    use tokio::sync::Notify;

    #[derive(Default)]
    struct AnnBuildHookState {
        entered: Notify,
        release: Notify,
        completed: Notify,
    }

    /// RAII guard for one model's detached ANN build. Dropping the guard always
    /// releases a held task and unregisters the hook so a failed test cannot
    /// strand later tests in the same process.
    pub struct AnnBuildHook {
        model: String,
        state: Arc<AnnBuildHookState>,
    }

    impl AnnBuildHook {
        pub async fn wait_entered(&self) {
            self.state.entered.notified().await;
        }

        pub fn release(&self) {
            self.state.release.notify_one();
        }

        pub async fn wait_completed(&self) {
            self.state.completed.notified().await;
        }
    }

    impl Drop for AnnBuildHook {
        fn drop(&mut self) {
            self.release();
            let mut hooks = ann_build_hooks().lock().unwrap();
            let owns_entry = hooks
                .get(&self.model)
                .is_some_and(|state| Arc::ptr_eq(state, &self.state));
            if owns_entry {
                hooks.remove(&self.model);
            }
        }
    }

    fn ann() -> &'static Mutex<HashSet<String>> {
        static S: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
        S.get_or_init(Default::default)
    }

    fn vec() -> &'static Mutex<HashSet<String>> {
        static S: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
        S.get_or_init(Default::default)
    }

    fn ann_build_hooks() -> &'static Mutex<HashMap<String, Arc<AnnBuildHookState>>> {
        static HOOKS: OnceLock<Mutex<HashMap<String, Arc<AnnBuildHookState>>>> = OnceLock::new();
        HOOKS.get_or_init(Default::default)
    }

    pub fn hold_ann_build(model: &str) -> AnnBuildHook {
        let state = Arc::new(AnnBuildHookState::default());
        match ann_build_hooks().lock().unwrap().entry(model.to_owned()) {
            std::collections::hash_map::Entry::Occupied(_) => {
                panic!("detached ANN build hook already installed for {model}")
            }
            std::collections::hash_map::Entry::Vacant(slot) => {
                slot.insert(Arc::clone(&state));
            }
        }
        AnnBuildHook {
            model: model.to_owned(),
            state,
        }
    }

    pub(super) async fn before_ann_build(model: &str) {
        let hook = ann_build_hooks().lock().unwrap().get(model).cloned();
        if let Some(hook) = hook {
            hook.entered.notify_one();
            hook.release.notified().await;
        }
    }

    pub(super) fn after_ann_build(model: &str) {
        let hook = ann_build_hooks().lock().unwrap().get(model).cloned();
        if let Some(hook) = hook {
            hook.completed.notify_one();
        }
    }

    pub fn fail_ann(model: &str) {
        ann().lock().unwrap().insert(model.to_owned());
    }

    pub fn clear_ann(model: &str) {
        ann().lock().unwrap().remove(model);
    }

    pub fn fail_vec(model: &str) {
        vec().lock().unwrap().insert(model.to_owned());
    }

    pub fn clear_vec(model: &str) {
        vec().lock().unwrap().remove(model);
    }

    pub(super) fn ann_flagged(model: &str) -> bool {
        ann().lock().unwrap().contains(model)
    }

    pub(super) fn vec_flagged(model: &str) -> bool {
        vec().lock().unwrap().contains(model)
    }
}

// KHIVE_RECALL_PROFILE emits per-call stage JSON to stderr.
pub(super) static RECALL_CALL_ID: AtomicU64 = AtomicU64::new(0);

// A recall can resume on another worker or interleave with another recall.
tokio::task_local! {
    pub(super) static PROF_CID: u64;
}

pub(super) fn recall_profile_enabled(runtime: &khive_runtime::KhiveRuntime) -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let enabled = *ENABLED.get_or_init(|| std::env::var("KHIVE_RECALL_PROFILE").is_ok());
    runtime.record_config_locked("KHIVE_RECALL_PROFILE", || enabled.to_string());
    enabled
}

pub(crate) fn ann_overfetch_max_rounds(runtime: &khive_runtime::KhiveRuntime) -> usize {
    static ROUNDS: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let rounds = *ROUNDS.get_or_init(|| {
        std::env::var("ANN_OVERFETCH_MAX_ROUNDS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(3)
    });
    runtime.record_config_locked("ANN_OVERFETCH_MAX_ROUNDS", || rounds.to_string());
    rounds
}

/// Return the cached ANN readiness timeout, defaulting to 8 seconds.
/// See `crates/khive-pack-memory/docs/api/configuration.md`.
pub(super) fn ann_ready_timeout_ms(runtime: &khive_runtime::KhiveRuntime) -> u64 {
    static TIMEOUT_MS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let ms = *TIMEOUT_MS.get_or_init(|| {
        const DEFAULT_ANN_READY_TIMEOUT_MS: u64 = 8_000;
        std::env::var("KHIVE_MEMORY_ANN_READY_TIMEOUT_MS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(DEFAULT_ANN_READY_TIMEOUT_MS)
    });
    runtime.record_config_locked("KHIVE_MEMORY_ANN_READY_TIMEOUT_MS", || ms.to_string());
    ms
}

#[inline(always)]
pub(super) fn plog(call_id: u64, stage: &str, us: u128) {
    eprintln!(r#"{{"c":{},"s":"{}","us":{}}}"#, call_id, stage, us);
}

#[inline(always)]
pub(super) fn plog_n(call_id: u64, stage: &str, us: u128, n: usize) {
    eprintln!(
        r#"{{"c":{},"s":"{}","us":{},"n":{}}}"#,
        call_id, stage, us, n
    );
}

/// Embed one model/query pair with the instruction-aware runtime path and local LRU.
pub(super) async fn embed_query_model(
    runtime: khive_runtime::KhiveRuntime,
    cache: QueryEmbeddingCache,
    model_name: String,
    query: String,
) -> Result<(String, Vec<f32>), RuntimeError> {
    if runtime.embedder_dimensions(&model_name).is_none() {
        return Err(RuntimeError::UnknownModel(model_name));
    }
    if let Some(v) = cache.get(&model_name, &query) {
        return Ok((model_name, v));
    }
    // A provider's `embed_query` runs inline here, so a panic would otherwise unwind
    // through every sibling model's embedding. Contain it to this model; nothing is
    // cached for a panicked embed because the error returns before `cache.put`.
    let mut embed = Box::pin(runtime.embed_query_with_model(&model_name, &query));
    let guarded = std::future::poll_fn(|cx| {
        let polled = catch_unwind(AssertUnwindSafe(|| embed.as_mut().poll(cx)));
        match polled {
            Ok(poll) => poll.map(Ok),
            Err(payload) => Poll::Ready(Err(payload)),
        }
    });
    let out = khive_storage::await_request_read_phase("memory.recall.embedding", guarded).await?;
    // Release the borrows of `model_name` and `query` before `model_name` moves out below.
    drop(embed);
    let v = out.map_err(|payload| {
        let message = payload
            .downcast_ref::<&str>()
            .map(|message| (*message).to_owned())
            .or_else(|| payload.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "non-string panic payload".to_owned());
        RuntimeError::Internal(format!("recall embed task panicked: {message}"))
    })??;
    cache.put(&model_name, &query, v.clone());
    Ok((model_name, v))
}

type NamedEmbedResult = (String, Result<(String, Vec<f32>), RuntimeError>);

#[cfg(test)]
#[path = "common_embedding_tests.rs"]
mod embedding_tests;

#[cfg(test)]
#[path = "common_cold_embedding_tests.rs"]
mod cold_embedding_tests;

#[cfg(test)]
#[path = "common_embed_branch_tests.rs"]
mod embed_branch_tests;

/// Partition per-engine embed results into successes, warning on each failure so one
/// unhealthy embedding engine degrades recall instead of aborting it. Errors only if
/// every engine failed.
pub(super) fn collect_embed_results(
    named_results: Vec<NamedEmbedResult>,
) -> Result<Vec<(String, Vec<f32>)>, RuntimeError> {
    khive_storage::ensure_request_read_active("memory.recall")?;
    let mut oks = Vec::with_capacity(named_results.len());
    let mut failures = Vec::new();
    for (model_name, result) in named_results {
        match result {
            Ok(pair) => oks.push(pair),
            Err(e) => {
                khive_storage::ensure_request_read_active("memory.recall")?;
                tracing::warn!(
                    model = %model_name,
                    error = %e,
                    "recall: embedding failed for engine, degrading to remaining engines"
                );
                failures.push(format!("{model_name}: {e}"));
            }
        }
    }
    if oks.is_empty() {
        return Err(RuntimeError::Internal(format!(
            "recall: all embedding engines failed: {}",
            failures.join("; ")
        )));
    }
    Ok(oks)
}

pub(super) fn to_json<T: serde::Serialize>(v: &T) -> Result<Value, RuntimeError> {
    serde_json::to_value(v).map_err(|e| RuntimeError::InvalidInput(e.to_string()))
}

pub(super) fn decode_params<T: serde::de::DeserializeOwned>(params: Value) -> Result<T, String> {
    serde_json::from_value(params).map_err(|error| {
        mask_for_redaction_surface(RedactionSurface::GateProbe, &error.to_string()).into_owned()
    })
}

pub(super) fn deser<T: serde::de::DeserializeOwned>(params: Value) -> Result<T, RuntimeError> {
    decode_params(params).map_err(RuntimeError::InvalidInput)
}

pub(crate) fn validate_memory_type(mt: &str) -> Result<(), RuntimeError> {
    match mt {
        "episodic" | "semantic" => Ok(()),
        other => Err(RuntimeError::InvalidInput(format!(
            "unknown memory_type {:?}; valid: episodic | semantic",
            mask_for_redaction_surface(RedactionSurface::GateProbe, other)
        ))),
    }
}

pub(super) fn parse_fusion_strategy_str(s: &str) -> Result<FusionStrategy, RuntimeError> {
    match s {
        "rrf" => Ok(FusionStrategy::Rrf { k: 60 }),
        "weighted" => Ok(FusionStrategy::Weighted {
            weights: vec![0.7, 0.3],
        }),
        "union" => Ok(FusionStrategy::Union),
        "vector_only" => Ok(FusionStrategy::VectorOnly),
        "keyword_only" => Ok(FusionStrategy::KeywordOnly),
        other => Err(RuntimeError::InvalidInput(format!(
            "invalid fusion_strategy {:?}: must be one of \"rrf\", \"weighted\", \"union\", \"vector_only\", \"keyword_only\"",
            mask_for_redaction_surface(RedactionSurface::GateProbe, other)
        ))),
    }
}

/// Apply the `fusion_strategy` a recall request names to the effective configuration.
///
/// A request naming `weighted` keeps the configured weights and one naming `rrf` keeps the
/// configured constant `k`, so naming a strategy never replaces a value the configuration
/// already carries. When the configured strategy is of another kind there is nothing to keep
/// and the named strategy's built-in default applies. A request naming no strategy leaves the
/// configuration untouched.
pub(crate) fn apply_requested_fusion_strategy(
    cfg: &mut RecallConfig,
    requested: Option<&str>,
) -> Result<(), RuntimeError> {
    let Some(name) = requested else {
        return Ok(());
    };
    let mut strategy = parse_fusion_strategy_str(name)?;
    match (&mut strategy, &cfg.fuse_strategy) {
        (
            FusionStrategy::Weighted { weights: new_w },
            FusionStrategy::Weighted { weights: old_w },
        ) => {
            *new_w = old_w.clone();
        }
        (FusionStrategy::Rrf { k: new_k }, FusionStrategy::Rrf { k: old_k }) => {
            *new_k = *old_k;
        }
        _ => {}
    }
    cfg.fuse_strategy = strategy;
    Ok(())
}

/// Resolve an explicit or actor-plus-namespace recall profile; omit global fallback.
pub(super) async fn resolve_serving_profile(
    brain_profile: &Option<String>,
    token: &NamespaceToken,
    registry: &VerbRegistry,
) -> Option<String> {
    use khive_brain_core::profile::ConsumerProfileResolution;

    match resolve_serving_profile_observed(brain_profile, token, registry).await {
        ConsumerProfileResolution::Bound(id) => Some(id),
        ConsumerProfileResolution::NoBinding | ConsumerProfileResolution::Unavailable => None,
    }
}

pub(super) async fn resolve_serving_profile_observed(
    brain_profile: &Option<String>,
    token: &NamespaceToken,
    registry: &VerbRegistry,
) -> khive_brain_core::profile::ConsumerProfileResolution {
    if let Some(profile_id) = brain_profile {
        return khive_brain_core::profile::ConsumerProfileResolution::Bound(profile_id.clone());
    }
    Box::pin(
        khive_brain_core::profile::resolve_consumer_profile_observed(
            registry,
            token,
            khive_brain_core::ConsumerKind::Recall,
        ),
    )
    .await
}

/// Maximum entity posteriors restored from a served profile snapshot.
pub(super) const PROFILE_STATE_ENTITY_CAPACITY: usize = 10_000;

/// Reconstruct profile state, returning `None` for absent or malformed snapshots.
pub(super) fn balanced_recall_state_from_profile_response(
    resp: &Value,
) -> Option<khive_brain_core::BalancedRecallState> {
    let snap_val = resp.get("state_snapshot")?;
    if snap_val.is_null() {
        return None;
    }
    let snapshot: khive_brain_core::BalancedRecallSnapshot =
        serde_json::from_value(snap_val.clone()).ok()?;
    Some(khive_brain_core::BalancedRecallState::from_snapshot(
        snapshot,
        PROFILE_STATE_ENTITY_CAPACITY,
    ))
}

/// The shared-pool factor a served profile carries, read from its `brain.profile` response.
///
/// A missing, null or non-numeric `local_factor`, and a value outside [0.5, 1] (which
/// `brain.create_profile` never stores), yield 1: no scaling.
pub(super) fn local_factor_from_profile_response(resp: &Value) -> f32 {
    resp.get("local_factor")
        .and_then(Value::as_f64)
        .filter(|factor| {
            factor.is_finite() && (LOCAL_FACTOR_MIN..=LOCAL_FACTOR_MAX).contains(factor)
        })
        .map_or(1.0, |factor| factor as f32)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RememberParams {
    pub(super) content: String,
    #[serde(alias = "idempotency_key")]
    pub(super) key: Option<String>,
    pub(super) memory_type: Option<String>,
    pub(super) salience: Option<f64>,
    #[serde(alias = "decay")]
    pub(super) decay_factor: Option<f64>,
    #[serde(alias = "source")]
    pub(super) source_id: Option<String>,
    pub(super) tags: Option<Vec<String>>,
    /// Caller-supplied structured fields stored beside `memory_type` and `tags`.
    /// Validated by `validate_properties` in the remember handler.
    #[serde(default)]
    pub(super) properties: Option<serde_json::Value>,
    #[serde(default)]
    pub(super) embedding_model: Option<String>,
    /// Exact namespace override. Without it, both memory types use the caller's actor
    /// namespace; an anonymous caller keeps the token's namespace. Every anonymous
    /// memory is flagged `attribution: "unresolved"`, with or without this override.
    #[serde(default)]
    pub(super) namespace: Option<String>,
}

/// Tag filter mode: `any` = OR, `all` = AND.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(super) enum TagMode {
    #[default]
    Any,
    All,
}

pub(super) fn note_matches_tags(props: Option<&Value>, expected: &[String], mode: TagMode) -> bool {
    let Some(stored) = props
        .and_then(|p| p.get("tags"))
        .and_then(|tags| tags.as_array())
    else {
        return false;
    };
    let stored: HashSet<&str> = stored.iter().filter_map(Value::as_str).collect();
    match mode {
        TagMode::Any => expected.iter().any(|tag| stored.contains(tag.as_str())),
        TagMode::All => expected.iter().all(|tag| stored.contains(tag.as_str())),
    }
}

/// True when the note's stored tags include any of `excluded`. A note without
/// tags is never excluded.
pub(super) fn note_has_any_tag(props: Option<&Value>, excluded: &[String]) -> bool {
    let Some(stored) = props
        .and_then(|p| p.get("tags"))
        .and_then(|tags| tags.as_array())
    else {
        return false;
    };
    let stored: HashSet<&str> = stored.iter().filter_map(Value::as_str).collect();
    excluded.iter().any(|tag| stored.contains(tag.as_str()))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RecallParams {
    #[serde(default)]
    pub(super) fields: Option<Vec<String>>,
    pub(super) query: String,
    pub(super) limit: Option<u32>,
    pub(super) memory_type: Option<String>,
    pub(super) min_score: Option<f64>,
    pub(super) min_salience: Option<f64>,
    pub(super) config: Option<RecallConfig>,
    pub(super) top_k: Option<usize>,
    pub(super) fusion_strategy: Option<String>,
    pub(super) score_floor: Option<f32>,
    #[serde(default)]
    pub(super) embedding_model: Option<String>,
    /// Session controls stay in the same deserialized contract as HandlerDef.
    /// Preserve explicit null so the strict boundary parser can reject it.
    #[serde(default, deserialize_with = "deserialize_present_value")]
    pub(super) consistency: Option<Value>,
    #[serde(default, deserialize_with = "deserialize_present_value")]
    pub(super) visibility_token: Option<Value>,
    #[serde(default, deserialize_with = "deserialize_present_value")]
    pub(super) timeout_ms: Option<Value>,
    #[serde(default)]
    pub(super) include_breakdown: Option<bool>,
    #[serde(default)]
    pub(super) tags: Option<Vec<String>>,
    #[serde(default)]
    pub(super) tag_mode: TagMode,
    /// Drop memories whose stored tags include any of these values. Applied
    /// after `tags`/`tag_mode` and before ranking and `limit`, so a run can
    /// recall everything except its own writes.
    #[serde(default)]
    pub(super) exclude_tags: Option<Vec<String>>,
    /// Exact full UUIDs removed before fusion and candidate-window widening.
    #[serde(default)]
    pub(super) exclude_ids: Option<Vec<String>>,
    /// Rank memories whose stored tags include any of these values ahead of
    /// the rest. Unlike `tags` it drops nothing: other matches fill the
    /// remaining slots, and each group keeps its score order.
    #[serde(default)]
    pub(super) prefer_tags: Option<Vec<String>>,
    /// When true every hit carries `source_id`: the target of the memory's
    /// `annotates` edge, or null when the memory has none.
    #[serde(default)]
    pub(super) include_source_id: Option<bool>,
    /// When true the response carries a `timings` object with this call's
    /// per-stage retrieval wall time and per-round candidate counts.
    #[serde(default)]
    pub(super) include_timings: Option<bool>,
    pub(super) include_result_status: Option<bool>,
    /// Entity names to boost in scoring.
    #[serde(default)]
    pub(super) entity_names: Option<Vec<String>>,
    #[serde(default)]
    pub(super) full_content: Option<bool>,
    /// Serving-profile override; unknown IDs are per-operation errors.
    #[serde(default)]
    pub(super) profile_id: Option<String>,
    /// Exact read namespace; invalid values error and direct callers receive defense-in-depth.
    #[serde(default)]
    pub(super) namespace: Option<String>,
    /// Only memories created at or after this instant. RFC 3339 with offset
    /// (e.g. "2026-08-20T00:00:00-04:00" or a "Z" form). Inclusive.
    #[serde(default)]
    pub(super) created_after: Option<String>,
    /// Only memories created strictly before this instant. Same format.
    /// Exclusive — with `created_after`, a half-open window, the
    /// `brain.event_counts` since/until convention.
    #[serde(default)]
    pub(super) created_before: Option<String>,
    /// Caller-chosen call-site label, kept on this recall's `recall_executed`
    /// event so `brain.event_counts` can count recalls by it.
    #[serde(default)]
    pub(super) label: Option<String>,
}

/// Longest `memory.recall` label accepted, in Unicode scalar values.
pub(super) const MAX_RECALL_LABEL_CHARS: usize = 128;

/// Check a caller-supplied recall label: non-empty, at most
/// [`MAX_RECALL_LABEL_CHARS`] characters, no control characters and no
/// leading or trailing whitespace, so a count keyed by it is exact.
pub(super) fn validate_recall_label(label: Option<&str>) -> Result<Option<String>, RuntimeError> {
    let Some(label) = label else {
        return Ok(None);
    };
    if label.is_empty() || label.trim() != label {
        return Err(RuntimeError::InvalidInput(
            "memory.recall: label must be non-empty with no leading or trailing whitespace"
                .to_string(),
        ));
    }
    if label.chars().count() > MAX_RECALL_LABEL_CHARS {
        return Err(RuntimeError::InvalidInput(format!(
            "memory.recall: label is longer than {MAX_RECALL_LABEL_CHARS} characters"
        )));
    }
    if label.chars().any(char::is_control) {
        return Err(RuntimeError::InvalidInput(
            "memory.recall: label must not contain control characters".to_string(),
        ));
    }
    Ok(Some(label.to_string()))
}

fn deserialize_present_value<'de, D>(deserializer: D) -> Result<Option<Value>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Value::deserialize(deserializer).map(Some)
}

/// Parse an RFC 3339 timestamp (offset required) into Unix microseconds.
/// Date-only and offset-less forms are rejected rather than guessed at:
/// anchoring a bare date to an instant is timezone semantics this surface
/// does not own.
pub(super) fn parse_recall_bound(field: &str, raw: &str) -> Result<i64, RuntimeError> {
    khive_runtime::rfc3339_to_utc_micros(raw).map_err(|e| {
        RuntimeError::InvalidInput(format!(
                "memory.recall: {field} must be a full RFC 3339 timestamp with offset \
                 (e.g. \"2026-08-20T00:00:00-04:00\" or \"2026-08-20T04:00:00Z\"); got {raw:?}: {e}"
            ))
    })
}

impl RecallParams {
    pub(super) fn excluded_ids(&self) -> Result<HashSet<Uuid>, RuntimeError> {
        self.exclude_ids
            .iter()
            .flatten()
            .enumerate()
            .map(|(index, raw)| {
                Uuid::parse_str(raw).map_err(|_| {
                    RuntimeError::InvalidInput(format!(
                        "memory.recall: exclude_ids[{index}] must be a full UUID; prefixes and names are not accepted"
                    ))
                })
            })
            .collect()
    }

    pub(super) fn effective_config(&self, base: RecallConfig) -> RecallConfig {
        let mut cfg = self.config.clone().unwrap_or(base);
        if let Some(ms) = self.min_score {
            cfg.min_score = ms;
        }
        if let Some(ms) = self.min_salience {
            cfg.min_salience = ms;
        }
        cfg
    }
}

/// Normalize a raw fusion score to the [0, 1] range.
pub(super) fn normalize_relevance(raw: f64, strategy: &FusionStrategy) -> f64 {
    match strategy {
        FusionStrategy::Rrf { k } => (raw * (*k as f64 + 1.0)).min(1.0),
        // Weighted RRF scores are weight / (k + rank) sums: a rank-one hit in the
        // heaviest source normalizes to 1.0, so unit weights reproduce the RRF arm.
        FusionStrategy::WeightedRrf { k, weights } => {
            let heaviest = weights.iter().copied().fold(0.0_f64, f64::max);
            if heaviest > 0.0 {
                (raw * (*k as f64 + 1.0) / heaviest).min(1.0)
            } else {
                raw
            }
        }
        _ => raw,
    }
}

/// Salience amplifier exponent applied to `effective_salience` in `compute_score`.
pub(super) const SALIENCE_AMPLIFIER_ALPHA: f64 = 1.5;

/// Default salience for episodic memories (session events; decay quickly).
pub(crate) const DEFAULT_SALIENCE_EPISODIC: f64 = 0.3;
/// Default salience for semantic memories (durable facts; stronger base weight).
pub(crate) const DEFAULT_SALIENCE_SEMANTIC: f64 = 0.5;
/// Default decay_factor for episodic memories (~35-day half-life).
pub(crate) const DEFAULT_DECAY_EPISODIC: f64 = 0.02;
/// Default decay_factor for semantic memories (~139-day half-life).
pub(crate) const DEFAULT_DECAY_SEMANTIC: f64 = 0.005;

/// Warn on recalls reaching 10 seconds; see `docs/api/recall-pipeline.md#slow-request-stage-telemetry`.
pub(super) const RECALL_SLOW_THRESHOLD_MS: u64 = 10_000;

pub(super) fn compute_score(
    cfg: &RecallConfig,
    pipeline: &MemoryRecallPipeline,
    raw_relevance: f64,
    salience: f64,
    decay_factor: f64,
    age_days: f64,
) -> (f64, ScoreBreakdown) {
    let relevance = normalize_relevance(raw_relevance, &cfg.fuse_strategy);
    let (total, mut breakdown) = compute_score_inner(
        cfg,
        pipeline,
        relevance,
        salience,
        decay_factor,
        age_days,
        true,
    );
    breakdown.fused_score = raw_relevance;
    (total, breakdown)
}

/// Breakdown for a hit `handle_recall` has already normalized: `relevance` is the value the
/// ranking composite received, and the breakdown reports it unchanged.
pub(super) fn compute_score_for_recall(
    cfg: &RecallConfig,
    pipeline: &MemoryRecallPipeline,
    relevance: f64,
    salience: f64,
    decay_factor: f64,
    age_days: f64,
) -> (f64, ScoreBreakdown) {
    compute_score_inner(
        cfg,
        pipeline,
        relevance,
        salience,
        decay_factor,
        age_days,
        false,
    )
}

fn compute_score_inner(
    cfg: &RecallConfig,
    pipeline: &MemoryRecallPipeline,
    relevance: f64,
    salience: f64,
    decay_factor: f64,
    age_days: f64,
    report: bool,
) -> (f64, ScoreBreakdown) {
    let effective_salience = cfg.decay_model.apply(
        salience,
        age_days,
        decay_factor,
        cfg.temporal_half_life_days,
    );
    let temporal = {
        let k = std::f64::consts::LN_2 / cfg.temporal_half_life_days;
        (-k * age_days).exp()
    };

    use uuid::Uuid;
    let candidate = NoteCandidate {
        id: Uuid::nil(),
        rrf_score: Some(relevance),
        salience,
        decay_factor,
        age_days,
        effective_salience,
        rerank_scores: std::collections::HashMap::new(),
    };

    let total = pipeline.score(&candidate);

    let weight_sum = cfg.relevance_weight + cfg.salience_weight + cfg.temporal_weight;
    let norm = if weight_sum > 0.0 { weight_sum } else { 1.0 };
    let amplified_salience = effective_salience.powf(SALIENCE_AMPLIFIER_ALPHA);
    let r_contrib = cfg.relevance_weight * relevance / norm;
    let i_contrib = cfg.salience_weight * amplified_salience / norm;
    let t_contrib = cfg.temporal_weight * temporal / norm;

    let breakdown = ScoreBreakdown {
        relevance,
        // The caller holds the score before normalization and sets it.
        fused_score: 0.0,
        salience_raw: salience,
        salience_decayed: effective_salience,
        temporal,
        weighted: WeightedContributions {
            relevance_contribution: r_contrib,
            salience_contribution: i_contrib,
            temporal_contribution: t_contrib,
        },
        // Neutral/absent here; `handle_recall` fills the fields it reports.
        composite: None,
        profile_component: 1.0,
        entity_posterior_mean: None,
        entity_evidence_mass: None,
        weights_served: if report {
            "default".to_string()
        } else {
            String::new()
        },
        namespace: String::new(),
        pre_entity_score: total as f32,
        entity_term: 1.0,
        local_factor: 1.0,
        duplicate_penalty: 0.0,
    };
    (total, breakdown)
}

/// Build a `MemoryRecallPipeline` from a `RecallConfig`.
pub(super) fn make_pipeline(cfg: &RecallConfig) -> MemoryRecallPipeline {
    MemoryRecallPipeline::new(
        cfg.relevance_weight,
        cfg.salience_weight,
        cfg.temporal_weight,
        cfg.temporal_half_life_days,
        SALIENCE_AMPLIFIER_ALPHA,
    )
}

/// #1657: machine-readable degradation label. `collect_model_ann_hits_inner`'s
/// bounded-wait arm and the `collect_model_ann_hits` wrapper's error arm are
/// the only producers of a degraded outcome; an empty degraded response cites
/// that failure-site reason and falls back to this label only if it is absent.
pub(super) const ANN_DEGRADED_REASON: &str = "ann_unavailable";

/// The per-result `degraded` stamp when the text leg's short-term scan
/// stopped at its row bound with older rows unread, so an older match may be
/// missing. An ANN degradation in the same recall keeps its own stamp.
pub(super) const SHORT_TERM_SCAN_DEGRADED: &str = "short_term_scan_bound";

/// The `degraded_reason` of a recall whose text leg's short-term scan stopped
/// at its row bound.
pub(super) fn short_term_scan_stop_reason(scan: ShortTermScan) -> String {
    format!(
        "{SHORT_TERM_SCAN_DEGRADED}: every query term is shorter than three characters, so the \
         text index was scanned; the scan read its newest {} rows and stopped with older rows \
         unread",
        scan.row_bound
    )
}

/// Wall time attributed to the named retrieval stages of one completed
/// recall. FTS and the vector arm run concurrently, so these fields are not
/// additive. Sequential outer widening rounds are accumulated; concurrent
/// embedding models contribute the maximum ANN/fresh-tail duration rather
/// than summing work that happened in parallel. `None` means the stage was
/// not entered; `Some(Duration::ZERO)` is a recorded, sub-millisecond stage.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct RecallStageTimings {
    embed: Option<Duration>,
    fts: Option<Duration>,
    ann: Option<Duration>,
    fresh_tail: Option<Duration>,
    hydrate: Option<Duration>,
}

impl RecallStageTimings {
    pub(super) fn add_retrieval_round(&mut self, round: Self) {
        add_stage_duration(&mut self.embed, round.embed);
        add_stage_duration(&mut self.fts, round.fts);
        add_stage_duration(&mut self.ann, round.ann);
        add_stage_duration(&mut self.fresh_tail, round.fresh_tail);
    }

    pub(super) fn add_hydration(&mut self, elapsed: Duration) {
        add_stage_duration(&mut self.hydrate, Some(elapsed));
    }

    fn record_parallel_model(&mut self, ann: Duration, fresh_tail: Option<Duration>) {
        self.ann = self.ann.max(Some(ann));
        self.fresh_tail = self.fresh_tail.max(fresh_tail);
    }

    pub(super) fn embed_ms(self) -> u64 {
        duration_millis(self.embed.unwrap_or_default())
    }

    pub(super) fn embed_attempted(self) -> bool {
        self.embed.is_some()
    }

    pub(super) fn fts_ms(self) -> u64 {
        duration_millis(self.fts.unwrap_or_default())
    }

    pub(super) fn fts_attempted(self) -> bool {
        self.fts.is_some()
    }

    pub(super) fn ann_ms(self) -> u64 {
        duration_millis(self.ann.unwrap_or_default())
    }

    pub(super) fn ann_attempted(self) -> bool {
        self.ann.is_some()
    }

    pub(super) fn fresh_tail_ms(self) -> u64 {
        duration_millis(self.fresh_tail.unwrap_or_default())
    }

    pub(super) fn fresh_tail_attempted(self) -> bool {
        self.fresh_tail.is_some()
    }

    pub(super) fn hydrate_ms(self) -> u64 {
        duration_millis(self.hydrate.unwrap_or_default())
    }

    pub(super) fn hydrate_attempted(self) -> bool {
        self.hydrate.is_some()
    }

    /// Per-stage wall time in microseconds for the `include_timings` report.
    /// `null` marks a stage this recall never entered.
    pub(super) fn stage_report(self) -> Value {
        let micros = |stage: Option<Duration>| {
            stage.map(|elapsed| u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX))
        };
        serde_json::json!({
            "embed_us": micros(self.embed),
            "fts_us": micros(self.fts),
            "ann_us": micros(self.ann),
            "fresh_tail_us": micros(self.fresh_tail),
            "hydrate_us": micros(self.hydrate),
        })
    }

    #[cfg(test)]
    pub(super) fn from_millis_for_test(
        embed: u64,
        fts: u64,
        ann: u64,
        fresh_tail: u64,
        hydrate: u64,
    ) -> Self {
        Self {
            embed: Some(Duration::from_millis(embed)),
            fts: Some(Duration::from_millis(fts)),
            ann: Some(Duration::from_millis(ann)),
            fresh_tail: Some(Duration::from_millis(fresh_tail)),
            hydrate: Some(Duration::from_millis(hydrate)),
        }
    }
}

fn add_stage_duration(total: &mut Option<Duration>, elapsed: Option<Duration>) {
    if let Some(elapsed) = elapsed {
        *total = Some(total.unwrap_or_default().saturating_add(elapsed));
    }
}

fn duration_millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

pub(super) struct CollectedMemoryCandidates {
    pub(super) candidates: RecallCandidateSet,
    pub(super) plan: QueryNode,
}

struct CollectedMemoryVectors {
    candidates: RecallVectorCandidateResult,
    declared: CollectionPlan,
    leaves: Vec<query_ir::MemoryLeaf>,
}

pub(super) struct RecallCandidateSet {
    pub(super) namespace: String,
    pub(super) text_hits: Vec<TextSearchHit>,
    /// One entry per embedding model: (model_name, hits). These have already been
    /// filtered to the caller's visible namespace set via over-fetch + post-filter.
    pub(super) vector_hits_per_model: Vec<(String, Vec<VectorSearchHit>)>,
    /// The caller's full visible namespace set (primary + any explicit extras).
    pub(super) visible_namespaces: Vec<String>,
    /// #836: true when at least one model's vector leg degraded to FTS-only
    /// after hitting the bounded ANN readiness wait.
    pub(super) ann_degraded: bool,
    /// #1657: the first degraded model's failure-site reason; `None` when no
    /// model degraded. Surfaced on empty degraded responses so they are
    /// distinguishable from a genuine no-match.
    pub(super) ann_degraded_reason: Option<String>,
    /// The text leg's short-term scan report: `Some` when every query term
    /// was shorter than three characters and the text store scanned for them.
    pub(super) text_short_term_scan: Option<ShortTermScan>,
    /// Session fences that the candidate-producing vector read could not prove.
    pub(super) session_unmet_models: Vec<String>,
    pub(super) timings: RecallStageTimings,
}

impl RecallCandidateSet {
    pub(super) fn all_vector_hits(&self) -> Vec<&VectorSearchHit> {
        self.vector_hits_per_model
            .iter()
            .flat_map(|(_, hits)| hits.iter())
            .collect()
    }
}

pub(super) fn recall_candidate_count(cfg: &RecallConfig, limit: u32) -> u32 {
    cfg.candidate_limit
        .unwrap_or_else(|| limit.saturating_mul(cfg.candidate_multiplier).max(40))
}

/// Controls whether the FTS5 `snippet(...)` function is called during text search.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[doc(hidden)]
pub enum TextSnippetPolicy {
    Omit,
    Include { chars: usize },
}

impl TextSnippetPolicy {
    pub(crate) fn snippet_chars(self) -> usize {
        match self {
            Self::Omit => 0,
            Self::Include { chars } => chars.max(1),
        }
    }
}

pub(super) const RECALL_DIAGNOSTIC_SNIPPET_CHARS: usize = 200;

/// The retrieval arms one candidate collection runs. A fusion strategy that
/// discards an arm's hits never pays for that arm: `keyword_only` neither
/// embeds the query nor searches ANN or the fresh tail, and `vector_only`
/// never runs FTS.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct RecallLegs {
    pub(super) text: bool,
    pub(super) vector: bool,
}

impl RecallLegs {
    /// Both arms: every fusing strategy and the diagnostic subhandlers.
    pub(super) const BOTH: Self = Self {
        text: true,
        vector: true,
    };

    pub(super) fn for_strategy(strategy: &FusionStrategy) -> Self {
        match strategy {
            FusionStrategy::KeywordOnly => Self {
                text: true,
                vector: false,
            },
            FusionStrategy::VectorOnly => Self {
                text: false,
                vector: true,
            },
            _ => Self::BOTH,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct RecallCandidateParams<'a> {
    pub(super) candidate_limit: u32,
    /// Arms to run; a skipped arm contributes no hits and no stage timing.
    pub(super) legs: RecallLegs,
    pub(super) embedding_model: Option<&'a str>,
    pub(super) session_fence: Option<&'a crate::visibility::VisibilityFence>,
    /// Skip FTS gather term selection. Keyed on `contains_cjk`; read only when FTS gather is
    /// enabled.
    pub(super) cjk_fts_bypass: bool,
    pub(super) snippet_policy: TextSnippetPolicy,
    pub(super) fts_gather: &'a crate::config::RecallFtsGatherConfig,
    /// Bounded ANN widening rounds, resolved before collection.
    pub(super) ann_overfetch_max_rounds: usize,
    /// Cold-ANN readiness wait before this model degrades to FTS-only.
    pub(super) ann_ready_timeout_ms: u64,
}

pub(super) struct RecallVectorCandidateParams<'a> {
    pub(super) candidate_limit: u32,
    pub(super) embedding_model: Option<&'a str>,
    pub(super) session_fence: Option<&'a crate::visibility::VisibilityFence>,
    /// Namespace set the caller is allowed to read. ANN returns global candidates;
    /// post-filter trims to this set before returning hits.
    pub(super) visible_namespaces: Vec<String>,
    /// Bounded widening rounds, already resolved from request or environment.
    pub(super) ann_overfetch_max_rounds: usize,
    /// Cold-ANN readiness wait before this model degrades to FTS-only.
    pub(super) ann_ready_timeout_ms: u64,
}

pub(super) struct RecallVectorCandidateResult {
    /// Whether any model timed out to FTS-only while its tracked build continued.
    pub(super) ann_degraded: bool,
    /// #1657: the first degraded model's failure-site reason; `None` when no
    /// model degraded.
    pub(super) ann_degraded_reason: Option<String>,
    pub(super) session_unmet_models: Vec<String>,
    timings: RecallStageTimings,
}

pub(super) fn retrieval_hybrid_config(strategy: &FusionStrategy, limit: usize) -> HybridConfig {
    let mut config = HybridConfig::new(limit)
        .with_pool_size(limit)
        .with_fusion_strategy(strategy.clone());

    if let FusionStrategy::Weighted { weights } = strategy {
        config.vector_weight = weights.first().copied().unwrap_or(0.0).max(0.0);
        config.keyword_weight = weights.get(1).copied().unwrap_or(0.0).max(0.0);
    }

    config
}

/// Combine N per-model vector source lists into one via Union (max score per ID).
pub(super) fn combine_vector_sources_union(
    sources: Vec<Vec<(Uuid, DeterministicScore)>>,
) -> Vec<(Uuid, DeterministicScore)> {
    khive_fusion::union_fusion(sources)
}

/// Rows of one vector arm, each labelled as returned by the vector leg alone.
fn vector_labelled(
    rows: Vec<(Uuid, DeterministicScore)>,
) -> Vec<(Uuid, DeterministicScore, HitLabel)> {
    rows.into_iter()
        .enumerate()
        .map(|(rank, (id, score))| {
            let label = HitLabel {
                rank,
                signals: khive_runtime::SearchSignals::default(),
                source: SearchSource::Vector,
                title: None,
                snippet: None,
            };
            (id, score, label)
        })
        .collect()
}

/// Fuse the candidates with every model's vector list, as `fuse_for_query` does for a query that
/// is not CJK-dominant.
#[cfg(test)]
pub(super) fn fuse_candidates(
    candidates: &RecallCandidateSet,
    memory_ids: &HashSet<Uuid>,
    cfg: &RecallConfig,
    limit: usize,
) -> Result<Vec<SearchHit>, RuntimeError> {
    fuse_for_query(candidates, memory_ids, cfg, limit, "", None)
}

/// Fuse the candidates of one recall.
///
/// When `query` is CJK-dominant (`is_cjk_dominant_query`), the vector lists of English-only
/// embedding models (`is_english_only_embedding_model`) take part with no candidates, so they
/// carry weight zero under every strategy that fuses per-model vector lists. The list keeps its
/// slot, which keeps the per-source weights of a weighted strategy aligned. The lists stay
/// whole when no other model contributed a candidate, and when `requested_model` names an
/// embedding model explicitly.
pub(super) fn fuse_for_query(
    candidates: &RecallCandidateSet,
    memory_ids: &HashSet<Uuid>,
    cfg: &RecallConfig,
    limit: usize,
    query: &str,
    requested_model: Option<&str>,
) -> Result<Vec<SearchHit>, RuntimeError> {
    let text_source: Vec<_> = candidates
        .text_hits
        .iter()
        .filter(|h| memory_ids.contains(&h.subject_id))
        .enumerate()
        .map(|(rank, h)| {
            let label = HitLabel {
                rank,
                signals: khive_runtime::SearchSignals::default(),
                source: SearchSource::Text,
                title: h.title.clone(),
                snippet: h.snippet.clone(),
            };
            (h.subject_id, h.score, label)
        })
        .collect();

    let mut named_vector_sources: Vec<(&str, Vec<(Uuid, DeterministicScore)>)> = candidates
        .vector_hits_per_model
        .iter()
        .map(|(model, hits)| {
            let list: Vec<(Uuid, DeterministicScore)> = hits
                .iter()
                .filter(|h| memory_ids.contains(&h.subject_id))
                .map(|h| (h.subject_id, h.score))
                .collect();
            (model.as_str(), list)
        })
        .collect();
    if requested_model.is_none()
        && crate::scoring::is_cjk_dominant_query(query)
        && named_vector_sources
            .iter()
            .any(|(model, list)| !list.is_empty() && !is_english_only_embedding_model(model))
    {
        for (model, list) in named_vector_sources.iter_mut() {
            if is_english_only_embedding_model(model) {
                list.clear();
            }
        }
    }
    let vector_sources: Vec<Vec<_>> = named_vector_sources
        .into_iter()
        .map(|(_, list)| list)
        .collect();

    let vector_only = matches!(&cfg.fuse_strategy, FusionStrategy::VectorOnly);
    let keyword_only = matches!(&cfg.fuse_strategy, FusionStrategy::KeywordOnly);
    let is_weighted = matches!(&cfg.fuse_strategy, FusionStrategy::Weighted { .. });

    let sources: Vec<Vec<_>> = if vector_only {
        vec![
            vector_labelled(combine_vector_sources_union(vector_sources)),
            vec![],
        ]
    } else if keyword_only {
        vec![vec![], text_source]
    } else if is_weighted && vector_sources.len() > 1 {
        let combined_vector = vector_labelled(combine_vector_sources_union(vector_sources));
        vec![combined_vector, text_source]
    } else {
        let mut s: Vec<Vec<_>> = if vector_sources.is_empty() {
            vec![vec![]]
        } else {
            vector_sources.into_iter().map(vector_labelled).collect()
        };
        s.push(text_source);
        s
    };

    let retrieval_cfg = retrieval_hybrid_config(&cfg.fuse_strategy, limit);
    let mut emitted = HashSet::new();
    Ok(
        fuse_labelled_scored(sources, &retrieval_cfg, combine_best_ranked_evidence)?
            .into_iter()
            .map(|(id, score, label)| {
                // A pass-through strategy returns a repeated id once per copy, and only the first
                // copy carries the labels its appearances combine to.
                let (source, title, snippet) = if emitted.insert(id) {
                    (label.source, label.title, label.snippet)
                } else if vector_only {
                    (SearchSource::Vector, None, None)
                } else {
                    (SearchSource::Text, None, None)
                };
                SearchHit {
                    entity_id: id,
                    score,
                    // The retrieval helper resolves custom strategies to its RRF fallback.
                    rank_score_kind: khive_runtime::RankScoreKind::of(&cfg.fuse_strategy)
                        .unwrap_or(khive_runtime::RankScoreKind::Rrf),
                    signals: khive_runtime::SearchSignals::default(),
                    source,
                    title,
                    snippet,
                }
            })
            .collect(),
    )
}

/// Maximum number of OR terms sent to the FTS5 trigram index per recall query.
pub(super) const RECALL_FTS_TERM_FANOUT_LIMIT: usize = 10;

/// Break a recall query into individual search terms for FTS fanout.
#[doc(hidden)]
pub fn recall_text_terms(query: &str) -> Vec<String> {
    recall_text_terms_with_limit(query, RECALL_FTS_TERM_FANOUT_LIMIT)
}

pub(super) fn recall_text_terms_with_limit(query: &str, limit: usize) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut terms: Vec<String> = query
        .split(|c: char| {
            c.is_whitespace() || matches!(c, ',' | '.' | '?' | '!' | ';' | ':' | '(' | ')')
        })
        .map(|t| {
            t.trim_matches(|c: char| !c.is_alphanumeric())
                .to_ascii_lowercase()
        })
        .filter(|t| !t.is_empty() && seen.insert(t.clone()))
        .collect();
    terms.truncate(limit);
    terms
}

impl MemoryPack {
    /// Resolve bounded query strings against live entity names in one namespace-scoped batch.
    /// See `crates/khive-pack-memory/docs/api/recall-pipeline.md`.
    pub(super) async fn entity_anchored_candidates(
        &self,
        token: &NamespaceToken,
        query: &str,
    ) -> Result<Vec<String>, RuntimeError> {
        khive_storage::ensure_request_read_active("memory.recall")?;
        let store = self.runtime.entities(token)?;
        let namespace = token.namespace().as_str();

        let candidates = crate::scoring::entity_lookup_candidates(query);
        if candidates.is_empty() {
            return Ok(Vec::new());
        }
        let filter = EntityFilter {
            names_ci: candidates,
            ..EntityFilter::default()
        };
        let page = store
            .query_entities(
                namespace,
                filter,
                PageRequest {
                    limit: crate::scoring::MAX_ENTITY_LOOKUP_CANDIDATES as u32,
                    offset: 0,
                },
            )
            .await?;
        khive_storage::ensure_request_read_active("memory.recall")?;
        let names = page
            .items
            .into_iter()
            .map(|e| e.name.to_lowercase())
            .collect();
        khive_storage::ensure_request_read_active("memory.recall")?;
        Ok(names)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn collect_recall_text_hits(
        &self,
        token: &NamespaceToken,
        query: &str,
        namespaces: &[String],
        candidate_limit: u32,
        snippet_policy: TextSnippetPolicy,
        cjk_fts_bypass: bool,
        fts_gather: &crate::config::RecallFtsGatherConfig,
    ) -> Result<(Vec<TextSearchHit>, Option<ShortTermScan>), RuntimeError> {
        khive_storage::ensure_request_read_active("memory.recall")?;
        let terms = recall_text_terms(query);
        if terms.is_empty() {
            return Ok((Vec::new(), None));
        }
        let prof = recall_profile_enabled(&self.runtime);
        let call_id = PROF_CID.try_with(|id| *id).unwrap_or(0);
        let t_fts = if prof { Some(Instant::now()) } else { None };
        let searcher = self.runtime.text_for_notes(token)?;

        // Sanitization handles known FTS5 syntax; residual parser errors propagate rather
        // than silently deleting the lexical leg. Gather-mode storage errors are already
        // flattened to RuntimeError::Internal and therefore also propagate.
        let fts_result: Result<(Vec<TextSearchHit>, Option<ShortTermScan>), RuntimeError> =
            if fts_gather.enabled {
                crate::text_gather::collect_text_hits_with_scan(
                    searcher.as_ref(),
                    query,
                    namespaces,
                    candidate_limit,
                    snippet_policy,
                    cjk_fts_bypass,
                    fts_gather,
                    &terms,
                )
                .await
            } else {
                searcher
                    .search_report(
                        TextSearchRequest {
                            query: terms.join(" "),
                            mode: TextQueryMode::AnyTerm,
                            filter: Some(TextFilter {
                                namespaces: namespaces.to_vec(),
                                kinds: vec![SubstrateKind::Note],
                                record_kinds: vec!["memory".to_string()],
                                ..TextFilter::default()
                            }),
                            top_k: candidate_limit,
                            snippet_chars: snippet_policy.snippet_chars(),
                        },
                        TextSearchOptions::default(),
                        fts_gather.short_term_scan_rows,
                    )
                    .await
                    .map(|report| (report.hits, report.short_term_scan))
                    .map_err(RuntimeError::from)
            };
        let (fts_result, short_term_scan) = match fts_result {
            Ok((hits, scan)) => (Ok(hits), scan),
            Err(error) => (Err(error), None),
        };

        khive_storage::ensure_request_read_active("memory.recall")?;
        let mut hits = fts_text_leg_or_err(fts_result, "collect_recall_text_hits", query)?;
        hits.sort_by_key(|h| h.rank);
        hits.truncate(candidate_limit as usize);

        if prof {
            if let Some(t) = t_fts {
                plog_n(call_id, "fts", t.elapsed().as_micros(), hits.len());
            }
        }
        khive_storage::ensure_request_read_active("memory.recall")?;
        Ok((hits, short_term_scan))
    }

    pub(super) async fn collect_recall_candidates(
        &self,
        query: &str,
        token: &NamespaceToken,
        opts: RecallCandidateParams<'_>,
    ) -> Result<RecallCandidateSet, RuntimeError> {
        Ok(self
            .collect_recall_candidates_with_plan(query, token, opts)
            .await?
            .candidates)
    }

    pub(super) async fn collect_recall_candidates_with_plan(
        &self,
        query: &str,
        token: &NamespaceToken,
        opts: RecallCandidateParams<'_>,
    ) -> Result<CollectedMemoryCandidates, RuntimeError> {
        khive_storage::ensure_request_read_active("memory.recall")?;
        let RecallCandidateParams {
            candidate_limit,
            legs,
            embedding_model,
            session_fence,
            cjk_fts_bypass,
            snippet_policy,
            fts_gather,
            ann_overfetch_max_rounds,
            ann_ready_timeout_ms,
        } = opts;

        // FTS filters the shared table by visible namespaces; global ANN over-fetches and
        // post-filters to the same set.
        let visible: Vec<String> = token
            .visible_namespace_strs()
            .into_iter()
            .map(|s| s.to_string())
            .collect();
        let primary_ns = token.namespace().as_str().to_string();

        let text_declared = query_ir::text_declaration()?;
        let text_fut = async {
            let started = legs.text.then(Instant::now);
            let leaf = query_ir::text_leaf(
                self,
                token,
                query,
                &visible,
                candidate_limit,
                legs.text,
                snippet_policy,
                cjk_fts_bypass,
                fts_gather,
            )
            .await?;
            Ok::<_, RuntimeError>((leaf, started.map(|time| time.elapsed())))
        };
        let vector_fut = async {
            if !legs.vector {
                // No embedding, ANN, fresh-tail or sqlite-vec work: the arm
                // never ran, so it reports no hits, no degradation and no
                // unproven session fence.
                return Ok::<_, RuntimeError>(CollectedMemoryVectors {
                    candidates: RecallVectorCandidateResult {
                        ann_degraded: false,
                        ann_degraded_reason: None,
                        session_unmet_models: Vec::new(),
                        timings: RecallStageTimings::default(),
                    },
                    declared: query_ir::declaration(Vec::new())?,
                    leaves: Vec::new(),
                });
            }
            self.collect_recall_vector_leaves(
                token,
                query,
                &primary_ns,
                RecallVectorCandidateParams {
                    candidate_limit,
                    embedding_model,
                    session_fence,
                    visible_namespaces: visible.clone(),
                    ann_overfetch_max_rounds,
                    ann_ready_timeout_ms,
                },
            )
            .await
        };
        let ((text_leaf, fts_elapsed), vector_result) = tokio::try_join!(text_fut, vector_fut)?;
        let declared = query_ir::declaration(
            text_declared
                .slots()
                .iter()
                .cloned()
                .chain(vector_result.declared.slots().iter().cloned())
                .collect(),
        )?;
        let mut leaves = vec![text_leaf];
        leaves.extend(vector_result.leaves);
        let executed = finish_collect(&declared, leaves, None).map_err(query_ir::executor_error)?;
        let (text_hits, text_short_term_scan, vector_hits_per_model) =
            query_ir::raw_streams(executed.collected)?;
        let vector_result = vector_result.candidates;
        let mut timings = vector_result.timings;
        timings.fts = fts_elapsed;
        khive_storage::ensure_request_read_active("memory.recall")?;
        Ok(CollectedMemoryCandidates {
            plan: executed.plan,
            candidates: RecallCandidateSet {
                namespace: primary_ns,
                text_hits,
                vector_hits_per_model,
                visible_namespaces: visible,
                ann_degraded: vector_result.ann_degraded,
                ann_degraded_reason: vector_result.ann_degraded_reason,
                text_short_term_scan,
                session_unmet_models: vector_result.session_unmet_models,
                timings,
            },
        })
    }

    /// Collect namespace-safe model candidates through ANN or exact sqlite-vec.
    ///
    /// Global ANN starts at `max(k * 4, k + 32)` and post-filters; sqlite-vec filters in
    /// SQL. See `crates/khive-pack-memory/docs/api/recall-pipeline.md`.
    async fn collect_recall_vector_leaves(
        &self,
        token: &NamespaceToken,
        query: &str,
        ns: &str,
        opts: RecallVectorCandidateParams<'_>,
    ) -> Result<CollectedMemoryVectors, RuntimeError> {
        khive_storage::ensure_request_read_active("memory.recall")?;
        let RecallVectorCandidateParams {
            candidate_limit,
            embedding_model,
            session_fence,
            visible_namespaces,
            ann_overfetch_max_rounds,
            ann_ready_timeout_ms,
        } = opts;

        // Over-fetch factor for the ANN path: F=4, M=32.
        // k' = max(k * F, k + M) so a 4× wider search compensates for foreign-namespace hits.
        // On a single-namespace store round-1 always satisfies k (zero foreign hits).
        const ANN_OVERFETCH_FACTOR: usize = 4;
        const ANN_OVERFETCH_MARGIN: usize = 32;
        let ann_fetch_limit = (candidate_limit as usize * ANN_OVERFETCH_FACTOR)
            .max(candidate_limit as usize + ANN_OVERFETCH_MARGIN);
        let prof = recall_profile_enabled(&self.runtime);
        let call_id = PROF_CID.try_with(|id| *id).unwrap_or(0);

        let mut ann_degraded = false;
        let mut timings = RecallStageTimings::default();
        // #1657: first degraded model's failure-site reason, propagated so an
        // empty degraded response can cite it verbatim.
        let mut ann_degraded_reason: Option<String> = None;
        let mut session_unmet_models = Vec::new();
        let model_names: Vec<String> = if let Some(m) = embedding_model {
            vec![m.to_string()]
        } else {
            self.runtime.registered_embedding_model_names()
        };

        let declared = query_ir::vector_declaration(&model_names)?;
        let permits = std::sync::Arc::new(tokio::sync::Semaphore::new(model_names.len().max(1)));
        let observer = query_ir::Observer::current();
        let mut executed_leaves = Vec::with_capacity(model_names.len());
        if !model_names.is_empty() {
            let embed_started = Instant::now();
            let t_embed = if prof { Some(embed_started) } else { None };
            let query_vecs: Vec<(String, Vec<f32>)> = match model_names.len() {
                1 => {
                    let m = model_names.into_iter().next().unwrap();
                    let result = embed_query_model(
                        self.runtime.clone(),
                        self.query_cache.clone(),
                        m.clone(),
                        query.to_string(),
                    )
                    .await;
                    khive_storage::ensure_request_read_active("memory.recall")?;
                    match result {
                        Ok(pair) => vec![pair],
                        Err(e) => {
                            if session_fence.is_some_and(|fence| fence.seq_for_model(&m).is_some())
                            {
                                tracing::warn!(model = %m, error = %e, "session embedding failed; visibility unproven");
                                Vec::new()
                            } else {
                                return Err(RuntimeError::Internal(format!(
                                    "recall: all embedding engines failed: {m}: {e}"
                                )));
                            }
                        }
                    }
                }
                2 => {
                    let mut it = model_names.into_iter();
                    let m0 = it.next().unwrap();
                    let m1 = it.next().unwrap();
                    let f0 = embed_query_model(
                        self.runtime.clone(),
                        self.query_cache.clone(),
                        m0.clone(),
                        query.to_string(),
                    );
                    let f1 = embed_query_model(
                        self.runtime.clone(),
                        self.query_cache.clone(),
                        m1.clone(),
                        query.to_string(),
                    );
                    let (r0, r1) = tokio::join!(f0, f1);
                    khive_storage::ensure_request_read_active("memory.recall")?;
                    match collect_embed_results(vec![(m0, r0), (m1, r1)]) {
                        Ok(pairs) => pairs,
                        Err(error)
                            if session_fence.is_some_and(|fence| !fence.fences.is_empty())
                                && matches!(&error, RuntimeError::Internal(message) if message.starts_with("recall: all embedding engines failed:")) =>
                        {
                            tracing::warn!(%error, "session embeddings failed; visibility unproven");
                            Vec::new()
                        }
                        Err(error) => return Err(error),
                    }
                }
                _ => {
                    // Request-owned children re-enter the dispatch's usage context, as the
                    // 1- and 2-model paths observe it directly.
                    let usage_ctx = khive_storage::usage::current();
                    let mut handles = Vec::with_capacity(model_names.len());
                    for model_name in model_names {
                        let rt = self.runtime.clone();
                        let cache = self.query_cache.clone();
                        let q = query.to_string();
                        let name_for_result = model_name.clone();
                        let ctx = usage_ctx.clone();
                        handles.push(tokio::spawn(
                            khive_runtime::runtime::inherit_request_embedder_scope(
                                khive_storage::inherit_request_read_context(async move {
                                    let embed = embed_query_model(rt, cache, model_name, q);
                                    let result = match ctx {
                                        Some(ctx) => khive_storage::usage::scope(ctx, embed).await,
                                        None => embed.await,
                                    };
                                    (name_for_result, result)
                                }),
                            ),
                        ));
                    }
                    let mut named_results = Vec::with_capacity(handles.len());
                    while !handles.is_empty() {
                        let mut handle = handles.remove(0);
                        let joined = match khive_storage::await_request_read_phase(
                            "memory.recall",
                            &mut handle,
                        )
                        .await
                        {
                            Ok(joined) => joined,
                            Err(error) => {
                                handle.abort();
                                for sibling in handles {
                                    sibling.abort();
                                }
                                return Err(error.into());
                            }
                        };
                        let pair = joined.map_err(|e| {
                            for sibling in &handles {
                                sibling.abort();
                            }
                            RuntimeError::Internal(format!("recall embed task panicked: {e}"))
                        })?;
                        named_results.push(pair);
                    }
                    match collect_embed_results(named_results) {
                        Ok(pairs) => pairs,
                        Err(error)
                            if session_fence.is_some_and(|fence| !fence.fences.is_empty())
                                && matches!(&error, RuntimeError::Internal(message) if message.starts_with("recall: all embedding engines failed:")) =>
                        {
                            tracing::warn!(%error, "session embeddings failed; visibility unproven");
                            Vec::new()
                        }
                        Err(error) => return Err(error),
                    }
                }
            };
            if let Some(fence) = session_fence {
                let embedded: HashSet<&str> =
                    query_vecs.iter().map(|(model, _)| model.as_str()).collect();
                for required in &fence.fences {
                    if !embedded.contains(required.model.as_str()) {
                        session_unmet_models.push(required.model.clone());
                    }
                }
            }
            timings.embed = Some(embed_started.elapsed());

            if prof {
                if let Some(t) = t_embed {
                    plog_n(call_id, "embed", t.elapsed().as_micros(), query_vecs.len());
                }
            }

            let embedded_models: HashSet<String> =
                query_vecs.iter().map(|(model, _)| model.clone()).collect();
            for slot in declared.slots() {
                if !embedded_models
                    .iter()
                    .any(|model| slot.key == format!("vector:{model}"))
                {
                    executed_leaves.push(query_ir::skipped_vector(slot, candidate_limit).await?);
                }
            }

            // Widening rounds are resolved before this loop, enabling deterministic tests.

            let t_ann_total = if prof { Some(Instant::now()) } else { None };
            let mut ann_route = "ann";

            // Resolve independent model I/O concurrently.
            // See `docs/api/recall-pipeline.md#vector-candidate-collection`.
            let per_model_results: Vec<query_ir::MemoryLeaf> = match query_vecs.len() {
                0 => Vec::new(),
                1 => {
                    let (model_name, vec) = query_vecs.into_iter().next().unwrap();
                    let session_seq =
                        session_fence.and_then(|fence| fence.proof_for_model(&model_name));
                    let slot = query_ir::model_slot(&declared, &model_name)?;
                    let r = query_ir::vector_leaf(
                        &self.runtime,
                        &self.ann,
                        token,
                        ns,
                        &visible_namespaces,
                        model_name,
                        vec,
                        candidate_limit,
                        ann_fetch_limit,
                        ann_overfetch_max_rounds,
                        ann_ready_timeout_ms,
                        session_seq,
                        slot,
                        &permits,
                        observer.clone(),
                    )
                    .await?;
                    khive_storage::ensure_request_read_active("memory.recall")?;
                    vec![r]
                }
                2 => {
                    let mut it = query_vecs.into_iter();
                    let (m0, v0) = it.next().unwrap();
                    let (m1, v1) = it.next().unwrap();
                    let seq0 = session_fence.and_then(|fence| fence.proof_for_model(&m0));
                    let seq1 = session_fence.and_then(|fence| fence.proof_for_model(&m1));
                    let slot0 = query_ir::model_slot(&declared, &m0)?;
                    let slot1 = query_ir::model_slot(&declared, &m1)?;
                    let f0 = query_ir::vector_leaf(
                        &self.runtime,
                        &self.ann,
                        token,
                        ns,
                        &visible_namespaces,
                        m0,
                        v0,
                        candidate_limit,
                        ann_fetch_limit,
                        ann_overfetch_max_rounds,
                        ann_ready_timeout_ms,
                        seq0,
                        slot0,
                        &permits,
                        observer.clone(),
                    );
                    let f1 = query_ir::vector_leaf(
                        &self.runtime,
                        &self.ann,
                        token,
                        ns,
                        &visible_namespaces,
                        m1,
                        v1,
                        candidate_limit,
                        ann_fetch_limit,
                        ann_overfetch_max_rounds,
                        ann_ready_timeout_ms,
                        seq1,
                        slot1,
                        &permits,
                        observer.clone(),
                    );
                    let (r0, r1) = tokio::join!(f0, f1);
                    khive_storage::ensure_request_read_active("memory.recall")?;
                    vec![r0?, r1?]
                }
                _ => {
                    let mut handles = Vec::with_capacity(query_vecs.len());
                    for (model_name, vec) in query_vecs {
                        let session_seq =
                            session_fence.and_then(|fence| fence.proof_for_model(&model_name));
                        let slot = query_ir::model_slot(&declared, &model_name)?;
                        let permits = permits.clone();
                        let observer = observer.clone();
                        let rt = self.runtime.clone();
                        let ann_shared = self.ann.clone();
                        let token_owned = token.clone();
                        let ns_owned = ns.to_string();
                        let visible_owned = visible_namespaces.clone();
                        handles.push(tokio::spawn(
                            khive_runtime::runtime::inherit_request_embedder_scope(
                                khive_storage::inherit_request_read_context(async move {
                                    query_ir::vector_leaf(
                                        &rt,
                                        &ann_shared,
                                        &token_owned,
                                        &ns_owned,
                                        &visible_owned,
                                        model_name,
                                        vec,
                                        candidate_limit,
                                        ann_fetch_limit,
                                        ann_overfetch_max_rounds,
                                        ann_ready_timeout_ms,
                                        session_seq,
                                        slot,
                                        &permits,
                                        observer,
                                    )
                                    .await
                                }),
                            ),
                        ));
                    }
                    let mut out = Vec::with_capacity(handles.len());
                    while !handles.is_empty() {
                        let mut handle = handles.remove(0);
                        let joined = match khive_storage::await_request_read_phase(
                            "memory.recall",
                            &mut handle,
                        )
                        .await
                        {
                            Ok(joined) => joined,
                            Err(error) => {
                                handle.abort();
                                for sibling in handles {
                                    sibling.abort();
                                }
                                return Err(error.into());
                            }
                        };
                        let r = joined.map_err(|e| {
                            for sibling in &handles {
                                sibling.abort();
                            }
                            RuntimeError::Internal(format!("recall ann task panicked: {e}"))
                        })??;
                        out.push(r);
                    }
                    out
                }
            };

            for leaf in &per_model_results {
                let r = query_ir::model_evidence(leaf)?;
                timings.record_parallel_model(r.ann_elapsed, r.fresh_tail_elapsed);
                if r.session_unmet {
                    session_unmet_models.push(r.model_name.clone());
                }
                if r.degraded {
                    ann_degraded = true;
                    if ann_degraded_reason.is_none() {
                        ann_degraded_reason = r.degraded_reason.clone();
                    }
                }
                if r.used_sqlite_vec_fallback {
                    ann_route = "sqlite_vec";
                }
            }
            let total_hits: usize = per_model_results.iter().map(|leaf| leaf.hits().len()).sum();
            executed_leaves.extend(per_model_results);

            if prof {
                if let Some(t) = t_ann_total {
                    eprintln!(
                        r#"{{"c":{},"s":"ann","us":{},"n":{},"route":"{}"}}"#,
                        call_id,
                        t.elapsed().as_micros(),
                        total_hits,
                        ann_route,
                    );
                }
            }
        }

        khive_storage::ensure_request_read_active("memory.recall")?;
        Ok(CollectedMemoryVectors {
            candidates: RecallVectorCandidateResult {
                ann_degraded,
                ann_degraded_reason,
                session_unmet_models,
                timings,
            },
            declared,
            leaves: executed_leaves,
        })
    }

    pub(super) async fn load_memory_candidate_notes(
        &self,
        token: &NamespaceToken,
        candidates: &RecallCandidateSet,
    ) -> Result<(HashSet<Uuid>, HashMap<Uuid, khive_storage::note::Note>), RuntimeError> {
        khive_storage::ensure_request_read_active("memory.recall")?;
        let all_vector_hits = candidates.all_vector_hits();
        let candidate_ids: Vec<Uuid> = {
            let mut seen = HashSet::new();
            let mut ids = Vec::new();
            for id in candidates
                .text_hits
                .iter()
                .map(|h| h.subject_id)
                .chain(all_vector_hits.iter().map(|h| h.subject_id))
            {
                if seen.insert(id) {
                    ids.push(id);
                }
            }
            ids
        };

        let note_store = self.runtime.notes_async(token).await?;
        let batch = note_store.get_notes_batch(&candidate_ids).await?;
        khive_storage::ensure_request_read_active("memory.recall")?;
        let mut memory_ids = HashSet::new();
        let mut notes_by_id = HashMap::new();
        let visible_set: std::collections::HashSet<&str> = candidates
            .visible_namespaces
            .iter()
            .map(String::as_str)
            .collect();
        let now_micros = chrono::Utc::now().timestamp_micros();
        for (index, note) in batch.into_iter().enumerate() {
            if index.is_multiple_of(64) {
                khive_storage::ensure_request_read_active("memory.recall")?;
            }
            // Post-filter: ANN over-fetch may include rows from outside the caller's
            // visible namespace set. Drop them here where the note row carries its namespace.
            // Also exclude memories whose expires_at is in the past (view-layer expiry).
            let expired = note.expires_at.map(|e| e <= now_micros).unwrap_or(false);
            if note.deleted_at.is_none()
                && note.kind == "memory"
                && visible_set.contains(note.namespace.as_str())
                && !expired
            {
                memory_ids.insert(note.id);
                notes_by_id.insert(note.id, note);
            }
        }

        khive_storage::ensure_request_read_active("memory.recall")?;
        Ok((memory_ids, notes_by_id))
    }
}

/// One embedding model's outcome from [`collect_model_ann_hits`].
pub(super) struct PerModelAnnHits {
    pub(super) model_name: String,
    pub(super) hits: Vec<VectorSearchHit>,
    /// This model's warm ANN wait was bounded out (#836); recall degraded to FTS-only for it.
    pub(super) degraded: bool,
    /// The degradation reason captured at the failure site with `{:?}` formatting;
    /// `Some` iff `degraded`.
    pub(super) degraded_reason: Option<String>,
    /// This model fell through to the exact sqlite-vec scan instead of warm ANN.
    pub(super) used_sqlite_vec_fallback: bool,
    /// Time spent in ANN readiness/search/widening or exact sqlite-vec work,
    /// excluding the separately measured fresh-tail leg.
    ann_elapsed: Duration,
    fresh_tail_elapsed: Option<Duration>,
    session_unmet: bool,
}

/// Resolve one embedding model's vector candidates via warm ANN or the exact sqlite-vec
/// fallback, degrading this model to FTS-only on any retrieval error instead of aborting
/// recall across every engine (ADR-031 engine-failure isolation). Takes owned/cloned
/// inputs (rather than `&self`) so the multi-model case can dispatch it via `tokio::spawn`.
#[allow(clippy::too_many_arguments)]
pub(super) async fn collect_model_ann_hits(
    runtime: &khive_runtime::KhiveRuntime,
    ann: &ann::SharedAnn,
    token: &NamespaceToken,
    ns: &str,
    visible_namespaces: &[String],
    model_name: String,
    vec: Vec<f32>,
    candidate_limit: u32,
    ann_fetch_limit: usize,
    ann_overfetch_max_rounds: usize,
    ann_ready_timeout_ms: u64,
    session_seq: Option<(u64, String)>,
) -> Result<PerModelAnnHits, RuntimeError> {
    let degrade_name = model_name.clone();
    let started = Instant::now();
    khive_storage::ensure_request_read_active("memory.recall")?;
    // A fenced model uses a single exact candidate-producing SQL snapshot.
    // The log or published-watermark proof and vector candidates are read by
    // the same statement;
    // an unrelated preflight clock must not certify ordinary ANN hits.
    if let Some((required_seq, receipt_namespace)) = session_seq {
        let result = ann::session_exact_candidates(
            runtime,
            &model_name,
            &vec,
            visible_namespaces,
            &receipt_namespace,
            required_seq,
            ann_fetch_limit,
        )
        .await;
        khive_storage::ensure_request_read_active("memory.recall")?;
        let (raw, unmet) = match result {
            Ok(Some(raw)) => (raw, false),
            Ok(None) => (Vec::new(), true),
            Err(error) => {
                tracing::warn!(model = %model_name, %error, "session exact read could not prove visibility");
                (Vec::new(), true)
            }
        };
        let hits = raw
            .into_iter()
            .enumerate()
            .map(|(idx, (subject_id, score))| VectorSearchHit {
                subject_id,
                score: khive_score::DeterministicScore::from_f64(score as f64),
                rank: (idx + 1) as u32,
            })
            .collect();
        return Ok(PerModelAnnHits {
            model_name,
            hits,
            degraded: false,
            degraded_reason: None,
            used_sqlite_vec_fallback: true,
            ann_elapsed: started.elapsed(),
            fresh_tail_elapsed: None,
            session_unmet: unmet,
        });
    }
    let result = collect_model_ann_hits_inner(
        runtime,
        ann,
        token,
        ns,
        visible_namespaces,
        model_name,
        vec,
        candidate_limit,
        ann_fetch_limit,
        ann_overfetch_max_rounds,
        ann_ready_timeout_ms,
    )
    .await;
    khive_storage::ensure_request_read_active("memory.recall")?;
    match result {
        Ok(hits) => Ok(hits),
        Err(e) => {
            tracing::warn!(
                model = %degrade_name,
                namespace = %ns,
                error = %e,
                "per-model recall retrieval failed; degrading this engine to \
                 FTS-only (empty vector hits) so healthy engines still serve (ADR-031)"
            );
            Ok(PerModelAnnHits {
                model_name: degrade_name,
                hits: Vec::new(),
                degraded: true,
                degraded_reason: Some(format!(
                    "{}{e:?}",
                    concat!(
                        "per-model recall retrieval failed; degrading this engine ",
                        "to FTS-only: "
                    )
                )),
                used_sqlite_vec_fallback: false,
                ann_elapsed: started.elapsed(),
                fresh_tail_elapsed: None,
                session_unmet: false,
            })
        }
    }
}

/// Propagate errors to the wrapper for per-model degradation (ADR-031).
/// See `docs/api/recall-pipeline.md#vector-candidate-collection`.
#[allow(clippy::too_many_arguments)]
async fn collect_model_ann_hits_inner(
    runtime: &khive_runtime::KhiveRuntime,
    ann: &ann::SharedAnn,
    token: &NamespaceToken,
    ns: &str,
    visible_namespaces: &[String],
    model_name: String,
    vec: Vec<f32>,
    candidate_limit: u32,
    ann_fetch_limit: usize,
    ann_overfetch_max_rounds: usize,
    ann_ready_timeout_ms: u64,
) -> Result<PerModelAnnHits, RuntimeError> {
    khive_storage::ensure_request_read_active("memory.recall")?;
    let ann_started = Instant::now();
    let key = AnnKey::new(&model_name);

    // Global ANN search widens only when namespace post-filtering leaves too few hits.
    // A stale installed graph remains the immediate fallback and triggers background
    // replacement; only a genuine miss waits for ensure. Durable epoch checking adds
    // cross-process reindex visibility beyond in-process generations.
    ann::maybe_check_durable_epoch(runtime, ann, &key).await;
    khive_storage::ensure_request_read_active("memory.recall")?;
    let cache_fresh = ann::is_current(ann, &key).await;
    // ADR-118: candidates and the bridge's fresh-tail watermark are captured
    // together from `search_loaded_with_seq`'s single lock acquisition (never
    // paired via a separate later read — see the merge below).
    let search_result = ann::search_loaded_with_seq(ann, &key, &vec, ann_fetch_limit).await;
    khive_storage::ensure_request_read_active("memory.recall")?;
    if !cache_fresh && matches!(search_result, Ok(Some(_))) {
        ann::ensure_ann_background(runtime, token, ann, &model_name).await;
        khive_storage::ensure_request_read_active("memory.recall")?;
    }
    // Bound genuine-miss readiness, but never drop the build itself: a tracked task
    // owns ensure and its phase span while this request races only the result channel.
    // Per-model single flight prevents duplicate detached builds.
    // Degradation reason, captured at the failure site when this model's
    // bounded readiness wait gives up; `None` while the ANN leg is healthy.
    let mut model_ann_degrade_reason: Option<String> = None;
    let initial_raw_hits: Option<(Vec<(Uuid, f32)>, u64)> = match search_result {
        Ok(Some(hits_and_seq)) => Some(hits_and_seq),
        Ok(None) if runtime.is_read_only() => {
            // Daemon warm deliberately leaves ANN state cold for a snapshot,
            // and the request path must not replace that omitted lifecycle
            // with a detached writer-bearing rebuild. Fall through to the
            // exact sqlite-vec reader below.
            None
        }
        Ok(None) => {
            use khive_runtime::resource_admission::JobOutcome;

            let (done_tx, done_rx) = tokio::sync::oneshot::channel();
            let readiness = tokio::time::timeout(
                std::time::Duration::from_millis(ann_ready_timeout_ms),
                done_rx,
            );
            let (tracking, attempt) = ann::submit_recall_miss(
                runtime.clone(),
                token.clone(),
                ann.clone(),
                model_name.clone(),
            );
            #[cfg(test)]
            let model_detached = model_name.clone();
            drop(tokio::spawn(async move {
                let _tracking = tracking;
                #[cfg(test)]
                retrieval_failpoints::before_ann_build(&model_detached).await;
                let result = attempt.await;
                #[cfg(test)]
                retrieval_failpoints::after_ann_build(&model_detached);
                let _ = done_tx.send(result);
            }));
            match khive_storage::await_request_read_phase("memory.recall", readiness).await? {
                Ok(Ok(JobOutcome::Completed(Ok(status)))) => {
                    tracing::debug!(
                        ?status,
                        model = %model_name,
                        namespace = %ns,
                        "memory ANN ensured on recall miss"
                    );
                    let searched =
                        ann::search_loaded_with_seq(ann, &key, &vec, ann_fetch_limit).await?;
                    khive_storage::ensure_request_read_active("memory.recall")?;
                    searched
                }
                Ok(Ok(JobOutcome::Completed(Err(e)))) => return Err(e),
                Ok(Ok(JobOutcome::Cancelled)) => {
                    tracing::warn!(
                        outcome = "Cancelled",
                        model = %model_name,
                        namespace = %ns,
                        "memory ANN Warm attempt not ready; degrading recall to FTS-only"
                    );
                    model_ann_degrade_reason = Some(
                        "memory ANN Warm attempt Cancelled; degrading recall to FTS-only for this model"
                            .to_owned(),
                    );
                    None
                }
                Ok(Ok(JobOutcome::Refused(_))) => {
                    tracing::warn!(
                        outcome = "Refused",
                        model = %model_name,
                        namespace = %ns,
                        "memory ANN Warm attempt not ready; degrading recall to FTS-only"
                    );
                    model_ann_degrade_reason = Some(
                        "memory ANN Warm attempt Refused; degrading recall to FTS-only for this model"
                            .to_owned(),
                    );
                    None
                }
                Ok(Ok(JobOutcome::FinalizationTimedOut)) => {
                    tracing::warn!(
                        outcome = "FinalizationTimedOut",
                        model = %model_name,
                        namespace = %ns,
                        "memory ANN Warm attempt not ready; degrading recall to FTS-only"
                    );
                    model_ann_degrade_reason = Some(
                        "memory ANN Warm attempt FinalizationTimedOut; degrading recall to FTS-only for this model"
                            .to_owned(),
                    );
                    None
                }
                Ok(Err(_sender_dropped)) => {
                    // A detached-task panic degrades this model instead of failing recall.
                    tracing::warn!(
                        model = %model_name,
                        namespace = %ns,
                        "memory ANN detached build task ended \
                         without a result; degrading recall to \
                         FTS-only for this model (#836)"
                    );
                    model_ann_degrade_reason = Some(
                        concat!(
                            "memory ANN detached build task ended without a result; ",
                            "degrading recall to FTS-only for this model"
                        )
                        .to_string(),
                    );
                    None
                }
                Err(_elapsed) => {
                    tracing::warn!(
                        model = %model_name,
                        namespace = %ns,
                        timeout_ms = ann_ready_timeout_ms,
                        "memory ANN not ready within bounded wait; \
                         degrading recall to FTS-only for this \
                         model and detaching the build to finish \
                         in the background (#836)"
                    );
                    model_ann_degrade_reason = Some(format!(
                        "{}{}{}",
                        "memory ANN not ready within bounded wait of ",
                        ann_ready_timeout_ms,
                        "ms; degrading recall to FTS-only for this model"
                    ));
                    None
                }
            }
        }
        Err(e) => {
            khive_storage::ensure_request_read_active("memory.recall")?;
            tracing::warn!(
                error = %e,
                namespace = %ns,
                model = %model_name,
                "memory ANN search failed; falling back to exact sqlite-vec"
            );
            ann::clear_key(ann, &key).await;
            khive_storage::ensure_request_read_active("memory.recall")?;
            None
        }
    };

    if let Some(mut degrade_reason) = model_ann_degrade_reason {
        // No serving index is available for this model within the bounded
        // wait. Rather than replace it with an O(corpus) exact scan, ADR-118
        // §3's second tier guarantees visibility of the newest
        // rebuild-threshold-sized suffix of writes while FTS covers the rest.
        let ann_elapsed = ann_started.elapsed();
        let fresh_tail_started = Instant::now();
        let tail_outcome =
            ann::fresh_tail_leg(runtime, ann, &key, &model_name, &vec, ann_fetch_limit, None).await;
        let fresh_tail_elapsed = fresh_tail_started.elapsed();
        khive_storage::ensure_request_read_active("memory.recall")?;
        let tail_ops = match tail_outcome {
            ann::FreshTailOutcome::Ops(ops) => ops,
            // A `Replace` cannot arise on this tier (no serving bridge,
            // so no watermark mismatch to re-resolve), but if one ever
            // does, its degradation disclosure must not be dropped.
            ann::FreshTailOutcome::Replace(_, reason) => {
                if let Some(reason) = reason {
                    degrade_reason =
                        format!("{degrade_reason}; fresh-tail re-resolution degraded: {reason}");
                }
                Vec::new()
            }
            // #1477: the capped exact leg sat out too — this is a second,
            // exceptional degradation on top of the already-degraded
            // ANN-not-ready path. Fold its failure-site reason into the
            // one already surfaced rather than silently discarding it,
            // so a caller sees why fresh-tail visibility was also lost.
            ann::FreshTailOutcome::Skipped(reason) => {
                degrade_reason = format!("{degrade_reason}; fresh-tail leg also skipped: {reason}");
                Vec::new()
            }
        };
        let merged = ann::merge_fresh_tail(Vec::new(), &vec, tail_ops);
        let hits: Vec<VectorSearchHit> = merged
            .into_iter()
            .enumerate()
            .map(|(idx, (uuid, score))| VectorSearchHit {
                subject_id: uuid,
                score: khive_score::DeterministicScore::from_f64(score as f64),
                rank: (idx + 1) as u32,
            })
            .collect();
        return Ok(PerModelAnnHits {
            model_name,
            hits,
            degraded: true,
            degraded_reason: Some(degrade_reason),
            used_sqlite_vec_fallback: false,
            ann_elapsed,
            fresh_tail_elapsed: Some(fresh_tail_elapsed),
            session_unmet: false,
        });
    }

    #[cfg(test)]
    let initial_raw_hits = if retrieval_failpoints::vec_flagged(&model_name) {
        None
    } else {
        initial_raw_hits
    };

    if let Some((first_raw, first_seq)) = initial_raw_hits {
        #[cfg(test)]
        if retrieval_failpoints::ann_flagged(&model_name) {
            return Err(RuntimeError::Internal(format!(
                "test-injected ANN retrieval failure for {model_name}"
            )));
        }

        // Widen until enough visible hits survive or ANN reports corpus exhaustion.
        let operation = "memory.recall.note_store";
        let note_result = khive_storage::await_request_read_phase(
            operation,
            crate::store_access::acquire_store(operation, {
                let runtime = runtime.clone();
                let token = token.clone();
                move || runtime.notes(&token)
            }),
        )
        .await??;
        let note_store = note_result?;
        let visible_set: HashSet<&str> = visible_namespaces.iter().map(String::as_str).collect();

        // Empty namespace metadata is conservative; a visible-only set skips retry.
        let index_namespaces = ann::index_namespace_set(ann, &key).await;
        khive_storage::ensure_request_read_active("memory.recall")?;
        let index_has_non_visible = match index_namespaces {
            Some(index_ns) if !index_ns.is_empty() => {
                !index_ns.iter().all(|ns| visible_set.contains(ns.as_str()))
            }
            // Empty set (snapshot-restored without population yet) or cache miss:
            // be conservative — assume non-visible namespaces may be present.
            _ => true,
        };

        let mut best_raw = first_raw;
        let mut best_seq = first_seq;
        let mut current_fetch_limit = ann_fetch_limit;

        // Visible-only indexes incur no hydration or extra ANN searches here.
        if index_has_non_visible {
            for _round in 1..ann_overfetch_max_rounds {
                khive_storage::ensure_request_read_active("memory.recall")?;
                let corpus_exhausted = best_raw.len() < current_fetch_limit;
                if corpus_exhausted {
                    break;
                }
                // Count visible-namespace survivors via a lightweight note batch fetch.
                let candidate_ids: Vec<Uuid> = best_raw.iter().map(|(id, _)| *id).collect();
                let notes = note_store.get_notes_batch(&candidate_ids).await?;
                khive_storage::ensure_request_read_active("memory.recall")?;
                let visible_count = notes
                    .iter()
                    .filter(|n| {
                        n.deleted_at.is_none()
                            && n.kind == "memory"
                            && visible_set.contains(n.namespace.as_str())
                    })
                    .count();
                if visible_count >= candidate_limit as usize {
                    break;
                }
                // Widen and retry.
                current_fetch_limit *= 2;
                tracing::debug!(
                    model = %model_name,
                    namespace = %ns,
                    visible_count,
                    candidate_limit,
                    new_fetch_limit = current_fetch_limit,
                    "memory ANN: widening over-fetch (visible survivors short)"
                );
                // ADR-118: re-pair candidates and watermark from this same
                // wider search (never keep the earlier round's watermark
                // against these new candidates).
                let wider = ann::search_loaded_with_seq(ann, &key, &vec, current_fetch_limit).await;
                khive_storage::ensure_request_read_active("memory.recall")?;
                if let Ok(Some((wider, wider_seq))) = wider {
                    best_raw = wider;
                    best_seq = wider_seq;
                } else {
                    break;
                }
            }
        }

        // ADR-118: merge the fresh-tail exact leg into this model's warm-ANN
        // candidates before fusion. `best_seq` was captured atomically with
        // `best_raw` (from the same bridge instance, same lock acquisition)
        // by whichever search produced it, so the pair is always coherent —
        // never a newer watermark paired with an older search's candidates.
        let ann_elapsed = ann_started.elapsed();
        let fresh_tail_started = Instant::now();
        let outcome = ann::fresh_tail_leg(
            runtime,
            ann,
            &key,
            &model_name,
            &vec,
            current_fetch_limit,
            Some(best_seq),
        )
        .await;
        let fresh_tail_elapsed = fresh_tail_started.elapsed();
        khive_storage::ensure_request_read_active("memory.recall")?;
        // #1477: an exceptional fresh-tail skip (disabled, registration/registry
        // failure, reader/snapshot failure, or tail-fetch failure — never an
        // ordinary "no tail rows" outcome, which comes back as `Ops(vec![])`)
        // still serves the warm-ANN candidates, but read-your-writes visibility
        // was lost for this query; the caller must be able to see that.
        let (best_raw, fresh_tail_skip_reason) =
            ann::outcome_into_candidates(outcome, best_raw, &vec);

        tracing::debug!(
            model = %model_name,
            namespace = %ns,
            hits = best_raw.len(),
            "memory recall via warm ANN"
        );
        let hits: Vec<VectorSearchHit> = best_raw
            .into_iter()
            .enumerate()
            .map(|(idx, (uuid, score))| VectorSearchHit {
                subject_id: uuid,
                score: khive_score::DeterministicScore::from_f64(score as f64),
                rank: (idx + 1) as u32,
            })
            .collect();
        return Ok(PerModelAnnHits {
            model_name,
            hits,
            degraded: fresh_tail_skip_reason.is_some(),
            degraded_reason: fresh_tail_skip_reason,
            used_sqlite_vec_fallback: false,
            ann_elapsed,
            fresh_tail_elapsed: Some(fresh_tail_elapsed),
            session_unmet: false,
        });
    }

    // sqlite-vec fallback: the query includes namespace IN (...) so it
    // respects the caller's visible set directly without over-fetch.
    // When visible_namespaces has multiple entries we fan out one search
    // per namespace and union the results, since VectorSearchRequest
    // accepts a single namespace string.
    tracing::debug!(model = %model_name, namespace = %ns, "memory recall via exact sqlite-vec");

    #[cfg(test)]
    if retrieval_failpoints::vec_flagged(&model_name) {
        return Err(RuntimeError::Internal(format!(
            "test-injected sqlite-vec retrieval failure for {model_name}"
        )));
    }

    let store = runtime.vectors_for_model(token, &model_name)?;
    let mut all_hits: Vec<VectorSearchHit> = Vec::new();
    for search_ns in visible_namespaces {
        khive_storage::ensure_request_read_active("memory.recall")?;
        let ns_hits = store
            .search(VectorSearchRequest {
                query_vectors: vec![vec.clone()],
                top_k: candidate_limit,
                namespace: Some(search_ns.clone()),
                kind: Some(SubstrateKind::Note),
                embedding_model: Some(model_name.clone()),
                filter: None,
                backend_hints: None,
            })
            .await?;
        khive_storage::ensure_request_read_active("memory.recall")?;
        all_hits.extend(ns_hits);
    }
    // Merge + re-rank by score descending.
    all_hits.sort_by_key(|hit| std::cmp::Reverse(hit.score));
    all_hits.truncate(candidate_limit as usize);
    for (idx, hit) in all_hits.iter_mut().enumerate() {
        hit.rank = (idx + 1) as u32;
    }
    khive_storage::ensure_request_read_active("memory.recall")?;
    Ok(PerModelAnnHits {
        model_name,
        hits: all_hits,
        degraded: false,
        degraded_reason: None,
        used_sqlite_vec_fallback: true,
        ann_elapsed: ann_started.elapsed(),
        fresh_tail_elapsed: None,
        session_unmet: false,
    })
}

#[cfg(test)]
#[path = "union_reuse_tests.rs"]
mod union_reuse_tests;

#[cfg(test)]
#[path = "common_request_cancellation_tests.rs"]
mod request_cancellation_tests;
