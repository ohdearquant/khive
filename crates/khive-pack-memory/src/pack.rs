//! `MemoryPack` struct, trait impls, verb handler table, and inventory registration.
//! See `crates/khive-pack-memory/docs/api/pack-integration.md`.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::Value;

use khive_runtime::pack::PackRuntime;
use khive_runtime::{
    KhiveRuntime, KindHook, NamespaceToken, PackSchemaPlan, RuntimeError, VerbRegistry,
};
use khive_storage::{SqlAccess, SqlDialect};
use khive_types::{HandlerDef, IdResolutionMode, Pack, ParamDef, VerbCategory, Visibility};

use khive_brain_core::BalancedRecallState;

use crate::ann::{
    new_shared_for_role, SharedAnn, MEMORY_POSTGRES_MIGRATIONS, MEMORY_SCHEMA_PLAN_STMTS,
};
use crate::config::RecallConfig;
use crate::query_cache::QueryEmbeddingCache;

/// Pack implementation providing `memory.remember` and `memory.recall` verbs.
pub struct MemoryPack {
    pub(crate) runtime: KhiveRuntime,
    pub(crate) sql: Arc<dyn SqlAccess>,
    /// True when `sql` was constructed directly from `runtime.sql()` via `new` /
    /// `new_with_index_role`, rather than supplied externally through `with_sql`.
    sql_from_runtime: bool,
    /// Active recall config.
    pub(crate) config: Mutex<RecallConfig>,
    /// Per-`(namespace, model)` warm ANN indexes.
    pub(crate) ann: SharedAnn,
    /// Bounded exact-match query embedding cache (model_name, query_text) → `Vec<f32>`.
    pub(crate) query_cache: QueryEmbeddingCache,
    /// In-memory recall posteriors; persistence is deferred and actions rebuild state.
    pub(crate) recall_state: Mutex<BalancedRecallState>,
    /// Optional tier-one brain profile used before binding and global-prior fallbacks.
    pub(crate) brain_profile: Option<String>,
}

impl MemoryPack {
    /// Clone the current tuned recall configuration for one request.
    pub(crate) fn active_config(&self) -> RecallConfig {
        self.config.lock().unwrap().clone()
    }

    /// Create a memory pack with default recall policy, ANN state, and query cache.
    ///
    /// See `crates/khive-pack-memory/docs/api/pack-integration.md`.
    pub fn new(runtime: KhiveRuntime) -> Self {
        Self::new_with_index_role(runtime, true)
    }

    /// Construct a memory pack backed by an explicit [`SqlAccess`] handle for its SQL statements
    /// while retaining `runtime` for cross-pack reads and writes.
    pub fn with_sql(runtime: KhiveRuntime, sql: Arc<dyn SqlAccess>) -> Self {
        Self::with_sql_and_index_role(runtime, sql, true, false)
    }

    /// As [`Self::new`], but states whether this process may build the memory
    /// index from the full corpus. The serving factory passes the daemon role:
    /// a corpus build is minutes of CPU and a segment rewrite every other reader
    /// on the index root must absorb, so a short-lived client serves what is
    /// persisted and leaves the build to the daemon. Direct constructions —
    /// admin reindex, benches, tests — build, because building is what they are
    /// for.
    pub fn new_with_index_role(runtime: KhiveRuntime, builds_corpus_indexes: bool) -> Self {
        let sql = runtime.sql();
        Self::with_sql_and_index_role(runtime, sql, builds_corpus_indexes, true)
    }

    fn with_sql_and_index_role(
        runtime: KhiveRuntime,
        sql: Arc<dyn SqlAccess>,
        builds_corpus_indexes: bool,
        sql_from_runtime: bool,
    ) -> Self {
        let brain_profile = runtime.config().brain_profile.clone();
        let config = initial_recall_config(runtime.config().memory.fusion_strategy.as_deref());
        Self {
            runtime,
            sql,
            sql_from_runtime,
            config: Mutex::new(config),
            ann: new_shared_for_role(builds_corpus_indexes),
            query_cache: QueryEmbeddingCache::with_default_capacity(),
            recall_state: Mutex::new(BalancedRecallState::new(10_000)),
            brain_profile,
        }
    }

    pub(crate) fn dialect(&self) -> SqlDialect {
        self.sql.dialect()
    }

    /// True when `self.sql` is known to be `self.runtime`'s own SQL store.
    ///
    /// `new` / `new_with_index_role` always bind `self.sql` directly from `runtime.sql()`.
    /// When `with_sql` supplies an external handle, the only identity `SqlAccess` exposes is
    /// `dialect()` and `database_path()` (and `Arc::ptr_eq` catches a shared handle when a
    /// runtime caches it). A handle supplied through `with_sql` therefore counts as the
    /// runtime's store only when both name the same database file; every other pairing is
    /// treated as a split, including two stores that have no path.
    pub(crate) fn sql_matches_runtime(&self) -> bool {
        if self.sql_from_runtime {
            return true;
        }
        let runtime_sql = self.runtime.sql();
        if Arc::ptr_eq(&self.sql, &runtime_sql) {
            return true;
        }
        // Two handles with no path (in-memory SQLite, or any Postgres store) cannot be told
        // apart from here, so they are treated as different stores: a split goes unproven
        // only when both sides name the same database file.
        match (self.sql.database_path(), runtime_sql.database_path()) {
            (Some(pack_path), Some(runtime_path)) => {
                self.sql.dialect() == runtime_sql.dialect() && pack_path == runtime_path
            }
            _ => false,
        }
    }

    #[cfg(test)]
    pub(crate) fn ann_for_test(&self) -> SharedAnn {
        self.ann.clone()
    }
}

/// The recall configuration a pack starts with: the built-in default, with the
/// `[memory] fusion_strategy` the runtime was configured with applied the way a
/// request's own `fusion_strategy` is. Brain tuning keeps the strategy it finds, and
/// a request naming a strategy, or passing a whole `config`, still decides its own.
fn initial_recall_config(configured: Option<&str>) -> RecallConfig {
    let mut config = RecallConfig::default();
    // A loaded configuration has already refused an unknown name; only a
    // runtime configuration built by hand can reach this arm.
    if let Err(error) = crate::handlers::apply_requested_fusion_strategy(&mut config, configured) {
        tracing::warn!(
            target: "khive.boot",
            "[memory] fusion_strategy not applied, recall keeps the built-in default: {error}"
        );
    }
    config
}

impl Pack for MemoryPack {
    const NAME: &'static str = "memory";
    const NOTE_KINDS: &'static [&'static str] = &["memory"];
    const ENTITY_KINDS: &'static [&'static str] = &[];
    const BRAIN_CONSUMER_KINDS: &'static [&'static str] =
        &[khive_brain_core::ConsumerKind::Recall.as_str()];
    const HANDLERS: &'static [HandlerDef] = &MEMORY_HANDLERS;
    const REQUIRES: &'static [&'static str] = &["kg"];
    /// Pack-owned durable ANN epoch schema, applied during registry boot.
    const SCHEMA_PLAN: Option<PackSchemaPlan> = Some(PackSchemaPlan {
        pack: "memory",
        statements: &MEMORY_SCHEMA_PLAN_STMTS,
        postgres: &MEMORY_POSTGRES_MIGRATIONS,
    });
}

// Illocutionary classification (Searle 1976):
//   Commissive — commits caller to a persistent change
//   Assertive  — retrieves/presents state of affairs
static MEMORY_HANDLERS: [HandlerDef; 12] = [
    HandlerDef {
        name: "memory.supersede_census",
        description: "Read one page of stored supersedes whose local target namespace differs from the edge or carrier namespace and local, including declared owned namespaces. Examines at most 1000 rows across all work; an empty findings page may still have a cursor. Reads only the caller's visible edge/carrier namespaces and changes no domain records. Remote targets and dangling local edges are reported without endpoint details.",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[ParamDef {
            name: "cursor",
            param_type: "string",
            required: false,
            description: "Opaque continuation from the preceding page, valid for the same process, backend and effective read scope. Omit to start; restart without it when unavailable or when its source changed.",
            resolution_mode: IdResolutionMode::NotApplicable,
        }],
    },
    // Commissive: commits a memory to the namespace
    HandlerDef {
        name: "memory.remember",
        description: "Create a memory note with salience and decay. When an embedding is written, recall can include the new vector immediately through its fresh-tail scan; a process able to build indexes can update the index in the background. The scan can be disabled or unavailable, and without a serving index it covers only a bounded recent tail, so immediate vector visibility is not guaranteed.",
        visibility: Visibility::Verb,
        category: VerbCategory::Commissive,
        params: &[
            ParamDef {
                name: "content",
                param_type: "string",
                required: true,
                description: "Memory content to store.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "key",
                param_type: "string",
                required: false,
                description: "Optional idempotency key (also accepted as the legacy `key` spelling), at most 512 UTF-8 bytes and no NUL. It is scoped to the write namespace. An identical replay returns the original memory with `replayed=true`; a different content under the same key is refused and names the conflict.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "idempotency_key",
                param_type: "string",
                required: false,
                description: "Alias for `key`; namespace-scoped idempotency key. An identical replay returns the original memory with `replayed=true`, while different content under the same key is refused.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "salience",
                param_type: "number",
                required: false,
                description: "Salience weight 0.0–1.0. Default is type-differentiated: episodic=0.3, semantic=0.5.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "decay_factor",
                param_type: "number",
                required: false,
                description: "Decay rate >= 0. Default is type-differentiated: episodic=0.02 (~35d half-life), semantic=0.005 (~139d half-life). Higher = faster decay.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "memory_type",
                param_type: "string",
                required: false,
                description: "Memory type tag: \"episodic\" | \"semantic\" (default \"episodic\"). Other values are rejected.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "source_id",
                param_type: "string",
                required: false,
                description: "UUID or 8-char short ID of the entity or note this memory annotates.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "embedding_model",
                param_type: "string",
                required: false,
                description: "Model name for vector embedding (must be registered). Defaults to pack-configured model.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "tags",
                param_type: "array",
                required: false,
                description: "Tag values to filter by. Matched against properties.tags on stored memories.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "properties",
                param_type: "object",
                required: false,
                description: "Structured fields stored beside memory_type and tags and returned on recall hits. Keep the memory text to the fact and put who, when, where, kind and source ids here. Rules: a JSON object; at most 32 keys; each key 1-64 chars, a lowercase ASCII letter first, then lowercase letters, digits or _; memory_type, tags, attribution and supersedes are reserved: use the top-level memory_type and tags parameters, omit attribution (the runtime sets it for anonymous callers), and record a replacement with a memory.apply_batch row with action=\"supersede\", or link(relation=\"supersedes\") from the new memory to the old memory; each value is a string, a finite number, a boolean or an array of strings (null and nested objects are refused); the serialized object is at most 8192 bytes, and an object over the limit is refused, never truncated.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "namespace",
                param_type: "string",
                required: false,
                description: "Write namespace override. When absent, both episodic and semantic memories land in the caller's actor namespace; an anonymous caller (no actor configured) writes to \"local\" and the memory is flagged with attribution \"unresolved\". When present, the explicit namespace wins, \"local\" included; an anonymous caller's memory is flagged either way.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
        ],
    },
    // Commissive: explicit feedback on a recalled memory — updates recall-domain posteriors
    HandlerDef {
        name: "memory.feedback",
        description: "Emit explicit feedback on a recalled entity; updates recall-domain posteriors",
        visibility: Visibility::Verb,
        category: VerbCategory::Commissive,
        params: &[
            ParamDef {
                name: "id",
                param_type: "uuid",
                required: true,
                description: "Full UUID of the recalled entity or memory being rated. A short-prefix resolution can miss or be ambiguous and is rejected because feedback must identify one exact recalled record. `target_id` remains accepted as an alias for `id`.",
                resolution_mode: IdResolutionMode::UnscopedFullUuidOnly,
            },
            ParamDef {
                name: "signal",
                param_type: "string",
                required: true,
                description: "Feedback signal: \"useful\" | \"not_useful\" | \"wrong\" | \"explicit_positive\" | \"explicit_negative\" | \"implicit_positive\" | \"implicit_negative\" | \"correction\".",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
        ],
    },
    // Assertive: retrieves memory notes via decay-aware ranking
    HandlerDef {
        name: "memory.recall",
        description: "Recall memory notes with decay-aware hybrid ranking. Server-side caps clamp config.scoring.max_recall_candidates to 500, config.scoring.default_token_budget to 16000 tokens, and the result limit (limit or top_k) to 200. Each hit carries resolved (read-model) values: memory_type defaults to \"episodic\" when not stored, salience and decay_factor reflect the effective defaults used for ranking. Each hit also carries hidden_incoming_edges, {total, by_relation: {supersedes: n}}, the number of incoming supersedes edges from memory rows in namespaces the caller cannot read (0 when none); it discloses no id, namespace or content of those rows. Default responses are arrays; budget-capped hits carry truncated: true per result. When the budget removes every ranked candidate, the response is {results: [], truncated: true, limit_truncated} so the cutoff stays distinguishable from a genuine no-match. Degraded serving is a third state and never changes ok: it stays true, and the degradation is reported in-band. A non-empty degraded response keeps the array shape and stamps each hit with degraded: \"ann_unavailable\" plus a degraded_reason naming the failure site; when degradation leaves no hits the response is {results: [], degraded: true, degraded_reason, limit_truncated} for the same reason the capped-empty response changes shape. A caller that reads only ok cannot tell a degraded serve from a healthy one, so read degraded. One more shape supersedes all of these: a verbose request whose vector recall ran against more than one model returns {results, candidates.vector_candidates_per_model, budget_capped, truncated_for_budget, limit_truncated}, which reports the budget as a COUNT rather than a flag and carries no top-level degraded marker, though the per-hit stamps are still on the results. include_timings=true adds a timings field and wraps an array as {results, timings, limit_truncated}. Every successful object response includes limit_truncated. A bare list carries no result-limit signal; use include_result_status=true to see whether the count limit cut the ranked results examined.",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[
            ParamDef {
                name: "fields",
                param_type: "array of string",
                required: false,
                description: "Optional nonempty, case-sensitive field list: id, full_id, name, score, rank_score, raw_score, content, salience, decay_factor, memory_type, created_at, namespace, tags, properties, hidden_incoming_edges, source_id, breakdown, served_by_profile_id, serve_attribution, degraded, degraded_reason, truncated. Omitted or null keeps default fields. Duplicate names collapse; unknown names refuse before retrieval. Projection changes canonical rows and chain values only; page metadata stays unchanged. Missing optional values are null. Actual degraded, degraded_reason and truncated row markers survive even when unselected; missing markers are never synthesized, including when selected. Selecting source_id or breakdown does not enable their optional computation. Without fields, Agent JSON displays id/full_id/content/name/score and actual diagnostics plus requested optional evidence; Verbose retains full canonical evidence.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "query",
                param_type: "string",
                required: true,
                description: "Semantic recall query.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "limit",
                param_type: "integer",
                required: false,
                description: "Maximum memories to return (default 10, max 200); 0 returns no hits.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "include_result_status",
                param_type: "boolean",
                required: false,
                description: "When true, always return an object with results and limit_truncated, even for no hits. The flag indicates that the bounded ranked set contained an additional eligible ID when the count limit applied. False does not describe unexamined records. Budget and degradation fields retain their own meaning. Default false.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "top_k",
                param_type: "integer",
                required: false,
                description: "Override result limit (max 200); 0 returns no hits. Takes priority over limit.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "min_score",
                param_type: "number",
                required: false,
                description: "Minimum rank_score to include (default 0.0). This filters `rank_score`, not `score`: `score` (absolute/raw relevance in each result) stays in [0,1] regardless of fusion strategy, but `rank_score` (the composite used for ranking and this filter) is the weighted relevance/salience/temporal composite under the configured default weights — nominally [0,1] — further adjusted whenever a brain profile serves the request: a per-entity term t0 = clamp(1 + 0.3 * (entity_posterior_mean - 0.5), 0.85, 1.15) scaled toward 1 by the posterior's evidence mass n, 1 + (t0 - 1) * n / (n + 16), so it stays within [0.85, 1.15] and is exactly 1 at n = 0, and, when the serving profile carries a `local_factor` (a number in [0.5, 1]), a multiplication of `local` rows' rank_score by that factor; rows of every other namespace are not scaled. So a served, positively-reinforced memory's rank_score can exceed 1.0 by up to 15%, and under a profile with a factor a `local` row's rank_score is scaled down. Typical production floor: 0.3–0.7.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "score_floor",
                param_type: "number",
                required: false,
                description: "Alias for min_score. Filters by `rank_score`, not `score` — see min_score for the [0,1]-plus-up-to-15% range of rank_score when a profile serves the request, and for the scaling of `local` rows' rank_score under a profile with a `local_factor`. `score` (absolute/raw relevance) stays in [0,1] regardless of fusion strategy or served profile.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "min_salience",
                param_type: "number",
                required: false,
                description: "Minimum salience score filter.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "memory_type",
                param_type: "string",
                required: false,
                description: "Filter to this memory_type.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "created_after",
                param_type: "string",
                required: false,
                description: "Only memories created at or after this instant (inclusive). RFC 3339 with offset, e.g. \"2026-08-20T00:00:00-04:00\" or a \"Z\" form; date-only strings are rejected. With created_before this is a half-open window [after, before) — the brain.event_counts since/until convention.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "created_before",
                param_type: "string",
                required: false,
                description: "Only memories created strictly before this instant (exclusive). Same RFC 3339-with-offset format as created_after. An empty window (created_after >= created_before) is an error.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "fusion_strategy",
                param_type: "string",
                required: false,
                description: "Fusion strategy: \"rrf\" | \"weighted\" | \"union\" | \"vector_only\" | \"keyword_only\". Omitted: the config's [memory] fusion_strategy if set, else rrf. Weighted values and the RRF constant come from pack config. keyword_only runs only the text search (no query embedding, no vector search, so it never reports degraded; under a session fence it still waits for the fence's ANN watermark); vector_only runs only the vector search.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "embedding_model",
                param_type: "string",
                required: false,
                description: "Model name for vector recall (must be registered). Defaults to pack-configured model.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "consistency",
                param_type: "string",
                required: false,
                description: "Recall consistency: eventual (default) or session. Session requires a visibility_token and proves each requested model fence in its candidate-producing read.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "visibility_token",
                param_type: "string",
                required: false,
                description: concat!(
                    "Opaque sealed visibility receipt returned by memory.remember; ",
                    "required when consistency is session. ",
                    "Clear version-1 receipts are refused."
                ),
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "timeout_ms",
                param_type: "integer",
                required: false,
                description: "Session proof wait in milliseconds, 0 by default and at most 10000; also bounded by the request deadline.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "include_breakdown",
                param_type: "boolean",
                required: false,
                description: "Include per-component score breakdowns in results. Each breakdown reports `relevance` (the value the ranking composite received, with no further scaling), `fused_score` (the fused score before normalization), `composite` (`relevance_term`, `temporal_boost`, `salience_boost` and `adjustment_factor`: the factors of the multiplicative composite that ranks the hit, whose product is `pre_entity_score` when no reranker weights are configured, `adjustment_factor` null when the other three do not multiply to a positive number, `composite` absent when the composite arithmetic fell back to a zero score; the additive `weighted` contributions are not that composite), `weights_served` (always \"default\": a served profile scores with the configured default weights), `profile_component` (diagnostic only: the hit's composite under the weights the serving profile's posteriors project to, divided by its composite under the default weights; it never enters rank_score), `entity_posterior_mean` and `entity_evidence_mass` (the serving profile's posterior mean and evidence mass n for the hit, present together, absent when no profile served the request or it holds no posterior for the hit; entity_term recomputes from them), and `namespace`, `pre_entity_score`, `entity_term`, `local_factor` (1 when no factor applies) and `duplicate_penalty` (the amount subtracted, 0 when none), each the 32-bit value used, so that rank_score = pre_entity_score * entity_term * local_factor - duplicate_penalty.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "include_timings",
                param_type: "boolean",
                required: false,
                description: "When true the response carries timings: total_us, the retrieval stage wall times embed_us, fts_us, ann_us, fresh_tail_us and hydrate_us (null when the stage did not run; FTS and the vector search run concurrently, so they do not add up), retrieval_rounds, and rounds[] with each round's candidate_limit, text_hits, vector_hits, hydrated and eligible counts and stage times. An array response becomes {results, timings, limit_truncated}; an object response gains timings. Default false.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "entity_names",
                param_type: "array",
                required: false,
                description: "Entity names to boost in scoring. Memories mentioning these entities receive a 1.3× score multiplier.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "label",
                param_type: "string",
                required: false,
                description: "Call-site label, up to 128 characters, with no control characters and no leading or trailing whitespace. It does not change the results: it is kept on this recall's recall_executed event, and brain.event_counts counts those events by it in counts_by_label.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "profile_id",
                param_type: "string",
                required: false,
                // MAINTENANCE, deliberately kept out of the description: ADR-104 §4.
                description: "Serving-profile override: short-circuits binding resolution so the named profile's state serves this request; stamped and ledgered like a resolved profile. Unknown ids error.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "full_content",
                param_type: "boolean",
                required: false,
                description: "When false, content is truncated to 200 chars in results. Default true.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "tags",
                param_type: "array",
                required: false,
                description: "Filter results to memories whose stored tags include at least one (any) or all (all) of these values. Matched against properties.tags.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "tag_mode",
                param_type: "string",
                required: false,
                description: "Tag filter mode: \"any\" (OR, default) or \"all\" (AND). Only applies when tags is non-empty.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "exclude_tags",
                param_type: "array",
                required: false,
                description: "Drop memories whose stored tags include any of these values. Applied after tags/tag_mode and before ranking and limit, so a run can recall everything except its own writes.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "exclude_ids",
                param_type: "array",
                required: false,
                description: "Exclude full memory UUIDs before fusion, ranking and limit. Prefixes and names are refused; IDs are not resolved or looked up. Empty or omitted means no exclusions. Candidate windows widen for excluded hits within the existing round, candidate and deadline bounds.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "prefer_tags",
                param_type: "array",
                required: false,
                description: "Rank memories whose stored tags include any of these values ahead of the rest. Unlike tags, nothing is dropped: other matches fill the remaining slots, and each group keeps its score order.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "include_source_id",
                param_type: "boolean",
                required: false,
                description: "When true every hit carries source_id: the UUID of the record the memory annotates (its source_id at remember time). source_id is null when the memory annotates nothing, or when that record is deleted or stored outside every namespace the caller can read (an explicit namespace argument does not narrow that set). Default false.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "namespace",
                param_type: "string",
                required: false,
                // MAINTENANCE, deliberately kept out of the description: this is the
                // ADR-007 Rev 6 escape hatch.
                description: "Exact-match read-namespace override. When absent, reads the caller's default visible namespace set (unchanged default behavior). When present, scopes the candidate fetch to exactly this namespace; invalid values are rejected.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
        ],
    },
    HandlerDef {
        name: "memory.recall_embed",
        description: "Return the embedding vector used by memory recall",
        visibility: Visibility::Subhandler,
        category: VerbCategory::Assertive,
        params: &[ParamDef {
            name: "include_embeddings",
            param_type: "boolean",
            required: false,
            description: "When true, include full embedding vector arrays in the response. Default false — only model name and dimension metadata are returned.",
            resolution_mode: IdResolutionMode::NotApplicable,
        }],
    },
    HandlerDef {
        name: "memory.recall_candidates",
        description: "Return raw memory recall candidates by retrieval source",
        visibility: Visibility::Subhandler,
        category: VerbCategory::Assertive,
        params: &[],
    },
    HandlerDef {
        name: "memory.recall_fuse",
        description: "Return fused memory recall candidates before final scoring",
        visibility: Visibility::Subhandler,
        category: VerbCategory::Assertive,
        params: &[],
    },
    // Rerank stage between fuse and final scoring.
    HandlerDef {
        name: "memory.recall_rerank",
        description: "Apply configured rerankers to fused candidates",
        visibility: Visibility::Subhandler,
        category: VerbCategory::Assertive,
        params: &[],
    },
    HandlerDef {
        name: "memory.recall_score",
        description: "Score a memory recall candidate and return score breakdown",
        visibility: Visibility::Subhandler,
        category: VerbCategory::Assertive,
        params: &[],
    },
    // Commissive: curation prune of low-salience or expired memories
    HandlerDef {
        name: "memory.prune",
        // MAINTENANCE, deliberately kept out of the description: ADR-014 defines the
        // curation layer this verb belongs to.
        description: "Soft-delete memories below a salience threshold and/or past expires_at. A curation-layer operation.",
        visibility: Visibility::Verb,
        category: VerbCategory::Commissive,
        params: &[
            ParamDef {
                name: "min_salience",
                param_type: "number",
                required: false,
                description: "Soft-delete memories with salience strictly below this value.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "min_effective_salience",
                param_type: "number",
                required: false,
                description: "Soft-delete memories whose decay-adjusted salience is strictly below this value, using the active recall decay configuration. Omit to disable this selector; criteria are combined with OR.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "before",
                param_type: "integer",
                required: false,
                description: "Soft-delete memories expired at or before this Unix microsecond timestamp. Defaults to now. Pass 0 to skip expiry filter.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "namespace",
                param_type: "string",
                required: false,
                description: "Namespace to prune. Defaults to \"local\".",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "dry_run",
                param_type: "boolean",
                required: false,
                description: "When true, count candidates without deleting. Default false.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
        ],
    },
    // Commissive: reclaim disk space freed by soft-deleted rows
    HandlerDef {
        name: "memory.vacuum",
        description: "Run SQLite VACUUM to reclaim space freed by soft-deleted rows.",
        visibility: Visibility::Verb,
        category: VerbCategory::Commissive,
        params: &[],
    },
    // Commissive: apply a chunk of memory rewrites, dry run by default
    HandlerDef {
        name: "memory.apply_batch",
        description: "Apply a chunk of memory rewrites: each row supersedes an existing memory with a new one, creates a memory, skips a row, or lists a row as a deletion candidate. Dry run by default. Every row is checked before anything is written, and re-running a chunk writes only what is missing.",
        visibility: Visibility::Verb,
        category: VerbCategory::Commissive,
        params: &[
            ParamDef {
                name: "batch",
                param_type: "string",
                required: true,
                description: "Name of the batch, at most 128 characters. It is stored on every written row as properties.batch and forms the idempotency key: <batch>:<old id>:<part> for supersede rows and <batch>:create:<part> for create rows. Re-running a chunk under the same name writes only what is missing; a corrected row needs a new part or a new batch name.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "rows",
                param_type: "array",
                required: true,
                description: "1 to 200 rows, each an object {id?, part = 1, action, content?, memory_type?, salience?, properties?, tags?}; unknown fields are refused. Each create row without id needs a distinct part within the call. Omitted part defaults to 1, so multiple creates that omit it share a key and all rows with that key are refused as duplicate-key, even if their content differs. action is one of: supersede (id is the full id of the old row; writes a new memory and a supersedes edge from it to the old row, and leaves the old row unchanged), create (no id; writes a new memory with no edge), skip (id; writes nothing), delete-candidate (id; writes nothing and lists the row). Rows are written in the caller's own namespace through the memory.remember path. supersede and create rows need content and properties.who; a stored salience above 0.4 needs properties.verified (true, or a non-empty string naming what was checked), and a semantic row that gives no salience is stored at its default 0.5; a supersede row whose old row is in the shared namespace needs properties.source_ids; properties may not contain batch, supersedes or batch_row, which the verb adds (batch_row is the SHA-256 of the row's canonical JSON). The old row must be a memory in the caller's namespace, the shared namespace, or a declared owned namespace. An unreadable target outside these namespaces is reported as old-unresolved. The result has one entry per row in input order, {id, part, action, outcome, old_namespace, new_id, reason}, with outcome one of planned, written, deduped, skipped, listed, refused, failed, and counts per outcome. A refused row carries reason {code, message} and never stops the others; codes: invalid-row, id-missing, id-not-allowed, old-unresolved, old-not-memory, old-namespace, content-invalid, salience-range, salience-unverified, who-missing, source-ids-missing, reserved-property, duplicate-key (all rows sharing a key in this call are refused), duplicate-payload (a new supersede row matches another row's complete typed payload apart from part; existing keyed replays are preserved, otherwise the earliest matching new row is kept; the reason names the matched row's zero-based index and part), secret-detected (the key, content, properties or tags hold credential-shaped text; the same scans the write runs), dedupe-name-taken (the key is taken by a row with a different batch_row). A row whose write was refused by the store after passing every check is failed with code write-failed or link-failed and can be re-run. A key already taken by an identical row is deduped and its supersedes edge is asserted again.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "dry_run",
                param_type: "boolean",
                required: false,
                description: "When true (the default), check every row and report what a real run would do (planned or deduped for writing rows) without writing anything. Pass false to write. An anonymous caller is refused either way.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
        ],
    },
];

// ── Inventory self-registration ───────────────────────────────────────────────

struct MemoryPackFactory;

impl khive_runtime::PackFactory for MemoryPackFactory {
    khive_runtime::pack_factory_metadata!(MemoryPack);

    fn create(&self, runtime: KhiveRuntime) -> Box<dyn khive_runtime::PackRuntime> {
        Box::new(MemoryPack::new_with_index_role(
            runtime,
            khive_runtime::daemon::is_warm_index_host(),
        ))
    }
}

inventory::submit! { khive_runtime::PackRegistration(&MemoryPackFactory) }

#[async_trait]
impl PackRuntime for MemoryPack {
    khive_runtime::pack_runtime_metadata!();

    fn validate_config(&self) -> Result<(), RuntimeError> {
        if let Some(notice) = self.runtime.visibility_receipt_custody_notice() {
            tracing::warn!(target: "khive.boot", "{notice}");
        }
        Ok(())
    }

    /// `memory.remember` and `memory.apply_batch` write the caller's own namespace
    /// rather than the dispatch token's; each handler finds its target through the
    /// function answered with here.
    fn write_namespace(
        &self,
        verb: &str,
        params: &Value,
        token: &NamespaceToken,
    ) -> Option<khive_runtime::Namespace> {
        match verb {
            "memory.remember" => crate::handlers::remember_write_namespace(
                token,
                params.get("namespace").and_then(Value::as_str),
            )
            .ok()
            .flatten(),
            "memory.apply_batch" => crate::handlers::actor_namespace(token).ok(),
            _ => None,
        }
    }

    /// `memory.recall` with `include_source_id` names a hit's source when the
    /// source is stored anywhere in the caller's whole read set, the default
    /// read set beside a named namespace included, so that is the set it reads.
    fn reads_default_read_set(&self, verb: &str, params: &Value) -> bool {
        verb == "memory.recall"
            && params.get("include_source_id").and_then(Value::as_bool) == Some(true)
    }

    fn kind_hook(&self, kind: &str) -> Option<Arc<dyn KindHook>> {
        match kind {
            "memory" => Some(Arc::new(crate::hook::MemoryHook)),
            _ => None,
        }
    }

    async fn warm(&self) {
        // ANN warm is not a read-only operation: a missing consumer is first
        // registered as pending, and a cold/stale segment can checkpoint and
        // compact. Snapshot inspection must not enter that lifecycle. The FTS
        // population check below is genuinely load-only and remains useful.
        if !self.runtime.is_read_only()
            && self.dialect() == SqlDialect::Sqlite
            && self.sql_matches_runtime()
        {
            crate::ann::warm_existing_memory_indexes(&self.runtime, &self.ann).await;
            crate::ann::start_rotation_watcher(&self.runtime, &self.ann);
        }
        fts_population_guard_on(self.sql.as_ref()).await;
    }

    /// Report registered models for remember's dispatch resource accounting.
    fn registered_embedding_model_names(&self) -> Vec<String> {
        self.runtime.registered_embedding_model_names()
    }

    /// Install memory-note generation bumps on this pack's own runtime.
    ///
    /// Generic KG mutation paths preserve the stale graph and schedule replacement. See
    /// `crates/khive-pack-memory/docs/api/pack-integration.md`.
    fn register_note_mutation_hook(&self, _runtime: &KhiveRuntime) {
        let runtime = self.runtime.detached_for_note_search_ann_provider();
        let ann = self.ann.clone();
        let hook: khive_runtime::NoteMutationHookFn = std::sync::Arc::new(move |kind, _id| {
            let runtime = runtime.clone();
            let ann = ann.clone();
            Box::pin(async move {
                if kind != "memory" {
                    return;
                }
                let Ok(token) = runtime.authorize(khive_runtime::Namespace::local()) else {
                    return;
                };
                for model in runtime.registered_embedding_model_names() {
                    let key = crate::ann::AnnKey::new(model.as_str());
                    crate::ann::bump_generation(&ann, &key).await;
                    crate::ann::ensure_ann_background(&runtime, &token, &ann, &model).await;
                }
            })
        });
        self.runtime.install_note_mutation_hook(hook);
    }

    fn register_note_search_ann_provider(&self, runtime: &KhiveRuntime) {
        if self.runtime.backend_id() != runtime.backend_id()
            || !std::ptr::eq(self.runtime.backend(), runtime.backend())
        {
            return;
        }
        crate::ann::enable_note_search_consumer(&self.ann);
        runtime.install_note_search_ann_provider(Arc::new(
            crate::note_search::MemoryNoteSearchAnnProvider::new(
                self.runtime.clone(),
                self.ann.clone(),
            ),
        ));
    }

    async fn dispatch(
        &self,
        verb: &str,
        params: Value,
        registry: &VerbRegistry,
        token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        match verb {
            "memory.remember" => self.handle_remember(token, params).await,
            "memory.supersede_census" => self.handle_supersede_census(token, params).await,
            "memory.feedback" => self.handle_feedback(token, params, registry).await,
            "memory.recall" => {
                self.handle_recall_with_deadline(token, params, registry)
                    .await
            }
            "memory.recall_embed" => self.handle_recall_embed(params).await,
            "memory.recall_candidates" => self.handle_recall_candidates(token, params).await,
            "memory.recall_fuse" => self.handle_recall_fuse(token, params, registry).await,
            "memory.recall_rerank" => self.handle_recall_rerank(token, params).await,
            "memory.recall_score" => self.handle_recall_score(params).await,
            "memory.prune" => self.handle_prune(token, params).await,
            "memory.vacuum" => self.handle_vacuum(params).await,
            "memory.apply_batch" => self.handle_apply_batch(token, params).await,
            _ => Err(RuntimeError::InvalidInput(format!(
                "memory pack does not handle verb {verb:?}"
            ))),
        }
    }
}

impl MemoryPack {
    /// Run the complete recall pipeline under its validated end-to-end deadline.
    ///
    /// Timeout returns `DeadlineExceeded` without claiming to cancel runtime-owned storage
    /// work. See `crates/khive-pack-memory/docs/api/recall-pipeline.md`.
    pub(crate) async fn handle_recall_with_deadline(
        &self,
        token: &NamespaceToken,
        params: Value,
        registry: &VerbRegistry,
    ) -> Result<Value, RuntimeError> {
        let budget_ms = match parse_recall_deadline_override(&params)? {
            Some(ms) => ms,
            None => recall_deadline_ms(&self.runtime),
        };
        let start = std::time::Instant::now();
        // `handle_recall` is a large state machine: its text/vector fan-out
        // contains several cancellation-aware select/join branches. Keep that
        // generator (inside its profiling wrapper `handle_recall_profiled`)
        // behind one heap pointer at the deadline boundary so it is
        // not embedded again in this future, `PackRuntime::dispatch`, and the
        // MCP request stack. Inlining it here can overflow Tokio's worker stack
        // even though the pipeline has no recursive call cycle.
        let hard_deadline = start.checked_add(std::time::Duration::from_millis(budget_ms));
        let recall = Box::pin(self.handle_recall_profiled(token, params, registry, hard_deadline));
        match tokio::time::timeout(std::time::Duration::from_millis(budget_ms), recall).await {
            Ok(result) => result,
            Err(_) => {
                let elapsed_ms = start.elapsed().as_millis() as u64;
                // #30/#889: the deadline-exceeded case is exactly the incident this
                // issue reports (a recall that never returns, no daemon-side trace)
                // -- the request never reaches recall.rs's own slow-request WARN
                // because `handle_recall`'s future is dropped, not completed. Log
                // it here, at the one call site every recall passes through.
                tracing::warn!(
                    operation = "memory.recall",
                    budget_ms,
                    elapsed_ms,
                    "memory.recall exceeded its deadline and was abandoned"
                );
                Err(RuntimeError::DeadlineExceeded {
                    operation: "memory.recall".to_string(),
                    budget_ms,
                    elapsed_ms,
                })
            }
        }
    }
}

#[cfg(test)]
#[path = "pack/recall_future_footprint_tests.rs"]
mod recall_future_footprint_tests;

/// Parse an optional positive per-request deadline; null or absence means fallback.
pub(crate) fn parse_recall_deadline_override(params: &Value) -> Result<Option<u64>, RuntimeError> {
    let Some(raw) = params
        .get("config")
        .and_then(|c| c.get("recall_deadline_ms"))
    else {
        return Ok(None);
    };
    if raw.is_null() {
        return Ok(None);
    }
    match raw.as_u64() {
        Some(ms) if ms > 0 => Ok(Some(ms)),
        _ => Err(RuntimeError::InvalidInput(format!(
            "config.recall_deadline_ms must be a positive integer milliseconds value, got {raw}"
        ))),
    }
}

/// Parse the operator deadline, falling back to 30 seconds for absent or invalid input.
///
/// Operator mistakes warn instead of breaking every recall; request mistakes are errors.
pub(crate) fn parse_recall_deadline_env(raw: Option<&str>) -> u64 {
    const DEFAULT_RECALL_DEADLINE_MS: u64 = 30_000;
    let Some(raw) = raw else {
        return DEFAULT_RECALL_DEADLINE_MS;
    };
    match raw.parse::<u64>() {
        Ok(ms) if ms > 0 => ms,
        Ok(_) => {
            tracing::warn!(
                raw = %raw,
                default_ms = DEFAULT_RECALL_DEADLINE_MS,
                "KHIVE_MEMORY_RECALL_DEADLINE_MS=0 is not a valid recall deadline; \
                 falling back to the default (#889)"
            );
            DEFAULT_RECALL_DEADLINE_MS
        }
        Err(_) => {
            tracing::warn!(
                raw = %raw,
                default_ms = DEFAULT_RECALL_DEADLINE_MS,
                "KHIVE_MEMORY_RECALL_DEADLINE_MS is not a valid positive integer; \
                 falling back to the default (#889)"
            );
            DEFAULT_RECALL_DEADLINE_MS
        }
    }
}

/// Return the cached end-to-end recall deadline, defaulting to 30 seconds.
pub(crate) fn recall_deadline_ms(runtime: &khive_runtime::KhiveRuntime) -> u64 {
    static DEADLINE_MS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let ms = *DEADLINE_MS.get_or_init(|| {
        let raw = std::env::var("KHIVE_MEMORY_RECALL_DEADLINE_MS").ok();
        parse_recall_deadline_env(raw.as_deref())
    });
    runtime.record_config_locked("KHIVE_MEMORY_RECALL_DEADLINE_MS", || ms.to_string());
    ms
}

/// Warn when a nontrivial base table has less than half its rows represented in FTS.
/// Never fail boot for an empty, fresh, or partially migrated database.
async fn fts_population_guard_on(sql: &dyn SqlAccess) {
    use khive_storage::types::{SqlStatement, SqlValue};

    use crate::queries::{self, Query};

    let dialect = sql.dialect();
    if dialect == SqlDialect::Postgres {
        // Postgres stores do not carry SQLite FTS5 shadow tables (`fts_notes`, `fts_entities`);
        // text search is served by the store's own search surface (ADR-228 R3).
        return;
    }

    let Ok(mut reader) = sql.reader().await else {
        tracing::warn!("fts_population_guard: could not open SQL reader — skipping check");
        return;
    };

    for (base_table, base_query, fts_table) in [
        ("notes", Query::FtsGuardLiveNotesCount, "fts_notes"),
        ("entities", Query::FtsGuardLiveEntitiesCount, "fts_entities"),
    ] {
        let base_row = reader
            .query_row(queries::statement(base_query, dialect, vec![]))
            .await;

        let base_count: u64 = match base_row {
            Ok(Some(r)) => match r.get("cnt") {
                Some(SqlValue::Integer(n)) => *n as u64,
                _ => 0,
            },
            _ => 0,
        };

        if base_count <= 100 {
            continue;
        }

        let fts_row = reader
            .query_row(SqlStatement {
                sql: format!("SELECT COUNT(*) AS cnt FROM {fts_table}"),
                params: vec![],
                label: None,
            })
            .await;

        let fts_count: u64 = match fts_row {
            Ok(Some(r)) => match r.get("cnt") {
                Some(SqlValue::Integer(n)) => *n as u64,
                _ => 0,
            },
            _ => 0,
        };

        if fts_count < base_count / 2 {
            tracing::warn!(
                base_table,
                fts_table,
                base_count,
                fts_count,
                "FTS table is severely under-populated relative to base rows. \
                 FTS recall will return near-nothing. This is typically caused by \
                 a V3→V4 schema migration that did not run `kkernel reindex`. \
                 Fix: run `kkernel reindex --no-knowledge` to repopulate {fts_table}."
            );
        }
    }
}

#[cfg(test)]
mod receipt_custody_tests;

#[cfg(test)]
#[path = "pack/read_only_warm_tests.rs"]
mod read_only_warm_tests;

// ── A second recall routes through warm ANN ─────────────────────────────────

#[cfg(test)]
#[path = "pack/ann_route_tests.rs"]
mod ann_route_tests;

/// Pack-level lifecycle coverage for `start_rotation_watcher`'s production
/// wiring (issue #2340): the rotation unit tests call the private
/// `refresh_rotated_segments_once` test helper directly, so nothing
/// previously asserted that a writable `warm()` actually starts the tracked
/// watcher, that a repeated `warm()` is idempotent, or that the watcher
/// exits once its `AnnState` is dropped. Time is paused so the watcher's
/// 5-second tick can be crossed deterministically instead of by a real
/// sleep. The assertions read the watcher's own state (the one-shot started
/// flag and the task handle retained for this `AnnState`) rather than the
/// process-wide `background_task_count()` counter, which any test that
/// dispatches a memory verb can move. `#[serial(background_tasks)]` stays on
/// the test because the watcher is a tracked task: while it runs it moves
/// that counter for the tests in this crate that read it under the same key.
#[cfg(test)]
#[path = "pack/rotation_watcher_lifecycle_tests.rs"]
mod rotation_watcher_lifecycle_tests;

/// Mutation-hook tests assert ANN generation staleness directly after corpus changes.
/// See `crates/khive-pack-memory/docs/recall-reliability.md`.
#[cfg(test)]
#[path = "pack/note_mutation_hook_tests.rs"]
mod note_mutation_hook_tests;

#[cfg(test)]
#[path = "pack/configured_fusion_tests.rs"]
mod configured_fusion_tests;
