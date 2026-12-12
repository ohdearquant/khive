//! The storage traits over a pooled Postgres store (ADR-228).
//!
//! [`PostgresStores`] owns a lazy bounded pool of [`PostgresStore`] connections for one schema of
//! one database. Each operation checks out a connection and runs in a transaction of its own, so
//! nothing is kept between operations and every connection works through a transaction-mode
//! pooler. Each trait is implemented in its own file (`entity.rs`, `note.rs`, `graph.rs`,
//! `event.rs`). An operation this backend does not serve yet refuses with
//! [`StorageError::Unsupported`] before any statement runs.

use std::fmt;
use std::ops::{Deref, DerefMut};
use std::sync::{Arc, Weak};
use std::time::Duration;

use khive_storage::{StorageCapability, StorageError, StorageResult};
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};
use tokio_postgres::types::{ToSql, Type};
use tokio_postgres::{Client, Row};

use crate::pool::{
    format_wait, PoolStatus, PooledStore, PostgresPool, DEFAULT_CHECKOUT_TIMEOUT, DEFAULT_POOL_CAP,
};
use crate::schema::quote_ident;
use crate::store::{check_writable, GuardedTransaction, OpenMode, PostgresStore};
use crate::writer_claim::WriterClaimCell;

/// The message of every refusal of an operation the Postgres backend does not serve yet.
pub(crate) const UNSERVED: &str = "the Postgres backend does not serve this operation yet";

/// The operation name reported when waiting for a handle's per-handle write gate times out.
pub(crate) const WRITE_GATE_WAIT: &str = "postgres_write_gate";

/// Checked-out connection paired with the handle's per-handle write gate and writer claim for one
/// per-call write.
///
/// Field declaration order guarantees `store` returns to the pool before `_write_gate` releases,
/// so a queued writer wakes after the connection is already idle.
pub(crate) struct PooledWriteStore {
    store: PooledStore,
    _write_gate: OwnedMutexGuard<()>,
    writer_claim: WriterClaimCell,
}

impl PooledWriteStore {
    pub(crate) fn into_parts(self) -> (PooledStore, OwnedMutexGuard<()>) {
        (self.store, self._write_gate)
    }

    /// A `READ COMMITTED` write transaction on this connection that checks the writer claim of
    /// the handle that checked it out. The connection itself carries no claim.
    pub(crate) async fn begin_write_transaction(
        &mut self,
        operation: &'static str,
    ) -> Result<GuardedTransaction<'_>, StorageError> {
        self.store
            .begin_write_transaction_claimed(Some(&self.writer_claim), operation)
            .await
    }
}

impl Deref for PooledWriteStore {
    type Target = PostgresStore;

    fn deref(&self) -> &Self::Target {
        &self.store
    }
}

impl DerefMut for PooledWriteStore {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.store
    }
}

pub(crate) fn write_gate_timeout_error(wait: Duration) -> StorageError {
    StorageError::Pool {
        operation: WRITE_GATE_WAIT.into(),
        message: format!(
            "postgres write gate busy: timed out after {} waiting for another write on this handle to finish",
            format_wait(wait)
        ),
    }
}

/// The storage traits over a pooled Postgres store. Clones share the pool, write gate, and writer
/// claim.
#[derive(Clone)]
pub struct PostgresStores {
    pool: PostgresPool,
    write_gate: Arc<AsyncMutex<()>>,
    checkout_timeout: Duration,
    schema: Arc<str>,
    schema_name: Arc<str>,
    mode: OpenMode,
    identity: Arc<str>,
    writer_claim: WriterClaimCell,
    namespace: Option<Arc<str>>,
}

impl fmt::Debug for PostgresStores {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PostgresStores")
            .field("identity", &self.identity)
            .field("mode", &self.mode)
            .field("pool", &self.pool.status())
            .finish_non_exhaustive()
    }
}

impl PostgresStores {
    /// Serve the storage traits over `store`, in the mode it was opened in, with the default pool
    /// cap of 4 connections opened lazily and a 30-second checkout timeout.
    pub fn new(store: PostgresStore) -> Self {
        Self::with_pool_cap(store, DEFAULT_POOL_CAP)
    }

    /// Serve the storage traits over `store`, in the mode it was opened in, with a pool cap of
    /// `cap` connections opened lazily (minimum 1; values below 1 are raised to 1) and a
    /// 30-second checkout timeout.
    pub fn with_pool_cap(store: PostgresStore, cap: usize) -> Self {
        let schema_name = store.schema().to_owned();
        let mode = store.mode();
        let identity = store.identity().to_owned();
        Self::from_pool(PostgresPool::new(store, cap), &schema_name, mode, &identity)
    }

    /// Serve the storage traits for the binding `schema_name`, `mode` and `identity` over `pool`,
    /// which other bindings may share. The binding has a write gate and a writer claim of its
    /// own, and a 30-second checkout timeout.
    pub(crate) fn from_pool(
        pool: PostgresPool,
        schema_name: &str,
        mode: OpenMode,
        identity: &str,
    ) -> Self {
        Self {
            pool,
            write_gate: Arc::new(AsyncMutex::new(())),
            checkout_timeout: DEFAULT_CHECKOUT_TIMEOUT,
            schema: quote_ident(schema_name).into(),
            schema_name: schema_name.into(),
            mode,
            identity: identity.into(),
            writer_claim: WriterClaimCell::new(),
            namespace: None,
        }
    }

    /// Share the pool, write gate and claim. Writers split one wait of `timeout` between
    /// the gate and a pool permit. Reads can use the entire wait for the permit.
    pub fn with_checkout_timeout(&self, timeout: Duration) -> Self {
        let mut handle = self.clone();
        handle.checkout_timeout = timeout;
        handle
    }

    /// Report the pool's current open, idle, and cap connection counts.
    pub fn pool_status(&self) -> PoolStatus {
        self.pool.status()
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn from_parts(
        pool: PostgresPool,
        write_gate: Arc<AsyncMutex<()>>,
        checkout_timeout: Duration,
        schema: Arc<str>,
        schema_name: Arc<str>,
        mode: OpenMode,
        identity: Arc<str>,
        writer_claim: WriterClaimCell,
    ) -> Self {
        Self {
            pool,
            write_gate,
            checkout_timeout,
            schema,
            schema_name,
            mode,
            identity,
            writer_claim,
            namespace: None,
        }
    }

    /// A handle sharing the same pool, write gate, and writer claim, scoped to `namespace`.
    pub fn scoped(&self, namespace: &str) -> Self {
        let mut handle = self.clone();
        handle.namespace = Some(namespace.into());
        handle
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

    /// Check out a pooled connection dressed in this handle's binding, waiting at most this
    /// handle's checkout timeout.
    pub(crate) async fn store(&self) -> StorageResult<PooledStore> {
        self.checkout(self.checkout_timeout).await
    }

    async fn checkout(&self, wait: Duration) -> StorageResult<PooledStore> {
        self.pool
            .checkout(wait, &self.schema_name, self.mode, &self.identity)
            .await
    }

    /// Acquire this handle's per-handle write gate, waiting at most `self.checkout_timeout`.
    ///
    /// Serializes writes (`write_unit()` and per-call writes) on one [`PostgresStores`] handle
    /// without blocking reads or writer-claim operations.
    pub(crate) async fn acquire_write_gate(&self) -> StorageResult<OwnedMutexGuard<()>> {
        match Arc::clone(&self.write_gate).try_lock_owned() {
            Ok(guard) => Ok(guard),
            Err(_) => tokio::time::timeout(
                self.checkout_timeout,
                Arc::clone(&self.write_gate).lock_owned(),
            )
            .await
            .map_err(|_| write_gate_timeout_error(self.checkout_timeout)),
        }
    }

    /// Check read-only mode and that this handle holds an active writer claim, take this handle's
    /// write gate, and check out a pooled connection for one per-call write operation.
    ///
    /// Refuses before waiting on the write gate, checking out a connection, or sending any
    /// statement to the server when the store is read-only or when its writer claim is untaken or
    /// lost.
    pub(crate) async fn store_for_write(
        &self,
        operation: &'static str,
    ) -> StorageResult<PooledWriteStore> {
        check_writable(self.mode, operation)?;
        let _ = self.writer_claim.prepare_write_check(operation)?;
        let start = tokio::time::Instant::now();
        let write_gate = self.acquire_write_gate().await?;
        let _ = self.writer_claim.prepare_write_check(operation)?;
        let wait = self.checkout_timeout.saturating_sub(start.elapsed());
        let store = self.checkout(wait).await?;
        Ok(PooledWriteStore {
            store,
            _write_gate: write_gate,
            writer_claim: self.writer_claim.clone(),
        })
    }

    pub(crate) fn pool(&self) -> &PostgresPool {
        &self.pool
    }

    pub(crate) fn write_gate_downgrade(&self) -> Weak<AsyncMutex<()>> {
        Arc::downgrade(&self.write_gate)
    }

    pub(crate) fn checkout_timeout(&self) -> Duration {
        self.checkout_timeout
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

    /// `name` qualified with this store's schema, quoted.
    pub(crate) fn table(&self, name: &str) -> String {
        Self::table_for(&self.schema, name)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_gate_timeout_error_names_operation_and_wait() {
        let err = write_gate_timeout_error(Duration::from_millis(250));
        match err {
            StorageError::Pool { operation, message } => {
                assert_eq!(operation, WRITE_GATE_WAIT);
                assert!(message.contains("write gate"), "{message}");
                assert!(message.contains("250ms"), "{message}");
            }
            other => panic!("expected Pool error, got {other:?}"),
        }
    }
}
