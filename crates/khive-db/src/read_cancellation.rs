//! Request-scoped cancellation and deadlines for read-only SQLite work.
//!
//! Tokio does not stop a [`tokio::task::spawn_blocking`] closure when its
//! awaiting future is dropped. Every async SQLite read therefore crosses the
//! boundary in this module: the async side can interrupt the exact registered
//! connection, while a connection-local progress callback is the backstop for
//! cancellation races and request deadlines. Write closures never register.

use std::cell::RefCell;
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant as WallInstant};

use khive_storage::error::StorageError;

use crate::progress_conn::ProgressConn;
use khive_storage::types::StorageResult;
use khive_storage::{
    capture_request_read_context, RequestReadContext, RequestReadStopReason, StorageCapability,
};

tokio::task_local! {
    static READ_WORKER_SETTLEMENT: ();
}

/// Keep an interrupted SQLite read joined until its backing worker has actually settled.
///
/// This opt-in applies only to reads polled within `future`. It changes the final hard-cap
/// detachment boundary, not interruption, cancellation or admitted-write completion. Hosts that
/// own an admission lease must keep this future in their worker supervisor after its outer waiter
/// leaves. Dropping this future itself cannot stop a running blocking worker. New Tokio tasks do
/// not inherit the marker; scope their read work explicitly when settlement is required.
pub async fn scope_read_worker_settlement<F: Future>(future: F) -> F::Output {
    READ_WORKER_SETTLEMENT.scope((), future).await
}

/// Post-deadline window for interrupted read tasks to finalize SQLite and
/// return their connection before a coordinator escalates async cancellation.
pub const DEFAULT_SQLITE_INTERRUPT_GRACE_MS: u64 = 500;

/// Resolve the validated SQLite interrupt-settlement grace.
pub fn sqlite_interrupt_grace_from_env() -> Duration {
    let millis = crate::env::env_parse_or(
        "KHIVE_SQLITE_INTERRUPT_GRACE_MS",
        DEFAULT_SQLITE_INTERRUPT_GRACE_MS,
    );
    Duration::from_millis(if (10..=5_000).contains(&millis) {
        millis
    } else {
        DEFAULT_SQLITE_INTERRUPT_GRACE_MS
    })
}

/// Second-stage bound applied once the grace window in
/// [`sqlite_interrupt_grace_from_env`] has already elapsed without the
/// worker settling. `spawn_blocking` cannot be force-aborted, so the only
/// way to prove pool admission was actually released before a caller is
/// told so is to keep joining the real worker up to this bound. Only a
/// unscoped worker that still has not settled after grace *and* this cap is detached
/// with admission left unrecovered. [`scope_read_worker_settlement`] instead keeps joining
/// after this cap (see the post-grace branch in [`run_interruptible_read_inner`]).
pub const DEFAULT_SQLITE_INTERRUPT_HARD_CAP_MS: u64 = 5_000;

/// Resolve the validated hard cap on post-grace join waiting.
pub fn sqlite_interrupt_hard_cap_from_env() -> Duration {
    let millis = crate::env::env_parse_or(
        "KHIVE_SQLITE_INTERRUPT_HARD_CAP_MS",
        DEFAULT_SQLITE_INTERRUPT_HARD_CAP_MS,
    );
    Duration::from_millis(if (100..=60_000).contains(&millis) {
        millis
    } else {
        DEFAULT_SQLITE_INTERRUPT_HARD_CAP_MS
    })
}

#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Default)]
struct DbReadTestContext {
    progress_probe: Option<Arc<std::sync::atomic::AtomicUsize>>,
    #[cfg(test)]
    fail_progress_clear: bool,
    #[cfg(test)]
    settlement_bounds: Option<(Duration, Duration)>,
    #[cfg(test)]
    bounded_wait_probe: Option<Arc<AtomicBool>>,
    #[cfg(test)]
    hard_cap_probe: Option<Arc<AtomicBool>>,
    #[cfg(test)]
    diagnostic_graph_probe: Option<Arc<DiagnosticGraphTestProbe>>,
}

/// Request-local synchronization and lifecycle witnesses for diagnostic tests.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct DiagnosticGraphTestProbe {
    pub(crate) armed: AtomicBool,
    pub(crate) entered: AtomicBool,
    pub(crate) release: AtomicBool,
    pub(crate) fail_safe: AtomicBool,
    pub(crate) interrupt_latched: AtomicBool,
    pub(crate) progress_returned_stop: AtomicBool,
    pub(crate) graph_returned: AtomicBool,
    pub(crate) connection_dropped: AtomicBool,
    pub(crate) worker_exited: AtomicBool,
}

#[cfg(test)]
pub(crate) async fn scope_test_diagnostic_graph_probe<F>(
    probe: Arc<DiagnosticGraphTestProbe>,
    future: F,
) -> F::Output
where
    F: Future,
{
    let mut context = current_test_context();
    context.diagnostic_graph_probe = Some(probe);
    DB_READ_TEST_CONTEXT.scope(context, future).await
}

#[cfg(any(test, feature = "test-support"))]
tokio::task_local! {
    static DB_READ_TEST_CONTEXT: DbReadTestContext;
}

#[cfg(any(test, feature = "test-support"))]
fn current_test_context() -> DbReadTestContext {
    DB_READ_TEST_CONTEXT
        .try_with(Clone::clone)
        .unwrap_or_default()
}

#[cfg(any(test, feature = "test-support"))]
pub async fn scope_test_read_progress<F>(
    probe: Arc<std::sync::atomic::AtomicUsize>,
    future: F,
) -> F::Output
where
    F: Future,
{
    let mut context = current_test_context();
    context.progress_probe = Some(probe);
    DB_READ_TEST_CONTEXT.scope(context, future).await
}

#[cfg(test)]
pub(crate) async fn scope_test_read_cleanup_failure<F>(future: F) -> F::Output
where
    F: Future,
{
    let mut context = current_test_context();
    context.fail_progress_clear = true;
    DB_READ_TEST_CONTEXT.scope(context, future).await
}

#[cfg(test)]
async fn scope_test_read_settlement_bounds<F>(
    grace: Duration,
    hard_cap: Duration,
    bounded_wait_probe: Arc<AtomicBool>,
    future: F,
) -> F::Output
where
    F: Future,
{
    let mut context = current_test_context();
    context.settlement_bounds = Some((grace, hard_cap));
    context.bounded_wait_probe = Some(bounded_wait_probe);
    DB_READ_TEST_CONTEXT.scope(context, future).await
}

const STOP_NONE: u8 = 0;
const STOP_ABANDONED: u8 = 1;
const STOP_REQUEST: u8 = 2;
const STOP_DEADLINE: u8 = 3;
const PHASE_WAITING: u8 = 0;
const PHASE_RUNNING: u8 = 1;
const PHASE_CLEANING: u8 = 2;
const PHASE_FINISHED: u8 = 3;
const WRITE_UNCLASSIFIED: u8 = 0;
const WRITE_COMMITTED: u8 = 1;
const WRITE_DETACH_AUTHORIZED: u8 = 2;

fn stop_reason_code(reason: RequestReadStopReason) -> u8 {
    match reason {
        RequestReadStopReason::Cancelled => STOP_REQUEST,
        RequestReadStopReason::Deadline => STOP_DEADLINE,
    }
}

enum RegistrationState {
    Waiting,
    Running(rusqlite::InterruptHandle),
    /// The statement/cursor is finalized and connection-local recovery is
    /// running. Late cancellation must not target the ROLLBACK or make the
    /// progress callback interrupt cleanup.
    Cleaning,
    Finished,
}

struct ReadControl {
    state: parking_lot::Mutex<RegistrationState>,
    /// Lock-free lifecycle mirror for SQLite's high-frequency progress path.
    /// The mutex remains authoritative for InterruptHandle ownership only.
    lifecycle: AtomicU8,
    stopped: AtomicBool,
    stop_reason: AtomicU8,
    registered: AtomicBool,
    /// Atomic arbitration between raw-SQL write admission and final read
    /// detachment. A write may transition `UNCLASSIFIED -> COMMITTED`; the
    /// async hard-cap boundary may transition `UNCLASSIFIED ->
    /// DETACH_AUTHORIZED`. Exactly one wins, so the caller can never report a
    /// timeout while a later-classified write starts executing.
    write_phase: AtomicU8,
    cleanup_failed: AtomicBool,
    deadline: Option<WallInstant>,
    operation: &'static str,
    interrupt_grace: Duration,
    interrupt_hard_cap: Duration,
    #[cfg(any(test, feature = "test-support"))]
    progress_probe: Option<Arc<std::sync::atomic::AtomicUsize>>,
    #[cfg(test)]
    fail_progress_clear: bool,
    #[cfg(test)]
    bounded_wait_probe: Option<Arc<AtomicBool>>,
    #[cfg(test)]
    hard_cap_probe: Option<Arc<AtomicBool>>,
    #[cfg(test)]
    diagnostic_graph_probe: Option<Arc<DiagnosticGraphTestProbe>>,
}

impl ReadControl {
    fn new(context: &RequestReadContext, operation: &'static str) -> Arc<Self> {
        #[cfg(any(test, feature = "test-support"))]
        let test_context = current_test_context();
        let default_settlement_bounds = (
            sqlite_interrupt_grace_from_env(),
            sqlite_interrupt_hard_cap_from_env(),
        );
        #[cfg(test)]
        let (interrupt_grace, interrupt_hard_cap) = test_context
            .settlement_bounds
            .unwrap_or(default_settlement_bounds);
        #[cfg(not(test))]
        let (interrupt_grace, interrupt_hard_cap) = default_settlement_bounds;
        let control = Arc::new(Self {
            state: parking_lot::Mutex::new(RegistrationState::Waiting),
            lifecycle: AtomicU8::new(PHASE_WAITING),
            stopped: AtomicBool::new(false),
            stop_reason: AtomicU8::new(STOP_NONE),
            registered: AtomicBool::new(false),
            write_phase: AtomicU8::new(WRITE_UNCLASSIFIED),
            cleanup_failed: AtomicBool::new(false),
            deadline: context.deadline().map(|deadline| deadline.blocking_at()),
            operation,
            interrupt_grace,
            interrupt_hard_cap,
            #[cfg(any(test, feature = "test-support"))]
            progress_probe: test_context.progress_probe,
            #[cfg(test)]
            fail_progress_clear: test_context.fail_progress_clear,
            #[cfg(test)]
            bounded_wait_probe: test_context.bounded_wait_probe,
            #[cfg(test)]
            hard_cap_probe: test_context.hard_cap_probe,
            #[cfg(test)]
            diagnostic_graph_probe: test_context.diagnostic_graph_probe,
        });
        if let Some(reason) = context.stop_reason() {
            control.cancel(stop_reason_code(reason));
        }
        control
    }

    fn cancel(&self, reason: u8) {
        if self.lifecycle.load(Ordering::Acquire) >= PHASE_CLEANING {
            return;
        }
        let state = self.state.lock();
        if matches!(
            *state,
            RegistrationState::Cleaning | RegistrationState::Finished
        ) {
            // Completion won the race. Never let a late task drop target a
            // connection that may already have been returned to its owner.
            return;
        }
        let _ = self.stop_reason.compare_exchange(
            STOP_NONE,
            reason,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
        self.stopped.store(true, Ordering::Release);
        if let RegistrationState::Running(interrupt) = &*state {
            interrupt.interrupt();
            #[cfg(test)]
            if let Some(probe) = &self.diagnostic_graph_probe {
                if probe.armed.load(Ordering::Acquire) {
                    probe.interrupt_latched.store(true, Ordering::Release);
                }
            }
        }
    }

    fn progress_should_stop(&self) -> bool {
        // This callback runs every 1,000 SQLite VM instructions. Never take
        // the lifecycle mutex here: it exists only to protect ownership of
        // the InterruptHandle used by asynchronous cancellers.
        if self.lifecycle.load(Ordering::Acquire) >= PHASE_CLEANING {
            return false;
        }
        if self
            .deadline
            .is_some_and(|deadline| WallInstant::now() >= deadline)
        {
            let _ = self.stop_reason.compare_exchange(
                STOP_NONE,
                STOP_DEADLINE,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
            self.stopped.store(true, Ordering::Release);
            return true;
        }
        self.stopped.load(Ordering::Acquire)
    }

    fn poll_blocking_request(&self, context: &RequestReadContext) {
        if self.lifecycle.load(Ordering::Acquire) >= PHASE_CLEANING {
            return;
        }
        if let Some(reason) = context.blocking_stop_reason() {
            let _ = self.stop_reason.compare_exchange(
                STOP_NONE,
                stop_reason_code(reason),
                Ordering::AcqRel,
                Ordering::Acquire,
            );
            self.stopped.store(true, Ordering::Release);
        }
    }

    fn timeout_error(&self) -> StorageError {
        StorageError::Timeout {
            operation: self.operation.into(),
        }
    }

    fn write_is_committed(&self) -> bool {
        self.write_phase.load(Ordering::Acquire) == WRITE_COMMITTED
    }

    /// Atomically close the raw-SQL write-admission gate before detaching an
    /// unclassified worker. `false` means write admission won the race, so the
    /// async side must await the worker without another timeout.
    fn authorize_detach_if_uncommitted(&self) -> bool {
        match self.write_phase.compare_exchange(
            WRITE_UNCLASSIFIED,
            WRITE_DETACH_AUTHORIZED,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) | Err(WRITE_DETACH_AUTHORIZED) => true,
            Err(WRITE_COMMITTED) => false,
            Err(other) => unreachable!("invalid raw-SQL write phase {other}"),
        }
    }

    fn register(
        self: &Arc<Self>,
        conn: &ProgressConn,
        capability: StorageCapability,
        blocking_context: Option<RequestReadContext>,
    ) -> StorageResult<ActiveRead> {
        if CURRENT_READ.with(|current| current.borrow().is_some()) {
            return Err(StorageError::Internal(format!(
                "{}: nested SQLite read registration on the same thread is not allowed",
                self.operation
            )));
        }
        if !conn.armed() {
            return Err(StorageError::Internal(format!(
                "{} ({capability:?}): connection has no read progress handler",
                self.operation
            )));
        }
        if self.progress_should_stop() {
            return Err(self.timeout_error());
        }
        {
            let mut state = self.state.lock();
            match &*state {
                RegistrationState::Waiting => {
                    *state = RegistrationState::Running(conn.get_interrupt_handle());
                    self.lifecycle.store(PHASE_RUNNING, Ordering::Release);
                    self.registered.store(true, Ordering::Release);
                }
                RegistrationState::Cleaning
                | RegistrationState::Finished
                | RegistrationState::Running(_) => {
                    return Err(StorageError::Internal(format!(
                        "{}: SQLite read scope registered more than once",
                        self.operation
                    )));
                }
            }
        }

        CURRENT_READ.with(|current| {
            *current.borrow_mut() = Some(Registered {
                conn: conn.id(),
                control: Arc::clone(self),
                blocking_context,
            });
        });
        if self.progress_should_stop() {
            if let RegistrationState::Running(interrupt) = &*self.state.lock() {
                interrupt.interrupt();
            }
        }
        Ok(ActiveRead {
            control: Arc::clone(self),
            finished: false,
        })
    }

    /// The registered read's verdict at one progress callback of its own connection.
    fn on_progress(&self, blocking_context: Option<&RequestReadContext>) -> bool {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(probe) = &self.progress_probe {
            probe.fetch_add(1, Ordering::Relaxed);
        }
        #[cfg(test)]
        if let Some(gate) = &self.diagnostic_graph_probe {
            if gate.armed.load(Ordering::Acquire) {
                gate.entered.store(true, Ordering::Release);
                let started = WallInstant::now();
                while !gate.release.load(Ordering::Acquire)
                    && !gate.interrupt_latched.load(Ordering::Acquire)
                {
                    if started.elapsed() >= Duration::from_secs(5) {
                        gate.fail_safe.store(true, Ordering::Release);
                        gate.release.store(true, Ordering::Release);
                        break;
                    }
                    std::thread::yield_now();
                }
            }
        }
        // Only the synchronous borrowed lease has no async waiter to
        // latch its watch signal. Keep watch polling off the ordinary
        // async progress path (its predicate remains lock-free).
        if let Some(context) = blocking_context {
            self.poll_blocking_request(context);
        }
        let stop = self.progress_should_stop();
        #[cfg(test)]
        if stop {
            if let Some(gate) = &self.diagnostic_graph_probe {
                if gate.armed.load(Ordering::Acquire) {
                    gate.progress_returned_stop.store(true, Ordering::Release);
                }
            }
        }
        stop
    }

    fn finish(&self) {
        self.lifecycle.store(PHASE_FINISHED, Ordering::Release);
        *self.state.lock() = RegistrationState::Finished;
    }

    fn begin_cleanup(&self) -> u8 {
        let mut state = self.state.lock();
        if matches!(*state, RegistrationState::Running(_)) {
            self.lifecycle.store(PHASE_CLEANING, Ordering::Release);
            *state = RegistrationState::Cleaning;
        }
        self.stop_reason.load(Ordering::Acquire)
    }
}

/// A read registered on this thread, naming the one connection its predicate may stop.
struct Registered {
    conn: u64,
    control: Arc<ReadControl>,
    blocking_context: Option<RequestReadContext>,
}

/// A bounded traversal's own stop predicate, naming its connection.
type TraversalStop = (u64, Box<dyn Fn() -> bool>);

thread_local! {
    static CURRENT_READ: RefCell<Option<Registered>> = const { RefCell::new(None) };
    static CURRENT_TRAVERSAL: RefCell<Option<TraversalStop>> = const { RefCell::new(None) };
}

/// The permanent progress handler's verdict for connection `conn` (see `ProgressConn`): stop only
/// when the read or traversal registered on this thread names that connection, so a statement on
/// any other connection of the thread is never stopped by them.
pub(crate) fn progress_stop(conn: u64) -> bool {
    let read = CURRENT_READ.with(|current| match &*current.borrow() {
        Some(read) if read.conn == conn => read.control.on_progress(read.blocking_context.as_ref()),
        _ => false,
    });
    read || CURRENT_TRAVERSAL.with(
        |current| matches!(&*current.borrow(), Some((owner, stop)) if *owner == conn && stop()),
    )
}

/// Whether the read registered on this thread has been told to stop, whatever its connection.
#[cfg(test)]
pub(crate) fn current_read_should_interrupt() -> bool {
    CURRENT_READ.with(|current| {
        current
            .borrow()
            .as_ref()
            .is_some_and(|read| read.control.progress_should_stop())
    })
}

/// Runs `body` with `stop` consulted at every progress callback of `conn`, beside any read
/// registered on this thread, and removes it afterwards, on unwind too.
pub(crate) fn with_traversal_stop<R>(
    conn: &ProgressConn,
    stop: impl Fn() -> bool + 'static,
    body: impl FnOnce() -> R,
) -> R {
    struct Restore(Option<TraversalStop>);
    impl Drop for Restore {
        fn drop(&mut self) {
            CURRENT_TRAVERSAL.with(|current| current.replace(self.0.take()));
        }
    }
    let previous =
        CURRENT_TRAVERSAL.with(|current| current.replace(Some((conn.id(), Box::new(stop)))));
    let _restore = Restore(previous);
    body()
}

struct ActiveRead {
    control: Arc<ReadControl>,
    finished: bool,
}

impl ActiveRead {
    /// Ends the registration. The handler stays on the connection and stops nothing once the
    /// slot no longer names it, so only the injected test failure can make this fail.
    fn clear(&mut self) -> StorageResult<()> {
        CURRENT_READ.with(|current| {
            *current.borrow_mut() = None;
        });
        self.control.finish();
        self.finished = true;
        #[cfg(test)]
        if self.control.fail_progress_clear {
            self.control.cleanup_failed.store(true, Ordering::Release);
            return Err(StorageError::Internal(format!(
                "{}: injected read registration clear failure",
                self.control.operation
            )));
        }
        Ok(())
    }
}

impl Drop for ActiveRead {
    fn drop(&mut self) {
        if !self.finished {
            // Unwind: the registration is still cleared, so the handler stops nothing on this
            // connection afterwards. A failed clear marks the control, and every connection owner
            // then discards or retires the connection.
            let _ = self.clear();
        }
    }
}

/// Blocking-side handle used to register the exact SQLite connection after
/// checkout and before any read statement starts.
pub(crate) struct InterruptibleReadScope {
    control: Arc<ReadControl>,
    capability: StorageCapability,
}

struct QuarantinePooledReaderOnDrop<'guard, 'pool> {
    guard: &'guard crate::pool::ReaderGuard<'pool>,
    control: Arc<ReadControl>,
}

impl Drop for QuarantinePooledReaderOnDrop<'_, '_> {
    fn drop(&mut self) {
        if self.control.cleanup_failed.load(Ordering::Acquire) {
            self.guard.discard();
        }
    }
}

struct QuarantinePooledWriterOnDrop<'conn, 'pool_ref> {
    pool: &'pool_ref crate::pool::ConnectionPool,
    conn: &'conn mut ProgressConn,
    control: Arc<ReadControl>,
}

impl Drop for QuarantinePooledWriterOnDrop<'_, '_> {
    fn drop(&mut self) {
        if self.control.cleanup_failed.load(Ordering::Acquire) {
            self.pool.retire_pooled_writer(self.conn);
        }
    }
}

impl InterruptibleReadScope {
    #[cfg(test)]
    pub(crate) fn diagnostic_graph_probe(&self) -> Option<Arc<DiagnosticGraphTestProbe>> {
        self.control.diagnostic_graph_probe.clone()
    }

    /// Refuse to acquire another read resource after this request stopped.
    pub(crate) fn ensure_active(&self) -> StorageResult<()> {
        if self.control.progress_should_stop() {
            Err(self.control.timeout_error())
        } else {
            Ok(())
        }
    }

    /// Whether this request has been told to stop, readable from another closure.
    #[cfg(test)]
    pub(crate) fn stop_probe(&self) -> impl Fn() -> bool + Send + Sync + 'static {
        let control = Arc::clone(&self.control);
        move || control.stopped.load(Ordering::Acquire)
    }

    /// Predicate for cooperative reader-pool checkout.
    pub(crate) fn should_stop(&self) -> bool {
        self.control.progress_should_stop()
    }

    /// Raw-SQL call sites call this exactly once, after classifying a
    /// prepared statement as an admitted write/transaction-control
    /// statement and before executing it. It tells the async boundary that
    /// this worker is no longer safe to bound-wait on: SQLite state is
    /// about to change and the completion-preserving contract (ADR-005)
    /// applies from this point on, even though no interrupt target was
    /// ever registered for it.
    pub(crate) fn mark_write_committed(&self) -> StorageResult<()> {
        match self.control.write_phase.compare_exchange(
            WRITE_UNCLASSIFIED,
            WRITE_COMMITTED,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) | Err(WRITE_COMMITTED) => Ok(()),
            Err(WRITE_DETACH_AUTHORIZED) => Err(self.control.timeout_error()),
            Err(other) => unreachable!("invalid raw-SQL write phase {other}"),
        }
    }

    /// Run one read closure with interrupt and progress-handler ownership.
    pub(crate) fn run<R, F>(&self, conn: &ProgressConn, read: F) -> StorageResult<R>
    where
        F: FnOnce() -> StorageResult<R>,
    {
        self.run_with_interrupted_cleanup(conn, read, || Ok(()))
    }

    /// Run a read with connection-local recovery that must occur after the
    /// statement/cursor is finalized but before the progress callback and
    /// interrupt target are cleared. Cached explicit read transactions use
    /// this seam to roll back an interrupted snapshot in teardown order.
    pub(crate) fn run_with_interrupted_cleanup<R, F, C>(
        &self,
        conn: &ProgressConn,
        read: F,
        interrupted_cleanup: C,
    ) -> StorageResult<R>
    where
        F: FnOnce() -> StorageResult<R>,
        C: FnOnce() -> StorageResult<()>,
    {
        self.run_with_cleanup_and_context(conn, read, interrupted_cleanup, None)
    }

    fn run_with_cleanup_and_context<R, F, C>(
        &self,
        conn: &ProgressConn,
        read: F,
        interrupted_cleanup: C,
        blocking_context: Option<RequestReadContext>,
    ) -> StorageResult<R>
    where
        F: FnOnce() -> StorageResult<R>,
        C: FnOnce() -> StorageResult<()>,
    {
        if let Some(context) = &blocking_context {
            self.control.poll_blocking_request(context);
        }
        let mut active = self
            .control
            .register(conn, self.capability, blocking_context.clone())?;
        let result = read();
        if let Some(context) = &blocking_context {
            self.control.poll_blocking_request(context);
        }
        let stop_reason = self.control.begin_cleanup();
        let cleanup = if stop_reason != STOP_NONE {
            interrupted_cleanup()
        } else {
            Ok(())
        };
        if cleanup.is_err() {
            self.control.cleanup_failed.store(true, Ordering::Release);
        }
        active.clear()?;
        cleanup?;
        match result {
            Err(error) if stop_reason != STOP_NONE && storage_error_is_sqlite_interrupt(&error) => {
                Err(self.control.timeout_error())
            }
            Ok(_) if stop_reason != STOP_NONE => Err(self.control.timeout_error()),
            other => other,
        }
    }

    /// Whether removing the connection-global progress callback failed.
    /// Connection owners consult this after a read and discard/quarantine the
    /// connection even though the cleanup error itself is already returned.
    pub(crate) fn cleanup_failed(&self) -> bool {
        self.control.cleanup_failed.load(Ordering::Acquire)
    }

    /// Run against a checked-out pooled reader and ensure a progress-handler
    /// cleanup failure makes that exact connection non-reusable.
    pub(crate) fn run_pooled_reader<R, F>(
        &self,
        guard: &mut crate::pool::ReaderGuard<'_>,
        read: F,
    ) -> StorageResult<R>
    where
        F: FnOnce(&ProgressConn) -> StorageResult<R>,
    {
        self.with_pooled_reader(guard, |conn| self.run(conn, || read(conn)))
    }

    /// Keep pooled-reader cleanup quarantine armed across arbitrary raw SQL
    /// classification and execution, including panic unwinding before the
    /// caller can inspect `cleanup_failed`.
    pub(crate) fn with_pooled_reader<R, F>(
        &self,
        guard: &mut crate::pool::ReaderGuard<'_>,
        read: F,
    ) -> R
    where
        F: FnOnce(&ProgressConn) -> R,
    {
        let quarantine = QuarantinePooledReaderOnDrop {
            guard,
            control: Arc::clone(&self.control),
        };
        let conn = quarantine.guard.conn();
        read(conn)
    }

    /// Keep the degraded/shared writer quarantiner armed across raw reader
    /// operations. Writes themselves never register this read control, but a
    /// SELECT issued through `SqlReader` on the writer can install the common
    /// progress callback and must retire the writer if cleanup fails or
    /// unwinds.
    pub(crate) fn with_pooled_writer<R, F>(
        &self,
        pool: &crate::pool::ConnectionPool,
        guard: &mut crate::pool::WriterGuard<'_>,
        read: F,
    ) -> R
    where
        F: FnOnce(&ProgressConn) -> R,
    {
        let quarantine = QuarantinePooledWriterOnDrop {
            pool,
            conn: guard.conn_mut(),
            control: Arc::clone(&self.control),
        };
        read(quarantine.conn)
    }

    /// Keep callback-cleanup quarantine inside the owner of an admitted
    /// pooled query. The write unit outlives both this guard and settlement.
    pub(crate) fn with_pooled_write_unit<R, F>(
        &self,
        pool: &crate::pool::ConnectionPool,
        unit: &mut crate::pool::PooledAutocommitWriteUnit<'_>,
        query: F,
    ) -> R
    where
        F: FnOnce(&ProgressConn) -> R,
    {
        let quarantine = QuarantinePooledWriterOnDrop {
            pool,
            conn: unit.conn_mut(),
            control: Arc::clone(&self.control),
        };
        query(quarantine.conn)
    }
}

/// Admission to the mapper, checked from inside the query.
///
/// The progress handler polls cancellation while SQLite is STEPPING. Parameter
/// conversion happens before any stepping, and a query cheap enough to finish
/// without tripping the handler never polls at all, so a request cancelled in
/// that window reached the mapper: `SELECT ?1` returned a timeout with the
/// mapper already called. The scope's own polls sit on either side of the whole
/// read, which is too coarse to see inside it.
pub(crate) struct MapperAdmission<'a> {
    control: &'a Arc<ReadControl>,
    context: &'a RequestReadContext,
}

impl MapperAdmission<'_> {
    /// True when the mapper may run. Polls the request first, so a cancellation
    /// that arrived during parameter conversion is observed here rather than
    /// after the mapper has already seen the row.
    pub(crate) fn admits(&self) -> bool {
        self.control.poll_blocking_request(self.context);
        !self.control.progress_should_stop()
    }
}

/// A synchronous lease cannot move its borrowed connection to spawn_blocking.
/// Reuse the same registration, stop translation and unwind quarantine in place.
pub(crate) fn run_borrowed_reader<R, F>(
    guard: &crate::pool::ReaderGuard<'_>,
    read: F,
) -> StorageResult<R>
where
    F: FnOnce(&rusqlite::Connection, MapperAdmission<'_>) -> StorageResult<R>,
{
    let context = capture_request_read_context();
    let scope = InterruptibleReadScope {
        control: ReadControl::new(&context, "reader_guard.query_row"),
        capability: StorageCapability::Sql,
    };
    let quarantine = QuarantinePooledReaderOnDrop {
        guard,
        control: Arc::clone(&scope.control),
    };
    let conn = quarantine.guard.conn();
    // The scope takes ownership of the context; the admission needs its own
    // borrowable copy for the duration of the read.
    let admission_context = context.clone();
    let admission = MapperAdmission {
        control: &scope.control,
        context: &admission_context,
    };
    scope.run_with_cleanup_and_context(conn, || read(conn, admission), || Ok(()), Some(context))
}

/// The SQLite primary result code a driver-level storage error carries, whether
/// the source is a bare `rusqlite::Error` or one wrapped in `SqliteError`.
/// `None` for every other storage error and for driver errors that are not
/// SQLite failures.
pub(crate) fn storage_error_sqlite_code(error: &StorageError) -> Option<rusqlite::ErrorCode> {
    let StorageError::Driver { source, .. } = error.without_sqlite_write_stage() else {
        return None;
    };
    if let Some(error) = source.downcast_ref::<rusqlite::Error>() {
        return error.sqlite_error_code();
    }
    source
        .downcast_ref::<crate::error::SqliteError>()
        .and_then(|error| match error {
            crate::error::SqliteError::Rusqlite(error)
            | crate::error::SqliteError::Write { source: error, .. } => error.sqlite_error_code(),
            _ => None,
        })
}

fn storage_error_is_sqlite_interrupt(error: &StorageError) -> bool {
    storage_error_sqlite_code(error) == Some(rusqlite::ErrorCode::OperationInterrupted)
}

struct CancelReadOnDrop {
    control: Arc<ReadControl>,
    armed: bool,
}

impl Drop for CancelReadOnDrop {
    fn drop(&mut self) {
        if self.armed {
            self.control.cancel(STOP_ABANDONED);
            // No async waiter remains to arbitrate at the hard-cap boundary.
            // Close the unclassified write gate now; if admission already
            // won, the detached worker retains completion ownership.
            let _ = self.control.authorize_detach_if_uncommitted();
        }
    }
}

#[cfg(test)]
struct TestDiagnosticWorkerWitness(Option<Arc<DiagnosticGraphTestProbe>>);

#[cfg(test)]
impl Drop for TestDiagnosticWorkerWitness {
    fn drop(&mut self) {
        if let Some(probe) = &self.0 {
            probe.worker_exited.store(true, Ordering::Release);
        }
    }
}

/// Run blocking read work under the current request cancellation/deadline.
async fn run_interruptible_read_inner<R, F>(
    capability: StorageCapability,
    operation: &'static str,
    declared_read_only: bool,
    work: F,
) -> StorageResult<R>
where
    R: Send + 'static,
    F: FnOnce(&InterruptibleReadScope) -> StorageResult<R> + Send + 'static,
{
    let settle_worker = READ_WORKER_SETTLEMENT.try_with(|_| true).unwrap_or(false);
    let context = capture_request_read_context();
    let control = ReadControl::new(&context, operation);
    let worker_control = Arc::clone(&control);
    let mut worker = tokio::task::spawn_blocking(move || {
        #[cfg(test)]
        let _worker_witness =
            TestDiagnosticWorkerWitness(worker_control.diagnostic_graph_probe.clone());
        let scope = InterruptibleReadScope {
            control: Arc::clone(&worker_control),
            capability,
        };
        let result = work(&scope);
        worker_control.finish();
        result
    });
    let mut drop_guard = CancelReadOnDrop {
        control: Arc::clone(&control),
        armed: true,
    };

    let result = tokio::select! {
        joined = &mut worker => joined
            .map_err(|error| StorageError::driver(capability, operation, error))?,
        reason = context.wait_for_stop() => {
            control.cancel(stop_reason_code(reason));
            // Registered reads translate their causally recorded
            // SQLITE_INTERRUPT inside `InterruptibleReadScope::run`. A
            // statement that has committed to running as an admitted write
            // (`mark_write_committed`) deliberately never registers, so
            // cancellation must await and return its real completion result
            // rather than inventing an ambiguous timeout. Everything else —
            // including work still classifying its statement, which has not
            // touched SQLite yet — stays bounded.
            if control.registered.load(Ordering::Acquire)
                || declared_read_only
                || !control.write_is_committed()
            {
                #[cfg(test)]
                if let Some(probe) = &control.bounded_wait_probe {
                    probe.store(true, Ordering::Release);
                }
                match tokio::time::timeout(control.interrupt_grace, &mut worker).await {
                    Ok(joined) => joined
                        .map_err(|error| StorageError::driver(capability, operation, error))?,
                    Err(_) => {
                        if control.write_is_committed() {
                            tracing::warn!(
                                operation,
                                "raw SQLite work committed to an admitted write during the \
                                 interrupt grace; awaiting its real completion"
                            );
                            worker.await.map_err(|error| {
                                StorageError::driver(capability, operation, error)
                            })?
                        } else {
                        // `spawn_blocking` cannot be force-aborted once it has
                        // started, so the only way to prove admission was
                        // actually released before answering the caller is to
                        // keep joining the real worker. Escalate to a second,
                        // longer bound instead of detaching immediately: the
                        // progress flag remains latched and the InterruptHandle
                        // was already fired, so ordinary work settles well
                        // inside this window and the caller still gets a
                        // typed timeout, just later. Only work that ignores
                        // the interrupt entirely (a hostile callback/UDF) can
                        // exhaust the hard cap below.
                        tracing::error!(
                            operation,
                            grace_ms = control.interrupt_grace.as_millis(),
                            hard_cap_ms = control.interrupt_hard_cap.as_millis(),
                            "interrupted SQLite read did not settle within grace; \
                             escalating to a bounded join before reporting a timeout"
                        );
                        match tokio::time::timeout(control.interrupt_hard_cap, &mut worker).await {
                            Ok(joined) => {
                                tracing::warn!(
                                    operation,
                                    "interrupted SQLite read settled after grace within the \
                                     hard cap; admission was released before this response"
                                );
                                joined.map_err(|error| {
                                    StorageError::driver(capability, operation, error)
                                })?
                            }
                            Err(_) => {
                                #[cfg(test)]
                                if let Some(probe) = &control.hard_cap_probe {
                                    probe.store(true, Ordering::Release);
                                }
                                if !control.authorize_detach_if_uncommitted() {
                                    tracing::warn!(
                                        operation,
                                        "raw SQLite work committed to an admitted write before \
                                         the interrupt hard cap; awaiting its real completion"
                                    );
                                    worker.await.map_err(|error| {
                                        StorageError::driver(capability, operation, error)
                                    })?
                                } else if settle_worker {
                                    // The write-admission gate is now closed. A supervisor
                                    // retaining a higher-level lease must not mistake this
                                    // timeout for the end of its backing SQLite read work.
                                    tracing::warn!(
                                        operation,
                                        "interrupted SQLite read exceeded the hard cap; \
                                         retaining scoped worker settlement"
                                    );
                                    if let Err(error) = worker.await {
                                        tracing::error!(
                                            operation,
                                            panicked = error.is_panic(),
                                            cancelled = error.is_cancelled(),
                                            "scoped SQLite worker ended abnormally after timeout"
                                        );
                                    }
                                    Err(control.timeout_error())
                                } else {
                                // Truly did not settle. Detach: the worker
                                // still owns its connection and admission
                                // until it eventually exits on its own, which
                                // this boundary cannot force or observe.
                                worker.abort();
                                tracing::error!(
                                    operation,
                                    hard_cap_ms = control.interrupt_hard_cap.as_millis(),
                                    "interrupted SQLite read exceeded the hard cap; detaching \
                                     worker — its pool admission will not recover until it exits"
                                );
                                Err(control.timeout_error())
                                }
                            }
                        }
                        }
                    }
                }
            } else {
                // An admitted write/transaction-control statement is running.
                // It must reach its real completion/rollback boundary.
                worker.await
                    .map_err(|error| StorageError::driver(capability, operation, error))?
            }
        }
    };
    drop_guard.armed = false;
    result
}

/// Run work that must classify its prepared statement before it is safe to
/// interrupt. Raw SQL entry points use this path so DML-with-RETURNING and
/// transaction control remain admitted, non-interruptible writes.
pub(crate) async fn run_interruptible_read<R, F>(
    capability: StorageCapability,
    operation: &'static str,
    work: F,
) -> StorageResult<R>
where
    R: Send + 'static,
    F: FnOnce(&InterruptibleReadScope) -> StorageResult<R> + Send + 'static,
{
    run_interruptible_read_inner(capability, operation, false, work).await
}

/// Run a statically read-only store operation.
///
/// Unlike raw SQL, typed store reads may return at the interrupt-grace bound
/// even if cancellation arrives while opening/checking out the reader, before
/// SQLite registration. Their blocking closure remains responsible for the
/// connection until it observes the latched stop and exits without executing
/// a statement.
pub(crate) async fn run_declared_interruptible_read<R, F>(
    capability: StorageCapability,
    operation: &'static str,
    work: F,
) -> StorageResult<R>
where
    R: Send + 'static,
    F: FnOnce(&InterruptibleReadScope) -> StorageResult<R> + Send + 'static,
{
    run_interruptible_read_inner(capability, operation, true, work).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use khive_storage::scope_request_read_cancellation;

    #[test]
    fn sqlite_interrupt_environment_bounds_remain_fresh() {
        const GRACE: &str = "KHIVE_SQLITE_INTERRUPT_GRACE_MS";
        const HARD_CAP: &str = "KHIVE_SQLITE_INTERRUPT_HARD_CAP_MS";
        if crate::test_process::run_in_child(|command| {
            command.env_remove(GRACE).env_remove(HARD_CAP);
        }) {
            return;
        }
        for (key, read, fallback, cases) in [
            (
                GRACE,
                sqlite_interrupt_grace_from_env as fn() -> Duration,
                500,
                [
                    ("10", 10),
                    ("5000", 5000),
                    ("9", 500),
                    ("5001", 500),
                    ("invalid", 500),
                    (" 10 ", 500),
                    ("18446744073709551616", 500),
                ],
            ),
            (
                HARD_CAP,
                sqlite_interrupt_hard_cap_from_env as fn() -> Duration,
                5000,
                [
                    ("100", 100),
                    ("60000", 60000),
                    ("99", 5000),
                    ("60001", 5000),
                    ("invalid", 5000),
                    (" 100 ", 5000),
                    ("18446744073709551616", 5000),
                ],
            ),
        ] {
            assert_eq!(read(), Duration::from_millis(fallback));
            for (value, expected) in cases {
                crate::test_process::set_var(key, value);
                assert_eq!(read(), Duration::from_millis(expected), "{key}={value:?}");
            }
            #[cfg(unix)]
            {
                use std::os::unix::ffi::OsStrExt;
                crate::test_process::set_var(key, std::ffi::OsStr::from_bytes(b"\xff"));
                assert_eq!(read(), Duration::from_millis(fallback));
            }
            crate::test_process::remove_var(key);
            assert_eq!(read(), Duration::from_millis(fallback));
        }
    }

    #[test]
    fn sqlite_progress_fast_path_never_locks_registration_state() {
        let source = include_str!("read_cancellation.rs");
        let body = source
            .split("fn progress_should_stop(&self) -> bool {")
            .nth(1)
            .and_then(|tail| tail.split("fn timeout_error(&self)").next())
            .expect("progress callback body remains discoverable");
        assert!(
            !body.contains("state.lock"),
            "SQLite's per-1,000-op progress callback must stay lock-free"
        );
    }

    #[test]
    fn storage_error_sqlite_code_reads_bare_and_wrapped_driver_sources_only() {
        fn failure(code: i32) -> rusqlite::Error {
            rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(code), None)
        }
        let bare = StorageError::driver(
            StorageCapability::Entities,
            "bare",
            failure(rusqlite::ffi::SQLITE_BUSY),
        );
        let wrapped = StorageError::driver(
            StorageCapability::Sql,
            "wrapped",
            crate::error::SqliteError::Rusqlite(failure(rusqlite::ffi::SQLITE_BUSY)),
        );
        let locked = StorageError::driver(
            StorageCapability::Sql,
            "locked",
            failure(rusqlite::ffi::SQLITE_LOCKED),
        );
        let not_sqlite_failure = StorageError::driver(
            StorageCapability::Sql,
            "invalid",
            crate::error::SqliteError::InvalidData("not a driver code".into()),
        );
        let timeout = StorageError::Timeout {
            operation: "timeout".into(),
        };

        assert_eq!(
            storage_error_sqlite_code(&bare),
            Some(rusqlite::ErrorCode::DatabaseBusy)
        );
        assert_eq!(
            storage_error_sqlite_code(&wrapped),
            Some(rusqlite::ErrorCode::DatabaseBusy)
        );
        assert_eq!(
            storage_error_sqlite_code(&locked),
            Some(rusqlite::ErrorCode::DatabaseLocked),
            "SQLITE_LOCKED is a different code and must not read as busy"
        );
        assert_eq!(storage_error_sqlite_code(&not_sqlite_failure), None);
        assert_eq!(storage_error_sqlite_code(&timeout), None);
    }

    #[test]
    fn write_admission_and_detachment_are_one_atomic_decision() {
        let context = capture_request_read_context();
        let detached = ReadControl::new(&context, "test_detach_wins");
        assert!(detached.authorize_detach_if_uncommitted());
        let detached_scope = InterruptibleReadScope {
            control: detached,
            capability: StorageCapability::Sql,
        };
        assert!(matches!(
            detached_scope.mark_write_committed(),
            Err(StorageError::Timeout { .. })
        ));

        let committed = ReadControl::new(&context, "test_write_wins");
        let committed_scope = InterruptibleReadScope {
            control: Arc::clone(&committed),
            capability: StorageCapability::Sql,
        };
        committed_scope.mark_write_committed().unwrap();
        assert!(!committed.authorize_detach_if_uncommitted());
    }

    /// Regression for the PR #1897 review's HIGH finding: raw SQL prepares
    /// its statement before deciding whether it is a cancellable read, so a
    /// cancellation arriving during that window has no interrupt target
    /// registered yet. Before this fix, `run_interruptible_read_inner` read
    /// that as "must be an in-flight write" and took the fully unbounded
    /// `worker.await` branch — abandoned work still classifying its
    /// statement could hold the async caller forever. This closure never
    /// registers and never calls `mark_write_committed`, simulating exactly
    /// that window; the assertion is that cancellation still returns within
    /// the grace+hard-cap bound rather than waiting for the closure's real
    /// 6-second completion.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancellation_during_unclassified_work_stays_bounded() {
        let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
        let started = std::time::Instant::now();
        let call = scope_request_read_cancellation(cancel_rx, async {
            run_interruptible_read(StorageCapability::Sql, "test_unclassified", |_scope| {
                std::thread::sleep(Duration::from_millis(6_000));
                Ok(1i64)
            })
            .await
        });
        let handle = tokio::spawn(call);
        tokio::task::yield_now().await;
        cancel_tx.send(true).unwrap();

        let result = tokio::time::timeout(Duration::from_millis(5_800), handle)
            .await
            .expect(
                "cancellation before registration/write-commit must stay grace+hard-cap \
                 bounded instead of waiting for the worker's real completion",
            )
            .unwrap();
        assert!(
            matches!(result, Err(StorageError::Timeout { .. })),
            "an abandoned, still-classifying read must surface a typed timeout; got {result:?}"
        );
        assert!(
            started.elapsed() < Duration::from_millis(6_000),
            "must return before the closure's own 6s completion"
        );
    }

    /// Cancellation may win the async select while raw SQL is still in
    /// prepare/classification, then the blocking worker may commit to DML
    /// before the grace window expires. The initial cancellation snapshot is
    /// therefore insufficient: once write admission wins, both timeout
    /// boundaries must yield to real completion.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn write_transition_during_grace_awaits_real_completion() {
        let classification_waiting = Arc::new(AtomicBool::new(false));
        let release_classification = Arc::new(AtomicBool::new(false));
        let bounded_wait_started = Arc::new(AtomicBool::new(false));
        let write_finished = Arc::new(AtomicBool::new(false));
        let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);

        let worker_waiting = Arc::clone(&classification_waiting);
        let worker_release = Arc::clone(&release_classification);
        let worker_finished = Arc::clone(&write_finished);
        let call = scope_test_read_settlement_bounds(
            Duration::from_millis(20),
            Duration::from_millis(40),
            Arc::clone(&bounded_wait_started),
            scope_request_read_cancellation(cancel_rx, async move {
                run_interruptible_read(
                    StorageCapability::Sql,
                    "test_write_transition",
                    move |scope| {
                        worker_waiting.store(true, Ordering::Release);
                        while !worker_release.load(Ordering::Acquire) {
                            std::thread::yield_now();
                        }
                        scope.mark_write_committed()?;
                        std::thread::sleep(Duration::from_millis(120));
                        worker_finished.store(true, Ordering::Release);
                        Ok(73i64)
                    },
                )
                .await
            }),
        );
        let handle = tokio::spawn(call);

        tokio::time::timeout(Duration::from_secs(1), async {
            while !classification_waiting.load(Ordering::Acquire) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("raw-SQL worker never reached classification");
        cancel_tx.send(true).unwrap();
        tokio::time::timeout(Duration::from_secs(1), async {
            while !bounded_wait_started.load(Ordering::Acquire) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("cancellation never entered the bounded unclassified wait");

        let admitted_at = WallInstant::now();
        release_classification.store(true, Ordering::Release);
        let result = tokio::time::timeout(Duration::from_secs(1), handle)
            .await
            .expect("admitted write did not reach real completion")
            .unwrap();
        assert_eq!(result.ok(), Some(73));
        assert!(write_finished.load(Ordering::Acquire));
        assert!(
            admitted_at.elapsed() >= Duration::from_millis(120),
            "the grace/hard-cap path returned before the admitted write completed"
        );
    }

    /// Companion to the above: once a raw-SQL work closure has classified
    /// its statement as an admitted write and calls `mark_write_committed`,
    /// cancellation must NOT bound-wait — ADR-005's completion-preserving
    /// contract for writes still applies even though this closure never
    /// registered an interrupt target either.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancellation_after_write_commit_awaits_real_completion() {
        let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
        let started = std::time::Instant::now();
        let call = scope_request_read_cancellation(cancel_rx, async {
            run_interruptible_read(StorageCapability::Sql, "test_write_committed", |scope| {
                scope.mark_write_committed()?;
                std::thread::sleep(Duration::from_millis(900));
                Ok(42i64)
            })
            .await
        });
        let handle = tokio::spawn(call);
        tokio::task::yield_now().await;
        cancel_tx.send(true).unwrap();

        let result = tokio::time::timeout(Duration::from_secs(3), handle)
            .await
            .expect("an admitted write must still complete")
            .unwrap();
        assert_eq!(
            result.ok(),
            Some(42),
            "a committed write must return its real result, never a fabricated timeout"
        );
        assert!(
            started.elapsed() >= Duration::from_millis(900),
            "a committed write must not return before its real completion"
        );
    }
}

#[cfg(test)]
#[path = "read_cancellation_identity_tests.rs"]
mod identity_tests;

#[cfg(test)]
#[path = "read_worker_settlement_tests.rs"]
mod worker_settlement_tests;
