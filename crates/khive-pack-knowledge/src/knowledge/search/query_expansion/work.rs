//! Request-local admission ledgers. Outside the opt-in scope every hook is a no-op.

use std::cell::RefCell;
use std::future::Future;

use khive_runtime::{ExpansionBudget, ExpansionCharge, ExpansionLimits};
use khive_storage::StorageError;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

tokio::task_local! {
    static WORK: RefCell<Work>;
}

struct Work {
    budget: ExpansionBudget,
    charged: [usize; 7],
    fts_rows: usize,
    ann_rows: usize,
    refused: bool,
    deadline: Instant,
    cancel: CancellationToken,
}

impl Drop for Work {
    fn drop(&mut self) {
        tracing::debug!(
            fts_calls = self.charged[0],
            fts_rows = self.charged[1],
            embedding_calls = self.charged[2],
            ann_calls = self.charged[3],
            ann_raw_candidates = self.charged[4],
            row_hydrations = self.charged[5],
            namespace_backend_calls = self.charged[6],
            refused = self.refused,
            "knowledge query expansion charged work"
        );
    }
}

pub(super) async fn scope<T>(
    limits: &ExpansionLimits,
    deadline: Instant,
    cancel: CancellationToken,
    body: impl Future<Output = T>,
) -> T {
    WORK.scope(
        RefCell::new(Work {
            budget: ExpansionBudget::new(limits),
            charged: [0; 7],
            fts_rows: 0,
            ann_rows: 0,
            refused: false,
            deadline,
            cancel,
        }),
        body,
    )
    .await
}

fn stopped() -> StorageError {
    StorageError::Timeout {
        operation: "knowledge.query_expansion".into(),
    }
}

pub(crate) fn charge(kind: ExpansionCharge, units: usize) -> Result<(), StorageError> {
    WORK.try_with(|work| {
        let mut work = work.borrow_mut();
        if work.refused
            || work.cancel.is_cancelled()
            || Instant::now() >= work.deadline
            || !work.budget.charge(kind, units)
        {
            work.refused = true;
            return Err(stopped());
        }
        work.charged[kind as usize] += units;
        Ok(())
    })
    .unwrap_or(Ok(()))
}

pub(super) fn begin_variant(fts_rows: usize, ann_rows: usize) {
    WORK.with(|work| {
        let mut work = work.borrow_mut();
        work.fts_rows = fts_rows;
        work.ann_rows = ann_rows;
    });
}

/// Reserve the full bounded backend window before dispatch. Unused reservations
/// stay with this variant; they are never transferred to another variant.
pub(crate) fn fts_window(requested: usize) -> Result<usize, StorageError> {
    let bounded = WORK
        .try_with(|work| {
            let mut work = work.borrow_mut();
            let bounded = requested.min(work.fts_rows);
            if bounded == 0 {
                work.refused = true;
                return Err(stopped());
            }
            work.fts_rows -= bounded;
            Ok(bounded)
        })
        .unwrap_or(Ok(requested))?;
    charge(ExpansionCharge::FtsRows, bounded)?;
    Ok(bounded)
}

pub(super) fn ann_window(requested: usize) -> Result<usize, StorageError> {
    let bounded = WORK.with(|work| {
        let mut work = work.borrow_mut();
        let bounded = requested.min(work.ann_rows);
        if bounded == 0 {
            work.refused = true;
            return Err(stopped());
        }
        work.ann_rows -= bounded;
        Ok(bounded)
    })?;
    charge(ExpansionCharge::AnnRawCandidates, bounded)?;
    charge(ExpansionCharge::AnnCalls, 1)?;
    Ok(bounded)
}

pub(super) fn active() -> bool {
    WORK.with(|work| {
        let work = work.borrow();
        !work.refused && !work.cancel.is_cancelled() && Instant::now() < work.deadline
    })
}

pub(super) fn quota(total: usize, variants: usize, index: usize) -> usize {
    total / variants + usize::from(index < total % variants)
}

/// Divide the variant's initial bounded windows across its existing term loop.
/// Widening still consumes the same remaining variant ledger.
pub(crate) fn initial_fts_window(requested: usize, terms: usize) -> usize {
    WORK.try_with(|work| requested.min((work.borrow().fts_rows / terms.max(1)).max(1)))
        .unwrap_or(requested)
}

/// The supervisor owns cancellation of the waiter; once a generated phase is
/// admitted, retain its future until it settles. The baseline keeps its exact
/// existing early-return wrapper.
pub(crate) async fn read_phase<T>(
    operation: &'static str,
    read: impl Future<Output = T>,
) -> Result<T, StorageError> {
    if WORK.try_with(|_| ()).is_err() {
        return khive_storage::await_request_read_phase(operation, read).await;
    }
    khive_storage::ensure_request_read_active(operation)?;
    charge(ExpansionCharge::NamespaceBackendCalls, 0)?;
    let result = read.await;
    khive_storage::ensure_request_read_active(operation)?;
    charge(ExpansionCharge::NamespaceBackendCalls, 0)?;
    Ok(result)
}

#[cfg(test)]
#[path = "work_tests.rs"]
mod tests;
