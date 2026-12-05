//! Bounded notes initialization shared by eager and explicitly async acquisition.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use khive_storage::{RequestReadContext, StorageCapability, StorageError};

use super::StoreSchemaGate;
use crate::error::SqliteError;
use crate::pool::ConnectionPool;
use crate::stores::note;
use crate::WriteClassContext;

const MAX_ATTEMPTS: usize = 2;

#[derive(Default)]
pub(super) struct Attempts {
    pub(super) started: usize,
    last_failure: Option<String>,
}

#[derive(Clone)]
pub(super) struct NotesInit {
    pub(super) pool: Arc<ConnectionPool>,
    pub(super) schema: Arc<StoreSchemaGate>,
    pub(super) successes: Arc<AtomicUsize>,
    pub(super) attempts: Arc<parking_lot::Mutex<Attempts>>,
    pub(super) admission: Arc<tokio::sync::Semaphore>,
}

impl NotesInit {
    fn ready(&self) -> bool {
        self.pool.config().read_only
            || (self.schema.ready.load(Ordering::Acquire)
                && self.successes.load(Ordering::Acquire) != 0)
    }

    fn async_ready(&self) -> bool {
        self.ready() && !self.pool.writer_task_needs_initialization()
    }

    pub(super) fn ensure_sync(&self) -> Result<(), SqliteError> {
        let context = khive_storage::capture_request_read_context();
        // Existing synchronous constructors opt into request cancellation only
        // through the explicit store-acquisition scope.
        let request_aware = context.store_acquisition_operation().is_some();
        let context = if request_aware {
            context
        } else {
            RequestReadContext::default()
        };
        self.ensure_blocking(&context, request_aware)
    }

    pub(super) async fn ensure_async(&self) -> Result<(), SqliteError> {
        if self.async_ready() {
            return Ok(());
        }
        // Dropping the caller stops admission that has not started. An admitted
        // schema/repair unit finishes on the blocking thread and keeps its result.
        let (lifetime, cancellation) = tokio::sync::watch::channel(false);
        let this = self.clone();
        let class = WriteClassContext::capture();
        let result = khive_storage::scope_request_read_cancellation(cancellation, async move {
            let context = khive_storage::capture_request_read_context();
            let operation = context.store_acquisition_operation().unwrap_or("notes");
            let permit = khive_storage::await_request_read_phase(
                operation,
                this.admission.clone().acquire_owned(),
            )
            .await
            .map_err(SqliteError::RequestReadStopped)?
            .map_err(|error| SqliteError::InvalidData(error.to_string()))?;
            if this.async_ready() {
                return Ok(());
            }
            tokio::task::spawn_blocking(class.wrap_blocking(move || -> Result<(), SqliteError> {
                // Keep the permit in the worker: aborting its first waiter
                // cannot admit a second blocking job while this one runs.
                let _permit = permit;
                this.ensure_blocking(&context, true)?;
                // SqlNoteStore::new resolves this same handle. Its first lookup
                // opens a connection, so do that here as well; retain its existing
                // degraded-handle behavior rather than inventing a new refusal.
                let _ = this.pool.writer_task_handle();
                Ok(())
            }))
            .await
            .map_err(|error| {
                SqliteError::RequestReadStopped(StorageError::driver(
                    StorageCapability::Notes,
                    "notes",
                    error,
                ))
            })?
        })
        .await;
        drop(lifetime);
        result
    }

    fn ensure_blocking(
        &self,
        context: &RequestReadContext,
        request_aware: bool,
    ) -> Result<(), SqliteError> {
        if self.ready() {
            return Ok(());
        }
        // Only blocking threads (or explicit synchronous callers) take this
        // mutex. Cancellation cannot drop the lock while its repair still runs.
        let mut attempts = self.attempts.lock();
        if self.ready() {
            return Ok(());
        }
        let operation = context.store_acquisition_operation().unwrap_or("notes");
        let stopped = || {
            SqliteError::RequestReadStopped(StorageError::Timeout {
                operation: operation.into(),
            })
        };
        if context.blocking_stop_reason().is_some() {
            return Err(stopped());
        }
        let needs_repair = self.successes.load(Ordering::Acquire) == 0;
        if needs_repair && attempts.started == MAX_ATTEMPTS {
            return Err(SqliteError::InvalidData(format!(
                "notes initialization exhausted its {MAX_ATTEMPTS} attempts; reopen the backend before retrying; last failure: {}",
                attempts.last_failure.as_deref().unwrap_or("unavailable")
            )));
        }
        if needs_repair {
            attempts.started += 1;
        }
        let result = (|| {
            let writer = if request_aware {
                self.pool
                    .schema_writer_until_for_admitted_operation(|| {
                        context.blocking_stop_reason().is_some()
                    })?
                    .ok_or_else(stopped)?
            } else {
                self.pool.writer_for_schema()?
            };
            if context.blocking_stop_reason().is_some() {
                return Err(stopped());
            }
            let writer = writer.admit_autocommit()?;
            self.schema
                .ensure(writer.conn(), note::ensure_notes_schema)?;
            // The explicit boot barrier shares this counter and the pool writer.
            // It may have repaired the ledger while this caller waited.
            static SKIP_FIRST_REPAIR: std::sync::atomic::AtomicBool =
                std::sync::atomic::AtomicBool::new(false);
            if self.successes.load(Ordering::Acquire) == 0
                && SKIP_FIRST_REPAIR.swap(true, Ordering::AcqRel)
            {
                note::repair_notes_seq(writer.conn())?;
                self.successes.fetch_add(1, Ordering::Release);
            }
            Ok(())
        })();
        if needs_repair {
            match &result {
                Err(
                    SqliteError::RequestReadStopped(_)
                    | SqliteError::WriterPoolCheckoutTimeout { .. }
                    | SqliteError::CapacityUnavailable {
                        phase: khive_storage::CapacityUnavailablePhase::LockContended,
                        ..
                    },
                ) => attempts.started -= 1,
                Err(SqliteError::Rusqlite(error))
                    if crate::timeout_sink::is_busy_or_locked(error) =>
                {
                    attempts.started -= 1;
                }
                Err(error) => attempts.last_failure = Some(error.to_string()),
                Ok(()) => attempts.last_failure = None,
            }
        }
        result
    }
}

#[cfg(test)]
#[path = "notes_init_tests.rs"]
mod tests;
