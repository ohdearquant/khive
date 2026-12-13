//! A core store bound in place of the SQLite backend's entity, note, graph and event stores
//! (ADR-228, R1).
//!
//! A runtime always holds one SQLite backend. A [`CoreStoreBinding`] given to
//! [`crate::KhiveRuntime::with_core_stores`] serves the typed accessors instead:
//! [`crate::KhiveRuntime::entities`], [`crate::KhiveRuntime::graph`],
//! [`crate::KhiveRuntime::notes`], [`crate::KhiveRuntime::events`] and
//! [`crate::KhiveRuntime::sql`]. Every other path of the runtime still reaches the SQLite
//! backend, so a registry built with the same binding
//! ([`crate::VerbRegistryBuilder::with_core_stores`]) dispatches only the verbs the binding names
//! as served. Any other verb refuses with [`crate::RuntimeError::BackendUnserved`] before its
//! handler runs, so no verb answers from a store the deployment did not choose.
//!
//! A verb is served only when none of its paths reaches the runtime's own SQLite backend. The
//! runtime counts each reach it makes while a binding is in place (a touch): its
//! [`crate::KhiveRuntime::backend`] accessor and every accessor the binding does not cover. A
//! touch made while a served verb runs refuses that dispatch with
//! [`crate::RuntimeError::BackendTouched`] once its handler returns, so a served list that is
//! wrong answers with a refusal rather than a reply read from the wrong store. A touch outside any
//! dispatch (startup, background work) is counted on the binding instead.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use khive_storage::types::{SqlStatement, SqlValue};
use khive_storage::{
    EdgeRelation, EdgeUpsertRequest, EdgeUpsertResult, EntityStore, Event, EventStore, GraphStore,
    GuardedEdgeUpsertOutcome, NeighborHit, NoteStore, SqlAccess, StorageError, StorageResult,
    TextSearch, VectorStore,
};
use uuid::Uuid;

tokio::task_local! {
    /// Touches of the runtime's own SQLite backend made inside the bound dispatch running on
    /// this task.
    static DISPATCH_TOUCHES: Cell<u64>;
}

/// One entity or note row read by its id alone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordRow {
    pub id: Uuid,
    /// The entity's kind; `None` for a note.
    pub entity_kind: Option<String>,
    pub namespace: String,
    pub deleted: bool,
}

/// The core stores of one backend, each scoped to a namespace on request.
///
/// A read by id (`get_entity`, `get_edge`, `get_note`, `get_event` and their batch and
/// including-deleted forms) answers for a record in any namespace, whatever namespace the store
/// was taken for: the runtime routes an id-only read through any one of them.
#[async_trait]
pub trait CoreStores: Send + Sync + 'static {
    fn entities(&self, namespace: &str) -> StorageResult<Arc<dyn EntityStore>>;
    fn graph(&self, namespace: &str) -> StorageResult<Arc<dyn GraphStore>>;
    fn notes(&self, namespace: &str) -> StorageResult<Arc<dyn NoteStore>>;
    fn events(&self, namespace: &str) -> StorageResult<Arc<dyn EventStore>>;
    fn sql(&self) -> Arc<dyn SqlAccess>;
    /// Whether these stores refuse every write. A runtime bound to them reports this as its
    /// read-only state.
    fn read_only(&self) -> bool;

    /// The text index of `corpus` (`entities` or `notes`), or `None` when these stores keep no
    /// text index of their own and the runtime's SQLite index serves it.
    fn text(&self, corpus: &str) -> StorageResult<Option<Arc<dyn TextSearch>>> {
        let _ = corpus;
        Ok(None)
    }

    /// The vector store of one embedding model in `namespace`, or `None` when these stores keep
    /// no vectors of their own and the runtime's SQLite vectors serve them.
    fn vectors(
        &self,
        model_key: &str,
        model_name: &str,
        dimensions: usize,
        namespace: &str,
    ) -> StorageResult<Option<Arc<dyn VectorStore>>> {
        let _ = (model_key, model_name, dimensions, namespace);
        Ok(None)
    }

    /// The entity and note rows `ids` name, live or deleted, in any namespace. An id with no
    /// row is left out. The default reads them over [`Self::sql`] in the SQLite dialect.
    async fn records_by_id(&self, ids: &[Uuid]) -> StorageResult<Vec<RecordRow>> {
        records_by_id_over_sql(self.sql().as_ref(), ids).await
    }

    /// Ids of entities, notes, events and edges in the text range `[lower, upper)`, without
    /// repeats, enough of them to tell none, one and several apart: an implementation may stop
    /// after two. `namespaces` limits the read when given; deleted entities and notes count only
    /// with `include_deleted`. With `tables_required` false a table the store lacks reads as
    /// holding no id. A short id prefix resolves through this read. The default reads over
    /// [`Self::sql`] in the SQLite dialect.
    async fn ids_in_range(
        &self,
        namespaces: Option<&[String]>,
        lower: &str,
        upper: &str,
        include_deleted: bool,
        tables_required: bool,
    ) -> StorageResult<Vec<String>> {
        ids_in_range_over_sql(
            self.sql().as_ref(),
            namespaces,
            lower,
            upper,
            include_deleted,
            tables_required,
        )
        .await
    }

    /// The live `annotates` edges whose target is `target_id`, from any namespace, as hits on
    /// their source, ordered by weight descending, then source id. The default reads them over
    /// [`Self::sql`] in the SQLite dialect.
    async fn annotating_edges(&self, target_id: Uuid) -> StorageResult<Vec<NeighborHit>> {
        annotating_edges_over_sql(self.sql().as_ref(), target_id).await
    }

    /// Upsert one edge in `namespace` with the endpoint guard on and append the event
    /// `event_for` builds from the written result, in one transaction of these stores.
    ///
    /// A refusal leaves the graph unchanged and appends no event. A failed upsert or append
    /// rolls both back. A `COMMIT` that gets no success reply is
    /// [`StorageError::WriteOutcomeUnknown`]: the edge and its event landed together or not at
    /// all, and the caller reads back before writing again.
    ///
    /// `None` means these stores cannot run the two writes in one transaction, and the caller
    /// writes them its own way. That is the default.
    async fn upsert_edge_with_event(
        &self,
        namespace: &str,
        request: &EdgeUpsertRequest,
        event_for: &(dyn for<'r> Fn(&'r EdgeUpsertResult) -> Event + Send + Sync),
    ) -> StorageResult<Option<GuardedEdgeUpsertOutcome>> {
        let _ = (namespace, request, event_for);
        Ok(None)
    }
}

/// [`CoreStores::annotating_edges`] over SQLite-dialect SQL.
pub(crate) async fn annotating_edges_over_sql(
    sql: &dyn SqlAccess,
    target_id: Uuid,
) -> StorageResult<Vec<NeighborHit>> {
    let mut reader = sql.reader().await?;
    let rows = reader
        .query_all(SqlStatement {
            sql: "SELECT source_id, id, weight FROM graph_edges \
                  WHERE target_id = ?1 AND relation = ?2 AND deleted_at IS NULL \
                  ORDER BY weight DESC, source_id ASC"
                .to_string(),
            params: vec![
                SqlValue::Text(target_id.to_string()),
                SqlValue::Text(EdgeRelation::Annotates.to_string()),
            ],
            label: Some("annotations.by_target_id_unfiltered".into()),
        })
        .await?;

    rows.into_iter()
        .map(|row| {
            let parse_uuid = |name: &str| match row.get(name) {
                Some(SqlValue::Text(value)) => Uuid::parse_str(value).map_err(|error| {
                    StorageError::Internal(format!("graph_edges.{name} is not a UUID: {error}"))
                }),
                Some(value) => Err(StorageError::Internal(format!(
                    "graph_edges.{name} has unexpected SQL value {value:?}"
                ))),
                None => Err(StorageError::Internal(format!(
                    "graph_edges row missing {name}"
                ))),
            };
            let weight = match row.get("weight") {
                Some(SqlValue::Float(value)) => Ok(*value),
                Some(value) => Err(StorageError::Internal(format!(
                    "graph_edges.weight has unexpected SQL value {value:?}"
                ))),
                None => Err(StorageError::Internal(
                    "graph_edges row missing weight".into(),
                )),
            }?;
            Ok(NeighborHit {
                node_id: parse_uuid("source_id")?,
                edge_id: parse_uuid("id")?,
                relation: EdgeRelation::Annotates,
                weight,
                name: None,
                kind: None,
                entity_type: None,
            })
        })
        .collect()
}

/// [`CoreStores::records_by_id`] over SQLite-dialect SQL.
pub(crate) async fn records_by_id_over_sql(
    sql: &dyn SqlAccess,
    ids: &[Uuid],
) -> StorageResult<Vec<RecordRow>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let n = ids.len();
    // Each UNION half gets its own numbered-placeholder block (?1..?n for entities,
    // ?(n+1)..?(2n) for notes): numbered SQLite params bind by index, so reusing the same
    // numbers across halves would collapse to one shared block instead of binding the full
    // list twice.
    let entities_placeholders = (0..n)
        .map(|i| format!("?{}", i + 1))
        .collect::<Vec<_>>()
        .join(",");
    let notes_placeholders = (0..n)
        .map(|i| format!("?{}", n + i + 1))
        .collect::<Vec<_>>()
        .join(",");
    let params: Vec<SqlValue> = ids
        .iter()
        .chain(ids.iter())
        .map(|id| SqlValue::Text(id.to_string()))
        .collect();
    let statement = SqlStatement {
        sql: format!(
            "SELECT id, kind, namespace, deleted_at IS NOT NULL AS is_deleted \
             FROM entities WHERE id IN ({entities_placeholders}) \
             UNION ALL \
             SELECT id, NULL, namespace, deleted_at IS NOT NULL AS is_deleted \
             FROM notes WHERE id IN ({notes_placeholders})"
        ),
        params,
        label: Some("deleted_entity_ids".into()),
    };
    let mut reader = sql.reader().await?;
    let rows = reader.query_all(statement).await?;
    let mut records = Vec::with_capacity(rows.len());
    for row in rows {
        let column = |index: usize| row.columns.get(index).map(|col| &col.value);
        let Some(SqlValue::Text(id)) = column(0) else {
            continue;
        };
        let Ok(id) = id.parse::<Uuid>() else {
            continue;
        };
        let deleted = match column(3) {
            Some(SqlValue::Integer(1)) => true,
            Some(SqlValue::Integer(0)) => false,
            _ => continue,
        };
        let namespace = match column(2) {
            Some(SqlValue::Text(namespace)) => namespace.clone(),
            // A namespace that does not read as text is in no read scope.
            _ => String::new(),
        };
        let entity_kind = match column(1) {
            Some(SqlValue::Text(kind)) => Some(kind.clone()),
            _ => None,
        };
        records.push(RecordRow {
            id,
            entity_kind,
            namespace,
            deleted,
        });
    }
    Ok(records)
}

/// [`CoreStores::ids_in_range`] over SQLite-dialect SQL.
pub(crate) async fn ids_in_range_over_sql(
    sql: &dyn SqlAccess,
    namespaces: Option<&[String]>,
    lower: &str,
    upper: &str,
    include_deleted: bool,
    tables_required: bool,
) -> StorageResult<Vec<String>> {
    let tables = [
        ("entities", true),
        ("notes", true),
        ("events", false),
        ("graph_edges", false),
    ];

    // A UUID can legitimately exist in more than one scanned table (the lookup is a
    // text-prefix range across independent tables, not a substrate-exclusive lookup), so ids
    // already taken are skipped: one record hit twice must not read as two matches.
    let mut matches: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut reader = sql.reader().await?;
    for (table, has_deleted_at) in tables {
        let statement = crate::operations::resolve_prefix_statement(
            table,
            has_deleted_at,
            include_deleted,
            namespaces,
            lower,
            upper,
        );
        match reader.query_all(statement).await {
            Ok(rows) => {
                for row in rows {
                    if let Some(SqlValue::Text(id)) = row.columns.first().map(|col| &col.value) {
                        if seen.insert(id.clone()) {
                            matches.push(id.clone());
                        }
                    }
                }
            }
            Err(error) if !tables_required && is_missing_table(&error) => continue,
            Err(error) => return Err(error),
        }
        if matches.len() > 1 {
            break;
        }
    }
    Ok(matches)
}

fn is_missing_table(error: &StorageError) -> bool {
    error.to_string().contains("no such table")
}

/// A backend's core stores and the verbs whose every storage path they serve. Clones share all
/// three, including the count of touches made outside a dispatch.
#[derive(Clone)]
pub struct CoreStoreBinding {
    backend: &'static str,
    stores: Arc<dyn CoreStores>,
    served_verbs: Arc<HashSet<String>>,
    touches_outside_dispatch: Arc<AtomicU64>,
    /// Every touch, from any task or thread.
    touches_total: Arc<AtomicU64>,
    /// Touches made since sealing that no dispatch has yet refused for.
    touches_held: Arc<AtomicU64>,
    sealed: Arc<AtomicBool>,
}

impl fmt::Debug for CoreStoreBinding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut served: Vec<&str> = self.served_verbs.iter().map(String::as_str).collect();
        served.sort_unstable();
        f.debug_struct("CoreStoreBinding")
            .field("backend", &self.backend)
            .field("served_verbs", &served)
            .field(
                "touches_outside_dispatch",
                &self.local_touches_outside_dispatch(),
            )
            .finish_non_exhaustive()
    }
}

impl CoreStoreBinding {
    /// Bind `stores`, named `backend` in refusals, serving exactly `served_verbs`.
    pub fn new<I, S>(backend: &'static str, stores: Arc<dyn CoreStores>, served_verbs: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            backend,
            stores,
            served_verbs: Arc::new(served_verbs.into_iter().map(Into::into).collect()),
            touches_outside_dispatch: Arc::new(AtomicU64::new(0)),
            touches_total: Arc::new(AtomicU64::new(0)),
            touches_held: Arc::new(AtomicU64::new(0)),
            sealed: Arc::new(AtomicBool::new(false)),
        }
    }

    /// The backend's name, as refusals give it.
    pub fn backend(&self) -> &'static str {
        self.backend
    }

    /// Whether `verb` is dispatched while this binding is in place.
    pub fn serves(&self, verb: &str) -> bool {
        self.served_verbs.contains(verb)
    }

    /// The verbs dispatched while this binding is in place, sorted.
    pub fn served_verbs(&self) -> Vec<&str> {
        let mut served: Vec<&str> = self.served_verbs.iter().map(String::as_str).collect();
        served.sort_unstable();
        served
    }

    /// Whether the bound stores refuse every write.
    pub fn read_only(&self) -> bool {
        self.stores.read_only()
    }

    /// Touches of the runtime's own SQLite backend made outside any dispatch since this binding
    /// was made.
    pub fn local_touches_outside_dispatch(&self) -> u64 {
        self.touches_outside_dispatch.load(Ordering::Relaxed)
    }

    /// Seal the binding once boot is done; a registry seals the bindings it is built with.
    /// From then on every touch logs at error and is held until a dispatch on this binding
    /// refuses for it, whichever task or thread made it.
    pub fn seal(&self) {
        self.sealed.store(true, Ordering::SeqCst);
    }

    /// Whether [`Self::seal`] has run on this binding or a clone of it.
    pub fn is_sealed(&self) -> bool {
        self.sealed.load(Ordering::SeqCst)
    }

    pub(crate) fn stores(&self) -> &Arc<dyn CoreStores> {
        &self.stores
    }

    /// Record one reach into the runtime's own SQLite backend, made at `site` while this binding
    /// is in place. Inside a bound dispatch it counts against that dispatch, which then refuses;
    /// outside one it counts on the binding.
    pub(crate) fn record_local_touch(&self, site: &'static str) {
        self.touches_total.fetch_add(1, Ordering::SeqCst);
        let sealed = self.is_sealed();
        if sealed {
            self.touches_held.fetch_add(1, Ordering::SeqCst);
        }
        let in_dispatch = DISPATCH_TOUCHES
            .try_with(|touches| touches.set(touches.get().saturating_add(1)))
            .is_ok();
        if !in_dispatch {
            self.touches_outside_dispatch
                .fetch_add(1, Ordering::Relaxed);
        }
        if in_dispatch || sealed {
            tracing::error!(
                backend = self.backend,
                site,
                in_dispatch,
                "the runtime's own SQLite backend was reached while a core store was bound"
            );
        } else {
            tracing::debug!(
                backend = self.backend,
                site,
                "the runtime's own SQLite backend was reached before the binding was sealed"
            );
        }
    }
}

impl crate::KhiveRuntime {
    /// The bound stores' text index for `corpus`, or `None` when no binding is in place or its
    /// stores keep no such index, so the caller reads the runtime's own backend.
    pub(crate) fn bound_text(&self, corpus: &str) -> StorageResult<Option<Arc<dyn TextSearch>>> {
        match self.core_store_binding() {
            Some(binding) => binding.stores().text(corpus),
            None => Ok(None),
        }
    }

    /// The bound stores' vectors of `model_name` at `dimensions` in `namespace`, or `None` when no
    /// binding is in place or its stores keep no vectors, so the caller reads the runtime's own
    /// backend.
    pub(crate) fn bound_vectors(
        &self,
        model_name: &str,
        dimensions: usize,
        namespace: &str,
    ) -> StorageResult<Option<Arc<dyn VectorStore>>> {
        match self.core_store_binding() {
            Some(binding) => binding.stores().vectors(
                &crate::config::sanitize_key(model_name),
                model_name,
                dimensions,
                namespace,
            ),
            None => Ok(None),
        }
    }
}

/// The bindings a registry applies to its packs' verbs. A pack named in `by_pack` takes its own
/// entry, where `None` says the pack runs on a SQLite backend and dispatches unrestricted; every
/// other pack takes the registry-wide binding, if any. A runtime whose packs sit on different
/// backends names every pack, so the registry-wide binding of one backend never governs a pack
/// on another.
#[derive(Clone, Debug, Default)]
pub(crate) struct RegistryBindings {
    every_pack: Option<CoreStoreBinding>,
    by_pack: HashMap<String, Option<CoreStoreBinding>>,
}

impl RegistryBindings {
    pub(crate) fn new(
        every_pack: Option<CoreStoreBinding>,
        by_pack: HashMap<String, Option<CoreStoreBinding>>,
    ) -> Self {
        Self {
            every_pack,
            by_pack,
        }
    }

    /// Seal every binding this registry applies.
    pub(crate) fn seal_all(&self) {
        for binding in self
            .every_pack
            .iter()
            .chain(self.by_pack.values().flatten())
        {
            binding.seal();
        }
    }

    /// Whether no binding governs any pack.
    pub(crate) fn is_unbound(&self) -> bool {
        self.every_pack.is_none() && self.by_pack.values().all(Option::is_none)
    }

    /// The binding that governs the verbs of `pack`, or of a verb no pack owns.
    pub(crate) fn for_pack(&self, pack: Option<&str>) -> Option<&CoreStoreBinding> {
        match pack.and_then(|name| self.by_pack.get(name)) {
            Some(own) => own.as_ref(),
            None => self.every_pack.as_ref(),
        }
    }
}

/// The touches of the runtime's own SQLite backend one bound dispatch has to answer for.
#[derive(Debug, Clone, Copy)]
pub(crate) struct DispatchTouches {
    /// Touches on the binding while the dispatch ran, plus those held from before it.
    touches: u64,
    /// Of those, the ones made on the dispatch's own task.
    attributed: u64,
}

impl DispatchTouches {
    /// The refusal that replaces the dispatch's outcome, if it has any touch to answer for.
    pub(crate) fn refusal(
        &self,
        binding: &CoreStoreBinding,
        verb: &str,
    ) -> Option<crate::RuntimeError> {
        (self.touches > 0).then(|| crate::RuntimeError::BackendTouched {
            backend: binding.backend().to_owned(),
            verb: verb.to_owned(),
            touches: self.touches,
            attributed: self.attributed,
        })
    }
}

/// Run `future` as one dispatch on `binding` and return its output with the touches it has to
/// answer for. Two counts decide it. The task-local count takes the touches made on the
/// dispatch's own task; the binding's own counter takes every touch from any task or thread
/// while the dispatch ran, so a handler that reaches the backend inside `tokio::spawn` or
/// `spawn_blocking` is caught too. A touch on a sealed binding made between dispatches (a
/// detached task finishing late) is held and refused by the next dispatch on the binding. A
/// concurrent dispatch on the same binding is refused as well when another dispatch touches
/// during its run; the refusal says so. A dispatch nested inside another adds its own-task
/// touches to the outer one, so a handler that swallows a nested refusal still refuses.
pub(crate) async fn watch_local_touches<F: Future>(
    binding: &CoreStoreBinding,
    future: F,
) -> (F::Output, DispatchTouches) {
    let before = binding.touches_total.load(Ordering::SeqCst);
    let (output, attributed) = DISPATCH_TOUCHES
        .scope(Cell::new(0), async move {
            let output = future.await;
            (output, DISPATCH_TOUCHES.with(Cell::get))
        })
        .await;
    let _ = DISPATCH_TOUCHES.try_with(|outer| outer.set(outer.get().saturating_add(attributed)));
    let during = binding
        .touches_total
        .load(Ordering::SeqCst)
        .saturating_sub(before);
    let held = binding.touches_held.swap(0, Ordering::SeqCst);
    let touches = during.max(held).max(attributed);
    (
        output,
        DispatchTouches {
            touches,
            attributed,
        },
    )
}

#[cfg(test)]
#[path = "core_stores_tests.rs"]
mod tests;
