//! Committed GTD write evidence stored with the task mutation (ADR-019 A10).

use std::any::Any;
use std::cell::RefCell;

use khive_storage::{
    Event, SqlStatement, SqlValue, SqlWriter, StorageError, StorageResult, WriterTaskRequestState,
};
use khive_types::{EventKind, EventOutcome, SubstrateKind};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    EventAttribution, KhiveRuntime, Namespace, NamespaceToken, RuntimeError, RuntimeResult,
};

pub(crate) const PAYLOAD_KEY: &str = "gtd_write";
pub(crate) const GTD_COVERAGE_GAP: &str = "uncovered_separate_gtd_store";

/// The facts established by a guarded task write or a successful assignment replay.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GtdWrite {
    Assignment {
        to_status: String,
    },
    AssignmentReplay,
    /// A canonical same-status note changes the record without moving the task.
    Annotation,
    Transition {
        from_status: String,
        to_status: String,
    },
    Completion {
        from_status: String,
        to_status: String,
    },
    Revisit,
    Repair {
        #[serde(skip_serializing_if = "Option::is_none")]
        from_status: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        to_status: Option<String>,
    },
}

impl GtdWrite {
    fn event_type(&self) -> (&'static str, EventKind) {
        match self {
            Self::Assignment { .. } => ("gtd.assign", EventKind::NoteCreated),
            Self::AssignmentReplay => ("gtd.assign", EventKind::Audit),
            Self::Annotation => ("gtd.transition", EventKind::NoteUpdated),
            Self::Transition { .. } => ("gtd.transition", EventKind::TaskTransitioned),
            Self::Completion { .. } => ("gtd.complete", EventKind::TaskTransitioned),
            Self::Revisit => ("gtd.revisit", EventKind::NoteUpdated),
            Self::Repair { .. } => ("gtd.repair", EventKind::NoteUpdated),
        }
    }
}

/// Stable identity of one GTD member within a committed atomic batch.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct GtdBatchMember {
    pub batch_event_id: Uuid,
    pub op_index: u32,
}

/// Typed payload stored by the task writer. A legacy row may lack this payload.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub(crate) struct GtdWriteEvidence {
    pub task_id: Uuid,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub batch_event_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub op_index: Option<u32>,
    #[serde(flatten)]
    pub write: GtdWrite,
}

impl GtdWriteEvidence {
    pub(crate) fn read(event: &Event) -> Option<Self> {
        let legacy_create_verb = event.kind == EventKind::NoteCreated && event.verb == "create";
        if event.outcome != EventOutcome::Success
            || (!is_gtd_write_verb(&event.verb) && !legacy_create_verb)
        {
            return None;
        }
        let value = event.payload.get(PAYLOAD_KEY)?;
        let evidence: Self = serde_json::from_value(value.clone()).ok()?;
        let (verb, kind) = evidence.write.event_type();
        let matches_verb = verb == event.verb
            || (legacy_create_verb && matches!(&evidence.write, GtdWrite::Assignment { .. }));
        (matches_verb && kind == event.kind && Some(evidence.task_id) == event.target_id)
            .then_some(evidence)
    }
}

/// Prepared immutable event evidence with the identity used by dispatch audit.
pub struct PreparedGtdEvent {
    receipt: GtdEventReceipt,
    pub statements: Vec<SqlStatement>,
}

/// A core event link to record after the applying task transaction succeeds.
#[derive(Clone, Debug)]
pub struct GtdEventReceipt {
    pub(crate) id: Uuid,
    pub(crate) namespace: Namespace,
}

pub(crate) const DIAGNOSTIC_KEY: &str = "gtd_write_diagnostic";

/// Established outcomes with no lifecycle mutation.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GtdNoChange {
    AssignmentReplay,
    SameStatusNoop,
    RepairDryRun,
    RefusedAfterHandler,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum GtdDiagnostic {
    Linked {
        event_ids: Vec<Uuid>,
        #[serde(skip_serializing_if = "Option::is_none")]
        withheld_event_count: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        settlement_unknown: Option<bool>,
    },
    NoLifecycleChange {
        reason: GtdNoChange,
    },
    SettlementUnknown,
    Withheld {
        withheld_event_count: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        settlement_unknown: Option<bool>,
    },
}

#[derive(Default)]
pub(crate) struct GtdDispatchCapture {
    committed: Vec<GtdEventReceipt>,
    no_change: Option<GtdNoChange>,
    settlement_unknown: bool,
}

impl GtdDispatchCapture {
    pub(crate) fn diagnostic(&self, namespace: &Namespace) -> Option<GtdDiagnostic> {
        if self.no_change == Some(GtdNoChange::AssignmentReplay) {
            return self
                .no_change
                .map(|reason| GtdDiagnostic::NoLifecycleChange { reason });
        }
        let event_ids: Vec<_> = self
            .committed
            .iter()
            .filter(|receipt| &receipt.namespace == namespace)
            .map(|receipt| receipt.id)
            .collect();
        let withheld = (self.committed.len() - event_ids.len()) as u64;
        if !event_ids.is_empty() {
            return Some(GtdDiagnostic::Linked {
                event_ids,
                withheld_event_count: (withheld > 0).then_some(withheld),
                settlement_unknown: self.settlement_unknown.then_some(true),
            });
        }
        if withheld > 0 {
            return Some(GtdDiagnostic::Withheld {
                withheld_event_count: withheld,
                settlement_unknown: self.settlement_unknown.then_some(true),
            });
        }
        if self.settlement_unknown {
            return Some(GtdDiagnostic::SettlementUnknown);
        }
        self.no_change
            .map(|reason| GtdDiagnostic::NoLifecycleChange { reason })
    }
}

tokio::task_local! {
    static DISPATCH_EVIDENCE: RefCell<GtdDispatchCapture>;
}

pub(crate) fn is_gtd_write_verb(verb: &str) -> bool {
    matches!(
        verb,
        "gtd.assign" | "gtd.transition" | "gtd.complete" | "gtd.revisit" | "gtd.repair"
    )
}

pub(crate) async fn capture_dispatch_evidence(
    handler: impl std::future::Future<Output = RuntimeResult<serde_json::Value>>,
) -> (RuntimeResult<serde_json::Value>, GtdDispatchCapture) {
    DISPATCH_EVIDENCE
        .scope(RefCell::default(), async {
            let result = handler.await;
            if result.as_ref().is_err_and(|error| {
                use crate::error::DomainDisposition;
                error.batch_write_disposition() == Some(DomainDisposition::NotCommitted)
                    || matches!(error.refusal_source(), RuntimeError::InvalidInput(_))
            }) {
                note_gtd_no_change(GtdNoChange::RefusedAfterHandler);
            }
            let capture = DISPATCH_EVIDENCE.with(|slot| slot.take());
            (result, capture)
        })
        .await
}

/// Record an exact no-lifecycle outcome established by the task handler.
pub fn note_gtd_no_change(reason: GtdNoChange) {
    let _ = DISPATCH_EVIDENCE.try_with(|slot| slot.borrow_mut().no_change = Some(reason));
}

/// Preserve evidence the task writer established about a failed operation.
pub fn gtd_writer_failure(error: StorageError) -> RuntimeError {
    match error.writer_request_state() {
        Some(
            WriterTaskRequestState::NotStarted | WriterTaskRequestState::TransactionRolledBack,
        ) => {
            note_gtd_no_change(GtdNoChange::RefusedAfterHandler);
        }
        Some(WriterTaskRequestState::SideEffectsUnknown) => {
            let _ = DISPATCH_EVIDENCE.try_with(|slot| slot.borrow_mut().settlement_unknown = true);
        }
        None => {}
    }
    RuntimeError::Storage(error)
}

impl GtdEventReceipt {
    /// Record a visible event link for the generic audit of this request.
    pub fn committed(self) {
        let _ = DISPATCH_EVIDENCE.try_with(|slot| slot.borrow_mut().committed.push(self));
    }
}

impl PreparedGtdEvent {
    /// Retain the identity for linking after commit.
    pub fn receipt(&self) -> GtdEventReceipt {
        self.receipt.clone()
    }

    /// Execute the prepared event insert and projections on the task writer.
    pub async fn append_on_writer(self, writer: &mut dyn SqlWriter) -> StorageResult<()> {
        for statement in self.statements {
            writer.execute(statement).await?;
        }
        Ok(())
    }
}

/// Build the existing core event and its projections as statements for the
/// same applying SQLite writer that changes the task. The caller must have
/// already resolved the record and guarded its live snapshot.
pub fn prepare_gtd_write(
    token: &NamespaceToken,
    task_namespace: &str,
    task_id: Uuid,
    write: GtdWrite,
    batch: Option<GtdBatchMember>,
) -> RuntimeResult<PreparedGtdEvent> {
    let (namespace, event) = gtd_write_event(token, task_namespace, task_id, write, batch)?;
    prepare_event(namespace, event)
}

pub(crate) fn prepare_gtd_assignment_event(
    token: &NamespaceToken,
    note: &khive_storage::Note,
    status: &str,
    keyed: bool,
) -> RuntimeResult<PreparedGtdEvent> {
    let (namespace, mut event) = gtd_write_event(
        token,
        &note.namespace,
        note.id,
        GtdWrite::Assignment {
            to_status: status.to_owned(),
        },
        None,
    )?;
    // The old unkeyed creator already emitted a NoteCreated domain event
    // under the shared create verb. Keep its metadata and add the typed facts
    // to that same event, now enlisted in the applying transaction.
    if !keyed {
        event.verb = "create".into();
    }
    event.payload["id"] = serde_json::json!(note.id);
    event.payload["namespace"] = serde_json::json!(note.namespace);
    event.payload["kind"] = serde_json::json!(note.kind);
    event.payload["salience"] = serde_json::json!(note.salience);
    prepare_event(namespace, event)
}

fn gtd_write_event(
    token: &NamespaceToken,
    task_namespace: &str,
    task_id: Uuid,
    write: GtdWrite,
    batch: Option<GtdBatchMember>,
) -> RuntimeResult<(Namespace, Event)> {
    let namespace = Namespace::parse(task_namespace).map_err(|error| {
        RuntimeError::Internal(format!(
            "GTD evidence has an invalid task namespace: {error}"
        ))
    })?;
    let (verb, kind) = write.event_type();
    let event = EventAttribution::from_token(&token.with_namespace(namespace.clone()))
        .stamp(Event::new(
            task_namespace,
            verb,
            kind,
            SubstrateKind::Note,
            "",
        ))
        .with_target(task_id);
    let evidence = GtdWriteEvidence {
        task_id,
        actor: (!token.actor().is_anonymous()).then(|| event.actor.clone()),
        batch_event_id: batch.map(|member| member.batch_event_id),
        op_index: batch.map(|member| member.op_index),
        write,
    };
    let payload = serde_json::to_value(evidence).map_err(|error| {
        RuntimeError::Internal(format!("serialize committed GTD evidence: {error}"))
    })?;
    let mut event = event.with_payload(serde_json::json!({ (PAYLOAD_KEY): payload }));
    if let Some(batch) = batch {
        event = event.with_aggregate("gtd_atomic_batch", batch.batch_event_id);
    }
    Ok((namespace, event))
}

fn prepare_event(namespace: Namespace, event: Event) -> RuntimeResult<PreparedGtdEvent> {
    Ok(PreparedGtdEvent {
        receipt: GtdEventReceipt {
            id: event.id,
            namespace,
        },
        statements: event_statements(&event)?,
    })
}

/// Anchor a batch's member links in the same writer unit as the first member.
pub fn gtd_batch_anchor_statements(
    token: &NamespaceToken,
    batch_event_id: Uuid,
) -> RuntimeResult<Vec<SqlStatement>> {
    let namespace = token.namespace().as_str();
    let mut anchor = EventAttribution::from_token(token).stamp(
        Event::new(
            namespace,
            "atomic.batch",
            EventKind::Audit,
            SubstrateKind::Event,
            "",
        )
        .with_payload(serde_json::json!({"kind": "gtd_atomic_batch"})),
    );
    anchor.id = batch_event_id;
    // The anchor is a batch fact. Only individual member rows have an op index.
    anchor.op_index = None;
    anchor.ref_resolution = None;
    event_statements(&anchor)
}

fn event_statements(event: &Event) -> RuntimeResult<Vec<SqlStatement>> {
    khive_db::stores::event::event_insert_statements(event)
        .map_err(|error| RuntimeError::Internal(format!("prepare committed GTD event: {error}")))
}

impl KhiveRuntime {
    /// Commit a replay receipt while the same task snapshot still holds the key.
    pub async fn record_gtd_assignment_replay(
        &self,
        token: &NamespaceToken,
        snapshot: &khive_storage::Note,
        key: &str,
    ) -> RuntimeResult<()> {
        let namespace = token.namespace().as_str();
        let event = prepare_gtd_write(
            token,
            namespace,
            snapshot.id,
            GtdWrite::AssignmentReplay,
            None,
        )?;
        let receipt = event.receipt();
        let live_holder = SqlStatement {
            sql: "SELECT 1 FROM notes \
                  WHERE id = ?1 AND namespace = ?2 AND kind = 'task' \
                    AND key = ?3 AND content = ?4 AND version = ?5 AND updated_at = ?6 \
                    AND deleted_at IS NULL"
                .into(),
            params: vec![
                SqlValue::Text(snapshot.id.to_string()),
                SqlValue::Text(namespace.to_owned()),
                SqlValue::Text(key.to_owned()),
                SqlValue::Text(snapshot.content.clone()),
                SqlValue::Integer(snapshot.version),
                SqlValue::Integer(snapshot.updated_at),
            ],
            label: Some("gtd_assignment_replay_holder".into()),
        };
        let result = self
            .sql()
            .atomic_unit(Box::new(move |writer| {
                Box::pin(async move {
                    let live = writer.query_row(live_holder).await?.is_some();
                    if live {
                        event.append_on_writer(writer).await?;
                    }
                    Ok(Box::new(live) as Box<dyn Any + Send>)
                })
            }))
            .await
            .map_err(gtd_writer_failure)?;
        let live = *result
            .downcast::<bool>()
            .map_err(|_| RuntimeError::Internal("invalid GTD assignment replay outcome".into()))?;
        if !live {
            note_gtd_no_change(GtdNoChange::RefusedAfterHandler);
            return Err(khive_types::KhiveError::conflict(
                "gtd.assign: the replay task changed before its key could be verified",
            )
            .into());
        }
        receipt.committed();
        note_gtd_no_change(GtdNoChange::AssignmentReplay);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn gtd_writer_reports_unknown_settlement_without_erasing_confirmed_prior_events() {
        let local = Namespace::local();
        let foreign = Namespace::parse("private-scope").unwrap();
        let local_id = Uuid::new_v4();
        let foreign_id = Uuid::new_v4();
        let unknown =
            || StorageError::writer_task_terminated(WriterTaskRequestState::SideEffectsUnknown);

        let (result, notice) =
            capture_dispatch_evidence(async { Err(gtd_writer_failure(unknown())) }).await;
        assert!(result.is_err());
        assert_eq!(
            serde_json::to_value(notice.diagnostic(&local)).unwrap(),
            json!({"kind":"settlement_unknown"})
        );

        let (result, notice) = capture_dispatch_evidence(async {
            GtdEventReceipt {
                id: local_id,
                namespace: local.clone(),
            }
            .committed();
            GtdEventReceipt {
                id: foreign_id,
                namespace: foreign.clone(),
            }
            .committed();
            Err(gtd_writer_failure(unknown()))
        })
        .await;
        assert!(result.is_err());
        let diagnostic = serde_json::to_value(notice.diagnostic(&local)).unwrap();
        assert_eq!(
            diagnostic,
            json!({
                "kind":"linked",
                "event_ids":[local_id],
                "withheld_event_count":1,
                "settlement_unknown":true,
            })
        );
        assert!(!diagnostic.to_string().contains(&foreign_id.to_string()));
        assert!(!diagnostic.to_string().contains(foreign.as_str()));
    }

    #[tokio::test]
    async fn gtd_assignment_replay_evidence_requires_the_observed_revision() {
        use khive_storage::{EventFilter, Note, PageRequest};

        let runtime = KhiveRuntime::memory().unwrap();
        let token = runtime.authorize(Namespace::local()).unwrap();
        let store = runtime.notes(&token).unwrap();
        let mut note = Note::new("local", "task", "parked note");
        note.key = Some("replay-audit-key".into());
        let id = note.id;
        store.upsert_note(note).await.unwrap();
        let before = store.get_note(id).await.unwrap().unwrap();
        runtime
            .sql()
            .writer()
            .await
            .unwrap()
            .execute(SqlStatement {
                sql: "UPDATE notes SET version = version + 1 WHERE id = ?1".into(),
                params: vec![SqlValue::Text(id.to_string())],
                label: Some("revisit_replay_test_revision".into()),
            })
            .await
            .unwrap();
        let current = store.get_note(id).await.unwrap().unwrap();
        assert_eq!(current.updated_at, before.updated_at);
        assert_eq!(current.version, before.version + 1);
        assert!(runtime
            .record_gtd_assignment_replay(&token, &before, "replay-audit-key")
            .await
            .is_err());

        runtime
            .record_gtd_assignment_replay(&token, &current, "replay-audit-key")
            .await
            .unwrap();
        let rows = runtime
            .events(&token)
            .unwrap()
            .query_events(
                EventFilter::default(),
                PageRequest {
                    limit: 10,
                    offset: 0,
                },
            )
            .await
            .unwrap()
            .items;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].target_id, Some(id));
        assert_eq!(rows[0].payload["gtd_write"]["kind"], "assignment_replay");
    }
}
