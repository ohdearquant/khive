//! Shared KG handle resolution and entity-delete routing for pack-scoped backends.

use std::collections::{BTreeSet, HashMap, HashSet};

use khive_storage::types::{Direction, NeighborCursor, NeighborHit, NeighborQuery};
use uuid::Uuid;

use crate::{KhiveRuntime, Namespace, NamespaceToken, Resolved, RuntimeError, VerbRegistry};

/// Query options for a KG neighbor read whose origin may live on a pack backend.
pub struct KgNeighborRead {
    pub query: NeighborQuery,
    pub after: Option<NeighborCursor>,
    pub neighbor_kinds: Option<Vec<String>>,
    pub enrich: bool,
    /// Narrow graph selection to an already visible namespace while retaining
    /// the caller token's identity and originating request metadata.
    pub namespace: Option<Namespace>,
}

/// One window of a KG neighbor read, screened across the configured backend inventory.
///
/// Unresolved storage ids are not part of the public window:
///
/// ```compile_fail,E0609
/// use khive_runtime::KgNeighborWindow;
/// fn unresolved(window: &KgNeighborWindow) {
///     let _ = &window.unresolved;
/// }
/// ```
///
/// The error code above is checked only by a nightly rustdoc; on stable a `compile_fail`
/// doctest passes on any compile error, including a moved re-export. The control below is
/// the same function reading a public field, so it must compile; if it stops compiling,
/// the arm above is passing on its scaffolding instead of on the missing field.
///
/// ```
/// use khive_runtime::KgNeighborWindow;
/// fn visible(window: &KgNeighborWindow) {
///     let _ = &window.hits;
/// }
/// ```
///
/// A runtime cannot return an unscreened window through the former public entrypoint:
///
/// ```compile_fail,E0599
/// use khive_runtime::{KgNeighborRead, KhiveRuntime, NamespaceToken};
/// async fn raw_window(runtime: &KhiveRuntime, token: &NamespaceToken, options: KgNeighborRead) {
///     let _ = runtime.neighbors_for_resolved_kg_read_with_entity_kinds(
///         token, uuid::Uuid::nil(), options,
///     ).await;
/// }
/// ```
///
/// Its control is the same call through the registry, which screens the window, so it
/// must compile:
///
/// ```
/// use khive_runtime::{KgNeighborRead, KhiveRuntime, NamespaceToken, VerbRegistry};
/// async fn screened_window(
///     registry: &VerbRegistry,
///     runtime: &KhiveRuntime,
///     token: &NamespaceToken,
///     options: KgNeighborRead,
/// ) {
///     let _ = registry.neighbors_for_resolved_kg_read_with_entity_kinds(
///         runtime, token, uuid::Uuid::nil(), options,
///     ).await;
/// }
/// ```
pub struct KgNeighborWindow {
    /// Live hits, without records outside the caller's read scope.
    pub hits: Vec<NeighborHit>,
    /// Visible live entity-kind hints, read for lightweight projections.
    pub entity_kinds: HashMap<Uuid, String>,
    /// Hits read from storage, before deleted records and records outside the
    /// read scope were dropped. A windowed caller compares this with its
    /// window to decide whether storage is exhausted.
    pub scanned: usize,
    pub(crate) scan_boundary: Option<NeighborCursor>,
    pub(crate) scan_selection: [u8; 32],
}

pub(crate) struct RawKgNeighborWindow {
    pub(crate) hits: Vec<NeighborHit>,
    pub(crate) entity_kinds: HashMap<Uuid, String>,
    pub(crate) scanned: usize,
    pub(crate) scan_boundary: Option<NeighborCursor>,
    pub(crate) unresolved: HashSet<Uuid>,
}

#[cfg(test)]
#[path = "kg_read/window_tests.rs"]
mod window_tests;

pub(crate) fn neighbor_read_namespaces<'a>(
    token: &'a NamespaceToken,
    namespace: Option<&'a Namespace>,
) -> Result<&'a [Namespace], RuntimeError> {
    match namespace {
        Some(namespace) if token.visible_namespaces().contains(namespace) => {
            Ok(std::slice::from_ref(namespace))
        }
        Some(_) => Err(RuntimeError::InvalidInput(
            "KG neighbor namespace must already be visible to the caller".into(),
        )),
        None => Ok(token.visible_namespaces()),
    }
}

impl VerbRegistry {
    /// Resolve a live KG origin across configured backends before expanding
    /// adjacency on the graph runtime with the original caller token.
    pub async fn neighbors_for_kg_read(
        &self,
        runtime: &KhiveRuntime,
        token: &NamespaceToken,
        node_id: Uuid,
        options: KgNeighborRead,
    ) -> Result<Vec<NeighborHit>, RuntimeError> {
        self.neighbors_for_kg_read_inner(runtime, token, node_id, options, false)
            .await
            .map(|window| window.hits)
    }

    /// Resolve a live origin and share entity-kind hints from its graph's
    /// deletion screen with mailbox filtering, retaining the original token.
    pub async fn neighbors_for_kg_read_with_entity_kinds(
        &self,
        runtime: &KhiveRuntime,
        token: &NamespaceToken,
        node_id: Uuid,
        options: KgNeighborRead,
    ) -> Result<KgNeighborWindow, RuntimeError> {
        self.neighbors_for_kg_read_inner(runtime, token, node_id, options, true)
            .await
    }

    /// Expand an already resolved live KG origin, including the cross-backend
    /// destination screen, without resolving the origin again for each window.
    ///
    /// The caller must verify the origin's existence and apply any record-kind
    /// read scope first. The original token still governs adjacency, enrichment
    /// and destination visibility; an optional namespace may only narrow it.
    pub async fn neighbors_for_resolved_kg_read_with_entity_kinds(
        &self,
        runtime: &KhiveRuntime,
        token: &NamespaceToken,
        node_id: Uuid,
        options: KgNeighborRead,
    ) -> Result<KgNeighborWindow, RuntimeError> {
        self.screened_kg_neighbor_window(runtime, token, node_id, options, true)
            .await
    }

    /// Retain an origin-checked screened scan for private prefix selection.
    pub async fn neighbor_scan_for_kg_read(
        &self,
        runtime: &KhiveRuntime,
        token: &NamespaceToken,
        node_id: Uuid,
        options: KgNeighborRead,
    ) -> Result<crate::KgNeighborScan, RuntimeError> {
        self.neighbors_for_kg_read_with_entity_kinds(runtime, token, node_id, options)
            .await
            .map(crate::KgNeighborScan)
    }

    /// Retain a screened scan after the caller has resolved and authorized the origin.
    pub async fn neighbor_scan_for_resolved_kg_read(
        &self,
        runtime: &KhiveRuntime,
        token: &NamespaceToken,
        node_id: Uuid,
        options: KgNeighborRead,
    ) -> Result<crate::KgNeighborScan, RuntimeError> {
        self.neighbors_for_resolved_kg_read_with_entity_kinds(runtime, token, node_id, options)
            .await
            .map(crate::KgNeighborScan)
    }

    /// Resume a screened window after a process-local encrypted continuation.
    /// Scope validation runs before origin lookup or adjacency reads.
    pub async fn neighbors_for_kg_read_continuation(
        &self,
        runtime: &KhiveRuntime,
        token: &NamespaceToken,
        node_id: Uuid,
        mut options: KgNeighborRead,
        scope: &crate::NeighborCursorScope,
        cursor: &crate::NeighborContinuation,
    ) -> Result<crate::KgNeighborScan, RuntimeError> {
        scope.resume(runtime, token, node_id, &mut options, cursor)?;
        self.neighbors_for_kg_read_with_entity_kinds(runtime, token, node_id, options)
            .await
            .map(crate::KgNeighborScan)
    }

    /// Resume after an already resolved origin, retaining the existing origin
    /// precondition and destination screen without an additional lookup.
    pub async fn neighbors_for_resolved_kg_read_continuation(
        &self,
        runtime: &KhiveRuntime,
        token: &NamespaceToken,
        node_id: Uuid,
        mut options: KgNeighborRead,
        scope: &crate::NeighborCursorScope,
        cursor: &crate::NeighborContinuation,
    ) -> Result<crate::KgNeighborScan, RuntimeError> {
        scope.resume(runtime, token, node_id, &mut options, cursor)?;
        self.neighbors_for_resolved_kg_read_with_entity_kinds(runtime, token, node_id, options)
            .await
            .map(crate::KgNeighborScan)
    }

    async fn neighbors_for_kg_read_inner(
        &self,
        runtime: &KhiveRuntime,
        token: &NamespaceToken,
        node_id: Uuid,
        options: KgNeighborRead,
        with_entity_kinds: bool,
    ) -> Result<KgNeighborWindow, RuntimeError> {
        neighbor_read_namespaces(token, options.namespace.as_ref())?;
        if self
            .resolve_kg_read_by_id(runtime, token, node_id, false)
            .await?
            .is_none()
            && !runtime.substrate_exists_by_id(token, node_id).await?
        {
            return Err(RuntimeError::NotFound(format!(
                "neighbor anchor {node_id} not found"
            )));
        }
        self.screened_kg_neighbor_window(runtime, token, node_id, options, with_entity_kinds)
            .await
    }

    async fn screened_kg_neighbor_window(
        &self,
        runtime: &KhiveRuntime,
        token: &NamespaceToken,
        node_id: Uuid,
        options: KgNeighborRead,
        with_entity_kinds: bool,
    ) -> Result<KgNeighborWindow, RuntimeError> {
        let scan_selection = crate::neighbor_cursor::selection(
            runtime,
            token,
            node_id,
            &options.query,
            options.neighbor_kinds.as_deref(),
        );
        let mut window = runtime
            .neighbors_for_resolved_kg_window(token, node_id, options, with_entity_kinds)
            .await?;
        // The graph's backend screened the records it holds; the rest are
        // screened on the other backends of the KG read inventory.
        let unresolved = std::mem::take(&mut window.unresolved);
        let outside = self
            .kg_ids_outside_read_scope_elsewhere(runtime, token, unresolved.into_iter().collect())
            .await?;
        if !outside.is_empty() {
            window.hits.retain(|h| !outside.contains(&h.node_id));
        }
        Ok(KgNeighborWindow {
            hits: window.hits,
            entity_kinds: window.entity_kinds,
            scanned: window.scanned,
            scan_boundary: window.scan_boundary,
            scan_selection,
        })
    }

    /// The directed form of [`Self::neighbors_for_kg_read`], retaining stored
    /// edge direction and the existing graph namespace selection.
    pub async fn directed_neighbors_for_kg_read(
        &self,
        runtime: &KhiveRuntime,
        token: &NamespaceToken,
        node_id: Uuid,
        query: NeighborQuery,
        namespace: Option<&Namespace>,
    ) -> Result<Vec<(NeighborHit, Direction)>, RuntimeError> {
        neighbor_read_namespaces(token, namespace)?;
        if self
            .resolve_kg_read_by_id(runtime, token, node_id, false)
            .await?
            .is_none()
            && !runtime.substrate_exists_by_id(token, node_id).await?
        {
            return Err(RuntimeError::NotFound(format!(
                "neighbor anchor {node_id} not found"
            )));
        }
        let (mut hits, unresolved) = runtime
            .directed_neighbors_for_resolved_kg_read(token, node_id, query, namespace)
            .await?;
        let outside = self
            .kg_ids_outside_read_scope_elsewhere(runtime, token, unresolved.into_iter().collect())
            .await?;
        hits.retain(|(h, _)| !outside.contains(&h.node_id));
        Ok(hits)
    }

    /// Ids among `ids` whose live entity or note, on a backend of the KG read
    /// inventory other than `runtime`'s, is stored in a namespace outside the
    /// token's read scope. Results `runtime` has already screened need only
    /// the ids it holds no record for.
    pub async fn kg_ids_outside_read_scope_elsewhere(
        &self,
        runtime: &KhiveRuntime,
        token: &NamespaceToken,
        ids: Vec<Uuid>,
    ) -> Result<HashSet<Uuid>, RuntimeError> {
        match self.kg_read_resolver() {
            Some(resolver) if !ids.is_empty() => {
                resolver
                    .ids_outside_read_scope(runtime.backend_id(), &ids, token.visible_namespaces())
                    .await
            }
            _ => Ok(HashSet::new()),
        }
    }
}

pub(crate) struct KgReadResolver {
    runtimes: Vec<KhiveRuntime>,
    primary: KhiveRuntime,
    by_pack: HashMap<String, KhiveRuntime>,
}

impl KgReadResolver {
    pub(crate) fn new(primary: &KhiveRuntime, runtimes: &HashMap<String, KhiveRuntime>) -> Self {
        // Keep primary precedence deterministic and query each assigned backend
        // once, even when several packs share it. These handles own no registry,
        // so the registry-held topology creates no reference cycle.
        let mut seen = HashSet::new();
        let mut unique = Vec::new();
        let mut packs: Vec<_> = runtimes.iter().collect();
        packs.sort_by_key(|(name, _)| *name);
        for runtime in std::iter::once(primary).chain(packs.into_iter().map(|(_, rt)| rt)) {
            if seen.insert(runtime.backend_id().clone()) {
                unique.push(runtime.clone());
            }
        }
        Self {
            runtimes: unique,
            primary: primary.clone(),
            by_pack: runtimes.clone(),
        }
    }

    /// Every configured graph owner, before lint's physical-database deduplication.
    pub(crate) fn runtimes_for_lint(&self) -> Vec<KhiveRuntime> {
        let mut by_pack: Vec<_> = self.by_pack.iter().collect();
        by_pack.sort_by_key(|(pack, _)| *pack);
        std::iter::once(self.primary.clone())
            .chain(by_pack.into_iter().map(|(_, runtime)| runtime.clone()))
            .collect()
    }

    /// Ids among `ids` whose live record on a configured backend other than
    /// `except` is stored in a namespace outside `scope`.
    pub(crate) async fn ids_outside_read_scope(
        &self,
        except: &crate::BackendId,
        ids: &[Uuid],
        scope: &[Namespace],
    ) -> Result<HashSet<Uuid>, RuntimeError> {
        let mut outside = HashSet::new();
        for runtime in &self.runtimes {
            if runtime.backend_id() == except {
                continue;
            }
            outside.extend(runtime.ids_outside_read_scope(ids.to_vec(), scope).await?);
        }
        Ok(outside)
    }

    pub(crate) fn runtime_for_pack(&self, pack: &str) -> &KhiveRuntime {
        self.by_pack.get(pack).unwrap_or(&self.primary)
    }

    pub(crate) async fn by_id(
        &self,
        token: &NamespaceToken,
        id: Uuid,
        include_deleted: bool,
    ) -> Result<Option<Resolved>, RuntimeError> {
        let mut found = None;
        for runtime in &self.runtimes {
            let candidate = if include_deleted {
                runtime.resolve_by_id_including_deleted(token, id).await?
            } else {
                runtime.resolve_by_id(token, id).await?
            };
            // Preserve entity-before-note substrate precedence. A success must
            // not hide a failure from a later configured backend.
            if found.is_none()
                || (matches!(&found, Some(Resolved::Note(_)))
                    && matches!(&candidate, Some(Resolved::Entity(_))))
            {
                found = candidate;
            }
        }
        Ok(found)
    }

    pub(crate) async fn entity_runtime(
        &self,
        token: &NamespaceToken,
        id: Uuid,
    ) -> Result<Option<KhiveRuntime>, RuntimeError> {
        let mut owner = None;
        for runtime in &self.runtimes {
            let store = runtime.entities(token)?;
            let entity = store.get_entity_including_deleted(id).await?;
            if entity.is_some() {
                if owner.is_some() {
                    return Err(RuntimeError::InvalidInput(format!(
                        "entity {id} exists on multiple backends; deletion is ambiguous"
                    )));
                }
                owner = Some(runtime.clone());
            }
        }
        Ok(owner)
    }

    pub(crate) async fn prefix(
        &self,
        prefix: &str,
        include_deleted: bool,
    ) -> Result<Option<Uuid>, RuntimeError> {
        let mut matches = BTreeSet::new();
        for runtime in &self.runtimes {
            let candidate = runtime
                .resolve_prefix_for_kg_read(prefix, include_deleted)
                .await;
            match candidate {
                Ok(Some(id)) => {
                    matches.insert(id);
                }
                Ok(None) => {}
                Err(RuntimeError::AmbiguousPrefix { matches: ids, .. }) => matches.extend(ids),
                Err(error) => return Err(error),
            }
        }
        match matches.len() {
            0 => Ok(None),
            1 => Ok(matches.into_iter().next()),
            _ => Err(RuntimeError::AmbiguousPrefix {
                prefix: prefix.into(),
                matches: matches.into_iter().collect(),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BackendId, Namespace, RuntimeConfig};
    use chrono::Utc;
    use khive_storage::types::{Edge, LinkId};
    use khive_storage::{Entity, Note};

    #[tokio::test]
    async fn kg_neighbor_namespace_selection_is_narrowing_and_keeps_directed_self_loops() {
        let project = Namespace::parse("project").unwrap();
        let main = KhiveRuntime::new(RuntimeConfig {
            db_path: None,
            backend_id: BackendId::main(),
            actor_id: Some("reader".into()),
            visible_namespaces: vec![project.clone()],
            ..RuntimeConfig::no_embeddings()
        })
        .unwrap();
        let token = main
            .authorize_with_visibility(Namespace::local(), vec![project.clone()])
            .unwrap();
        let anchor = Entity::new("local", "concept", "namespace selector anchor");
        let neighbor = Entity::new("project", "concept", "namespace selector neighbor");
        for entity in [&anchor, &neighbor] {
            main.entities(&token)
                .unwrap()
                .upsert_entity(entity.clone())
                .await
                .unwrap();
        }
        let self_loop = Uuid::new_v4();
        for (namespace, id, source) in [
            (Namespace::local(), self_loop, anchor.id),
            (project.clone(), Uuid::new_v4(), neighbor.id),
        ] {
            let edge_token = main.authorize(namespace.clone()).unwrap();
            let now = Utc::now();
            main.graph(&edge_token)
                .unwrap()
                .upsert_edge(Edge {
                    id: LinkId(id),
                    namespace: namespace.to_string(),
                    source_id: source,
                    target_id: anchor.id,
                    relation: khive_storage::EdgeRelation::Extends,
                    weight: 1.0,
                    created_at: now,
                    updated_at: now,
                    deleted_at: None,
                    metadata: None,
                    target_backend: None,
                })
                .await
                .unwrap();
        }
        let registry = crate::VerbRegistryBuilder::new().build().unwrap();
        let query = NeighborQuery {
            direction: Direction::Both,
            relations: None,
            limit: Some(10),
            min_weight: None,
        };
        let baseline = main
            .neighbors_with_query_directed(&token, anchor.id, query.clone())
            .await
            .unwrap();
        let full = registry
            .directed_neighbors_for_kg_read(&main, &token, anchor.id, query.clone(), None)
            .await
            .unwrap();
        let keys = |hits: &[(NeighborHit, Direction)]| {
            hits.iter()
                .map(|(hit, direction)| (hit.node_id, hit.edge_id, direction.clone()))
                .collect::<Vec<_>>()
        };
        assert_eq!(keys(&full), keys(&baseline));
        let local = registry
            .directed_neighbors_for_kg_read(
                &main,
                &token,
                anchor.id,
                query.clone(),
                Some(&Namespace::local()),
            )
            .await
            .unwrap();
        assert_eq!(local.len(), 2);
        assert_eq!(local[0].0.edge_id, self_loop);
        assert_eq!(local[0].1, Direction::Out);
        assert_eq!(local[1].1, Direction::In);
        let project_hits = registry
            .neighbors_for_kg_read(
                &main,
                &token,
                anchor.id,
                KgNeighborRead {
                    query: query.clone(),
                    after: None,
                    neighbor_kinds: None,
                    enrich: true,
                    namespace: Some(project),
                },
            )
            .await
            .unwrap();
        assert_eq!(project_hits.len(), 1);
        assert_eq!(project_hits[0].node_id, neighbor.id);
        let outside = Namespace::parse("outside").unwrap();
        assert!(matches!(
            registry
                .directed_neighbors_for_kg_read(
                    &main,
                    &token,
                    anchor.id,
                    query.clone(),
                    Some(&outside)
                )
                .await,
            Err(RuntimeError::InvalidInput(_))
        ));
        assert!(matches!(
            registry
                .neighbors_for_kg_read(
                    &main,
                    &token,
                    anchor.id,
                    KgNeighborRead {
                        query,
                        after: None,
                        neighbor_kinds: None,
                        enrich: true,
                        namespace: Some(outside),
                    },
                )
                .await,
            Err(RuntimeError::InvalidInput(_))
        ));
    }

    fn runtime(name: &str) -> KhiveRuntime {
        KhiveRuntime::new(RuntimeConfig {
            db_path: None,
            backend_id: BackendId::parse(name).unwrap(),
            ..RuntimeConfig::no_embeddings()
        })
        .unwrap()
    }

    async fn note(runtime: &KhiveRuntime, id: Uuid, namespace: &str) -> Note {
        let token = runtime
            .authorize(Namespace::parse(namespace).unwrap())
            .unwrap();
        let mut note = Note::new(namespace, "observation", "read routing fixture");
        note.id = id;
        runtime
            .notes(&token)
            .unwrap()
            .upsert_note(note.clone())
            .await
            .unwrap();
        note
    }

    #[tokio::test]
    async fn issue2992_shared_reads_deduplicate_backends_and_preserve_global_prefix_ambiguity() {
        let main = runtime("main");
        let secondary = runtime("comm");
        let resolver = KgReadResolver::new(
            &main,
            &HashMap::from([
                ("kg".into(), main.clone()),
                ("comm".into(), secondary.clone()),
                ("another-pack".into(), secondary.clone()),
            ]),
        );
        assert_eq!(resolver.runtimes.len(), 2);
        let first = Uuid::parse_str("cafe1234-0000-4000-8000-000000000001").unwrap();
        let second = Uuid::parse_str("cafe1234-0000-4000-8000-000000000002").unwrap();
        let remote = note(&secondary, first, "elsewhere").await;
        let token = main.authorize(Namespace::local()).unwrap();
        assert!(
            matches!(resolver.by_id(&token, first, false).await.unwrap(), Some(Resolved::Note(found)) if found == remote)
        );
        assert_eq!(
            resolver.prefix("cafe1234", false).await.unwrap(),
            Some(first)
        );
        // The same global UUID in another backend is not a distinct prefix candidate.
        note(&main, first, "local").await;
        assert_eq!(
            resolver.prefix("cafe1234", false).await.unwrap(),
            Some(first)
        );
        note(&main, second, "local").await;
        let error = resolver.prefix("cafe1234", false).await.unwrap_err();
        assert!(
            matches!(error, RuntimeError::AmbiguousPrefix { matches, .. } if matches == vec![first, second])
        );
        assert!(resolver.prefix("deadbeef", false).await.unwrap().is_none());
        assert!(resolver
            .by_id(&token, Uuid::new_v4(), false)
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn issue2992_shared_reads_surface_backend_read_failures_instead_of_partial_results() {
        let main = runtime("main");
        let secondary = runtime("comm");
        let resolver =
            KgReadResolver::new(&main, &HashMap::from([("comm".into(), secondary.clone())]));
        let id = Uuid::parse_str("bad01234-0000-4000-8000-000000000001").unwrap();
        note(&main, id, "local").await;
        let token = main.authorize(Namespace::local()).unwrap();
        assert!(resolver.by_id(&token, id, false).await.unwrap().is_some());
        assert_eq!(resolver.prefix("bad01234", false).await.unwrap(), Some(id));
        // A backend read that cannot be admitted is a storage failure of the
        // whole lookup, never a quiet miss: a pooled reader checkout refused by
        // an exhausted request read deadline surfaces through both entry points.
        // (Schema faults injected through the SQL writer are invisible to the
        // pooled readers' snapshots, so admission is the fault a test can inject.)
        let expired = std::time::Duration::ZERO;
        assert!(matches!(
            khive_storage::scope_request_read_deadline(expired, resolver.by_id(&token, id, false))
                .await,
            Err(RuntimeError::Storage(_))
        ));
        assert!(matches!(
            khive_storage::scope_request_read_deadline(expired, resolver.prefix("bad01234", false))
                .await,
            Err(RuntimeError::Storage(_))
        ));
        assert!(matches!(
            khive_storage::scope_request_read_deadline(expired, resolver.prefix("deadbeef", false))
                .await,
            Err(RuntimeError::Storage(_))
        ));
    }

    #[tokio::test]
    async fn issue2992_shared_reads_include_live_entities_and_explicit_deleted_notes() {
        let main = runtime("main");
        let secondary = runtime("archive");
        let resolver = KgReadResolver::new(
            &main,
            &HashMap::from([("archive".into(), secondary.clone())]),
        );
        let token = main.authorize(Namespace::local()).unwrap();
        let entity = Entity::new("elsewhere", "concept", "remote entity");
        let entity_id = entity.id;
        secondary
            .entities(&token)
            .unwrap()
            .upsert_entity(entity)
            .await
            .unwrap();
        assert!(
            matches!(resolver.by_id(&token, entity_id, false).await.unwrap(), Some(Resolved::Entity(found)) if found.id == entity_id)
        );
        let mut deleted = Note::new("local", "observation", "deleted remote note");
        deleted.deleted_at = Some(deleted.updated_at);
        secondary
            .notes(&token)
            .unwrap()
            .upsert_note(deleted.clone())
            .await
            .unwrap();
        assert!(resolver
            .by_id(&token, deleted.id, false)
            .await
            .unwrap()
            .is_none());
        assert!(
            matches!(resolver.by_id(&token, deleted.id, true).await.unwrap(), Some(Resolved::Note(found)) if found == deleted)
        );
        let prefix = deleted.id.simple().to_string();
        assert_eq!(
            resolver.prefix(&prefix, true).await.unwrap(),
            Some(deleted.id)
        );
    }

    /// The read-scope screen names a live record stored outside the scope on
    /// any backend it reads, and nothing else: not an in-scope record, not a
    /// deleted one, not an id no backend holds, and not a record on the
    /// excluded backend, which its own runtime screens.
    #[tokio::test]
    async fn read_scope_screen_names_out_of_scope_records_on_other_backends() {
        let main = runtime("main");
        let secondary = runtime("archive");
        let resolver = KgReadResolver::new(
            &main,
            &HashMap::from([("archive".into(), secondary.clone())]),
        );
        let token = main.authorize(Namespace::local()).unwrap();
        let remote_outside = note(&secondary, Uuid::new_v4(), "elsewhere").await.id;
        let remote_inside = note(&secondary, Uuid::new_v4(), "local").await.id;
        let remote_entity = Entity::new("elsewhere", "concept", "remote entity");
        let remote_entity_id = remote_entity.id;
        secondary
            .entities(&token)
            .unwrap()
            .upsert_entity(remote_entity)
            .await
            .unwrap();
        let mut deleted = Note::new("elsewhere", "observation", "deleted remote note");
        deleted.deleted_at = Some(deleted.updated_at);
        secondary
            .notes(&token)
            .unwrap()
            .upsert_note(deleted.clone())
            .await
            .unwrap();
        let main_outside = note(&main, Uuid::new_v4(), "elsewhere").await.id;
        let absent = Uuid::new_v4();
        let ids = vec![
            remote_outside,
            remote_inside,
            remote_entity_id,
            deleted.id,
            main_outside,
            absent,
        ];
        let scope = [Namespace::local()];

        let elsewhere = resolver
            .ids_outside_read_scope(main.backend_id(), &ids, &scope)
            .await
            .unwrap();
        assert_eq!(
            elsewhere,
            HashSet::from([remote_outside, remote_entity_id]),
            "other backends only, live records outside the scope only"
        );
        let on_main = main
            .ids_outside_read_scope(ids.clone(), &scope)
            .await
            .unwrap();
        assert_eq!(on_main, HashSet::from([main_outside]));
        let widened = [Namespace::local(), Namespace::parse("elsewhere").unwrap()];
        assert!(resolver
            .ids_outside_read_scope(main.backend_id(), &ids, &widened)
            .await
            .unwrap()
            .is_empty());
    }
}
