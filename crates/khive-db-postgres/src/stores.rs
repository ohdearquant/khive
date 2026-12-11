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
use tokio_postgres::types::{ToSql, Type};
use tokio_postgres::{Client, Row};

use crate::schema::quote_ident;
use crate::store::{OpenMode, PostgresStore};
use crate::writer_claim::WriterClaimCell;

/// The message of every refusal of an operation the Postgres backend does not serve yet.
pub(crate) const UNSERVED: &str = "the Postgres backend does not serve this operation yet";

/// The storage traits over one Postgres store. Clones share the store.
#[derive(Clone)]
pub struct PostgresStores {
    store: Arc<Mutex<PostgresStore>>,
    schema: Arc<str>,
    schema_name: Arc<str>,
    mode: OpenMode,
    identity: Arc<str>,
    writer_claim: WriterClaimCell,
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
        let writer_claim = store.writer_claim().clone();
        Self {
            schema: quote_ident(store.schema()).into(),
            schema_name: store.schema().into(),
            mode: store.mode(),
            identity: store.identity().into(),
            store: Arc::new(Mutex::new(store)),
            writer_claim,
        }
    }

    pub(crate) fn from_parts(
        store: Arc<Mutex<PostgresStore>>,
        schema: Arc<str>,
        schema_name: Arc<str>,
        mode: OpenMode,
        identity: Arc<str>,
        writer_claim: WriterClaimCell,
    ) -> Self {
        Self {
            store,
            schema,
            schema_name,
            mode,
            identity,
            writer_claim,
        }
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
        let guard = self.store.lock().await;
        guard.roll_back_abandoned_transaction().await;
        guard
    }

    pub(crate) fn store_arc(&self) -> &Arc<Mutex<PostgresStore>> {
        &self.store
    }

    pub(crate) fn writer_claim(&self) -> &WriterClaimCell {
        &self.writer_claim
    }

    pub(crate) fn quoted_schema_arc(&self) -> Arc<str> {
        Arc::clone(&self.schema)
    }

    pub(crate) fn schema_name_arc(&self) -> Arc<str> {
        Arc::clone(&self.schema_name)
    }

    pub(crate) fn identity_arc(&self) -> Arc<str> {
        Arc::clone(&self.identity)
    }

    /// The double-quoted schema identifier.
    pub(crate) fn quoted_schema(&self) -> &str {
        &self.schema
    }

    /// The unquoted validated schema identifier.
    pub(crate) fn schema_name(&self) -> &str {
        &self.schema_name
    }

    /// `name` qualified with the quoted `schema`.
    pub(crate) fn table_for(quoted_schema: &str, name: &str) -> String {
        format!("{quoted_schema}.{name}")
    }
}

/// One open Postgres transaction: either a per-call [`tokio_postgres::Transaction`]
/// or the live transaction held by a [`crate::PgWriteUnit`].
pub(crate) struct PgTx<'a> {
    client: &'a Client,
}

impl<'a> PgTx<'a> {
    pub(crate) fn new(client: &'a Client) -> Self {
        Self { client }
    }

    pub(crate) fn client(&self) -> &'a Client {
        self.client
    }

    pub(crate) async fn query_typed(
        &self,
        statement: &str,
        params: &[(&(dyn ToSql + Sync), Type)],
    ) -> Result<Vec<Row>, tokio_postgres::Error> {
        self.client.query_typed(statement, params).await
    }

    pub(crate) async fn savepoint(
        &mut self,
        name: &'static str,
    ) -> Result<PgSavepoint<'_>, tokio_postgres::Error> {
        self.client
            .batch_execute(&format!("SAVEPOINT {name}"))
            .await?;
        Ok(PgSavepoint {
            client: self.client,
            name,
        })
    }
}

/// A named savepoint inside a [`PgTx`].
pub(crate) struct PgSavepoint<'a> {
    client: &'a Client,
    name: &'static str,
}

impl PgSavepoint<'_> {
    pub(crate) fn client(&self) -> &Client {
        self.client
    }

    pub(crate) async fn query_typed(
        &self,
        statement: &str,
        params: &[(&(dyn ToSql + Sync), Type)],
    ) -> Result<Vec<Row>, tokio_postgres::Error> {
        self.client.query_typed(statement, params).await
    }

    pub(crate) async fn commit(self) -> Result<(), tokio_postgres::Error> {
        self.client
            .batch_execute(&format!("RELEASE SAVEPOINT {}", self.name))
            .await
    }

    pub(crate) async fn rollback(self) -> Result<(), tokio_postgres::Error> {
        self.client
            .batch_execute(&format!(
                "ROLLBACK TO SAVEPOINT {}; RELEASE SAVEPOINT {}",
                self.name, self.name
            ))
            .await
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
