//! Explicitly authorized, single-pass recovery of derived entity indexes.
//!
//! This is a Rust maintenance primitive, not host activation. A supervisor must
//! retain the future through settlement, including after cancellation, and must
//! not start a replacement over a running predecessor (ADR-014 A7 / ADR-119).

use std::sync::Arc;
use std::time::Duration;

use khive_types::Namespace;

use khive_db::pending_index::{
    self, PendingEntityIndex, PendingIndexCursor, PendingIndexPageLimits,
};
use khive_storage::{
    capture_request_read_context, scope_request_read_cancellation, scope_request_read_deadline,
};

use super::entity_pending_index::PendingIndexMutation;
use crate::{KhiveRuntime, RuntimeError, RuntimeResult};

mod source;
mod state;

mod authority;
pub(super) use authority::RecoveryAuthority;
pub use authority::{
    EntityIndexAuthorityDecision, EntityIndexMaintenanceAuthority, EntityIndexStoreIdentity,
};

/// Host-supplied finite pass budgets; no background schedule or defaults.
#[derive(Clone, Copy, Debug)]
pub struct EntityIndexRecoveryLimits {
    /// Bounds examined pending rows, including rows still in backoff.
    pub max_examined: usize,
    pub max_target_attempts: usize,
    /// Payload budget shared by the page, one source projection and one prepared
    /// target. Source admission reserves a conservative expansion allowance;
    /// statement serialization is also checked without allocating another copy.
    /// This is not an allocator/RSS limit or a provider implementation guarantee.
    pub max_prepared_bytes: usize,
    /// Stops new work. Already admitted reads/providers/writers are awaited, not
    /// detached; the host must resolve providers that satisfy its drain bound.
    pub max_elapsed: Duration,
    pub retry_initial: Duration,
    pub retry_max: Duration,
}

impl EntityIndexRecoveryLimits {
    fn validate(self) -> RuntimeResult<Self> {
        if self.max_examined == 0
            || self.max_target_attempts == 0
            || self.max_prepared_bytes < 4096
            || self.max_elapsed.is_zero()
            || self.max_elapsed.as_nanos() > u64::MAX as u128
            || self.retry_initial.is_zero()
            || self.retry_initial > self.retry_max
            || i64::try_from(self.retry_initial.as_micros())
                .ok()
                .filter(|v| *v > 0)
                .is_none()
            || i64::try_from(self.retry_max.as_micros()).is_err()
            || i64::try_from(self.max_prepared_bytes).is_err()
        {
            return Err(RuntimeError::InvalidInput(
                "invalid entity index recovery limits".into(),
            ));
        }
        Ok(self)
    }
}

/// One pass, not a complete backlog census. `next` must be carried into the next
/// pass even when no target was due. At the end of the scan it is `None`.
#[derive(Clone, Debug, Default)]
pub struct EntityIndexRecoveryReport {
    pub examined: usize,
    pub attempted: usize,
    pub published: usize,
    pub failed: usize,
    pub blocked: usize,
    pub authority_denied: usize,
    pub authority_errors: usize,
    pub authority_missing: usize,
    pub refreshed: usize,
    pub retired: usize,
    pub superseded: usize,
    pub oversized: usize,
    pub next: Option<PendingIndexCursor>,
    pub stopped: bool,
}

enum WriteAdmission {
    Authorized(Namespace),
    Superseded,
    Blocked(EntityIndexAuthorityDecision),
    Stopped,
}

struct Pass<'a> {
    runtime: &'a KhiveRuntime,
    authority: RecoveryAuthority,
    now: &'a (dyn Fn() -> i64 + Send + Sync),
    limits: EntityIndexRecoveryLimits,
    report: EntityIndexRecoveryReport,
    yield_after_record: bool,
}

impl KhiveRuntime {
    /// Recover at most one bounded pending page under explicit current authority.
    /// `now` supplies UTC microseconds for persisted retry times; elapsed limits
    /// use a monotonic request deadline. No domain mutation, event replay, hooks,
    /// model enrollment, daemon startup, or alternate publication path is used.
    ///
    /// The caller owns this future until it returns. A cancellation signal stops
    /// new work while admitted work settles. Unknown writer outcomes return the
    /// original typed error immediately after that attempt settles; they are not
    /// converted into failure counts, retries, or completion inferred by reread.
    pub async fn recover_entity_indexes(
        &self,
        authority: Option<Arc<dyn EntityIndexMaintenanceAuthority>>,
        limits: EntityIndexRecoveryLimits,
        after: Option<PendingIndexCursor>,
        cancellation: tokio::sync::watch::Receiver<bool>,
        now: &(dyn Fn() -> i64 + Send + Sync),
    ) -> RuntimeResult<EntityIndexRecoveryReport> {
        let limits = limits.validate()?;
        let Some(checker) = authority else {
            return Ok(EntityIndexRecoveryReport {
                blocked: 1,
                authority_missing: 1,
                next: after,
                ..Default::default()
            });
        };
        let authority = RecoveryAuthority {
            checker,
            store: self.entity_index_store_identity(),
        };
        khive_db::scope_read_worker_settlement(scope_request_read_cancellation(
            cancellation,
            scope_request_read_deadline(limits.max_elapsed, async {
                Pass {
                    runtime: self,
                    authority,
                    now,
                    limits,
                    report: EntityIndexRecoveryReport {
                        next: after,
                        ..Default::default()
                    },
                    yield_after_record: false,
                }
                .run(after)
                .await
            }),
        ))
        .await
    }
}

impl Pass<'_> {
    fn stopped(&mut self) -> bool {
        if capture_request_read_context().stop_reason().is_some() {
            self.report.stopped = true;
        }
        self.report.stopped
    }

    fn authority_blocked(&mut self, decision: EntityIndexAuthorityDecision) -> bool {
        match decision {
            EntityIndexAuthorityDecision::Allowed => return false,
            EntityIndexAuthorityDecision::Denied => self.report.authority_denied += 1,
            EntityIndexAuthorityDecision::GateError => self.report.authority_errors += 1,
            EntityIndexAuthorityDecision::MissingBinding => self.report.authority_missing += 1,
        }
        self.report.blocked += 1;
        true
    }

    fn authorized(&mut self, namespace: &str) -> bool {
        !self.stopped() && !self.authority_blocked(self.authority.check(namespace))
    }

    // All Gate work finishes before an atomic writer is requested. The writer
    // receives only the exact namespace this second check allowed and rechecks
    // equality, generation and revision before any derived-index/pending DML.
    async fn authorize_write(
        &mut self,
        observed: &PendingEntityIndex,
    ) -> RuntimeResult<WriteAdmission> {
        if self.stopped() {
            return Ok(WriteAdmission::Stopped);
        }
        let Some(live) = pending_index::read_live(
            self.runtime.sql().reader().await?.as_mut(),
            observed.entity_id,
        )
        .await?
        else {
            return Ok(WriteAdmission::Superseded);
        };
        if self.stopped() {
            return Ok(WriteAdmission::Stopped);
        }
        let decision = self.authority.check(&live.namespace);
        if decision != EntityIndexAuthorityDecision::Allowed {
            return Ok(WriteAdmission::Blocked(decision));
        }
        if self.stopped() {
            return Ok(WriteAdmission::Stopped);
        }
        if live.inactive
            || live.namespace != observed.namespace
            || live.source_version != observed.source_version
        {
            return Ok(WriteAdmission::Superseded);
        }
        let namespace = Namespace::parse(&live.namespace)
            .map_err(|_| RuntimeError::InvalidInput("invalid recovery namespace".into()))?;
        Ok(WriteAdmission::Authorized(namespace))
    }

    async fn run(
        mut self,
        after: Option<PendingIndexCursor>,
    ) -> RuntimeResult<EntityIndexRecoveryReport> {
        if self.stopped() {
            return Ok(self.report);
        }
        let page = pending_index::due_page(
            self.runtime.sql().reader().await?.as_mut(),
            (self.now)(),
            after.as_ref(),
            PendingIndexPageLimits {
                max_examined: self.limits.max_examined,
                max_bytes: self.limits.max_prepared_bytes / 4,
            },
        )
        .await?;
        self.report.examined = page.examined;
        self.report.oversized = page.oversized.len();
        self.report.blocked = page.oversized.len();
        // A record that consumed the attempt budget yields to later entities.
        // Unattempted targets remain durable for the next sweep. Cancellation
        // before settlement retains the prior cursor instead.
        for record in page.records {
            if self.stopped() || self.report.attempted >= self.limits.max_target_attempts {
                self.report.stopped = true;
                return Ok(self.report);
            }
            let cursor = PendingIndexCursor {
                first_pending_at: record.first_pending_at,
                entity_id: record.entity_id,
            };
            self.yield_after_record = false;
            if !self.recover_record(record).await? {
                if self.yield_after_record {
                    self.report.next = Some(cursor);
                }
                return Ok(self.report);
            }
            self.report.next = Some(cursor);
        }
        self.report.next = page.next;
        Ok(self.report)
    }

    async fn recover_record(&mut self, observed: PendingEntityIndex) -> RuntimeResult<bool> {
        if self.stopped() {
            return Ok(false);
        }
        let live = pending_index::read_live(
            self.runtime.sql().reader().await?.as_mut(),
            observed.entity_id,
        )
        .await?;
        // The host selected this actual store; never infer absence from a
        // namespace-scoped miss. Namespace authority is checked before work.
        let namespace = live
            .as_ref()
            .map_or(observed.namespace.as_str(), |row| row.namespace.as_str());
        if !self.authorized(namespace) {
            return Ok(!self.report.stopped);
        }
        if live.as_ref().is_none_or(|row| row.inactive) {
            if state::retire(self.runtime, observed, live).await? {
                self.report.retired += 1;
            } else {
                self.report.superseded += 1;
            }
            return Ok(true);
        }
        let live = live.expect("active source was checked");
        let record = match state::refresh(
            self.runtime,
            observed,
            live,
            self.limits.max_prepared_bytes / 4,
        )
        .await?
        {
            pending_index::PendingIndexRefresh::Current(record) => record,
            pending_index::PendingIndexRefresh::Refreshed(record) => {
                self.report.refreshed += 1;
                record
            }
            pending_index::PendingIndexRefresh::Superseded => {
                self.report.superseded += 1;
                return Ok(true);
            }
            pending_index::PendingIndexRefresh::Oversized { .. } => {
                self.report.oversized += 1;
                self.report.blocked += 1;
                return Ok(true);
            }
        };
        // Every settled failure schedules a strictly later eligibility time.
        // Oldest eligibility first therefore gives another due target a turn,
        // even when the next host pass occurs after the failed target's delay.
        let mut targets: Vec<_> = record
            .targets
            .iter()
            .filter(|target| !target.done)
            .collect();
        targets.sort_by_key(|target| target.next_eligible_at);
        for target in targets {
            if target.next_eligible_at > (self.now)() {
                continue;
            }
            if self.stopped() {
                return Ok(false);
            }
            if self.report.attempted >= self.limits.max_target_attempts {
                self.report.stopped = true;
                self.yield_after_record = true;
                return Ok(false);
            }
            if !self.authorized(&record.namespace) {
                return Ok(!self.report.stopped);
            }
            // A concurrent successful consumer/backoff write may have changed
            // this target since the page was captured. Do not start it early.
            match state::still_due(
                self.runtime,
                &record,
                &target.kind,
                (self.now)(),
                self.limits.max_prepared_bytes / 4,
            )
            .await?
            {
                PendingIndexMutation::Applied => {}
                PendingIndexMutation::Blocked(decision) => {
                    self.authority_blocked(decision);
                    return Ok(true);
                }
                PendingIndexMutation::Superseded => {
                    self.report.superseded += 1;
                    continue;
                }
                PendingIndexMutation::Oversized => {
                    self.report.oversized += 1;
                    self.report.blocked += 1;
                    return Ok(true);
                }
            }
            if self.stopped() {
                return Ok(false);
            }
            self.report.attempted += 1;
            let prepared = self.prepare(&record, &target.kind).await;
            // Do not publish or record failure after cancellation/authority
            // revocation during provider preparation. The work stays pending.
            if self.stopped() {
                return Ok(false);
            }
            let outcome = match prepared {
                Ok(Some(statements)) => match self.authorize_write(&record).await? {
                    WriteAdmission::Authorized(namespace) => self
                        .runtime
                        .publish_pending_entity_target_bounded(
                            &record,
                            &target.kind,
                            statements,
                            self.limits.max_prepared_bytes / 4,
                            namespace,
                        )
                        .await
                        .map_err(|error| ("index_publish", error)),
                    WriteAdmission::Superseded => Ok(PendingIndexMutation::Superseded),
                    WriteAdmission::Blocked(decision) => {
                        Ok(PendingIndexMutation::Blocked(decision))
                    }
                    WriteAdmission::Stopped => return Ok(false),
                },
                Ok(None) => {
                    self.report.superseded += 1;
                    continue;
                }
                Err(error) => Err(error),
            };
            match outcome {
                Ok(PendingIndexMutation::Applied) => self.report.published += 1,
                Ok(PendingIndexMutation::Blocked(decision)) => {
                    self.authority_blocked(decision);
                    return Ok(true);
                }
                Ok(PendingIndexMutation::Superseded) => self.report.superseded += 1,
                Ok(PendingIndexMutation::Oversized) => {
                    self.report.oversized += 1;
                    self.report.blocked += 1;
                    return Ok(true);
                }
                Err((_, error)) if super::entity_pending_index::unsettled(&error) => {
                    return Err(error)
                }
                Err(("source_read" | "model_snapshot", error)) => return Err(error),
                Err((stage, _)) => {
                    if self.stopped() {
                        return Ok(false);
                    }
                    let namespace = match self.authorize_write(&record).await? {
                        WriteAdmission::Authorized(namespace) => namespace,
                        WriteAdmission::Superseded => {
                            self.report.superseded += 1;
                            continue;
                        }
                        WriteAdmission::Blocked(decision) => {
                            self.authority_blocked(decision);
                            return Ok(true);
                        }
                        WriteAdmission::Stopped => return Ok(false),
                    };
                    match state::failure(
                        self.runtime,
                        &record,
                        &target.kind,
                        stage,
                        (self.now)(),
                        self.limits,
                        namespace,
                    )
                    .await?
                    {
                        PendingIndexMutation::Applied => {
                            self.report.failed += 1;
                            if matches!(
                                stage,
                                "prepared_bytes"
                                    | "invalid_source"
                                    | "blocked_model_missing"
                                    | "blocked_dimensions"
                                    | "blocked_model_unresolved"
                            ) {
                                self.report.blocked += 1;
                            }
                            if stage == "prepared_bytes" {
                                self.report.oversized += 1;
                            }
                        }
                        PendingIndexMutation::Superseded => self.report.superseded += 1,
                        PendingIndexMutation::Blocked(decision) => {
                            self.authority_blocked(decision);
                            return Ok(true);
                        }
                        PendingIndexMutation::Oversized => {
                            self.report.oversized += 1;
                            self.report.blocked += 1;
                            return Ok(true);
                        }
                    }
                }
            }
        }
        Ok(true)
    }
}

#[cfg(test)]
mod bounds_tests;
#[cfg(test)]
mod fairness_tests;
#[cfg(test)]
mod fixture;
#[cfg(test)]
mod publication_guard_tests;
#[cfg(test)]
mod tests;
