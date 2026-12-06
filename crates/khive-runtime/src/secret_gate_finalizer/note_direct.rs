//! Opaque structural note candidates; legacy curation is not an admission route.

use khive_storage::Note;

use super::note_admission::{NoteAdmissionContext, NoteEntryPoint};
use crate::{
    AtomicOpFailure, AtomicOpPlan, AtomicRunOutcome, KhiveRuntime, NamespaceToken, RuntimeError,
    RuntimeResult,
};

#[derive(Debug, Clone, Copy)]
pub enum NoteCandidateOrigin {
    CodeIngest,
    CodeFindingsIngest,
}

/// Capture one immutable manifest snapshot before direct-ingest preparation.
#[derive(Debug, Clone)]
pub struct NoteCandidateContext {
    context: NoteAdmissionContext,
    origin: NoteCandidateOrigin,
}

/// A scanned candidate, without caller authority to mint a stamp or SQL plan.
#[derive(Debug)]
pub struct NoteCandidatePrepared {
    context: NoteCandidateContext,
    candidate: Note,
}

impl NoteCandidateContext {
    pub fn new(namespace: &str, origin: NoteCandidateOrigin) -> Self {
        Self {
            context: NoteAdmissionContext::capture(namespace, NoteEntryPoint::Create, "note"),
            origin,
        }
    }

    pub fn check_fields(
        &self,
        content: &str,
        name: Option<&str>,
        properties: Option<&serde_json::Value>,
    ) -> RuntimeResult<()> {
        self.context.check_fields(Some(content), name, properties)
    }

    pub fn prepare(self, candidate: Note) -> RuntimeResult<NoteCandidatePrepared> {
        self.check_fields(
            &candidate.content,
            candidate.name.as_deref(),
            candidate.properties.as_ref(),
        )?;
        Ok(NoteCandidatePrepared {
            context: self,
            candidate,
        })
    }
}

impl NoteCandidatePrepared {
    pub fn note(&self) -> &Note {
        &self.candidate
    }
}

#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)] // Retain the exact captured snapshot without another allocation.
pub enum NoteCandidateMutation {
    CreateIfAbsent,
    ReplaceIfUnchanged { expected: Note },
}

#[derive(Debug)]
pub enum NoteCandidateAdmission {
    /// No write occurred. Continue the existing clean-candidate storage route.
    Legacy(Note),
    /// The conditional row, FTS, stamp and one audit committed together.
    Committed(Note),
    Conflict,
}

impl KhiveRuntime {
    /// Structural direct-ingest finalization. Dense vectors remain the ingest
    /// owner's responsibility, as for structural entity candidates. Keyed
    /// candidates are excluded until their exact-payload replay contract has an
    /// explicit stamp representation. This does not enable existing curation,
    /// stream or proposal writers.
    pub async fn try_commit_manifest_note_candidate(
        &self,
        token: &NamespaceToken,
        prepared: NoteCandidatePrepared,
        mutation: NoteCandidateMutation,
    ) -> RuntimeResult<NoteCandidateAdmission> {
        let NoteCandidatePrepared {
            mut context,
            candidate,
        } = prepared;
        if candidate.namespace != token.namespace().as_str() {
            return Err(RuntimeError::InvalidInput(
                "direct-ingest note namespace differs from its authorization token".into(),
            ));
        }
        let updating = matches!(&mutation, NoteCandidateMutation::ReplaceIfUnchanged { .. });
        context.context.entry = match context.origin {
            NoteCandidateOrigin::CodeIngest => NoteEntryPoint::CodeIngest { updating },
            NoteCandidateOrigin::CodeFindingsIngest => {
                NoteEntryPoint::CodeFindingsIngest { updating }
            }
        };
        // The initial read is only a decision about admission. Reuse the same
        // immutable snapshot when the complete guarded plan is materialized.
        let (_, finalizer) = context.context.clone().admit(token, candidate.clone())?;
        if finalizer.is_none() {
            return Ok(NoteCandidateAdmission::Legacy(candidate));
        }
        self.validate_note_kind(&candidate.kind)?;
        if candidate
            .salience
            .is_some_and(|value| !value.is_finite() || !(0.0..=1.0).contains(&value))
            || candidate
                .decay_factor
                .is_some_and(|value| !value.is_finite() || value < 0.0)
        {
            return Err(RuntimeError::InvalidInput(
                "invalid note salience or decay factor".into(),
            ));
        }
        crate::note_write::validate_head(&candidate)?;
        if candidate.key.is_some() {
            return Err(RuntimeError::InvalidInput(
                "manifest note candidates do not support keyed writes".into(),
            ));
        }
        if let Some(error) = self.stream_member_error(&candidate).await? {
            return Err(error);
        }
        let _ = self.notes(token)?;
        let _ = self.text(token)?;
        let (note, plan) = match mutation {
            NoteCandidateMutation::CreateIfAbsent => {
                let (mut note, finalizer) = context.context.admit(token, candidate)?;
                note.version = 1;
                let mut statements = vec![crate::atomic_plan::PlanStatement {
                    statement: khive_db::stores::note::note_insert_if_absent_statement(&note),
                    guard: Some(crate::AffectedRowGuard::exactly(1)),
                }];
                statements.extend(
                    khive_db::stores::text::insert_document_statements(
                        "fts_notes",
                        &crate::curation::note_fts_document(&note),
                    )
                    .into_iter()
                    .map(|statement| crate::atomic_plan::PlanStatement {
                        statement,
                        guard: None,
                    }),
                );
                let plan = crate::AddNotePlan {
                    note_id: note.id,
                    note_guard: None,
                    statements,
                    post_commit: crate::PostCommitEffect::None,
                    note_finalization: Some(
                        finalizer
                            .expect("same snapshot and candidate")
                            .into_finalization()?,
                    ),
                };
                (note, AtomicOpPlan::AddNote(Box::new(plan)))
            }
            NoteCandidateMutation::ReplaceIfUnchanged { expected } => {
                if candidate.id != expected.id
                    || candidate.namespace != expected.namespace
                    || candidate.kind != expected.kind
                    || candidate.created_at != expected.created_at
                    || candidate.key != expected.key
                    || candidate.version != expected.version
                {
                    return Err(RuntimeError::InvalidInput(
                        "note finalization CAS snapshot mismatch".into(),
                    ));
                }
                if let Some(error) = self.stream_member_error(&expected).await? {
                    return Err(error);
                }
                let text_changed =
                    candidate.name != expected.name || candidate.content != expected.content;
                let changed = candidate != expected;
                let (note, mut plan) = Self::materialize_note_update_with_admission(
                    token,
                    expected,
                    candidate,
                    text_changed,
                    changed,
                    crate::NoteWriteOptions {
                        embed: Some(false),
                        ..Default::default()
                    },
                    false,
                    chrono::Utc::now().timestamp_micros(),
                    Some(context.context),
                )?;
                // Retain identity predicates in addition to the revision fence.
                let row = &mut plan.statements[0].statement;
                for (column, value) in [
                    (
                        "namespace",
                        khive_storage::SqlValue::Text(note.namespace.clone()),
                    ),
                    ("kind", khive_storage::SqlValue::Text(note.kind.clone())),
                    (
                        "created_at",
                        khive_storage::SqlValue::Integer(note.created_at),
                    ),
                ] {
                    row.params.push(value);
                    row.sql
                        .push_str(&format!(" AND {column} = ?{}", row.params.len()));
                }
                row.sql.push_str(" AND key IS NULL");
                // Structural ingest does not remove or recreate vector rows.
                plan.note_vector_purge = None;
                plan.post_commit = crate::PostCommitEffect::None;
                (note, AtomicOpPlan::Update(Box::new(plan)))
            }
        };
        match crate::run_atomic_unit(self.sql().as_ref(), vec![plan]).await {
            Ok(AtomicRunOutcome::Committed { .. }) => Ok(NoteCandidateAdmission::Committed(note)),
            Ok(AtomicRunOutcome::RolledBack {
                failure: AtomicOpFailure::GuardFailed { .. },
                ..
            }) => Ok(NoteCandidateAdmission::Conflict),
            Ok(AtomicRunOutcome::RolledBack {
                failure: AtomicOpFailure::NoteConflict(conflict),
                ..
            }) => Err(conflict.into_error().into()),
            Ok(AtomicRunOutcome::RolledBack { failure, .. }) => Err(RuntimeError::Internal(
                format!("note manifest finalization rolled back: {failure}"),
            )),
            Err(error) => Err(RuntimeError::Storage(error.0)),
        }
    }
}
