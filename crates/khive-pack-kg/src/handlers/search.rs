//! `search` verb handler.

use std::collections::HashMap;

/// Maximum candidate window used when property/tag filters are active.
/// See `docs/api/scan-cliff.md`.
const FILTERED_SCAN_CAP: u32 = 500;

use std::time::Instant;

use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use uuid::Uuid;

use khive_runtime::secret_gate::{mask_for_redaction_surface, RedactionSurface};
use khive_runtime::{
    integer_params_from_whole_floats, micros_to_iso, KhiveRuntime, NamespaceToken, RankScoreKind,
    RuntimeError, SearchSignals, SearchSource, VerbRegistry,
};
use khive_score::DeterministicScore;
use khive_storage::types::{PageRequest, TextQueryMode};
use khive_storage::{EdgeRelation, EntityFilter};

use super::common::{
    canonical_entity_kind, canonical_note_kind, deser, missing_kind_error, parse_relation,
    props_match, reconcile_entity_type, reconcile_specific, resolve_kind_spec, tags_match_any,
    to_json, validate_graph_read_kind, KindSpec, SearchParams,
};
use crate::handler_defs::SEARCH_PARAMS;
use crate::KgPack;

/// Most targets one search hit carries over a followed relation. A hit with
/// more reports `followed_truncated: true`.
const FOLLOW_TARGET_CAP: u32 = 100;

/// Canonical search ranking fields shared by KG and coordinated search.
/// These floats are wire projections only, never inputs to rank decisions.
pub fn search_rank_fields(
    score: DeterministicScore,
    kind: RankScoreKind,
    signals: SearchSignals,
) -> Value {
    let rank_score = score.to_f64();
    let mut evidence = serde_json::Map::new();
    if let Some(score) = signals.vector_similarity {
        evidence.insert("vector_similarity".to_string(), json!(score.to_f64()));
    }
    if let Some(score) = signals.keyword_score {
        evidence.insert("keyword_score".to_string(), json!(score.to_f64()));
    }
    json!({
        "rank_score": rank_score,
        "score": rank_score,
        "rank_score_kind": kind.as_str(),
        "signals": evidence,
    })
}

/// Search substrate after the public `kind` discriminator and compatibility
/// filters have been reconciled against the loaded pack registry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchSubstrate {
    /// Entity storage and retrieval path.
    Entity,
    /// Note storage and retrieval path.
    Note,
}

/// Order the handler applies to search hits before imposing the caller limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchOrder {
    /// Relevance score, highest first. The default.
    Score,
    /// Record `updated_at`, most recently updated first.
    UpdatedAt,
    /// Record `created_at`, most recently created first.
    CreatedAt,
}

impl SearchOrder {
    /// The record timestamp this order sorts on, or `None` for the relevance
    /// order, which does not read the record at all.
    fn timestamp_of(self, created_at: i64, updated_at: i64) -> Option<i64> {
        match self {
            Self::Score => None,
            Self::UpdatedAt => Some(updated_at),
            Self::CreatedAt => Some(created_at),
        }
    }
}

/// Reorder hits by a record timestamp, most recent first, then impose `limit`.
///
/// Entity search omits hits absent from its caller-visible metadata before
/// sorting. Any missing timestamp sorts last. The sort is stable, so hits
/// sharing a timestamp keep the relevance order they arrived in.
fn apply_time_order<T>(hits: &mut Vec<T>, limit: usize, timestamp: impl Fn(&T) -> Option<i64>) {
    hits.sort_by_key(|hit| std::cmp::Reverse(timestamp(hit)));
    hits.truncate(limit);
}

/// Entity fields the hit render and the time orders read, fetched once per
/// candidate batch.
struct EntityMeta {
    kind: String,
    properties: Option<Value>,
    tags: Vec<String>,
    created_at: i64,
    updated_at: i64,
    version: i64,
}

// A scoped test-only rendezvous between candidate retrieval and metadata fetch.
// Production builds have neither the hook nor a branch for it.
#[cfg(test)]
tokio::task_local! {
    static ENTITY_HYDRATION_TEST_BARRIER: std::cell::RefCell<Option<(
        tokio::sync::oneshot::Sender<Vec<Uuid>>,
        tokio::sync::oneshot::Receiver<()>,
    )>>;
}

#[cfg(test)]
async fn wait_for_entity_hydration_test_barrier(ids: &[Uuid]) {
    let barrier = ENTITY_HYDRATION_TEST_BARRIER
        .try_with(|slot| slot.borrow_mut().take())
        .ok()
        .flatten();
    if let Some((reached, proceed)) = barrier {
        reached
            .send(ids.to_vec())
            .expect("entity test barrier observer");
        proceed.await.expect("entity test barrier release");
    }
}

/// Strict, canonical search request shared by the KG handler and the
/// multi-backend coordinator boundary.
///
/// Construction performs the same deny-unknown-fields deserialization,
/// granular-kind reconciliation, entity-type validation, and substrate-field
/// validation for every dispatch path. Downstream coordinator code receives
/// this type rather than rebuilding a narrower payload from raw JSON.
#[derive(Clone, Debug, PartialEq)]
pub struct ValidatedSearchRequest {
    query: String,
    text_mode: TextQueryMode,
    limit: u32,
    substrate: SearchSubstrate,
    kind_filter: Option<String>,
    entity_type: Option<String>,
    include_superseded: bool,
    note_status: Option<khive_storage::note::NoteStatusSelector>,
    properties: Option<Value>,
    tags: Vec<String>,
    source: Option<SearchSource>,
    min_score: f64,
    min_rank_score: DeterministicScore,
    order_by: SearchOrder,
    rerank: bool,
    created_after: Option<DateTime<Utc>>,
    created_before: Option<DateTime<Utc>>,
    follow: Option<EdgeRelation>,
}

fn parse_created_bound(
    value: Option<&str>,
    field: &str,
) -> Result<Option<DateTime<Utc>>, RuntimeError> {
    value
        .map(|value| {
            // Chrono silently discards fractional digits after the ninth. Refuse them
            // before parsing so a lower bound cannot admit an earlier stored instant.
            if value.split_once('.').is_some_and(|(_, fraction)| {
                fraction.bytes().take_while(u8::is_ascii_digit).count() > 9
            }) {
                return Err(RuntimeError::InvalidInput(format!(
                    "{field} supports at most 9 fractional-second digits"
                )));
            }
            DateTime::parse_from_rfc3339(value)
                .map(|time| time.with_timezone(&Utc))
                .map_err(|error| {
                    RuntimeError::InvalidInput(format!("{field} must be RFC 3339: {error}"))
                })
        })
        .transpose()
}

impl ValidatedSearchRequest {
    /// Parse and validate the canonical KG search wire contract.
    pub fn from_value(mut params: Value, registry: &VerbRegistry) -> Result<Self, RuntimeError> {
        // Coordinated search parses the caller's arguments here without going through registry
        // dispatch, so it applies the same whole-number float rule for integer parameters.
        integer_params_from_whole_floats(&mut params, SEARCH_PARAMS);
        if params.get("min_rank_score").is_some() && params.get("min_score").is_some() {
            return Err(RuntimeError::InvalidInput(
                "supply only min_rank_score; min_score is its deprecated alias".to_string(),
            ));
        }
        let floor_name = if params.get("min_rank_score").is_some() {
            "min_rank_score"
        } else {
            "min_score"
        };
        let note_status_present = params.get("note_status").is_some();
        let p: SearchParams = deser(params)?;
        let rerank = p.rerank.unwrap_or(false);
        if rerank && p.query.trim().is_empty() {
            return Err(RuntimeError::InvalidInput(
                "rerank requires a nonempty query".into(),
            ));
        }
        let created_after = parse_created_bound(p.created_after.as_deref(), "created_after")?;
        let created_before = parse_created_bound(p.created_before.as_deref(), "created_before")?;
        if created_after
            .zip(created_before)
            .is_some_and(|(after, before)| after > before)
        {
            return Err(RuntimeError::InvalidInput(
                "created_after must not be later than created_before".into(),
            ));
        }
        let text_mode = match p.text_mode.as_deref() {
            None | Some("all_terms") => TextQueryMode::Plain,
            Some("any_term") => TextQueryMode::AnyTerm,
            Some(value) => {
                let shown = mask_for_redaction_surface(RedactionSurface::GateProbe, value);
                return Err(RuntimeError::InvalidInput(format!(
                    "text_mode must be one of: all_terms, any_term; got {shown:?}"
                )));
            }
        };
        super::common::require_object_param(p.properties.as_ref(), "properties")?;
        let kind_raw = p
            .kind
            .as_deref()
            .ok_or_else(|| missing_kind_error("kind", registry))?;
        validate_graph_read_kind(kind_raw, "kind", "search")?;
        let properties = match p.properties {
            Some(Value::Object(map)) if !map.is_empty() => Some(Value::Object(map)),
            Some(Value::Object(_)) | None => None,
            Some(_) => {
                return Err(RuntimeError::InvalidInput(
                    "properties must be an object when provided".to_string(),
                ));
            }
        };
        let tags = p.tags.unwrap_or_default();
        let limit = p.limit.unwrap_or(10).min(100);
        let min_score = match p.min_rank_score.or(p.min_score) {
            None => 0.0,
            Some(value) if value.is_finite() && (0.0..=1.0).contains(&value) => value,
            Some(value) => {
                return Err(RuntimeError::InvalidInput(format!(
                    "{floor_name} must be between 0.0 and 1.0; got {value}"
                )))
            }
        };
        let min_rank_score = DeterministicScore::from_f64(min_score);
        let source = match p.source.as_deref() {
            None => None,
            Some("text") => Some(SearchSource::Text),
            Some("vector") => Some(SearchSource::Vector),
            Some("both") => Some(SearchSource::Both),
            Some(value) => {
                let shown = mask_for_redaction_surface(RedactionSurface::GateProbe, value);
                return Err(RuntimeError::InvalidInput(format!(
                    "source must be one of: text, vector, both; got {shown:?}"
                )));
            }
        };
        // Both time orders are descending: the question they exist to answer is
        // "what is the most recent state", so there is no ascending spelling to
        // choose between. An unrecognised value is refused rather than falling
        // back to the score order, which would answer a different question and
        // read as success.
        let order_by = match p.order_by.as_deref() {
            None | Some("score") => SearchOrder::Score,
            Some("updated_at") => SearchOrder::UpdatedAt,
            Some("created_at") => SearchOrder::CreatedAt,
            Some(value) => {
                let shown = mask_for_redaction_surface(RedactionSurface::GateProbe, value);
                return Err(RuntimeError::InvalidInput(format!(
                    "order_by must be one of: score, updated_at, created_at; got {shown:?}"
                )));
            }
        };
        let follow = p.follow.as_deref().map(parse_relation).transpose()?;

        match resolve_kind_spec(kind_raw, registry)? {
            KindSpec::Entity {
                specific,
                entity_type,
            } => {
                reject_search_field_for_substrate(
                    p.note_kind.as_ref(),
                    "note_kind",
                    SearchSubstrate::Entity,
                )?;
                reject_search_field_for_substrate(
                    p.include_superseded.as_ref(),
                    "include_superseded",
                    SearchSubstrate::Entity,
                )?;
                if note_status_present {
                    return Err(RuntimeError::InvalidInput(
                        "note_status is only valid when kind resolves to note".into(),
                    ));
                }
                let kind_filter = reconcile_specific(
                    specific,
                    p.entity_kind.as_deref(),
                    |s| {
                        validate_graph_read_kind(s, "entity_kind", "search")?;
                        canonical_entity_kind(s, registry)
                    },
                    "entity_kind",
                )?;
                let entity_type = reconcile_entity_type(
                    kind_filter.as_deref(),
                    entity_type.as_deref(),
                    p.entity_type.as_deref(),
                    registry,
                )?;
                Ok(Self {
                    query: p.query,
                    text_mode,
                    limit,
                    substrate: SearchSubstrate::Entity,
                    kind_filter,
                    entity_type,
                    include_superseded: false,
                    note_status: None,
                    properties,
                    tags,
                    source,
                    min_score,
                    min_rank_score,
                    order_by,
                    rerank,
                    created_after,
                    created_before,
                    follow,
                })
            }
            KindSpec::Note { specific } => {
                if rerank {
                    return Err(RuntimeError::InvalidInput(
                        "rerank is only supported for entity search".into(),
                    ));
                }
                reject_search_field_for_substrate(
                    p.entity_kind.as_ref(),
                    "entity_kind",
                    SearchSubstrate::Note,
                )?;
                reject_search_field_for_substrate(
                    p.entity_type.as_ref(),
                    "entity_type",
                    SearchSubstrate::Note,
                )?;
                let kind_filter = reconcile_specific(
                    specific,
                    p.note_kind.as_deref().filter(|kind| !kind.is_empty()),
                    |s| canonical_note_kind(s, registry),
                    "note_kind",
                )?;
                Ok(Self {
                    query: p.query,
                    text_mode,
                    limit,
                    substrate: SearchSubstrate::Note,
                    kind_filter,
                    entity_type: None,
                    include_superseded: p.include_superseded.unwrap_or(false),
                    note_status: Some(p.note_status.unwrap_or(khive_storage::note::NoteStatusSelector::Active)),
                    properties,
                    tags,
                    source,
                    min_score,
                    min_rank_score,
                    order_by,
                    rerank,
                    created_after,
                    created_before,
                    follow,
                })
            }
            KindSpec::Edge => Err(RuntimeError::InvalidInput(
                "search does not support kind=edge — use `list(kind=\"edge\", ...)` for edge browsing"
                    .into(),
            )),
            KindSpec::Event => Err(RuntimeError::InvalidInput(
                "search does not support kind=event — use `list(kind=\"event\", ...)` for event browsing"
                    .into(),
            )),
            KindSpec::Proposal => Err(RuntimeError::InvalidInput(
                "search does not support kind=proposal — use `list(kind=\"proposal\", ...)` for proposal browsing"
                    .into(),
            )),
        }
    }

    /// Free-text query supplied by the caller.
    pub fn query(&self) -> &str {
        &self.query
    }

    /// Relation followed outward from each hit, when the caller named one.
    pub fn follow(&self) -> Option<EdgeRelation> {
        self.follow
    }

    /// Lexical matching mode for the text arm.
    pub fn text_mode(&self) -> TextQueryMode {
        self.text_mode.clone()
    }

    /// Public spelling reported with text-arm participation.
    pub fn text_mode_name(&self) -> &'static str {
        match &self.text_mode {
            TextQueryMode::Plain => "all_terms",
            TextQueryMode::AnyTerm => "any_term",
            TextQueryMode::Phrase => "phrase",
        }
    }

    /// Caller limit after applying the public cap of 100.
    pub fn limit(&self) -> u32 {
        self.limit
    }

    /// Resolved entity or note substrate.
    pub fn substrate(&self) -> SearchSubstrate {
        self.substrate
    }

    /// Canonical granular entity/note kind, or `None` for a substrate-wide search.
    pub fn kind_filter(&self) -> Option<&str> {
        self.kind_filter.as_deref()
    }

    /// Canonical entity subtype filter; always `None` for note searches.
    pub fn entity_type(&self) -> Option<&str> {
        self.entity_type.as_deref()
    }

    /// Effective lifecycle selector for note searches; absent for entity searches.
    pub fn note_status(&self) -> Option<khive_storage::note::NoteStatusSelector> {
        self.note_status
    }

    /// Whether notes targeted by a `supersedes` edge remain eligible.
    pub fn include_superseded(&self) -> bool {
        self.include_superseded
    }

    /// Non-empty property-superset filter.
    pub fn properties(&self) -> Option<&Value> {
        self.properties.as_ref()
    }

    /// OR-matched tag filter; empty means unrestricted.
    pub fn tags(&self) -> &[String] {
        &self.tags
    }

    /// Exact retrieval leg membership required by the caller.
    pub fn source(&self) -> Option<SearchSource> {
        self.source
    }

    /// Original validated wire floor, retained for compatibility callers.
    /// New ranking decisions should use [`Self::min_rank_score`] directly.
    pub fn min_score(&self) -> f64 {
        self.min_score
    }

    /// Inclusive strategy-local floor, quantized once from validated input.
    pub fn min_rank_score(&self) -> DeterministicScore {
        self.min_rank_score
    }

    /// Order applied to hits before the caller limit is imposed.
    pub fn order_by(&self) -> SearchOrder {
        self.order_by
    }

    /// Whether an inclusive creation-time bound was supplied.
    pub fn has_created_range(&self) -> bool {
        self.created_after.is_some() || self.created_before.is_some()
    }

    /// Test the stored microsecond timestamp against the full-precision input bounds.
    pub fn matches_created_at(&self, created_at: i64) -> bool {
        if !self.has_created_range() {
            return true;
        }
        DateTime::from_timestamp_micros(created_at).is_some_and(|at| {
            self.created_after.is_none_or(|after| at >= after)
                && self.created_before.is_none_or(|before| at <= before)
        })
    }

    /// Whether to score entity candidates in the configured default vector space.
    pub fn rerank(&self) -> bool {
        self.rerank
    }

    /// Bounded backend candidate window used to preserve filtered-result recall.
    pub fn candidate_limit(&self) -> u32 {
        // A time order widens the window for the same reason a filter does: it
        // selects a different subset than the score order, so re-ranking only
        // the top `limit` scored hits would answer "the most recent of the most
        // relevant few" instead of the question asked.
        if self.rerank
            || self.properties.is_some()
            || self.has_created_range()
            || !self.tags.is_empty()
            || self.source.is_some()
            || self.order_by != SearchOrder::Score
        {
            self.limit.saturating_mul(50).min(FILTERED_SCAN_CAP)
        } else {
            self.limit
        }
    }
}

fn reject_search_field_for_substrate<T>(
    value: Option<&T>,
    field: &str,
    substrate: SearchSubstrate,
) -> Result<(), RuntimeError> {
    if value.is_some() {
        let required = match substrate {
            SearchSubstrate::Entity => "note",
            SearchSubstrate::Note => "entity",
        };
        return Err(RuntimeError::InvalidInput(format!(
            "{field} is only valid when kind resolves to {required}"
        )));
    }
    Ok(())
}

impl KgPack {
    pub(crate) async fn handle_search(
        &self,
        token: &NamespaceToken,
        params: Value,
        registry: &VerbRegistry,
    ) -> Result<Value, RuntimeError> {
        self.handle_search_with_metadata(token, params, registry)
            .await
            .map(|outcome| outcome.result)
    }

    /// Execute the same search core while retaining note-only operation metadata.
    /// Entity hits absent from the caller-visible metadata fetch are omitted.
    /// Concurrent updates may leave fields from different generations: this is
    /// not a snapshot, and an omitted hit is not replaced with another candidate.
    pub(crate) async fn handle_search_with_metadata(
        &self,
        token: &NamespaceToken,
        params: Value,
        registry: &VerbRegistry,
    ) -> Result<
        khive_runtime::pack::InterceptedDispatchResult<
            Option<(khive_storage::note::NoteStatusSelector, u64)>,
        >,
        RuntimeError,
    > {
        let search_start = Instant::now();
        let request = ValidatedSearchRequest::from_value(params.clone(), registry)?;
        match request.substrate() {
            SearchSubstrate::Entity => {
                let props_filter = request.properties();
                let tag_filter = (!request.tags().is_empty()).then_some(request.tags());
                let source_filter = request.source();
                let mut hits = self
                    .runtime
                    .hybrid_search_with_text_mode(
                        token,
                        request.query(),
                        None,
                        request.candidate_limit(),
                        request.kind_filter(),
                        request.entity_type(),
                        tag_filter.unwrap_or(&[]),
                        props_filter,
                        request.text_mode(),
                    )
                    .await?;
                if !request.rerank() {
                    hits.retain(|hit| hit.score >= request.min_rank_score());
                }

                let candidate_ids: Vec<Uuid> = hits.iter().map(|h| h.entity_id).collect();
                #[cfg(test)]
                wait_for_entity_hydration_test_barrier(&candidate_ids).await;
                let entity_meta: HashMap<Uuid, EntityMeta> = if candidate_ids.is_empty() {
                    HashMap::new()
                } else {
                    let entities_page = self
                        .runtime
                        .entities(token)?
                        .query_entities(
                            token.namespace().as_str(),
                            EntityFilter {
                                ids: candidate_ids,
                                namespaces: token
                                    .visible_namespace_strs()
                                    .iter()
                                    .map(|s| s.to_string())
                                    .collect(),
                                ..EntityFilter::default()
                            },
                            PageRequest {
                                offset: 0u64,
                                limit: hits.len() as u32,
                            },
                        )
                        .await
                        .map_err(RuntimeError::Storage)?;
                    entities_page
                        .items
                        .into_iter()
                        .map(|e| {
                            (
                                e.id,
                                EntityMeta {
                                    kind: e.kind,
                                    properties: e.properties,
                                    tags: e.tags,
                                    created_at: e.created_at,
                                    updated_at: e.updated_at,
                                    version: e.version,
                                },
                            )
                        })
                        .collect()
                };

                // A candidate can disappear or become invisible between the
                // retrieval pass and this caller-visible metadata fetch.
                hits.retain(|hit| entity_meta.contains_key(&hit.entity_id));

                let mut filtered_hits = if props_filter.is_some()
                    || tag_filter.is_some()
                    || source_filter.is_some()
                    || request.has_created_range()
                {
                    let kept = hits.into_iter().filter(|h| {
                        if source_filter.is_some_and(|source| h.source != source) {
                            return false;
                        }
                        let Some(meta) = entity_meta.get(&h.entity_id) else {
                            return false;
                        };
                        request.matches_created_at(meta.created_at)
                            && props_filter
                                .is_none_or(|pf| props_match(meta.properties.as_ref(), pf))
                            && tag_filter.is_none_or(|wanted| tags_match_any(&meta.tags, wanted))
                    });
                    if request.order_by() == SearchOrder::Score && !request.rerank() {
                        // Score order imposes the caller limit as candidates
                        // stream past the filters, as it always has.
                        kept.take(request.limit() as usize).collect::<Vec<_>>()
                    } else {
                        // A time order has to see every candidate that passed
                        // the filters before it can pick the most recent ones.
                        kept.collect::<Vec<_>>()
                    }
                } else {
                    hits
                };

                if request.rerank() {
                    super::search_rerank::rerank_entity_candidates(
                        &self.runtime,
                        token,
                        request.query(),
                        &mut filtered_hits,
                    )
                    .await?;
                    filtered_hits.retain(|hit| hit.score >= request.min_rank_score());
                    if request.order_by() == SearchOrder::Score {
                        filtered_hits.truncate(request.limit() as usize);
                    }
                }

                if request.order_by() != SearchOrder::Score {
                    apply_time_order(&mut filtered_hits, request.limit() as usize, |h| {
                        entity_meta.get(&h.entity_id).and_then(|meta| {
                            request
                                .order_by()
                                .timestamp_of(meta.created_at, meta.updated_at)
                        })
                    });
                }

                let mut result: Vec<Value> = filtered_hits
                    .iter()
                    .map(|h| {
                        let meta = entity_meta.get(&h.entity_id);
                        let entity_kind = meta.map(|m| m.kind.as_str());
                        let created_at = meta.map(|m| micros_to_iso(m.created_at));
                        let updated_at = meta.map(|m| micros_to_iso(m.updated_at));
                        let mut row = serde_json::json!({
                            "id": h.entity_id.to_string(),
                            // `kind`/`name` match the list()/get() row shape (#1174);
                            // `entity_kind`/`title` are kept for compatibility.
                            "kind": entity_kind,
                            "entity_kind": entity_kind,
                            "name": h.title,
                            "source": h.source.as_str(),
                            "title": h.title,
                            "snippet": h.snippet,
                            "created_at": created_at,
                            "updated_at": updated_at,
                            "version": meta.map(|m| m.version),
                        });
                        row.as_object_mut()
                            .expect("search row is an object")
                            .extend(
                                search_rank_fields(h.score, h.rank_score_kind, h.signals)
                                    .as_object()
                                    .expect("ranking fields are an object")
                                    .clone(),
                            );
                        row
                    })
                    .collect();
                if let Some(relation) = request.follow() {
                    self.attach_followed(token, registry, relation, &mut result)
                        .await?;
                }
                self.track_search_serve(
                    token,
                    request.query(),
                    "entity",
                    &result,
                    search_start.elapsed().as_micros() as i64,
                );
                to_json(&result)
                    .map(|result| khive_runtime::pack::InterceptedDispatchResult::new(result, None))
            }
            SearchSubstrate::Note => {
                let mailbox = self
                    .runtime
                    .authorize_mailbox_view(token, "search", None, &params)?;
                let props_filter = request.properties();
                let tag_filter = (!request.tags().is_empty()).then_some(request.tags());
                let source_filter = request.source();
                let note_status = request.note_status().ok_or_else(|| {
                    RuntimeError::Internal("validated note search has no lifecycle selector".into())
                })?;
                let (mut hits, note_status_dropped) = self
                    .runtime
                    .search_notes_with_text_mode_and_status(
                        token,
                        request.query(),
                        None,
                        request.candidate_limit(),
                        request.kind_filter(),
                        request.include_superseded(),
                        tag_filter.unwrap_or(&[]),
                        props_filter,
                        request.text_mode(),
                        note_status,
                        Some(&mailbox),
                    )
                    .await?;
                hits.retain(|hit| hit.score >= request.min_rank_score());

                // Batch-fetch all candidate notes in one IN(...) query instead of
                // N individual gets. Notes absent from the batch result (deleted
                // between the search and the fetch) are simply absent from the map
                // and filtered out by the `note_meta.get` guard below.
                let note_meta: HashMap<Uuid, khive_storage::note::Note> = if hits.is_empty() {
                    HashMap::new()
                } else {
                    let candidate_ids: Vec<Uuid> = hits.iter().map(|h| h.note_id).collect();
                    let note_store = self.runtime.notes_async(token).await?;
                    note_store
                        .get_notes_batch(&candidate_ids)
                        .await
                        .map_err(RuntimeError::Storage)?
                        .into_iter()
                        .map(|n| (n.id, n))
                        .collect()
                };
                // Broad note searches use the same message partition as an
                // explicit message search, before ordering or rendering hits.
                hits.retain(|hit| {
                    note_meta
                        .get(&hit.note_id)
                        .is_some_and(|note| mailbox.permits_message_note(token, note))
                });

                let mut filtered_hits: Vec<_> = if props_filter.is_some()
                    || tag_filter.is_some()
                    || source_filter.is_some()
                    || request.has_created_range()
                {
                    let kept = hits.into_iter().filter(|h| {
                        if source_filter.is_some_and(|source| h.source != source) {
                            return false;
                        }
                        let Some(note) = note_meta.get(&h.note_id) else {
                            return false;
                        };
                        let props = &note.properties;
                        let props_ok =
                            props_filter.is_none_or(|pf| props_match(props.as_ref(), pf));
                        let tags_ok = tag_filter.is_none_or(|wanted| {
                            let note_tags: Vec<String> = props
                                .as_ref()
                                .and_then(|p| p.get("tags"))
                                .and_then(Value::as_array)
                                .map(|arr| {
                                    arr.iter()
                                        .filter_map(Value::as_str)
                                        .map(str::to_owned)
                                        .collect()
                                })
                                .unwrap_or_default();
                            tags_match_any(&note_tags, wanted)
                        });
                        request.matches_created_at(note.created_at) && props_ok && tags_ok
                    });
                    if request.order_by() == SearchOrder::Score {
                        // Score order imposes the caller limit as candidates
                        // stream past the filters, as it always has.
                        kept.take(request.limit() as usize).collect()
                    } else {
                        // A time order has to see every candidate that passed
                        // the filters before it can pick the most recent ones.
                        kept.collect()
                    }
                } else {
                    hits
                };

                if request.order_by() != SearchOrder::Score {
                    apply_time_order(&mut filtered_hits, request.limit() as usize, |h| {
                        note_meta.get(&h.note_id).and_then(|note| {
                            request
                                .order_by()
                                .timestamp_of(note.created_at, note.updated_at)
                        })
                    });
                }

                let mut result: Vec<Value> = filtered_hits
                    .iter()
                    .filter_map(|h| {
                        let note = note_meta.get(&h.note_id)?;
                        let note_kind = note.kind.as_str();
                        let name = &note.name;
                        let created_at = micros_to_iso(note.created_at);
                        let updated_at = micros_to_iso(note.updated_at);
                        let mut row = serde_json::json!({
                            "id": h.note_id.to_string(),
                            // `kind`/`name` match the list()/get() row shape (#1174);
                            // `note_kind`/`title` are kept for compatibility.
                            "kind": note_kind,
                            "note_kind": note_kind,
                            "name": name,
                            "source": h.source.as_str(),
                            "title": h.title,
                            "snippet": h.snippet,
                            "created_at": created_at,
                            "updated_at": updated_at,
                            "version": note.version,
                        });
                        row.as_object_mut()
                            .expect("search row is an object")
                            .extend(
                                search_rank_fields(h.score, h.rank_score_kind, h.signals)
                                    .as_object()
                                    .expect("ranking fields are an object")
                                    .clone(),
                            );
                        Some(row)
                    })
                    .collect();
                if let Some(relation) = request.follow() {
                    self.attach_followed(token, registry, relation, &mut result)
                        .await?;
                }
                self.track_search_serve(
                    token,
                    request.query(),
                    "note",
                    &result,
                    search_start.elapsed().as_micros() as i64,
                );
                to_json(&result).map(|result| {
                    khive_runtime::pack::InterceptedDispatchResult::new(
                        result,
                        Some((note_status, note_status_dropped)),
                    )
                })
            }
        }
    }

    /// Attach to each search row the targets its outgoing edges of `relation`
    /// reach, read through the `neighbors` verb so the same visibility and
    /// mailbox rules decide which targets appear. Each target is the summary
    /// neighbor row; `followed_truncated` is true when the hit has more than
    /// [`FOLLOW_TARGET_CAP`] targets or the neighbor scan stopped early.
    async fn attach_followed(
        &self,
        token: &NamespaceToken,
        registry: &VerbRegistry,
        relation: EdgeRelation,
        rows: &mut [Value],
    ) -> Result<(), RuntimeError> {
        for row in rows.iter_mut() {
            let Some(id) = row.get("id").and_then(Value::as_str).map(str::to_owned) else {
                continue;
            };
            let params = json!({
                "id": id,
                "direction": "outgoing",
                "relations": [relation.as_str()],
                "limit": FOLLOW_TARGET_CAP,
                "projection": "summary",
            });
            let (targets, truncated) = match self.handle_neighbors(token, params, registry).await {
                Ok(page) => {
                    let truncated = !page["next_after"].is_null()
                        || page["scan_incomplete"].as_bool() == Some(true);
                    (page["neighbors"].clone(), truncated)
                }
                // A hit deleted after the search pass has no edges left to follow.
                Err(RuntimeError::NotFound(_)) => (json!([]), false),
                Err(error) => return Err(error),
            };
            let fields = row
                .as_object_mut()
                .ok_or_else(|| RuntimeError::Internal("search row is not an object".into()))?;
            fields.insert("followed".into(), targets);
            fields.insert("followed_truncated".into(), Value::Bool(truncated));
        }
        Ok(())
    }

    /// Fire-and-forget `search_executed` telemetry (ADR-103 event plane),
    /// mirroring `memory.recall`'s `track_recall_serve` seam (#866): the
    /// event append runs off the response path via `track_background_task`
    /// so a slow or failing event store never affects a served search.
    fn track_search_serve(
        &self,
        token: &NamespaceToken,
        query_raw: &str,
        result_kind: &'static str,
        results: &[Value],
        latency_us: i64,
    ) {
        let selected: Vec<String> = results
            .iter()
            .filter_map(|r| r.get("id").and_then(Value::as_str).map(str::to_string))
            .collect();
        let result_count = selected.len();
        let query = query_raw.to_string();
        let actor = format!("{}:{}", token.actor().kind, token.actor().id);
        let runtime = self.runtime.clone();
        let token = token.clone();

        khive_runtime::track_named_background_task("kg_search_event_append", async move {
            emit_search_executed_event(
                &runtime,
                &token,
                actor,
                query,
                result_kind,
                selected,
                result_count,
                latency_us,
            )
            .await;
        });
    }
}

/// Append best-effort search telemetry without affecting the search response.
#[allow(clippy::too_many_arguments)]
async fn emit_search_executed_event(
    rt: &KhiveRuntime,
    token: &NamespaceToken,
    actor: String,
    query: String,
    result_kind: &'static str,
    selected: Vec<String>,
    result_count: usize,
    latency_us: i64,
) {
    let store = match rt.events(token) {
        Ok(store) => store,
        Err(err) => {
            tracing::warn!(
                error = %err,
                namespace = token.namespace().as_str(),
                event_kind = "search_executed",
                "search_executed event store acquisition failed; search result is unaffected"
            );
            return;
        }
    };
    let payload = json!({
        "actor": actor,
        "served_by_profile_id": Value::Null,
        "query": query,
        "result_kind": result_kind,
        "result_count": result_count,
        "candidates": selected,
        "selected": selected,
        "latency_us": latency_us,
    });
    let event = khive_storage::Event::new(
        token.namespace().as_str(),
        "search",
        khive_types::EventKind::SearchExecuted,
        khive_types::SubstrateKind::Event,
        actor,
    )
    .with_payload(payload)
    .with_duration_us(latency_us);
    if let Err(err) = store.append_event(event).await {
        tracing::warn!(
            error = %err,
            "search_executed event append failed; search result is unaffected"
        );
    }
}

#[cfg(test)]
#[path = "search_note_status_tests.rs"]
mod note_status_tests;

#[cfg(test)]
#[path = "search_entity_race_tests.rs"]
mod entity_race_tests;
