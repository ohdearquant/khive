//! Keep the legacy creation row write and memory target check in one transaction.

use khive_storage::{Note, NoteStore, SqlStatement, SqlValue};

use crate::atomic_runner::{
    run_prepared_atomic_unit, PreparedAtomicError, PreparedAtomicOp, PreparedAtomicOutcome,
};
use crate::note_write::NoteSupersedeTarget;
use crate::sql;
use crate::{KhiveRuntime, RuntimeError, RuntimeResult};

impl KhiveRuntime {
    pub(super) async fn insert_created_memory(
        &self,
        notes: &dyn NoteStore,
        note: &Note,
        target: Box<NoteSupersedeTarget>,
    ) -> RuntimeResult<()> {
        // Keep the accessor's existing policy checks, including an existing UUID's
        // immutable identity. The caller has already acquired/initialized that accessor.
        crate::note_store_guard::validate_note_upsert(notes, note).await?;
        let statement = khive_db::stores::note::note_upsert_statement(note);
        let id = note.id.to_string();
        let op: PreparedAtomicOp<(), String> = Box::new(move |writer| {
            Box::pin(async move {
                if let Some(message) = target.refusal(writer).await? {
                    return Err(PreparedAtomicError::Refused {
                        failure: message,
                        message: "memory creation target refused".into(),
                    });
                }
                writer.execute(statement).await?;
                // Match NoteStore::upsert_note's idempotent safeguard as well as
                // the schema's INSERT trigger, without advancing an existing sequence.
                writer
                    .execute(
                        SqlStatement::new(
                            sql!("note-create-assign-sequence"),
                            vec![SqlValue::Text(id)],
                        )
                        .labelled("note-create-sequence"),
                    )
                    .await?;
                Ok(((), Vec::new()))
            })
        });
        match run_prepared_atomic_unit(self.sql().as_ref(), op).await? {
            PreparedAtomicOutcome::Committed { .. } => Ok(()),
            PreparedAtomicOutcome::RolledBack(message) => Err(RuntimeError::InvalidInput(message)),
        }
    }
}

#[cfg(test)]
#[path = "../note_creation_tests.rs"]
mod tests;
