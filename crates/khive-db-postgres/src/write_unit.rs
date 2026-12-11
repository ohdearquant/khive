//! A multi-operation write transaction over one [`PostgresStores`] handle.
//!
//! [`PgWriteUnit`] holds the store's connection lock and an open `READ COMMITTED` read-write
//! transaction with `SET LOCAL search_path = pg_catalog` until [`PgWriteUnit::commit`] is called.
//! Dropping the unit without committing rolls the transaction back: on the current runtime when
//! there is one, otherwise by the next caller that takes the store lock, before it uses the client.

use std::fmt;
use std::sync::Arc;

use khive_storage::{StorageError, StorageResult};
use tokio::sync::{Mutex, MutexGuard, OwnedMutexGuard};

use crate::store::{check_writable, driver, PostgresStore};
use crate::stores::{PgTx, PostgresStores};

const WRITE_UNIT_BEGIN: &str = "write_unit";
const WRITE_UNIT_COMMIT: &str = "write_unit_commit";

/// An open read-write transaction over a [`PostgresStores`], holding its single connection lock
/// until [`Self::commit`] completes or the unit is dropped.
///
/// The transaction starts with `SET LOCAL search_path = pg_catalog`, so every statement run
/// through the unit must reference schema-qualified relations. Both core storage trait calls
/// (`EntityStore`, `NoteStore`, `GraphStore`, `EventStore`) and registered owner statements
/// (`execute_owned`, `query_owned`) share this transaction and commit or roll back together.
///
/// Dropping a `PgWriteUnit` without calling [`Self::commit`] rolls the transaction back. Because
/// [`PostgresStores`] shares one connection without a pool, any concurrent call on the same
/// [`PostgresStores`] (including another [`PostgresStores::write_unit`]) waits until this unit
/// commits or its rollback finishes.
pub struct PgWriteUnit<'a> {
    stores: &'a PostgresStores,
    guard: Mutex<Option<OwnedMutexGuard<PostgresStore>>>,
}

impl fmt::Debug for PgWriteUnit<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PgWriteUnit")
            .field("identity", &self.stores.identity())
            .finish_non_exhaustive()
    }
}

impl Drop for PgWriteUnit<'_> {
    fn drop(&mut self) {
        if let Some(guard) = self.guard.get_mut().take() {
            // Marked first: if no runtime is current, or the spawned task never runs, the next
            // caller to take the store lock rolls the transaction back before using the client.
            guard.mark_abandoned_transaction();
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    guard.roll_back_abandoned_transaction().await;
                    drop(guard);
                });
            }
        }
    }
}

pub(crate) struct UnitTxGuard<'a> {
    guard: MutexGuard<'a, Option<OwnedMutexGuard<PostgresStore>>>,
}

impl UnitTxGuard<'_> {
    pub(crate) fn tx(&mut self, operation: &'static str) -> StorageResult<PgTx<'_>> {
        let store = self
            .guard
            .as_ref()
            .ok_or_else(|| StorageError::Transaction {
                operation: operation.into(),
                message: "write unit transaction is no longer active".to_owned(),
            })?;
        Ok(PgTx::new(store.client()))
    }
}

impl<'a> PgWriteUnit<'a> {
    pub(crate) fn stores(&self) -> &'a PostgresStores {
        self.stores
    }

    pub(crate) fn quoted_schema(&self) -> &str {
        self.stores.quoted_schema()
    }

    pub(crate) async fn lock_tx(&self) -> UnitTxGuard<'_> {
        UnitTxGuard {
            guard: self.guard.lock().await,
        }
    }

    /// Commit the unit's transaction and release the store lock.
    pub async fn commit(mut self) -> StorageResult<()> {
        let guard = self
            .guard
            .get_mut()
            .take()
            .ok_or_else(|| StorageError::Transaction {
                operation: WRITE_UNIT_COMMIT.into(),
                message: "write unit transaction is no longer active".to_owned(),
            })?;
        guard
            .client()
            .batch_execute("COMMIT")
            .await
            .map_err(driver(WRITE_UNIT_COMMIT))?;
        drop(guard);
        Ok(())
    }
}

impl PostgresStores {
    /// Open a multi-operation write unit over this store.
    ///
    /// Takes the store's connection lock, starts a `READ COMMITTED` read-write transaction, and
    /// runs `SET LOCAL search_path = pg_catalog`. Both lock and transaction stay held until
    /// [`PgWriteUnit::commit`] completes; dropping the unit without committing rolls back the
    /// transaction.
    ///
    /// On a store opened [`crate::OpenMode::ReadOnly`], this refuses with
    /// [`StorageError::Unsupported`] before acquiring the lock or sending `BEGIN`.
    ///
    /// Concurrency: [`PostgresStores`] owns a single connection without a client pool, so a
    /// second `write_unit()` call on the same handle (or a clone of it) waits until the active
    /// unit commits or finishes rolling back.
    pub async fn write_unit(&self) -> StorageResult<PgWriteUnit<'_>> {
        check_writable(self.mode(), WRITE_UNIT_BEGIN)?;
        let guard = Arc::clone(self.store_arc()).lock_owned().await;
        guard.roll_back_abandoned_transaction().await;
        let mut unit = PgWriteUnit {
            stores: self,
            guard: Mutex::new(Some(guard)),
        };
        let begin_result = {
            let store = unit
                .guard
                .get_mut()
                .as_ref()
                .expect("write unit guard initialized");
            store
                .client()
                .batch_execute(
                    "START TRANSACTION ISOLATION LEVEL READ COMMITTED, READ WRITE; \
                     SET LOCAL search_path = pg_catalog",
                )
                .await
        };
        if let Err(error) = begin_result {
            if let Some(guard) = unit.guard.get_mut().take() {
                let _ = guard.client().batch_execute("ROLLBACK").await;
                drop(guard);
            }
            return Err(driver(WRITE_UNIT_BEGIN)(error));
        }
        Ok(unit)
    }
}
