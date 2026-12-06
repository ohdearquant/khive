//! A message pair claims its caller key before any extra statement of the unit runs.
//!
//! The claim decides a duplicate-key race, so a competing pair loses at the claim and replays the
//! existing holder instead of failing at a later row.

use khive_storage::{Note, SqlStatement, SqlValue};
use khive_types::{Details, KhiveError};
use uuid::Uuid;

use crate::atomic_message::{prepare_atomic_notes_admitted, AtomicNoteOptions, AtomicNoteSpec};
use crate::atomic_plan::{AffectedRowGuard, PlanStatement};
use crate::atomic_runner::{run_atomic_unit, AtomicOpFailure, AtomicOpPlan, AtomicRunOutcome};
use crate::{KhiveRuntime, RuntimeError, RuntimeResult};

const KEY_CLAIM: &str = "message-key-claim";

pub enum KeyedMessageWrite {
    Created {
        notes: Vec<Note>,
        embedding_truncation: crate::retrieval::EmbeddingTruncationReport,
    },
    Existing(Uuid),
}

/// Create two caller-namespaced message notes, an outbound copy and its
/// recipient copy, or return the outbound holder after rolling back a competing
/// pair. The comm layer verifies payload
/// and sibling integrity before treating `Existing` as a successful replay.
pub async fn create_keyed_message_pair(
    runtime: &KhiveRuntime,
    specs: [AtomicNoteSpec<'_>; 2],
    physical_key: &str,
) -> RuntimeResult<KeyedMessageWrite> {
    create_keyed_message_pair_with_attachments(runtime, specs, physical_key, &[]).await
}

/// Include every copy's attachments in the same unit, ahead of the key claim.
pub async fn create_keyed_message_pair_with_attachments(
    runtime: &KhiveRuntime,
    specs: [AtomicNoteSpec<'_>; 2],
    physical_key: &str,
    attachments: &[khive_storage::NewAttachment],
) -> RuntimeResult<KeyedMessageWrite> {
    create_keyed_message_pair_with_extra_statements(
        runtime,
        specs.into(),
        physical_key,
        attachments,
        Vec::new(),
    )
    .await
}

/// Like [`create_keyed_message_pair_with_attachments`], and also commit `extra_statements` in the
/// same unit, after the attachments and after the key claim. The claim is the only statement that
/// decides a duplicate-key race: a competing write loses there, before any extra row is written,
/// and the existing holder is returned. A winning write commits the claim, the notes, the
/// attachments and the extra rows together.
///
/// `specs` is the outbound copy first, then its recipient copies: a pairwise message has one, a
/// forum topic post has one per other participant and none when the poster is the topic's only
/// participant. Only the outbound copy holds the key.
pub async fn create_keyed_message_pair_with_extra_statements(
    runtime: &KhiveRuntime,
    specs: Vec<AtomicNoteSpec<'_>>,
    physical_key: &str,
    attachments: &[khive_storage::NewAttachment],
    extra_statements: Vec<SqlStatement>,
) -> RuntimeResult<KeyedMessageWrite> {
    crate::atomic_message::validate_note_attachments(runtime, attachments)?;
    crate::secret_gate::check_at(physical_key, "note", "key")?;
    let Some(first) = specs.first() else {
        return Err(RuntimeError::InvalidInput(
            "a keyed message write requires an outbound copy".into(),
        ));
    };
    let namespace = first.token.namespace().as_str().to_owned();
    let actor = first.token.actor().id.clone();
    let mut ids = std::collections::HashSet::new();
    if specs.iter().any(|spec| {
        spec.kind != "message"
            || spec.token.namespace().as_str() != namespace
            || spec.token.actor().id != actor
            || !spec.id.is_some_and(|id| ids.insert(id))
    }) {
        return Err(RuntimeError::InvalidInput(
            "a keyed message write requires distinct IDs in one actor namespace".into(),
        ));
    }
    let mut prepared = prepare_atomic_notes_admitted(
        runtime,
        specs,
        AtomicNoteOptions::default(),
        crate::secret_gate_finalizer::note_admission::NoteEntryPoint::AtomicMessage,
    )
    .await?;
    crate::atomic_message::append_note_attachments(&mut prepared, attachments)?;
    let outbound_id = prepared.notes[0].id;
    for (plan, note) in prepared.plans.iter_mut().zip(&prepared.notes) {
        let AtomicOpPlan::AddNote(plan) = plan else {
            return Err(RuntimeError::Internal(
                "expected prepared message note".into(),
            ));
        };
        // A caller-supplied UUID must never turn pair creation into an upsert.
        plan.statements[0].statement =
            khive_db::stores::note::note_insert_if_absent_statement(note);
    }
    let Some(AtomicOpPlan::AddNote(last)) = prepared.plans.last_mut() else {
        return Err(RuntimeError::Internal(
            "expected recipient message plan".into(),
        ));
    };
    last.statements.push(PlanStatement {
        statement: SqlStatement {
            sql: "UPDATE OR IGNORE notes SET key = ?1 WHERE id = ?2 AND namespace = ?3 \
                  AND kind = 'message' AND key IS NULL AND deleted_at IS NULL"
                .into(),
            params: vec![
                SqlValue::Text(physical_key.to_owned()),
                SqlValue::Text(outbound_id.to_string()),
                SqlValue::Text(namespace.clone()),
            ],
            label: Some(KEY_CLAIM.into()),
        },
        guard: Some(AffectedRowGuard::exactly(1)),
    });
    // The claim is the only statement that decides a duplicate-key race, so it runs before the
    // extra statements. A competing pair then rolls back here and replays the existing holder;
    // were an extra row (for example a transport row keyed by the same logical id) placed first,
    // the loser would fail on that row and surface as an internal error instead of a replay.
    crate::atomic_message::append_extra_statements(&mut prepared, extra_statements)?;

    match run_atomic_unit(runtime.sql().as_ref(), prepared.plans).await {
        Ok(AtomicRunOutcome::Committed { .. }) => {
            prepared.notes[0].key = Some(physical_key.to_owned());
            Ok(KeyedMessageWrite::Created {
                notes: prepared.notes,
                embedding_truncation: prepared.embedding_truncation,
            })
        }
        Ok(AtomicRunOutcome::RolledBack {
            failure:
                AtomicOpFailure::GuardFailed {
                    statement_label,
                    observed: 0,
                    ..
                },
            ..
        }) if statement_label.as_deref() == Some(KEY_CLAIM) => {
            find_keyed_message_holder(runtime, &namespace, physical_key)
                .await?
                .map(KeyedMessageWrite::Existing)
                .ok_or_else(|| {
                    KhiveError::unavailable("message key holder disappeared during reconciliation")
                        .with_details(Details::new_owned([(
                            "reason",
                            "key_holder_unresolved".into(),
                        )]))
                        .into()
                })
        }
        Ok(AtomicRunOutcome::RolledBack {
            failed_op_index,
            failure,
        }) => Err(RuntimeError::Internal(format!(
            "atomic message pair rolled back at op {failed_op_index}: {failure}"
        ))),
        Err(error) => Err(RuntimeError::Storage(error.0)),
    }
}

/// Look up the live outbound holder without preparing or attempting a write.
/// The comm layer must validate the request and intact pair before returning it.
pub async fn find_keyed_message_holder(
    runtime: &KhiveRuntime,
    namespace: &str,
    physical_key: &str,
) -> RuntimeResult<Option<Uuid>> {
    let holder = runtime
        .sql()
        .reader()
        .await?
        .query_scalar(SqlStatement {
            sql: "SELECT id FROM notes WHERE namespace = ?1 AND kind = 'message' \
              AND key = ?2 AND deleted_at IS NULL LIMIT 1"
                .into(),
            params: vec![
                SqlValue::Text(namespace.to_owned()),
                SqlValue::Text(physical_key.to_owned()),
            ],
            label: Some("message-key-holder".into()),
        })
        .await?;
    match holder {
        Some(SqlValue::Text(id)) => Uuid::parse_str(&id)
            .map(Some)
            .map_err(|error| RuntimeError::Internal(format!("invalid message holder id: {error}"))),
        None => Ok(None),
        Some(_) => Err(RuntimeError::Internal(
            "message holder id is not text".into(),
        )),
    }
}

#[cfg(test)]
#[path = "keyed_message_tests.rs"]
mod tests;
