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
