//! A multi-operation write transaction over one [`PostgresStores`] handle.
//!
//! [`PgWriteUnit`] holds the handle's per-handle write gate, one checked-out connection from the
//! handle's pool, and an open `READ COMMITTED` read-write transaction with
//! `SET LOCAL search_path = pg_catalog` until [`PgWriteUnit::commit`] is called. Other writes on
//! the same handle (another `write_unit()` or a per-call write) wait on the write gate; reads and
//! writer-claim operations (including background renewal) proceed concurrently on other pooled
//! connections. Dropping the unit without committing rolls the transaction back: on the current
//! runtime when there is one, otherwise by the pool before the next checkout hands out that
//! connection.

use std::fmt;

use khive_storage::{StorageError, StorageResult};
use tokio::sync::{Mutex, MutexGuard, OwnedMutexGuard};

use crate::pool::PooledStore;
use crate::store::{check_writable, driver};
use crate::stores::{PgTx, PostgresStores};
use crate::writer_claim::{verify_writer_claim_in_tx, writer_claim_lost_error};

const WRITE_UNIT_BEGIN: &str = "write_unit";
const WRITE_UNIT_COMMIT: &str = "write_unit_commit";

/// Resources held for the lifetime of an open [`PgWriteUnit`].
///
/// Field declaration order guarantees `store` returns to the pool before `_write_gate` releases,
/// so a queued writer wakes after the connection is already idle.
struct HeldUnit {
    store: PooledStore,
    _write_gate: OwnedMutexGuard<()>,
}

/// An open read-write transaction over a [`PostgresStores`], holding the handle's write gate and
/// one checked-out connection from the handle's pool until [`Self::commit`] completes or the unit
/// is dropped.
///
/// The transaction starts with `SET LOCAL search_path = pg_catalog`, so every statement run
/// through the unit must reference schema-qualified relations. Both core storage trait calls
/// (`EntityStore`, `NoteStore`, `GraphStore`, `EventStore`) and registered owner statements
/// (`execute_owned`, `query_owned`) share this transaction and commit or roll back together.
///
/// Dropping a `PgWriteUnit` without calling [`Self::commit`] rolls the transaction back. While a
/// unit is open, other writes on the same handle wait on the write gate, while reads and
/// writer-claim operations (including background renewal) proceed on other connections from the
/// pool.
pub struct PgWriteUnit<'a> {
    stores: &'a PostgresStores,
    guard: Mutex<Option<HeldUnit>>,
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
        if let Some(held) = self.guard.get_mut().take() {
            // Marked first: if no runtime is current, or the spawned task never runs or is
            // cancelled mid-rollback, the pool heals (or discards) this connection before handing
            // it to the next caller.
            held.store.mark_abandoned_transaction();
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    if !held.store.roll_back_abandoned_transaction().await {
                        let HeldUnit { store, _write_gate } = held;
                        store.discard();
                        drop(_write_gate);
                    } else {
                        drop(held);
                    }
                });
            }
            // With no current runtime, `held` drops here: `store` returns to the pool marked
            // abandoned, and `_write_gate` releases immediately after.
        }
    }
}

pub(crate) struct UnitTxGuard<'a> {
    guard: MutexGuard<'a, Option<HeldUnit>>,
}

impl UnitTxGuard<'_> {
    pub(crate) fn tx(&mut self, operation: &'static str) -> StorageResult<PgTx<'_>> {
        let held = self
            .guard
            .as_ref()
            .ok_or_else(|| StorageError::Transaction {
                operation: operation.into(),
                message: "write unit transaction is no longer active".to_owned(),
            })?;
        Ok(PgTx::new(held.store.client()))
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

    /// Commit the unit's transaction, return its connection to the pool, and release the write
    /// gate.
    pub async fn commit(mut self) -> StorageResult<()> {
        let held = self
            .guard
            .get_mut()
            .take()
            .ok_or_else(|| StorageError::Transaction {
                operation: WRITE_UNIT_COMMIT.into(),
                message: "write unit transaction is no longer active".to_owned(),
            })?;
        // Mark before awaiting COMMIT so dropping this future at any await point returns the
        // connection marked abandoned and the pool heals or discards it at next checkout. Keep
        // `held` intact across awaits so `store` always drops before `_write_gate`.
        held.store.mark_abandoned_transaction();
        match held.store.client().batch_execute("COMMIT").await {
            Ok(()) => {
                held.store.clear_abandoned_transaction();
                drop(held);
                Ok(())
            }
            Err(error) => {
                if !held.store.roll_back_abandoned_transaction().await {
                    let HeldUnit { store, _write_gate } = held;
                    store.discard();
                    drop(_write_gate);
                } else {
                    drop(held);
                }
                Err(driver(WRITE_UNIT_COMMIT)(error))
            }
        }
    }
}

pub(crate) async fn rollback_unit(unit: &mut PgWriteUnit<'_>) {
    if let Some(held) = unit.guard.get_mut().take() {
        held.store.mark_abandoned_transaction();
        if !held.store.roll_back_abandoned_transaction().await {
            let HeldUnit { store, _write_gate } = held;
            store.discard();
            drop(_write_gate);
        } else {
            drop(held);
        }
    }
}

impl PostgresStores {
    /// Open a multi-operation write unit over this store.
    ///
    /// Takes the handle's per-handle write gate, checks out one connection from the pool, starts a
    /// `READ COMMITTED` read-write transaction, and runs `SET LOCAL search_path = pg_catalog`.
    /// This handle must hold a writer claim: while its status is [`crate::WriterClaimStatus::None`]
    /// or [`crate::WriterClaimStatus::Lost`], this refuses before waiting on the write gate,
    /// checking out a connection, or sending `BEGIN`. With a held claim, the transaction verifies
    /// the claim before returning the unit: locking an unexpired own row `FOR KEY SHARE`, or
    /// renewing an expired own row in place in the same transaction. If the claim row is missing
    /// or held by another holder, the transaction is rolled back, the claim is marked lost, and
    /// this refuses.
    ///
    /// The write gate, checked-out connection, and transaction stay held until
    /// [`PgWriteUnit::commit`] completes; dropping the unit without committing rolls back the
    /// transaction and releases the gate.
    ///
    /// On a store opened [`crate::OpenMode::ReadOnly`], this refuses with
    /// [`StorageError::Unsupported`] before waiting on the write gate, checking out a connection,
    /// or sending `BEGIN`.
    ///
    /// Concurrency: one handle admits one writer at a time via the per-handle write gate, so other
    /// `write_unit()` calls and per-call writes on the same handle wait for this unit to finish.
    /// Reads and writer-claim operations (including background renewal) never take the write gate
    /// and proceed concurrently on other connections from the pool.
    pub async fn write_unit(&self) -> StorageResult<PgWriteUnit<'_>> {
        check_writable(self.mode(), WRITE_UNIT_BEGIN)?;
        let _ = self.writer_claim().prepare_write_check(WRITE_UNIT_BEGIN)?;
        let write_gate = self.acquire_write_gate().await?;
        let (project, holder, lease) = self.writer_claim().prepare_write_check(WRITE_UNIT_BEGIN)?;
        let store = self.store().await?;
        let mut unit = PgWriteUnit {
            stores: self,
            guard: Mutex::new(Some(HeldUnit {
                store,
                _write_gate: write_gate,
            })),
        };
        let begin_result = {
            let held = unit
                .guard
                .get_mut()
                .as_ref()
                .expect("write unit guard initialized");
            held.store
                .client()
                .batch_execute(
                    "START TRANSACTION ISOLATION LEVEL READ COMMITTED, READ WRITE; \
                     SET LOCAL search_path = pg_catalog",
                )
                .await
        };
        if let Err(error) = begin_result {
            rollback_unit(&mut unit).await;
            return Err(driver(WRITE_UNIT_BEGIN)(error));
        }
        let check_result = {
            let held = unit
                .guard
                .get_mut()
                .as_ref()
                .expect("write unit guard initialized");
            verify_writer_claim_in_tx(
                held.store.client(),
                self.quoted_schema(),
                &project,
                &holder,
                lease,
                WRITE_UNIT_BEGIN,
            )
            .await
        };
        match check_result {
            Ok(true) => {}
            Ok(false) => {
                rollback_unit(&mut unit).await;
                self.writer_claim().mark_lost(&project, &holder);
                return Err(writer_claim_lost_error(WRITE_UNIT_BEGIN, &project));
            }
            Err(error) => {
                rollback_unit(&mut unit).await;
                return Err(error);
            }
        }
        Ok(unit)
    }
}
