//! `neighbors`, `traverse`, and `query` verb handlers.

use std::collections::HashMap;

use serde::Serialize;
use serde_json::Value;
use uuid::Uuid;

use khive_runtime::{
    KgNeighborRead, NamespaceToken, NeighborContinuation, NeighborCursorQuery, NeighborCursorScope,
    Resolved, RuntimeError, VerbRegistry,
};
use khive_storage::types::{
    LimitReport, NeighborCursor, NeighborHit, NeighborQuery, TraversalExecutionBudget,
    TraversalOptions, TraversalRequest, DEFAULT_TRAVERSAL_LIMIT, MAX_TRAVERSAL_DEPTH,
    MAX_TRAVERSAL_LIMIT, MAX_TRAVERSAL_ROOTS,
};

use super::common::{
    deser, parse_direction, parse_relation, render_query_result, resolve_alias_async,
    resolve_uuid_async, to_json, DoublingWindowIter, NeighborProjection, NeighborsParams,
    QueryParams, TraverseParams, HARD_CAP,
};
use super::message_scope::{
    message_endpoint_permitted, message_neighbor_permitted, resolve_mailbox_graph_id,
};
use crate::KgPack;

const NEIGHBOR_LIMIT_CAP: u32 = 1000;

/// Whether an anchor reads as an id (a UUID or an 8+ hex-digit prefix) rather
/// than a name.
fn id_shaped(reference: &str) -> bool {
    Uuid::parse_str(reference).is_ok()
        || (reference.len() >= 8 && reference.chars().all(|ch| ch.is_ascii_hexdigit()))
}
const MESSAGE_NEIGHBOR_SCAN_CAP: u32 = 10_000;

/// What the full projection adds about one neighbor beyond the record fields.
#[derive(Clone, Default)]
struct NeighborBody {
    properties: Option<Value>,
    description: Option<String>,
    content: Option<String>,
}

#[derive(Serialize)]
struct NeighborHitResponse {
    origin_id: Uuid,
    /// Stored endpoints of the edge behind this hit. `None` (serialized as
    /// `null`) means the edge could not be read back, not that the edge runs
    /// between nil nodes: the whole point of these fields is to convey stored
    /// direction, so an unknown direction must be distinguishable from a
    /// known one rather than being reported as a pair of nil UUIDs.
    source_id: Option<Uuid>,
    target_id: Option<Uuid>,
    #[serde(flatten)]
    hit: NeighborHit,
}

impl KgPack {
    pub(crate) async fn handle_neighbors(
        &self,
        token: &NamespaceToken,
        params: Value,
        registry: &VerbRegistry,
    ) -> Result<Value, RuntimeError> {
        let mailbox_view =
            self.runtime
                .authorize_mailbox_view(token, "neighbors", None, &params)?;
        let p: NeighborsParams = deser(params)?;
        let node_id =
            match resolve_mailbox_graph_id(&self.runtime, registry, token, &mailbox_view, &p.id)
                .await
            {
                // A name no entity carries may be an alias one entity holds.
                Err(RuntimeError::NotFound(message)) if !id_shaped(&p.id) => {
                    resolve_alias_async(&p.id, &self.runtime, token)
                        .await?
                        .ok_or(RuntimeError::NotFound(message))?
                }
                resolved => resolved?,
            };
        let direction = parse_direction(p.direction.as_deref())?;
        let relations = p
            .relations
            .map(|v| {
                v.iter()
                    .map(|s| parse_relation(s))
                    .collect::<Result<Vec<_>, _>>()
            })
            .transpose()?;
        if p.after.is_some() && p.limit.is_none() {
            return Err(RuntimeError::InvalidInput(
                "neighbors requires an explicit limit when `after` is supplied".into(),
            ));
        }
        let neighbor_kinds = p.neighbor_kinds.map(|kinds| {
            let mut kinds: Vec<String> = kinds
                .into_iter()
                .map(|kind| kind.trim().to_ascii_lowercase())
                .filter(|kind| !kind.is_empty())
                .collect();
            kinds.sort_unstable();
            kinds.dedup();
            kinds
        });
        let projection = p.projection.unwrap_or(NeighborProjection::Record);
        let requested_limit = p.limit;
        let effective_limit = requested_limit.map(|limit| limit.min(NEIGHBOR_LIMIT_CAP));
        let page_mode = requested_limit.is_some()
            || p.after.is_some()
            || neighbor_kinds
                .as_ref()
                .is_some_and(|kinds| !kinds.is_empty())
            || !matches!(projection, NeighborProjection::Record);
        let enrich = !matches!(projection, NeighborProjection::Edge);
        let hidden_relations: Option<Vec<String>> = relations
            .as_ref()
            .filter(|scope| !scope.is_empty())
            .map(|scope| scope.iter().map(|relation| relation.to_string()).collect());
        let count_hidden_incoming = matches!(
            &direction,
            khive_storage::Direction::In | khive_storage::Direction::Both
        );
        let mut query = NeighborQuery {
            direction,
            relations,
            limit: effective_limit.map(|limit| limit.saturating_add(1)),
            min_weight: p.min_weight,
        };
        let binding_query = NeighborQuery {
            limit: effective_limit,
            ..query.clone()
        };
        let cursor_scope = NeighborCursorScope::new(
            &self.runtime,
            token,
            node_id,
            NeighborCursorQuery {
                query: &binding_query,
                neighbor_kinds: neighbor_kinds.as_deref(),
                projection: match projection {
                    NeighborProjection::Record => "record",
                    NeighborProjection::Edge => "edge",
                    NeighborProjection::Summary => "summary",
                    NeighborProjection::Full => "full",
                },
                include_entity_type: p.include_entity_type.unwrap_or(false),
            },
            &mailbox_view,
        )?;
        // Visible JSON cursors retain their existing path. An encrypted token
        // that cannot be opened never falls back to a plaintext interpretation.
        let (after, continuation) = match p.after.as_deref() {
            None | Some("") => (None, None),
            Some(raw) if raw.trim_start().starts_with('{') => {
                (Self::parse_neighbor_cursor(raw)?, None)
            }
            Some(raw) => (None, Some(cursor_scope.open(raw)?)),
        };
        let origin = match self.runtime.resolve_by_id(token, node_id).await? {
            Some(origin) => Some(origin),
            None => {
                registry
                    .resolve_kg_read_by_id(&self.runtime, token, node_id, false)
                    .await?
            }
        };
        let memory_anchor = matches!(
            &origin,
            Some(Resolved::Note(note)) if note.kind == "memory"
        );
        let anchor_permitted = match &origin {
            Some(Resolved::Note(note)) => mailbox_view.permits_message_note(token, note),
            Some(_) => true,
            None => {
                message_endpoint_permitted(&self.runtime, registry, token, &mailbox_view, node_id)
                    .await?
            }
        };
        let mut permitted = HashMap::from([(node_id, anchor_permitted)]);
        if !page_mode {
            query.limit = None;
        }
        let admitted_target = query.limit;
        let (mut hits, scan_after) = if !anchor_permitted {
            (Vec::new(), None)
        } else {
            let namespaces = if admitted_target.is_some() {
                token
                    .visible_namespaces()
                    .iter()
                    .cloned()
                    .map(Some)
                    .collect()
            } else {
                vec![None]
            };
            let mut scans = Vec::new();
            let mut scan_incomplete = false;
            for namespace in namespaces {
                let mut windows = admitted_target
                    .map(|first| DoublingWindowIter::new(first, MESSAGE_NEIGHBOR_SCAN_CAP));
                loop {
                    query.limit = windows.as_mut().and_then(|iter| iter.next());
                    let options = KgNeighborRead {
                        query: query.clone(),
                        after,
                        neighbor_kinds: neighbor_kinds.clone(),
                        enrich,
                        namespace: namespace.clone(),
                    };
                    let scan = match (origin.is_some(), continuation.as_ref()) {
                        (true, Some(cursor)) => {
                            registry
                                .neighbors_for_resolved_kg_read_continuation(
                                    &self.runtime,
                                    token,
                                    node_id,
                                    options,
                                    &cursor_scope,
                                    cursor,
                                )
                                .await?
                        }
                        (false, Some(cursor)) => {
                            registry
                                .neighbors_for_kg_read_continuation(
                                    &self.runtime,
                                    token,
                                    node_id,
                                    options,
                                    &cursor_scope,
                                    cursor,
                                )
                                .await?
                        }
                        (true, None) => {
                            registry
                                .neighbor_scan_for_resolved_kg_read(
                                    &self.runtime,
                                    token,
                                    node_id,
                                    options,
                                )
                                .await?
                        }
                        (false, None) => {
                            registry
                                .neighbor_scan_for_kg_read(&self.runtime, token, node_id, options)
                                .await?
                        }
                    };
                    // Inspect immutable, destination-screened rows to decide
                    // whether this namespace needs a larger physical window.
                    let window = scan.window();
                    let raw_count = window.scanned;
                    let mut visible_count = 0;
                    for hit in &window.hits {
                        let allowed = match permitted.get(&hit.node_id) {
                            Some(allowed) => *allowed,
                            None => {
                                let allowed = if window
                                    .entity_kinds
                                    .get(&hit.node_id)
                                    .is_some_and(|kind| kind != "message")
                                {
                                    true
                                } else {
                                    message_neighbor_permitted(
                                        &self.runtime,
                                        registry,
                                        token,
                                        &mailbox_view,
                                        hit,
                                    )
                                    .await?
                                };
                                permitted.insert(hit.node_id, allowed);
                                allowed
                            }
                        };
                        visible_count += usize::from(allowed);
                    }
                    let Some(window) = query.limit else {
                        scans.push(scan.retain_hits(
                            |hit| permitted.get(&hit.node_id).copied().unwrap_or(false),
                            admitted_target.map(|target| target as usize),
                        ));
                        break;
                    };
                    if visible_count >= admitted_target.unwrap_or(window) as usize
                        || raw_count < window as usize
                    {
                        scans.push(scan.retain_hits(
                            |hit| permitted.get(&hit.node_id).copied().unwrap_or(false),
                            admitted_target.map(|target| target as usize),
                        ));
                        break;
                    }
                    if window >= MESSAGE_NEIGHBOR_SCAN_CAP {
                        scans.push(scan.retain_hits(
                            |hit| permitted.get(&hit.node_id).copied().unwrap_or(false),
                            admitted_target.map(|target| target as usize),
                        ));
                        scan_incomplete = true;
                        break;
                    }
                    if let Some(windows) = windows.as_mut() {
                        windows.advance(window, 0, true);
                    }
                }
            }
            // A capped namespace can have unseen rows before another
            // namespace's watermark. Emit only the common examined prefix;
            // retain later visible rows for the next request instead of skipping
            // them when advancing past an empty or short screened page.
            let mut boundary: Option<NeighborContinuation> = None;
            if scan_incomplete {
                for scan in &scans {
                    if let Some(candidate) = cursor_scope.scan_boundary(scan)? {
                        let earlier = match &boundary {
                            Some(current) => candidate.precedes(current)?,
                            None => true,
                        };
                        if earlier {
                            boundary = Some(candidate);
                        }
                    }
                }
                if boundary.is_none() {
                    return Err(RuntimeError::Internal(
                        "incomplete neighbor scan has no continuation boundary".into(),
                    ));
                }
            }
            let mut merged = Vec::new();
            for scan in scans {
                let window = match &boundary {
                    Some(boundary) => scan.into_prefix(&cursor_scope, boundary)?,
                    None => scan.into_window(),
                };
                merged.extend(
                    window
                        .hits
                        .into_iter()
                        .filter(|hit| permitted.get(&hit.node_id).copied().unwrap_or(false)),
                );
            }
            merged.sort_by_key(|hit| (hit.node_id, hit.edge_id));
            merged.dedup_by_key(|hit| (hit.node_id, hit.edge_id));
            merged.sort_by(compare_neighbor_hits);
            (merged, boundary)
        };
        // entity_type is a cheap String field already fetched in the same
        // entity batch, so the clear happens handler-side rather than
        // threading a flag down to the runtime layer.
        if !p.include_entity_type.unwrap_or(false) {
            for hit in &mut hits {
                hit.entity_type = None;
            }
        }
        // #1670: the SQL neighbor query aliases one edge endpoint to `node_id`
        // and discards the other. Record and Edge projections recover stored
        // source/target with one edge read per returned hit; Summary does not
        // return endpoints and needs no edge read. An edge deleted between the
        // adjacency and endpoint reads yields `null` rather than nil UUIDs.
        let has_more = effective_limit.is_some_and(|limit| hits.len() > limit as usize);
        if let Some(limit) = effective_limit {
            hits.truncate(limit as usize);
        }
        let next_after = if has_more {
            hits.last()
                .map(|hit| {
                    serde_json::to_string(&NeighborCursor {
                        weight: hit.weight,
                        node_id: hit.node_id,
                        edge_id: hit.edge_id,
                    })
                })
                .transpose()
                .map_err(|error| {
                    RuntimeError::Internal(format!("serialize neighbor cursor: {error}"))
                })?
        } else {
            scan_after
                .as_ref()
                .map(|cursor| cursor_scope.seal(cursor))
                .transpose()?
        };
        let edges: Vec<Option<(Uuid, Uuid, Option<Value>)>> = match projection {
            NeighborProjection::Summary => vec![None; hits.len()],
            _ => {
                let ids: Vec<_> = hits.iter().map(|hit| hit.edge_id).collect();
                self.runtime
                    .get_edges_by_id(token, &ids)
                    .await?
                    .into_iter()
                    .map(|edge| edge.map(|edge| (edge.source_id, edge.target_id, edge.metadata)))
                    .collect()
            }
        };
        let bodies = if matches!(projection, NeighborProjection::Full) {
            self.neighbor_bodies(token, hits.iter().map(|hit| hit.node_id).collect())
                .await?
        } else {
            HashMap::new()
        };
        let mut responses = Vec::with_capacity(hits.len());
        for (hit, edge) in hits.into_iter().zip(edges) {
            let (endpoints, metadata) = match edge {
                Some((source, target, metadata)) => (Some((source, target)), metadata),
                None => (None, None),
            };
            let response = match projection {
                NeighborProjection::Edge => serde_json::json!({
                    "origin_id": node_id,
                    "source_id": endpoints.map(|(source, _)| source),
                    "target_id": endpoints.map(|(_, target)| target),
                    "edge_id": hit.edge_id,
                    "relation": hit.relation,
                    "weight": hit.weight,
                }),
                NeighborProjection::Summary => serde_json::json!({
                    "origin_id": node_id,
                    "id": hit.node_id,
                    "edge_id": hit.edge_id,
                    "relation": hit.relation,
                    "weight": hit.weight,
                    "name": hit.name,
                    "kind": hit.kind,
                    "entity_type": hit.entity_type,
                }),
                NeighborProjection::Record => to_json(&NeighborHitResponse {
                    origin_id: node_id,
                    source_id: endpoints.map(|(source, _)| source),
                    target_id: endpoints.map(|(_, target)| target),
                    hit,
                })?,
                NeighborProjection::Full => {
                    let body = bodies.get(&hit.node_id).cloned().unwrap_or_default();
                    let mut response = to_json(&NeighborHitResponse {
                        origin_id: node_id,
                        source_id: endpoints.map(|(source, _)| source),
                        target_id: endpoints.map(|(_, target)| target),
                        hit,
                    })?;
                    response["properties"] = body.properties.unwrap_or(Value::Null);
                    response["description"] = body.description.map_or(Value::Null, Value::String);
                    response["content"] = body.content.map_or(Value::Null, Value::String);
                    response["edge_metadata"] = metadata.unwrap_or(Value::Null);
                    response
                }
            };
            responses.push(response);
        }
        let hidden_incoming_edges = if memory_anchor {
            let mut by_relation = serde_json::Map::new();
            if let Some(scope) = &hidden_relations {
                for relation in scope {
                    by_relation.insert(relation.clone(), serde_json::json!(0_u64));
                }
            }
            let mut total = 0_u64;
            if count_hidden_incoming {
                let namespaces: Vec<String> = token
                    .visible_namespaces()
                    .iter()
                    .map(|namespace| namespace.as_str().to_string())
                    .collect();
                let counts = self
                    .runtime
                    .graph(token)?
                    .count_hidden_incoming_memory_edges(
                        &[node_id.to_string()],
                        hidden_relations.as_deref(),
                        &namespaces,
                    )
                    .await?;
                for (_, relation, count) in counts {
                    total = total.checked_add(count).ok_or_else(|| {
                        RuntimeError::Internal("hidden incoming edge count overflow".into())
                    })?;
                    by_relation.insert(relation, serde_json::json!(count));
                }
            }
            Some(serde_json::json!({ "total": total, "by_relation": by_relation }))
        } else {
            None
        };
        if let Some(requested) = requested_limit {
            let report = LimitReport::new(requested, effective_limit.unwrap_or(requested)).value();
            let mut response = serde_json::json!({
                "neighbors": responses,
                "next_after": next_after,
            });
            if !has_more && scan_after.is_some() {
                response["scan_incomplete"] = serde_json::json!(true);
            }
            if let Some(hidden) = &hidden_incoming_edges {
                response["hidden_incoming_edges"] = hidden.clone();
            }
            if let Some(fields) = report.as_object() {
                response
                    .as_object_mut()
                    .expect("limited neighbors response is an object")
                    .extend(fields.clone());
            }
            return Ok(response);
        }
        if let Some(hidden) = hidden_incoming_edges {
            return Ok(serde_json::json!({
                "neighbors": responses,
                "next_after": null,
                "hidden_incoming_edges": hidden,
            }));
        }
        to_json(&responses)
    }

    /// Each neighbor's body, read once per distinct node across the caller's visible
    /// namespaces. An entity has properties and a description and no content; a note has
    /// properties and its content as `get` returns them, and no description.
    async fn neighbor_bodies(
        &self,
        token: &NamespaceToken,
        mut ids: Vec<Uuid>,
    ) -> Result<HashMap<Uuid, NeighborBody>, RuntimeError> {
        ids.sort_unstable();
        ids.dedup();
        let mut bodies = HashMap::with_capacity(ids.len());
        for entity in self
            .runtime
            .get_entities_by_ids_visible(token, &ids)
            .await?
        {
            bodies.insert(
                entity.id,
                NeighborBody {
                    properties: entity.properties,
                    description: entity.description,
                    content: None,
                },
            );
        }
        let notes: Vec<Uuid> = ids
            .into_iter()
            .filter(|id| !bodies.contains_key(id))
            .collect();
        if !notes.is_empty() {
            for note in self
                .runtime
                .notes_async(token)
                .await?
                .get_notes_batch(&notes)
                .await?
            {
                bodies.insert(
                    note.id,
                    NeighborBody {
                        properties: note.properties,
                        description: None,
                        content: Some(note.content),
                    },
                );
            }
        }
        Ok(bodies)
    }

    fn parse_neighbor_cursor(raw: &str) -> Result<Option<NeighborCursor>, RuntimeError> {
        if raw.is_empty() {
            return Ok(None);
        }
        let cursor: NeighborCursor = serde_json::from_str(raw).map_err(|error| {
        RuntimeError::InvalidInput(format!(
            "after must be an opaque neighbor cursor containing weight, node_id, and edge_id: {error}"
        ))
    })?;
        if !cursor.weight.is_finite() {
            return Err(RuntimeError::InvalidInput(
                "after cursor weight must be finite".into(),
            ));
        }
        Ok(Some(cursor))
    }

    pub(crate) async fn handle_traverse(
        &self,
        token: &NamespaceToken,
        params: Value,
        registry: &VerbRegistry,
    ) -> Result<Value, RuntimeError> {
        let p: TraverseParams = deser(params)?;
        if p.roots.len() > MAX_TRAVERSAL_ROOTS {
            return Err(RuntimeError::InvalidInput(format!(
                "traverse roots must contain at most {MAX_TRAVERSAL_ROOTS} entries, got {}",
                p.roots.len()
            )));
        }
        let max_depth = p.max_depth.unwrap_or(3);
        if max_depth > MAX_TRAVERSAL_DEPTH {
            return Err(RuntimeError::InvalidInput(format!(
                "traverse max_depth must be <= {MAX_TRAVERSAL_DEPTH}, got {max_depth}"
            )));
        }
        let limit = p.limit.unwrap_or(DEFAULT_TRAVERSAL_LIMIT);
        if limit > MAX_TRAVERSAL_LIMIT {
            return Err(RuntimeError::InvalidInput(format!(
                "traverse limit must be <= {MAX_TRAVERSAL_LIMIT}, got {limit}"
            )));
        }
        let direction = parse_direction(p.direction.as_deref())?;
        let mut relations = p
            .relations
            .map(|v| {
                v.iter()
                    .map(|s| parse_relation(s))
                    .collect::<Result<Vec<_>, _>>()
            })
            .transpose()?;
        if let Some(relations) = &mut relations {
            let mut seen = std::collections::HashSet::with_capacity(relations.len());
            relations.retain(|relation| seen.insert(*relation));
        }
        let options = TraversalOptions {
            max_depth,
            direction,
            relations,
            min_weight: p.min_weight,
            limit: Some(limit),
        };
        options.validate().map_err(RuntimeError::InvalidInput)?;

        // The raw-root cap is checked before resolution so a caller cannot
        // turn one request into unbounded sequential lookup work. Resolution
        // aliases may still collapse to one UUID, so de-duplicate afterward
        // while preserving the caller's first-root order.
        let mut roots = Vec::with_capacity(p.roots.len());
        let mut seen = std::collections::HashSet::with_capacity(p.roots.len());
        for root in p.roots {
            let id = resolve_uuid_async(&root, &self.runtime, token).await?;
            if seen.insert(id) {
                roots.push(id);
            }
        }
        let root_ids = seen;
        let request = TraversalRequest {
            roots,
            options,
            include_roots: p.include_roots.unwrap_or(true),
            include_properties: p.include_properties.unwrap_or(false),
            execution_budget: TraversalExecutionBudget::default(),
        };
        let mut paths = self.runtime.traverse(token, request).await?;
        // The runtime screened its own backend; records the KG read
        // inventory holds on other backends are screened here.
        let outside = registry
            .kg_ids_outside_read_scope_elsewhere(
                &self.runtime,
                token,
                paths
                    .iter()
                    .flat_map(|path| path.nodes.iter().map(|node| node.node_id))
                    .filter(|id| !root_ids.contains(id))
                    .collect(),
            )
            .await?;
        khive_runtime::KhiveRuntime::drop_path_nodes(&mut paths, &outside);
        to_json(&paths)
    }

    pub(crate) async fn handle_query(
        &self,
        token: &NamespaceToken,
        params: Value,
    ) -> Result<Value, RuntimeError> {
        self.runtime
            .authorize_mailbox_view(token, "query", None, &params)?;
        let p: QueryParams = deser(params)?;
        let requested_page_size = match (p.page_size, p.limit) {
            (Some(_), Some(_)) => {
                return Err(RuntimeError::InvalidInput(
                    "query accepts either `page_size` or deprecated `limit`, not both".into(),
                ));
            }
            (Some(page_size), None) | (None, Some(page_size)) => page_size,
            (None, None) => 500,
        };
        if requested_page_size == 0 {
            return Err(RuntimeError::InvalidInput(
                "query page_size must be at least 1".into(),
            ));
        }
        let opts = khive_query::CompileOptions {
            max_limit: requested_page_size.min(HARD_CAP),
            ..Default::default()
        };
        let result = self
            .runtime
            .query_with_metadata(token, &p.query, opts)
            .await?;
        Ok(render_query_result(result))
    }
}

fn compare_neighbor_hits(a: &NeighborHit, b: &NeighborHit) -> std::cmp::Ordering {
    khive_score::cmp_desc_then_id_f64(
        a.weight,
        &(a.node_id, a.edge_id),
        b.weight,
        &(b.node_id, b.edge_id),
    )
}

#[cfg(test)]
#[path = "graph_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "graph_ordering_tests.rs"]
mod ordering_tests;
