//! `context` verb handler (ADR-089): entity-anchored graph context in one call.
//!
//! Composes `hybrid_search` (anchor selection from a query) and
//! `neighbors_with_query` / `neighbors_with_query_directed` (bounded 1/2-hop
//! expansion) — both runtime ops are reused unchanged. Two handler-local
//! decisions fill gaps the runtime ops don't cover, documented at their call
//! sites below:
//!   1. A plain `NeighborHit` carries no `direction` field, so an effective
//!      direction of `Both` uses `neighbors_with_query_directed`, which fetches
//!      both directions in a single storage query (`UNION ALL` with a
//!      direction literal per arm) and returns each hit tagged `Out`/`In`.
//!   3. An edge endpoint is any record kind, so the neighbour walk returns
//!      notes as readily as entities, while record metadata lives in two
//!      stores. The handler hydrates entities and then the remainder from the
//!      note store rather than reading one store and dropping what it cannot
//!      find, which is what made a note neighbour disappear with nothing in
//!      the response saying it had.
//!   2. Symmetric relations (`competes_with`, `composed_with`) force
//!      `Direction::Both` inside `neighbors_with_query` regardless of the
//!      direction requested (existing op behavior) — the handler mirrors
//!      that check to avoid double-counting and tags those neighbors
//!      `"both"` rather than guessing outgoing/incoming for an undirected
//!      relation.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use serde_json::{json, Value};
use uuid::Uuid;

use khive_runtime::{
    KgNeighborRead, KhiveRuntime, MailboxView, Namespace, NamespaceToken, Resolved, RuntimeError,
    VerbRegistry,
};
use khive_storage::types::{Direction, NeighborHit, NeighborQuery, PageRequest};
use khive_storage::{EdgeRelation, Entity, EntityFilter};

use super::common::{deser, parse_direction, parse_relation, ContextParams, DoublingWindowIter};
use super::message_scope::{message_neighbor_permitted, resolve_mailbox_graph_id};
use crate::KgPack;

static CONTEXT_CALL_ID: AtomicU64 = AtomicU64::new(0);

/// What a neighbour block needs about the record it points at, independent of
/// which store holds that record.
struct NeighborMeta {
    substrate: &'static str,
    kind: String,
    name: Option<String>,
    description: Option<String>,
}

/// A note's body stands in for an entity's description, bounded so that one
/// long note cannot crowd every other neighbour out of the response budget.
const NOTE_SNIPPET_CHARS: usize = 200;

/// Truncation is by character and never by byte: a byte cut can land inside a
/// UTF-8 sequence, and the result is a panic on a note nobody thought was
/// unusual.
fn note_snippet(content: &str) -> Option<String> {
    if content.is_empty() {
        return None;
    }
    let mut out: String = content.chars().take(NOTE_SNIPPET_CHARS).collect();
    if content.chars().nth(NOTE_SNIPPET_CHARS).is_some() {
        out.push('\u{2026}');
    }
    Some(out)
}

fn context_profile_enabled(runtime: &khive_runtime::KhiveRuntime) -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let enabled = *ENABLED.get_or_init(|| std::env::var("KHIVE_CONTEXT_PROFILE").is_ok());
    runtime.record_config_locked("KHIVE_CONTEXT_PROFILE", || enabled.to_string());
    enabled
}

fn plog(call_id: u64, stage: &str, us: u128) {
    eprintln!(r#"{{"c":{call_id},"s":"{stage}","us":{us}}}"#);
}

const DEFAULT_HOPS: i64 = 1;
const MIN_HOPS: i64 = 0;
const MAX_HOPS: i64 = 2;

const DEFAULT_BUDGET: i64 = 4096;
const MIN_BUDGET: i64 = 256;
const MAX_BUDGET: i64 = 65536;

const DEFAULT_LIMIT: u32 = 5;
const MIN_LIMIT: u32 = 1;
const MAX_LIMIT: u32 = 20;

const DEFAULT_FANOUT: u32 = 10;
const MIN_FANOUT: u32 = 1;
const MAX_FANOUT: u32 = 50;

/// One expansion record — either hop-1 (`via: None`) or hop-2 (`via: Some(parent)`).
///
/// `id` is the record shown and `stored_id` the endpoint of the stored edge. They differ
/// only where a superseded note is shown as its current replacement (ADR-089 Amendment 4).
struct NeighborRecord {
    id: Uuid,
    stored_id: Uuid,
    superseded: Vec<Uuid>,
    supersession_incomplete: bool,
    relation: EdgeRelation,
    direction: &'static str,
    weight: f64,
    hop: u8,
    via: Option<Uuid>,
}

impl NeighborRecord {
    fn from_kept(kept: KeptNeighbor, hop: u8, via: Option<Uuid>) -> Self {
        Self {
            id: kept.shown,
            stored_id: kept.candidate.id,
            superseded: kept.superseded,
            supersession_incomplete: kept.supersession_incomplete,
            relation: kept.candidate.relation,
            direction: kept.candidate.direction,
            weight: kept.candidate.weight,
            hop,
            via,
        }
    }
}

/// A neighbour row the mailbox view admitted, dated by the stored `created_at` of the
/// record it points at.
#[derive(Clone)]
struct NeighborCandidate {
    id: Uuid,
    edge_id: Uuid,
    relation: EdgeRelation,
    weight: f64,
    direction: &'static str,
    created_at: i64,
    is_note: bool,
}

/// A candidate the cut kept, and the record it is shown as.
struct KeptNeighbor {
    candidate: NeighborCandidate,
    shown: Uuid,
    superseded: Vec<Uuid>,
    supersession_incomplete: bool,
}

/// The record a note candidate is shown as after the supersession walk.
struct CurrentNote {
    shown: Uuid,
    superseded: Vec<Uuid>,
    incomplete: bool,
}

impl CurrentNote {
    fn itself(id: Uuid) -> Self {
        Self {
            shown: id,
            superseded: Vec::new(),
            incomplete: false,
        }
    }
}

/// What one expansion of one node kept, across the visible namespaces.
struct Expansion {
    kept: Vec<KeptNeighbor>,
    scan_incomplete: bool,
    recency_incomplete: bool,
}

/// The caller-scoped reads one expansion makes.
struct ExpansionReader<'a> {
    runtime: &'a KhiveRuntime,
    registry: &'a VerbRegistry,
    token: &'a NamespaceToken,
    view: &'a MailboxView,
    visible: &'a HashSet<String>,
}

struct AnchorEdgeRecord {
    edge_id: Uuid,
    source_id: Uuid,
    target_id: Uuid,
    relation: EdgeRelation,
    weight: f64,
}

fn context_edge_endpoints(parent_id: Uuid, neighbor_id: Uuid, direction: &str) -> (Uuid, Uuid) {
    // Incoming preserves neighbor -> parent; outgoing and symmetric both use parent -> neighbor.
    if direction == "incoming" {
        (neighbor_id, parent_id)
    } else {
        (parent_id, neighbor_id)
    }
}

/// True iff every relation in the filter is symmetric. See `docs/api/context-verb.md`.
fn relations_all_symmetric(relations: Option<&[EdgeRelation]>) -> bool {
    match relations {
        None => false,
        Some([]) => false,
        Some(rels) => rels
            .iter()
            .all(|r| matches!(r, EdgeRelation::CompetesWith | EdgeRelation::ComposedWith)),
    }
}

struct ContextNeighborRead<'a> {
    direction: &'a Direction,
    relations: Option<&'a [EdgeRelation]>,
    fanout: u32,
}

/// Fetch one namespace's neighbor window without replacing the caller token.
async fn fetch_directed_neighbors(
    runtime: &KhiveRuntime,
    registry: &VerbRegistry,
    token: &NamespaceToken,
    node_id: Uuid,
    namespace: &Namespace,
    options: &ContextNeighborRead<'_>,
) -> Result<Vec<(NeighborHit, &'static str)>, RuntimeError> {
    let symmetric = relations_all_symmetric(options.relations);
    let query = NeighborQuery {
        direction: if symmetric {
            Direction::Both
        } else {
            options.direction.clone()
        },
        relations: options.relations.map(|r| r.to_vec()),
        limit: Some(options.fanout),
        min_weight: None,
    };
    if !symmetric && *options.direction == Direction::Both {
        let hits = registry
            .directed_neighbors_for_kg_read(runtime, token, node_id, query, Some(namespace))
            .await?;
        return Ok(hits
            .into_iter()
            .map(|(h, dir)| {
                let tag = if h.relation.is_symmetric() {
                    "both"
                } else if dir == Direction::Out {
                    "outgoing"
                } else {
                    "incoming"
                };
                (h, tag)
            })
            .collect());
    }
    let hits = registry
        .neighbors_for_kg_read(
            runtime,
            token,
            node_id,
            KgNeighborRead {
                query,
                after: None,
                neighbor_kinds: None,
                enrich: true,
                namespace: Some(namespace.clone()),
            },
        )
        .await?;
    let tag = if symmetric {
        "both"
    } else if *options.direction == Direction::Out {
        "outgoing"
    } else {
        "incoming"
    };
    Ok(hits
        .into_iter()
        .map(|h| {
            let tag = if h.relation.is_symmetric() {
                "both"
            } else {
                tag
            };
            (h, tag)
        })
        .collect())
}

/// The per-window scan cap every neighbour read of `context` shares.
const SCAN_CAP: u32 = 10_000;
/// ADR-089 Amendment 4: the first window of an expansion reads four times the fanout.
const FIRST_WINDOW_MULTIPLIER: u32 = 4;
/// ADR-089 Amendment 4: the longest supersession walk, in steps.
const SUPERSESSION_STEP_BOUND: usize = 16;

/// Expand one node in every visible namespace: read a window, admit it through the
/// mailbox view, date and sort the admitted rows, and keep the first `fanout` of each
/// namespace (ADR-089 Amendment 4).
///
/// `listed` is the anchor's visited set before this expansion. A superseded note whose
/// replacement is already in it, or already kept from the same window, is skipped so
/// the cut takes the next row.
async fn fetch_mailbox_neighbors(
    reader: &ExpansionReader<'_>,
    node_id: Uuid,
    options: &ContextNeighborRead<'_>,
    permitted: &mut HashMap<Uuid, bool>,
    listed: &HashSet<Uuid>,
) -> Result<Expansion, RuntimeError> {
    let fanout = options.fanout as usize;
    let first_window = options
        .fanout
        .saturating_mul(FIRST_WINDOW_MULTIPLIER)
        .min(SCAN_CAP);
    let mut merged: Vec<KeptNeighbor> = Vec::new();
    let mut scan_incomplete = false;
    let mut recency_incomplete = false;
    for namespace in reader.token.visible_namespaces() {
        let mut windows = DoublingWindowIter::new(first_window, SCAN_CAP);
        while let Some(window) = windows.next() {
            let raw = missing_neighbor_anchor_as_empty(
                fetch_directed_neighbors(
                    reader.runtime,
                    reader.registry,
                    reader.token,
                    node_id,
                    namespace,
                    &ContextNeighborRead {
                        direction: options.direction,
                        relations: options.relations,
                        fanout: window,
                    },
                )
                .await,
            )?;
            let raw_count = raw.len();
            // Storage returns rows weight descending, so this is the weight of the
            // window's last row.
            let last_weight = raw.iter().map(|(hit, _)| hit.weight).min_by(f64::total_cmp);
            let mut admitted = Vec::with_capacity(raw_count);
            for hit in raw {
                let allowed = match permitted.get(&hit.0.node_id) {
                    Some(allowed) => *allowed,
                    None => {
                        let allowed = message_neighbor_permitted(
                            reader.runtime,
                            reader.registry,
                            reader.token,
                            reader.view,
                            &hit.0,
                        )
                        .await?;
                        permitted.insert(hit.0.node_id, allowed);
                        allowed
                    }
                };
                if allowed {
                    admitted.push(hit);
                }
            }
            let settled = admitted.len() >= fanout || raw_count < window as usize;
            if !settled && window < SCAN_CAP {
                windows.advance(window, 0, true);
                continue;
            }
            scan_incomplete |= !settled;
            let kept = cut_window(reader, admitted, fanout, listed).await?;
            // A full window whose last row carries the boundary weight may have left
            // newer rows of that weight unread.
            if raw_count >= window as usize {
                if let (Some(boundary), Some(last)) = (kept.last(), last_weight) {
                    recency_incomplete |= boundary.candidate.weight.total_cmp(&last).is_eq();
                }
            }
            merged.extend(kept);
            break;
        }
    }
    let direction_rank = |tag: &str| match tag {
        "outgoing" => 0,
        "incoming" => 1,
        _ => 2,
    };
    merged.sort_by_key(|kept| {
        let c = &kept.candidate;
        (c.id, c.edge_id, direction_rank(c.direction))
    });
    merged.dedup_by_key(|kept| {
        let c = &kept.candidate;
        (c.id, c.edge_id, direction_rank(c.direction))
    });
    merged.sort_by(|a, b| compare_context_neighbors(&a.candidate, &b.candidate));
    Ok(Expansion {
        kept: merged,
        scan_incomplete,
        recency_incomplete,
    })
}

/// Date the admitted rows of one window, sort them, and keep the first `fanout`. The
/// supersession walk runs only for a row that would be kept, and for each next row
/// taken in place of a collapsed replacement.
async fn cut_window(
    reader: &ExpansionReader<'_>,
    admitted: Vec<(NeighborHit, &'static str)>,
    fanout: usize,
    listed: &HashSet<Uuid>,
) -> Result<Vec<KeptNeighbor>, RuntimeError> {
    let mut ids: Vec<Uuid> = admitted.iter().map(|(hit, _)| hit.node_id).collect();
    ids.sort_unstable();
    ids.dedup();
    let dates = read_record_dates(reader, &ids).await?;
    // A record neither store returns is left out, as hydration leaves it out.
    let mut dated: Vec<NeighborCandidate> = admitted
        .into_iter()
        .filter_map(|(hit, direction)| {
            let &(created_at, is_note) = dates.get(&hit.node_id)?;
            Some(NeighborCandidate {
                id: hit.node_id,
                edge_id: hit.edge_id,
                relation: hit.relation,
                weight: hit.weight,
                direction,
                created_at,
                is_note,
            })
        })
        .collect();
    dated.sort_by(compare_context_neighbors);
    let mut kept: Vec<KeptNeighbor> = Vec::with_capacity(fanout.min(dated.len()));
    let mut shown_here: HashSet<Uuid> = HashSet::new();
    let mut replacements_here: HashSet<Uuid> = HashSet::new();
    for candidate in dated {
        if kept.len() >= fanout {
            break;
        }
        let current = if candidate.is_note {
            current_note(reader, candidate.id).await?
        } else {
            CurrentNote::itself(candidate.id)
        };
        if current.shown != candidate.id {
            if listed.contains(&current.shown) || shown_here.contains(&current.shown) {
                continue;
            }
            replacements_here.insert(current.shown);
        } else if replacements_here.contains(&candidate.id) {
            continue;
        }
        shown_here.insert(current.shown);
        kept.push(KeptNeighbor {
            candidate,
            shown: current.shown,
            superseded: current.superseded,
            supersession_incomplete: current.incomplete,
        });
    }
    Ok(kept)
}

/// One batched read of the stored `created_at` of a window's rows: entities through the
/// entity store, notes as `get` would read them. The flag is true for a note.
async fn read_record_dates(
    reader: &ExpansionReader<'_>,
    ids: &[Uuid],
) -> Result<HashMap<Uuid, (i64, bool)>, RuntimeError> {
    let mut dates = HashMap::with_capacity(ids.len());
    if ids.is_empty() {
        return Ok(dates);
    }
    let page = reader
        .runtime
        .entities(reader.token)?
        .query_entities(
            reader.token.namespace().as_str(),
            EntityFilter {
                ids: ids.to_vec(),
                namespaces: reader.visible.iter().cloned().collect(),
                ..EntityFilter::default()
            },
            PageRequest {
                offset: 0,
                limit: ids.len() as u32,
            },
        )
        .await
        .map_err(RuntimeError::Storage)?;
    for entity in page.items {
        dates.insert(entity.id, (entity.created_at, false));
    }
    let rest: Vec<Uuid> = ids
        .iter()
        .copied()
        .filter(|id| !dates.contains_key(id))
        .collect();
    for note in readable_notes(reader, &rest).await? {
        dates.insert(note.id, (note.created_at, true));
    }
    Ok(dates)
}

/// A note the caller could read with `get`: live, in a visible namespace, and admitted
/// by the mailbox view when it is a message.
fn note_readable(reader: &ExpansionReader<'_>, note: &khive_storage::note::Note) -> bool {
    note.deleted_at.is_none()
        && reader.visible.contains(&note.namespace)
        && reader.view.permits_message_note(reader.token, note)
}

/// The notes among `ids` the caller could read: the local batch first, then the pack
/// backends for ids the local store does not hold, as hydration reads them.
async fn readable_notes(
    reader: &ExpansionReader<'_>,
    ids: &[Uuid],
) -> Result<Vec<khive_storage::note::Note>, RuntimeError> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let local = reader
        .runtime
        .notes_async(reader.token)
        .await?
        .get_notes_batch(ids)
        .await
        .map_err(RuntimeError::Storage)?;
    let local_ids: HashSet<Uuid> = local.iter().map(|note| note.id).collect();
    let mut readable: Vec<khive_storage::note::Note> = local
        .into_iter()
        .filter(|note| note_readable(reader, note))
        .collect();
    for &id in ids.iter().filter(|id| !local_ids.contains(id)) {
        if let Some(Resolved::Note(note)) = reader
            .registry
            .resolve_kg_read_by_id(reader.runtime, reader.token, id, false)
            .await?
        {
            if note_readable(reader, &note) {
                readable.push(note);
            }
        }
    }
    Ok(readable)
}

/// Walk a note toward its current replacement (ADR-089 Amendment 4): follow live
/// `supersedes` edges into it from notes the caller could read, the newest
/// `created_at` first and then the lowest UUID, and stop where no readable note
/// supersedes it, at a cycle, or at the step bound.
async fn current_note(
    reader: &ExpansionReader<'_>,
    note: Uuid,
) -> Result<CurrentNote, RuntimeError> {
    let mut current = note;
    let mut superseded = Vec::new();
    let mut seen = HashSet::from([note]);
    for _ in 0..SUPERSESSION_STEP_BOUND {
        match newest_successor(reader, current).await? {
            Some(next) if seen.insert(next) => {
                superseded.push(current);
                current = next;
            }
            _ => {
                return Ok(CurrentNote {
                    shown: current,
                    superseded,
                    incomplete: false,
                });
            }
        }
    }
    Ok(CurrentNote {
        shown: current,
        superseded,
        incomplete: true,
    })
}

/// The newest note the caller could read that supersedes `note`, if any.
async fn newest_successor(
    reader: &ExpansionReader<'_>,
    note: Uuid,
) -> Result<Option<Uuid>, RuntimeError> {
    let direction = Direction::In;
    let relations = [EdgeRelation::Supersedes];
    let options = ContextNeighborRead {
        direction: &direction,
        relations: Some(&relations),
        fanout: SCAN_CAP,
    };
    let mut sources = Vec::new();
    for namespace in reader.token.visible_namespaces() {
        let hits = missing_neighbor_anchor_as_empty(
            fetch_directed_neighbors(
                reader.runtime,
                reader.registry,
                reader.token,
                note,
                namespace,
                &options,
            )
            .await,
        )?;
        sources.extend(
            hits.into_iter()
                .filter(|(hit, _)| hit.relation == EdgeRelation::Supersedes && hit.node_id != note)
                .map(|(hit, _)| hit.node_id),
        );
    }
    sources.sort_unstable();
    sources.dedup();
    Ok(readable_notes(reader, &sources)
        .await?
        .into_iter()
        .max_by(|a, b| {
            a.created_at
                .cmp(&b.created_at)
                .then_with(|| b.id.cmp(&a.id))
        })
        .map(|successor| successor.id))
}

fn missing_neighbor_anchor_as_empty<T>(
    result: Result<Vec<T>, RuntimeError>,
) -> Result<Vec<T>, RuntimeError> {
    match result {
        Err(RuntimeError::NotFound(_)) => Ok(Vec::new()),
        other => other,
    }
}

fn compact_len(v: &Value) -> Result<usize, RuntimeError> {
    let s =
        serde_json::to_string(v).map_err(|e| RuntimeError::Internal(format!("serialize: {e}")))?;
    Ok(s.chars().count())
}

/// The two projections of one discovery step share a single admission cost.
struct ContextPair {
    neighbor: Value,
    edge: Value,
    size: usize,
}

impl ContextPair {
    fn new(neighbor: Value, edge: Value) -> Result<Self, RuntimeError> {
        let size = compact_len(&neighbor)? + compact_len(&edge)?;
        Ok(Self {
            neighbor,
            edge,
            size,
        })
    }
}

struct AnchorBlock {
    entity_json: Value,
    entity_size: usize,
    pairs: Vec<ContextPair>,
}

// Only the library unit-test target has this private, namespace-scoped barrier.
// No state or public test API is compiled into production or integration targets.
#[cfg(test)]
mod hydration_pause {
    use super::*;
    use std::sync::{Mutex, OnceLock};
    use std::time::Duration;
    use tokio::sync::oneshot;

    struct Pause {
        id: Uuid,
        entered: oneshot::Sender<()>,
        resume: oneshot::Receiver<()>,
    }

    fn pauses() -> &'static Mutex<HashMap<String, Pause>> {
        static PAUSES: OnceLock<Mutex<HashMap<String, Pause>>> = OnceLock::new();
        PAUSES.get_or_init(|| Mutex::new(HashMap::new()))
    }

    pub(super) struct Arm {
        namespace: String,
        id: Uuid,
        entered: Option<oneshot::Receiver<()>>,
        resume: Option<oneshot::Sender<()>>,
    }

    impl Arm {
        pub(super) async fn reached(&mut self) {
            tokio::time::timeout(Duration::from_secs(10), self.entered.take().unwrap())
                .await
                .expect("context expansion watchdog")
                .expect("context must reach the hydration barrier");
        }

        pub(super) fn release(&mut self) {
            if let Some(resume) = self.resume.take() {
                let _ = resume.send(());
            }
        }
    }

    impl Drop for Arm {
        fn drop(&mut self) {
            self.release();
            let mut entries = pauses().lock().expect("hydration pause lock");
            if entries
                .get(&self.namespace)
                .is_some_and(|pause| pause.id == self.id)
            {
                entries.remove(&self.namespace);
            }
        }
    }

    pub(super) fn arm(namespace: &str) -> Arm {
        let id = Uuid::new_v4();
        let (entered, reached) = oneshot::channel();
        let (resume, released) = oneshot::channel();
        let mut entries = pauses().lock().expect("hydration pause lock");
        assert!(!entries.contains_key(namespace), "one pause per namespace");
        entries.insert(
            namespace.to_owned(),
            Pause {
                id,
                entered,
                resume: released,
            },
        );
        Arm {
            namespace: namespace.to_owned(),
            id,
            entered: Some(reached),
            resume: Some(resume),
        }
    }

    pub(super) async fn wait(namespace: &str) {
        let pause = {
            pauses()
                .lock()
                .expect("hydration pause lock")
                .remove(namespace)
        };
        if let Some(pause) = pause {
            let _ = pause.entered.send(());
            // Arm drop releases the read even if the mutation/assertion panics.
            let _ = tokio::time::timeout(Duration::from_secs(10), pause.resume)
                .await
                .expect("context hydration release watchdog");
        }
    }
}

impl KgPack {
    pub(crate) async fn handle_context(
        &self,
        token: &NamespaceToken,
        params: Value,
        registry: &VerbRegistry,
    ) -> Result<Value, RuntimeError> {
        let call_id = CONTEXT_CALL_ID.fetch_add(1, Ordering::Relaxed);
        let prof = context_profile_enabled(&self.runtime);
        let mailbox_view = self
            .runtime
            .authorize_mailbox_view(token, "context", None, &params)?;
        let p: ContextParams = deser(params)?;

        let has_query = p.query.as_deref().is_some_and(|s| !s.trim().is_empty());
        let has_ids = p.entity_ids.as_ref().is_some_and(|v| !v.is_empty());
        if !has_query && !has_ids {
            return Err(RuntimeError::InvalidInput(
                "context requires at least one of `query` or `entity_ids`".into(),
            ));
        }
        if has_query {
            if let Some(binding) = self.runtime.core_store_binding() {
                return Err(RuntimeError::ShapeUnserved {
                    backend: binding.backend().to_owned(),
                    verb: "context".to_owned(),
                    shape: "query".to_owned(),
                    needs: "text search".to_owned(),
                });
            }
        }

        let hops = p.hops.unwrap_or(DEFAULT_HOPS).clamp(MIN_HOPS, MAX_HOPS);
        let budget_effective = p
            .budget
            .unwrap_or(DEFAULT_BUDGET)
            .clamp(MIN_BUDGET, MAX_BUDGET);
        let budget = budget_effective as usize;
        let requested_limit = p.limit;
        let limit = requested_limit
            .unwrap_or(DEFAULT_LIMIT)
            .clamp(MIN_LIMIT, MAX_LIMIT);
        let fanout = p
            .fanout
            .unwrap_or(DEFAULT_FANOUT)
            .clamp(MIN_FANOUT, MAX_FANOUT);
        // Every clamped number reports back under its own name, and only when
        // the caller supplied it: a default is not a clamp.
        let clamp_reports: [(&str, Option<i64>, i64); 4] = [
            ("hops", p.hops, hops),
            ("budget", p.budget, budget_effective),
            ("limit", requested_limit.map(i64::from), i64::from(limit)),
            ("fanout", p.fanout.map(i64::from), i64::from(fanout)),
        ];
        let direction = parse_direction(p.direction.as_deref())?;
        let relations: Option<Vec<EdgeRelation>> = p
            .relations
            .as_ref()
            .map(|v| {
                v.iter()
                    .map(|s| parse_relation(s))
                    .collect::<Result<Vec<_>, _>>()
            })
            .transpose()?;

        // ---- Stage 1: anchor resolution ----
        let t0 = if prof { Some(Instant::now()) } else { None };
        let mut anchor_ids: Vec<Uuid> = Vec::new();
        let mut seen: HashSet<Uuid> = HashSet::new();
        let mut explicit_ids: Vec<Uuid> = Vec::new();
        if let Some(ids) = &p.entity_ids {
            for s in ids {
                let uuid =
                    resolve_mailbox_graph_id(&self.runtime, registry, token, &mailbox_view, s)
                        .await?;
                explicit_ids.push(uuid);
                if seen.insert(uuid) {
                    anchor_ids.push(uuid);
                }
            }
        }
        // ADR-089 §1 explicit-anchor contract; fail loudly on bad ids instead of
        // silently vanishing them in Stage 4. See docs/api/context-verb.md.
        if !explicit_ids.is_empty() {
            let mut dedup_explicit = explicit_ids.clone();
            dedup_explicit.sort_unstable();
            dedup_explicit.dedup();
            let page = self
                .runtime
                .entities(token)?
                .query_entities(
                    token.namespace().as_str(),
                    EntityFilter {
                        ids: dedup_explicit.clone(),
                        namespaces: token
                            .visible_namespace_strs()
                            .iter()
                            .map(|s| s.to_string())
                            .collect(),
                        ..EntityFilter::default()
                    },
                    PageRequest {
                        offset: 0,
                        limit: dedup_explicit.len() as u32,
                    },
                )
                .await
                .map_err(RuntimeError::Storage)?;
            let found: HashSet<Uuid> = page.items.iter().map(|e| e.id).collect();
            let missing: Vec<String> = dedup_explicit
                .iter()
                .filter(|id| !found.contains(id))
                .map(|id| id.to_string())
                .collect();
            if !missing.is_empty() {
                return Err(RuntimeError::NotFound(format!(
                    "entity_ids must name existing, visible entities; not found or not an \
                     entity: {}",
                    missing.join(", ")
                )));
            }
        }
        if let Some(t) = t0 {
            plog(call_id, "anchor_ids", t.elapsed().as_micros());
        }

        let t1 = if prof { Some(Instant::now()) } else { None };
        if has_query {
            let q = p.query.as_deref().unwrap();
            // Overfetch so entity_ids-overlap doesn't under-fill (ADR-089 §1); see
            // docs/api/context-verb.md.
            const QUERY_FILL_WINDOW_MULTIPLIER: u32 = 4;
            let fetch_n = limit
                .saturating_add(explicit_ids.len() as u32)
                .saturating_mul(QUERY_FILL_WINDOW_MULTIPLIER)
                .max(limit);
            let hits = self
                .runtime
                .hybrid_search(token, q, None, fetch_n, None, None, &[], None)
                .await?;
            let mut added = 0u32;
            for h in hits {
                if added >= limit {
                    break;
                }
                if seen.insert(h.entity_id) {
                    anchor_ids.push(h.entity_id);
                    added += 1;
                }
            }
        }
        if let Some(t) = t1 {
            plog(call_id, "anchor_search", t.elapsed().as_micros());
        }

        // ---- Stage 2: expansion ----
        let t2 = if prof { Some(Instant::now()) } else { None };
        let visible: HashSet<String> = token
            .visible_namespace_strs()
            .iter()
            .map(|s| s.to_string())
            .collect();
        let reader = ExpansionReader {
            runtime: &self.runtime,
            registry,
            token,
            view: &mailbox_view,
            visible: &visible,
        };
        let anchor_id_set: HashSet<Uuid> = anchor_ids.iter().copied().collect();
        let mut seen_anchor_edge_ids = HashSet::new();
        let mut anchor_edge_records = Vec::new();
        let mut per_anchor_neighbors: Vec<Vec<NeighborRecord>> =
            Vec::with_capacity(anchor_ids.len());
        let mut permitted = HashMap::new();
        let mut scan_incomplete = false;
        // Expanded nodes whose window may have cut a group of equal weights, once each
        // and in expansion order (ADR-089 Amendment 4).
        let mut recency_incomplete: Vec<Uuid> = Vec::new();
        let mut recency_flagged: HashSet<Uuid> = HashSet::new();
        let neighbor_options = ContextNeighborRead {
            direction: &direction,
            relations: relations.as_deref(),
            fanout,
        };

        for &anchor in &anchor_ids {
            // Each anchor owns its visited set (ADR-089 Amendment: one visited set per
            // anchor), so a node several anchors reach is listed under each of them.
            // The anchors seed it so an anchor shown at the top level never also
            // appears inside an anchor's neighbor list.
            let mut visited: HashSet<Uuid> = anchor_id_set.clone();
            let mut recs: Vec<NeighborRecord> = Vec::new();
            let mut hop1_parents: Vec<Uuid> = Vec::new();

            // hops=0 means anchors only — skip expansion entirely.
            if hops >= 1 {
                let expansion = fetch_mailbox_neighbors(
                    &reader,
                    anchor,
                    &neighbor_options,
                    &mut permitted,
                    &visited,
                )
                .await?;
                scan_incomplete |= expansion.scan_incomplete;
                if expansion.recency_incomplete && recency_flagged.insert(anchor) {
                    recency_incomplete.push(anchor);
                }

                for kept in expansion.kept {
                    let hit = &kept.candidate;
                    if anchor_id_set.contains(&hit.id) {
                        if seen_anchor_edge_ids.insert(hit.edge_id) {
                            let (source_id, target_id) =
                                context_edge_endpoints(anchor, hit.id, hit.direction);
                            anchor_edge_records.push(AnchorEdgeRecord {
                                edge_id: hit.edge_id,
                                source_id,
                                target_id,
                                relation: hit.relation,
                                weight: hit.weight,
                            });
                        }
                        continue;
                    }
                    // Visited ownership applies to the record shown, and hop 2 expands
                    // from it (ADR-089 Amendment 4).
                    if !visited.insert(kept.shown) {
                        continue;
                    }
                    hop1_parents.push(kept.shown);
                    recs.push(NeighborRecord::from_kept(kept, 1, None));
                }
            }

            if hops == 2 {
                let mut hop2_pool: Vec<(Uuid, KeptNeighbor)> = Vec::new();
                for parent in &hop1_parents {
                    let expansion = fetch_mailbox_neighbors(
                        &reader,
                        *parent,
                        &neighbor_options,
                        &mut permitted,
                        &visited,
                    )
                    .await?;
                    scan_incomplete |= expansion.scan_incomplete;
                    if expansion.recency_incomplete && recency_flagged.insert(*parent) {
                        recency_incomplete.push(*parent);
                    }
                    hop2_pool.extend(expansion.kept.into_iter().map(|kept| (*parent, kept)));
                }
                // Deterministic hop-1 stratum ordering; see docs/api/context-verb.md.
                hop2_pool.sort_by(|a, b| {
                    compare_hop2_neighbors(a.0, &a.1.candidate, b.0, &b.1.candidate)
                });
                for (parent, kept) in hop2_pool {
                    if !visited.insert(kept.shown) {
                        continue;
                    }
                    recs.push(NeighborRecord::from_kept(kept, 2, Some(parent)));
                }
            }

            per_anchor_neighbors.push(recs);
        }
        if let Some(t) = t2 {
            plog(call_id, "expand", t.elapsed().as_micros());
        }

        #[cfg(test)]
        hydration_pause::wait(token.namespace().as_str()).await;

        // ---- Stage 3: batch entity metadata fetch (anchors + all neighbors) ----
        let t3 = if prof { Some(Instant::now()) } else { None };
        let mut all_ids: Vec<Uuid> = anchor_ids.clone();
        for recs in &per_anchor_neighbors {
            for r in recs {
                all_ids.push(r.id);
                all_ids.push(r.stored_id);
            }
        }
        all_ids.sort_unstable();
        all_ids.dedup();

        let entity_meta: HashMap<Uuid, Entity> = if all_ids.is_empty() {
            HashMap::new()
        } else {
            let page = self
                .runtime
                .entities(token)?
                .query_entities(
                    token.namespace().as_str(),
                    EntityFilter {
                        ids: all_ids.clone(),
                        namespaces: token
                            .visible_namespace_strs()
                            .iter()
                            .map(|s| s.to_string())
                            .collect(),
                        ..EntityFilter::default()
                    },
                    PageRequest {
                        offset: 0,
                        limit: all_ids.len() as u32,
                    },
                )
                .await
                .map_err(RuntimeError::Storage)?;
            page.items.into_iter().map(|e| (e.id, e)).collect()
        };

        // The neighbour walk returns edge endpoints of every record kind, and
        // the query above answers for entities alone. Without this second
        // fetch a note neighbour missed the stage 4 lookup and was skipped
        // before `assemble_within_budget` ever saw it, so the response could
        // report an empty neighbour list beside `dropped.neighbors == 0` and
        // both halves were true. Preserve the local batch read, then resolve
        // only missing handles across pack backends.
        let unresolved: Vec<Uuid> = all_ids
            .iter()
            .copied()
            .filter(|id| !entity_meta.contains_key(id))
            .collect();
        let local_notes = self
            .runtime
            .notes_async(token)
            .await?
            .get_notes_batch(&unresolved)
            .await
            .map_err(RuntimeError::Storage)?;
        let local_ids: HashSet<Uuid> = local_notes.iter().map(|note| note.id).collect();
        let mut note_meta: HashMap<Uuid, khive_storage::note::Note> = local_notes
            .into_iter()
            .filter(|note| {
                visible.contains(&note.namespace) && mailbox_view.permits_message_note(token, note)
            })
            .map(|note| (note.id, note))
            .collect();
        for id in unresolved.into_iter().filter(|id| !local_ids.contains(id)) {
            if let Some(Resolved::Note(note)) = registry
                .resolve_kg_read_by_id(&self.runtime, token, id, false)
                .await?
            {
                if visible.contains(&note.namespace)
                    && mailbox_view.permits_message_note(token, &note)
                {
                    note_meta.insert(id, note);
                }
            }
        }
        let meta_for = |id: &Uuid| -> Option<NeighborMeta> {
            if let Some(e) = entity_meta.get(id) {
                return Some(NeighborMeta {
                    substrate: "entity",
                    kind: e.kind.clone(),
                    name: Some(e.name.clone()),
                    description: e.description.clone(),
                });
            }
            note_meta.get(id).map(|n| NeighborMeta {
                substrate: "note",
                kind: n.kind.clone(),
                name: n.name.clone(),
                description: note_snippet(&n.content),
            })
        };
        if let Some(t) = t3 {
            plog(call_id, "record_fetch", t.elapsed().as_micros());
        }

        // ---- Stage 4: assembly with budget enforcement ----
        let t4 = if prof { Some(Instant::now()) } else { None };
        // An anchor that resolves to nothing here is the residual delete race
        // (see docs/api/context-verb.md). Anchors stay entity-only by the
        // verb's own contract, which refuses a note id up front with a named
        // error; it is the NEIGHBOURS that are substrate-free, and this
        // `continue` used to drop every one of them that was not an entity.
        let mut blocks: Vec<AnchorBlock> = Vec::with_capacity(anchor_ids.len());
        for (i, anchor) in anchor_ids.iter().enumerate() {
            let Some(e) = entity_meta.get(anchor) else {
                continue;
            };
            let entity_json = json!({
                "id": e.id.to_string(),
                "name": e.name,
                "kind": e.kind,
                "description": e.description,
                "properties": e.properties,
            });
            let entity_size = compact_len(&entity_json)?;

            let mut pairs = Vec::with_capacity(per_anchor_neighbors[i].len());
            for rec in &per_anchor_neighbors[i] {
                let Some(ne) = meta_for(&rec.id) else {
                    continue;
                };
                // A replacement keeps the stored edge, which names the superseded note.
                let substituted = rec.stored_id != rec.id;
                let stored_name = if substituted {
                    let Some(stored) = meta_for(&rec.stored_id) else {
                        continue;
                    };
                    stored.name
                } else {
                    ne.name.clone()
                };
                let parent_id = rec.via.unwrap_or(*anchor);
                let Some(parent) = meta_for(&parent_id) else {
                    // Separate scoped reads can lose a parent after discovery.
                    // Skip both projections before budgeting; retain visited ownership.
                    continue;
                };
                let mut nj = json!({
                    "id": rec.id.to_string(),
                    "name": ne.name,
                    "kind": ne.kind,
                    "substrate": ne.substrate,
                    "relation": rec.relation.as_str(),
                    "direction": rec.direction,
                    "weight": rec.weight,
                    "hop": rec.hop,
                    "via": rec.via.map(|v| v.to_string()),
                    "description": ne.description,
                });
                if substituted {
                    nj["via_supersedes"] = json!(rec.stored_id.to_string());
                    nj["superseded"] = json!(rec
                        .superseded
                        .iter()
                        .map(Uuid::to_string)
                        .collect::<Vec<_>>());
                    if rec.supersession_incomplete {
                        nj["supersession_incomplete"] = json!(true);
                    }
                }
                let (source_id, target_id) =
                    context_edge_endpoints(parent_id, rec.stored_id, rec.direction);
                let source_name = if source_id == parent_id {
                    parent.name.as_deref()
                } else {
                    stored_name.as_deref()
                };
                let target_name = if target_id == parent_id {
                    parent.name.as_deref()
                } else {
                    stored_name.as_deref()
                };
                let edge = json!({
                    "source_id": source_id.to_string(),
                    "source_name": source_name,
                    "target_id": target_id.to_string(),
                    "target_name": target_name,
                    "relation": rec.relation.as_str(),
                    "weight": rec.weight,
                    "direction": rec.direction,
                    "hop": rec.hop,
                    "via": rec.via.map(|v| v.to_string()),
                });
                pairs.push(ContextPair::new(nj, edge)?);
            }
            blocks.push(AnchorBlock {
                entity_json,
                entity_size,
                pairs,
            });
        }

        let (out_anchors, out_edges, mut truncated, dropped_anchors, dropped_neighbors, mut used) =
            assemble_within_budget(&blocks, budget);

        anchor_edge_records.sort_by_key(|edge| edge.edge_id);
        let candidates: Vec<Value> = anchor_edge_records
            .into_iter()
            .filter_map(|edge| {
                let source = entity_meta.get(&edge.source_id)?;
                let target = entity_meta.get(&edge.target_id)?;
                Some(json!({
                    "source_id": edge.source_id.to_string(),
                    "source_name": source.name,
                    "target_id": edge.target_id.to_string(),
                    "target_name": target.name,
                    "relation": edge.relation.as_str(),
                    "weight": edge.weight,
                }))
            })
            .collect();
        let admitted_anchors: HashSet<&str> = out_anchors
            .iter()
            .filter_map(|anchor| anchor["entity"]["id"].as_str())
            .collect();
        let mut anchor_edges = Vec::with_capacity(candidates.len());
        let mut dropped_anchor_edges = 0usize;
        for edge in candidates {
            let endpoints_admitted = ["source_id", "target_id"].iter().all(|field| {
                edge[*field]
                    .as_str()
                    .is_some_and(|id| admitted_anchors.contains(id))
            });
            let size = compact_len(&edge)?;
            if !endpoints_admitted || size > budget - used {
                dropped_anchor_edges += 1;
                truncated = true;
                continue;
            }
            used += size;
            anchor_edges.push(edge);
        }

        if let Some(t) = t4 {
            plog(call_id, "assembly", t.elapsed().as_micros());
        }

        let mut response = json!({
            "anchors": out_anchors,
            "edges": out_edges,
            "anchor_edges": anchor_edges,
            "truncated": truncated,
            // `stage` is additive: every drop this handler produces originates in the
            // Stage-4 budget walk — `fanout`/`hops` bound the neighbor candidate pool
            // upstream, before assembly, so they never show up as a "drop" here today.
            "dropped": {
                "anchors": dropped_anchors,
                "neighbors": dropped_neighbors,
                "edges": dropped_neighbors,
                "anchor_edges": dropped_anchor_edges,
                "stage": "budget",
            },
        });
        let fields = response
            .as_object_mut()
            .expect("context response is an object");
        if scan_incomplete {
            fields.insert("scan_incomplete".into(), json!(true));
        }
        if !recency_incomplete.is_empty() {
            fields.insert(
                "recency_incomplete".into(),
                json!(recency_incomplete
                    .iter()
                    .map(Uuid::to_string)
                    .collect::<Vec<_>>()),
            );
        }
        for (name, requested, effective) in clamp_reports {
            let Some(requested) = requested else {
                continue;
            };
            fields.insert(format!("requested_{name}"), json!(requested));
            fields.insert(format!("effective_{name}"), json!(effective));
            fields.insert(format!("{name}_clamped"), json!(requested != effective));
        }
        Ok(response)
    }
}

/// Two-pass deterministic budget walk over anchors + neighbors. See
/// `docs/api/context-verb.md`.
///
/// Pass 1 reserves budget for every anchor's own entity record, in rank
/// order, ignoring neighbors entirely. Pass 2 then fills neighbors for the
/// anchors that made it through pass 1, again in rank order, spending
/// whatever budget remains.
///
/// A single-pass walk (entity+neighbors per anchor before moving to the
/// next) lets one anchor's neighbor fan-out (driven by `fanout`/`hops`,
/// unrelated to how relevant that anchor is) exhaust the entire budget and
/// starve every anchor ranked after it — including anchors that are more
/// relevant to the query and would otherwise have made it into the result.
/// Reserving entity space first guarantees every anchor that fits gets
/// *some* representation before any anchor's neighbor list is allowed to
/// consume shared budget.
fn assemble_within_budget(
    blocks: &[AnchorBlock],
    budget: usize,
) -> (Vec<Value>, Vec<Value>, bool, usize, usize, usize) {
    let mut running = 0usize;
    let mut truncated = false;
    let mut included: Vec<bool> = vec![false; blocks.len()];

    for (i, block) in blocks.iter().enumerate() {
        if running + block.entity_size > budget {
            truncated = true;
            break;
        }
        running += block.entity_size;
        included[i] = true;
    }

    let mut out_anchors: Vec<Value> = Vec::with_capacity(blocks.len());
    let mut out_edges: Vec<Value> = Vec::new();
    let mut committed_neighbors: Vec<usize> = vec![0; blocks.len()];
    for (i, block) in blocks.iter().enumerate() {
        if !included[i] {
            continue;
        }
        let mut neighbor_out: Vec<Value> = Vec::new();
        for pair in &block.pairs {
            if running + pair.size > budget {
                truncated = true;
                break;
            }
            running += pair.size;
            neighbor_out.push(pair.neighbor.clone());
            out_edges.push(pair.edge.clone());
            committed_neighbors[i] += 1;
        }
        out_anchors.push(json!({
            "entity": block.entity_json.clone(),
            "neighbors": neighbor_out,
        }));
    }

    let committed_anchor_entities = out_anchors.len();
    let dropped_anchors = blocks.len() - committed_anchor_entities;
    let dropped_neighbors: usize = blocks
        .iter()
        .enumerate()
        .map(|(i, b)| b.pairs.len() - committed_neighbors[i])
        .sum();

    (
        out_anchors,
        out_edges,
        truncated,
        dropped_anchors,
        dropped_neighbors,
        running,
    )
}

/// Edge weight descending, then `created_at` descending, then node and edge UUID
/// ascending (ADR-089 Amendment 4).
fn compare_context_neighbors(a: &NeighborCandidate, b: &NeighborCandidate) -> std::cmp::Ordering {
    khive_score::cmp_desc_then_id_f64(
        a.weight,
        &(Reverse(a.created_at), a.id, a.edge_id),
        b.weight,
        &(Reverse(b.created_at), b.id, b.edge_id),
    )
}

/// The hop-2 pool's order: the same key, with a full tie broken by parent UUID.
fn compare_hop2_neighbors(
    a_parent: Uuid,
    a: &NeighborCandidate,
    b_parent: Uuid,
    b: &NeighborCandidate,
) -> std::cmp::Ordering {
    khive_score::cmp_desc_then_id_f64(
        a.weight,
        &(Reverse(a.created_at), a.id, a_parent),
        b.weight,
        &(Reverse(b.created_at), b.id, b_parent),
    )
}

#[cfg(test)]
#[path = "context_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "context_ordering_tests.rs"]
mod ordering_tests;
