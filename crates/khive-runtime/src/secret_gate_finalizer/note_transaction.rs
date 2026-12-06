//! Record/stamp/audit settlement for explicitly admitted note constructors.

use std::sync::{Arc, Mutex};

use khive_db::stores::event::event_insert_statements;
use khive_storage::{Event, SqlAccess, SqlStatement, SqlWriter, StorageError};
use khive_types::{EventKind, EventOutcome, SubstrateKind};

use super::entity_admission::observe;
use super::log_sink::{FinalizerAuditGap, LogSink, TracingLogSink};
use super::note_admission::PreparedNoteExemption;
use super::outcome::{
    ExemptionCommit, FailureClass, FailureDiagnostic, FinalizerOutcome, Substrate,
};
use crate::atomic_runner::{AtomicOpFailure, AtomicOpPlan, PlanExecutionFailure};
use crate::{RuntimeError, RuntimeResult};

#[derive(Debug)]
enum RecordedFailure {
    Contention,
    Finalization {
        diagnostic: FailureDiagnostic,
        source: Option<Box<StorageError>>,
    },
}

/// Private authority carried only by a plan whose exact candidate was scanned.
#[derive(Debug)]
pub(crate) struct NoteFinalization {
    prepared: PreparedNoteExemption,
    success_audit: Vec<SqlStatement>,
    failure: Arc<Mutex<Option<RecordedFailure>>>,
}

impl Clone for NoteFinalization {
    fn clone(&self) -> Self {
        let mut plan = self.for_settlement();
        plan.failure = Arc::new(Mutex::new(None));
        plan
    }
}

impl PreparedNoteExemption {
    pub(crate) fn into_finalization(self) -> RuntimeResult<NoteFinalization> {
        let mut event = self.attribution.stamp(
            Event::new(
                &self.note.namespace,
                self.entry.verb(),
                EventKind::Audit,
                SubstrateKind::Note,
                "",
            )
            .with_target(self.note.id)
            .with_payload(serde_json::json!({
                "mechanism": "content-sha256-manifest-v1",
                "digest_sha256": self.digest_sha256,
                "field_scope": self.field_scope,
                "manifest_id": self.snapshot.manifest_id(),
                "canonical_verb": self.entry.verb(),
                "namespace": self.note.namespace,
                "overridden_detector": self.overridden_detector,
                "outcome": "exempted",
                "record_id": self.note.id,
                "entry_point": self.entry.family(),
            })),
        );
        event.payload["actor"] = event.actor.clone().into();
        let success_audit = event_insert_statements(&event).map_err(|error| {
            RuntimeError::Internal(format!("finalizer event preparation: {error}"))
        })?;
        Ok(NoteFinalization {
            prepared: self,
            success_audit,
            failure: Arc::new(Mutex::new(None)),
        })
    }
}

pub(crate) fn for_plan(plan: &AtomicOpPlan) -> Option<&NoteFinalization> {
    match plan {
        AtomicOpPlan::AddNote(plan) => plan.note_finalization.as_ref(),
        AtomicOpPlan::Update(plan) => plan.note_finalization.as_ref(),
        _ => None,
    }
}

impl NoteFinalization {
    pub(crate) fn for_settlement(&self) -> Self {
        Self {
            prepared: self.prepared.clone(),
            success_audit: self.success_audit.clone(),
            failure: Arc::clone(&self.failure),
        }
    }

    pub(crate) fn before_record(&self) -> Result<(), AtomicOpFailure> {
        if super::faults::consume_record_write_fail(&self.prepared.note.namespace) {
            return Err(self.fail(FailureClass::RecordWrite, None));
        }
        Ok(())
    }

    pub(crate) fn after_record(&self) -> Result<(), AtomicOpFailure> {
        // The stamp is in the same row DML; there is no second revision.
        if super::faults::consume_stamp_fail(&self.prepared.note.namespace) {
            return Err(self.fail(FailureClass::Stamp, None));
        }
        Ok(())
    }

    pub(crate) async fn write_success(
        &self,
        writer: &mut dyn SqlWriter,
    ) -> Result<(), AtomicOpFailure> {
        if super::faults::consume_success_audit_fail(&self.prepared.note.namespace) {
            return Err(self.fail(FailureClass::SuccessAudit, None));
        }
        for statement in &self.success_audit {
            let affected = writer
                .execute(statement.clone())
                .await
                .map_err(|source| self.fail(FailureClass::SuccessAudit, Some(source)))?;
            if affected != 1 {
                return Err(self.fail(FailureClass::SuccessAudit, None));
            }
        }
        Ok(())
    }

    /// Retain native errors until the transaction owner confirms rollback.
    pub(crate) fn execution_failed(&self, failure: PlanExecutionFailure) -> PlanExecutionFailure {
        match failure {
            PlanExecutionFailure::Storage { source, .. } => {
                self.fail(FailureClass::RecordWrite, Some(source)).into()
            }
            PlanExecutionFailure::Operation(failure) => {
                if matches!(failure, AtomicOpFailure::NoteConflict(_))
                    || failure.note_supersede_refusal().is_some()
                {
                    *self
                        .failure
                        .lock()
                        .expect("note finalizer failure lock poisoned") =
                        Some(RecordedFailure::Contention);
                }
                failure.into()
            }
        }
    }

    pub(crate) fn contention(&self) {
        *self
            .failure
            .lock()
            .expect("note finalizer failure lock poisoned") = Some(RecordedFailure::Contention);
    }

    fn fail(&self, class: FailureClass, source: Option<StorageError>) -> AtomicOpFailure {
        *self
            .failure
            .lock()
            .expect("note finalizer failure lock poisoned") = Some(RecordedFailure::Finalization {
            diagnostic: self.diagnostic(class),
            source: source.map(Box::new),
        });
        AtomicOpFailure::SqlError {
            statement_label: Some("note-manifest-finalization".into()),
            message: format!("note manifest finalization failed at {class:?}"),
        }
    }

    fn diagnostic(&self, class: FailureClass) -> FailureDiagnostic {
        FailureDiagnostic::new(
            self.prepared.note.id,
            Substrate::Note,
            &self.prepared.note.namespace,
            self.prepared.entry.family(),
            class,
        )
    }

    pub(crate) fn finish_commit(&self) {
        observe(
            &self.prepared.note.namespace,
            FinalizerOutcome::Exempted(ExemptionCommit {
                record_id: self.prepared.note.id,
                substrate: Substrate::Note,
                entry_point: self.prepared.entry.family(),
                digest_sha256: self.prepared.digest_sha256.clone(),
                field_scope: self.prepared.field_scope,
                manifest_id: self.prepared.snapshot.manifest_id().into(),
            }),
        );
    }

    /// Called only after the outer owner confirms rollback, never from the
    /// failed writer callback. Native causes survive the best-effort audit.
    pub(crate) async fn finish_rollback(&self, access: &dyn SqlAccess) -> Option<StorageError> {
        let recorded = self
            .failure
            .lock()
            .expect("note finalizer failure lock poisoned")
            .take();
        let (diagnostic, source) = match recorded {
            Some(RecordedFailure::Contention) => return None,
            Some(RecordedFailure::Finalization { diagnostic, source }) => (diagnostic, source),
            None => (self.diagnostic(FailureClass::RecordWrite), None),
        };
        let outcome = match diagnostic.failure_class {
            FailureClass::RecordWrite => FinalizerOutcome::RecordWriteFailed(diagnostic.clone()),
            FailureClass::Stamp => FinalizerOutcome::StampFailed(diagnostic.clone()),
            FailureClass::SuccessAudit => FinalizerOutcome::AuditFailed(diagnostic.clone()),
        };
        observe(&diagnostic.namespace, outcome);
        let event = self.prepared.attribution.stamp(Event::new(
            &diagnostic.namespace, self.prepared.entry.verb(), EventKind::Audit, SubstrateKind::Note, "",
        ).with_target(diagnostic.record_id).with_outcome(EventOutcome::Error).with_payload(serde_json::json!({
            "mechanism": "content-sha256-manifest-v1", "outcome": match diagnostic.failure_class {
                FailureClass::RecordWrite => "record-write-failed",
                FailureClass::Stamp => "stamp-failed",
                FailureClass::SuccessAudit => "audit-failed",
            },
            "diagnostic_id": diagnostic.diagnostic_id, "record_id": diagnostic.record_id,
            "entry_point": diagnostic.entry_point, "failure_class": format!("{:?}", diagnostic.failure_class),
        })));
        let failed = if super::faults::consume_failure_audit_fail(&diagnostic.namespace) {
            true
        } else {
            match event_insert_statements(&event) {
                Err(_) => true,
                Ok(statements) => access
                    .atomic_unit(Box::new(move |writer| {
                        Box::pin(async move {
                            for statement in statements {
                                if writer.execute(statement).await? != 1 {
                                    return Err(StorageError::Internal(
                                        "note finalizer failure audit was not persisted".into(),
                                    ));
                                }
                            }
                            Ok(Box::new(()) as Box<dyn std::any::Any + Send>)
                        })
                    }))
                    .await
                    .is_err(),
            }
        };
        if failed {
            let gap = FinalizerAuditGap {
                failure_class: diagnostic.failure_class,
                diagnostic_id: diagnostic.diagnostic_id,
                record_id: diagnostic.record_id,
                substrate: diagnostic.substrate,
                namespace: diagnostic.namespace,
                entry_point: diagnostic.entry_point,
            };
            TracingLogSink.record_audit_gap(&gap);
            #[cfg(test)]
            super::entity_admission::fixture::record_gap(gap);
        }
        source.map(|source| *source)
    }
}
