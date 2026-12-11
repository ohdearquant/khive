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
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use khive_storage::{EntityStore, EventStore, GraphStore, NoteStore, SqlAccess, StorageResult};

tokio::task_local! {
    /// Touches of the runtime's own SQLite backend made inside the bound dispatch running on
    /// this task.
    static DISPATCH_TOUCHES: Cell<u64>;
}

/// The core stores of one backend, each scoped to a namespace on request.
pub trait CoreStores: Send + Sync + 'static {
    fn entities(&self, namespace: &str) -> StorageResult<Arc<dyn EntityStore>>;
    fn graph(&self, namespace: &str) -> StorageResult<Arc<dyn GraphStore>>;
    fn notes(&self, namespace: &str) -> StorageResult<Arc<dyn NoteStore>>;
    fn events(&self, namespace: &str) -> StorageResult<Arc<dyn EventStore>>;
    fn sql(&self) -> Arc<dyn SqlAccess>;
    /// Whether these stores refuse every write. A runtime bound to them reports this as its
    /// read-only state.
    fn read_only(&self) -> bool;
}

/// A backend's core stores and the verbs whose every storage path they serve. Clones share all
/// three, including the count of touches made outside a dispatch.
#[derive(Clone)]
pub struct CoreStoreBinding {
    backend: &'static str,
    stores: Arc<dyn CoreStores>,
    served_verbs: Arc<HashSet<String>>,
    touches_outside_dispatch: Arc<AtomicU64>,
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

    pub(crate) fn stores(&self) -> &Arc<dyn CoreStores> {
        &self.stores
    }

    /// Record one reach into the runtime's own SQLite backend, made at `site` while this binding
    /// is in place. Inside a bound dispatch it counts against that dispatch, which then refuses;
    /// outside one it counts on the binding.
    pub(crate) fn record_local_touch(&self, site: &'static str) {
        let in_dispatch = DISPATCH_TOUCHES
            .try_with(|touches| touches.set(touches.get().saturating_add(1)))
            .is_ok();
        if in_dispatch {
            tracing::error!(
                backend = self.backend,
                site,
                "a served verb reached the runtime's own SQLite backend"
            );
        } else {
            self.touches_outside_dispatch
                .fetch_add(1, Ordering::Relaxed);
            tracing::debug!(
                backend = self.backend,
                site,
                "the runtime's own SQLite backend was reached outside a dispatch"
            );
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

/// Run `future` as one bound dispatch and return its output with the number of touches of the
/// runtime's own SQLite backend it made. A dispatch nested inside another adds its touches to the
/// outer one as well, so a handler that swallows a nested refusal still refuses.
pub(crate) async fn count_local_touches<F: Future>(future: F) -> (F::Output, u64) {
    let (output, touches) = DISPATCH_TOUCHES
        .scope(Cell::new(0), async move {
            let output = future.await;
            (output, DISPATCH_TOUCHES.with(Cell::get))
        })
        .await;
    let _ = DISPATCH_TOUCHES.try_with(|outer| outer.set(outer.get().saturating_add(touches)));
    (output, touches)
}

#[cfg(test)]
#[path = "core_stores_tests.rs"]
mod tests;
