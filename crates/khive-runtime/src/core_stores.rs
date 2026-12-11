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

use std::collections::HashSet;
use std::fmt;
use std::sync::Arc;

use khive_storage::{EntityStore, EventStore, GraphStore, NoteStore, SqlAccess, StorageResult};

/// The core stores of one backend, each scoped to a namespace on request.
pub trait CoreStores: Send + Sync + 'static {
    fn entities(&self, namespace: &str) -> StorageResult<Arc<dyn EntityStore>>;
    fn graph(&self, namespace: &str) -> StorageResult<Arc<dyn GraphStore>>;
    fn notes(&self, namespace: &str) -> StorageResult<Arc<dyn NoteStore>>;
    fn events(&self, namespace: &str) -> StorageResult<Arc<dyn EventStore>>;
    fn sql(&self) -> Arc<dyn SqlAccess>;
}

/// A backend's core stores and the verbs whose every storage path they serve. Clones share both.
#[derive(Clone)]
pub struct CoreStoreBinding {
    backend: &'static str,
    stores: Arc<dyn CoreStores>,
    served_verbs: Arc<HashSet<String>>,
}

impl fmt::Debug for CoreStoreBinding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut served: Vec<&str> = self.served_verbs.iter().map(String::as_str).collect();
        served.sort_unstable();
        f.debug_struct("CoreStoreBinding")
            .field("backend", &self.backend)
            .field("served_verbs", &served)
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

    pub(crate) fn stores(&self) -> &Arc<dyn CoreStores> {
        &self.stores
    }
}

#[cfg(test)]
#[path = "core_stores_tests.rs"]
mod tests;
