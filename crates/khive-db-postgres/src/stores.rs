//! The storage traits over one Postgres store (ADR-228 slice 1).
//!
//! [`PostgresStores`] shares one [`PostgresStore`] among the callers of a runtime. Callers take
//! turns on its client and each operation runs in a transaction of its own, so nothing is kept
//! between operations and the store still works through a transaction-mode pooler. Each trait is
//! implemented in its own file (`entity.rs`, `note.rs`, `graph.rs`, `event.rs`). An operation
//! this backend does not serve yet refuses with [`StorageError::Unsupported`] before any
//! statement runs.

use std::fmt;
use std::sync::Arc;

use khive_storage::{StorageCapability, StorageError};
use tokio::sync::{Mutex, MutexGuard};

use crate::schema::quote_ident;
use crate::store::{OpenMode, PostgresStore};

/// The message of every refusal of an operation the Postgres backend does not serve yet.
pub(crate) const UNSERVED: &str = "the Postgres backend does not serve this operation yet";

/// The storage traits over one Postgres store. Clones share the store.
#[derive(Clone)]
pub struct PostgresStores {
    store: Arc<Mutex<PostgresStore>>,
    schema: Arc<str>,
    mode: OpenMode,
    identity: Arc<str>,
    namespace: Option<Arc<str>>,
}

impl fmt::Debug for PostgresStores {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PostgresStores")
            .field("identity", &self.identity)
            .field("mode", &self.mode)
            .finish_non_exhaustive()
    }
}

impl PostgresStores {
    /// Serve the storage traits over `store`, in the mode it was opened in.
    pub fn new(store: PostgresStore) -> Self {
        Self {
            schema: quote_ident(store.schema()).into(),
            mode: store.mode(),
            identity: store.identity().into(),
            store: Arc::new(Mutex::new(store)),
            namespace: None,
        }
    }

    /// A clone sharing the same store, scoped to `namespace`.
    pub fn scoped(&self, namespace: &str) -> Self {
        let mut clone = self.clone();
        clone.namespace = Some(namespace.into());
        clone
    }

    /// The namespace scope on this handle, if set.
    pub fn namespace(&self) -> Option<&str> {
        self.namespace.as_deref()
    }

    pub fn mode(&self) -> OpenMode {
        self.mode
    }

    /// What tells this store apart from another, as [`PostgresStore::identity`] gives it.
    pub fn identity(&self) -> &str {
        &self.identity
    }

    /// The store, held by this caller until the guard drops.
    pub(crate) async fn store(&self) -> MutexGuard<'_, PostgresStore> {
        self.store.lock().await
    }

    /// `name` qualified with the store's schema, quoted.
    pub(crate) fn table(&self, name: &str) -> String {
        format!("{}.{name}", self.schema)
    }
}

/// The refusal of `operation`, which the Postgres backend does not serve yet. No statement runs.
pub(crate) fn unserved(capability: StorageCapability, operation: &'static str) -> StorageError {
    StorageError::Unsupported {
        capability,
        operation: operation.into(),
        message: UNSERVED.to_owned(),
    }
}
