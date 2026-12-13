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
use crate::store::driver;
use crate::stores::{PgTx, PostgresStores};
use crate::writer_claim::begin_claimed_write_transaction;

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
    ///
    /// When the server answers `COMMIT` with an `ERROR` reply, the transaction did not commit and
    /// this returns that error after rolling back. When `COMMIT` gets no reply (the connection
    /// ends or fails first), or the reply is `FATAL` or `PANIC`, the transaction may or may not
    /// have committed: this returns [`StorageError::WriteOutcomeUnknown`] with a fixed cause,
    /// discards the connection, and claims no rollback. A caller reads the outcome back before
    /// writing again.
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
            Err(error) if commit_reply_confirms_rollback(&error) => {
                if !held.store.roll_back_abandoned_transaction().await {
                    let HeldUnit { store, _write_gate } = held;
                    store.discard();
                    drop(_write_gate);
                } else {
                    drop(held);
                }
                Err(driver(WRITE_UNIT_COMMIT)(error))
            }
            Err(_) => {
                // No reply came, or the reply ended the session, so nothing read on this
                // connection can say whether the commit landed. The connection is not reused, and
                // the error names no driver text.
                let HeldUnit { store, _write_gate } = held;
                store.discard();
                drop(_write_gate);
                Err(commit_outcome_unknown())
            }
        }
    }
}

/// Whether the server's reply to `COMMIT` confirms that the transaction rolled back.
///
/// Only an `ERROR` reply does: the server raises one during commit only before it writes the
/// commit record. A `FATAL` or `PANIC` reply can come after the commit record is durable, for
/// example when the backend is terminated while it waits for a synchronous standby, so it settles
/// nothing. A reply without a parsed severity settles nothing either.
fn commit_reply_confirms_rollback(error: &tokio_postgres::Error) -> bool {
    error.as_db_error().is_some_and(|reply| {
        reply.parsed_severity() == Some(tokio_postgres::error::Severity::Error)
    })
}

/// The outcome of a `COMMIT` that was sent and got no reply that settles it.
fn commit_outcome_unknown() -> StorageError {
    StorageError::WriteOutcomeUnknown {
        source: Box::new(std::io::Error::other(
            "COMMIT got no reply that settles its outcome",
        )),
    }
}

#[cfg(test)]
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
        let (store, write_gate) = self.store_for_write(WRITE_UNIT_BEGIN).await?.into_parts();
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
            begin_claimed_write_transaction(
                self.writer_claim(),
                &held.store,
                self.quoted_schema(),
                "START TRANSACTION ISOLATION LEVEL READ COMMITTED, READ WRITE; \
                 SET LOCAL search_path = pg_catalog",
                WRITE_UNIT_BEGIN,
                driver(WRITE_UNIT_BEGIN),
            )
            .await
        };
        if let Err(error) = begin_result {
            if let Some(held) = unit.guard.get_mut().take() {
                if held.store.has_abandoned_transaction() {
                    let HeldUnit { store, _write_gate } = held;
                    store.discard();
                    drop(_write_gate);
                } else {
                    drop(held);
                }
            }
            return Err(error);
        }
        Ok(unit)
    }
}
