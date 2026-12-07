//! A note property patch that commits together with statements the caller hands in.

use std::any::Any;
use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};

use khive_storage::note::NoteFilter;
use khive_storage::{AtomicUnitOp, SqlStatement, StorageCapability, StorageError};
use serde_json::Value;
use uuid::Uuid;

use crate::{KhiveRuntime, NamespaceToken, RuntimeResult};

const OPERATION: &str = "patch_note_property_with_statements";

/// How [`KhiveRuntime::patch_note_property_with_statements`] ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotePatchOutcome {
    /// Every note was patched, and the caller statements committed with the patch.
    Applied,
    /// The patch of note `id` changed `rows` rows where one was expected, so the unit rolled
    /// back: no note was patched and no caller statement kept its change.
    NotApplied {
        /// The first note whose patch did not change exactly one row.
        id: Uuid,
        /// The rows that patch changed.
        rows: u64,
    },
}

impl KhiveRuntime {
    /// Set `json_path` to `value` on every note in `ids` in the token's namespace while each row
    /// still matches `filter`, and run `before` first, in one atomic unit.
    ///
    /// The checks the public note store makes on a property patch run first, before any statement:
    /// the target path, web receipt provenance and an existing secret-gate property on each
    /// target. Each note's patch must then change exactly one row. When one does not, the whole
    /// unit rolls back, the changes of `before` included, and the call answers
    /// [`NotePatchOutcome::NotApplied`].
    ///
    /// `before` runs ahead of the patch, so a statement in it that should change a row only when
    /// the patch applies must state the patch's own row conditions.
    #[allow(clippy::too_many_arguments)]
    pub async fn patch_note_property_with_statements(
        &self,
        token: &NamespaceToken,
        ids: Vec<Uuid>,
        filter: &NoteFilter,
        json_path: &str,
        value: Value,
        updated_at: i64,
        before: Vec<SqlStatement>,
    ) -> RuntimeResult<NotePatchOutcome> {
        let mut seen = HashSet::with_capacity(ids.len());
        let ids: Vec<Uuid> = ids.into_iter().filter(|id| seen.insert(*id)).collect();
        if ids.is_empty() {
            return Err(StorageError::InvalidInput {
                capability: StorageCapability::Notes,
                operation: OPERATION.into(),
                message: "at least one note id is required".to_string(),
            }
            .into());
        }
        let store = self.raw_notes_async(token).await?;
        crate::note_store_guard::check_property_patch_targets(
            store.as_ref(),
            &ids,
            json_path,
            OPERATION,
        )
        .await?;

        let namespace = token.namespace().as_str();
        let mut patches = Vec::with_capacity(ids.len());
        for id in ids {
            let statement = khive_db::stores::note::note_property_patch_statement(
                id, namespace, filter, json_path, &value, updated_at,
            )?;
            patches.push((id, statement));
        }

        let not_applied: Arc<Mutex<Option<NotePatchOutcome>>> = Arc::new(Mutex::new(None));
        let slot = Arc::clone(&not_applied);
        let op: AtomicUnitOp = Box::new(move |writer| {
            Box::pin(async move {
                for statement in before {
                    writer.execute(statement).await?;
                }
                for (id, statement) in patches {
                    let rows = writer.execute(statement).await?;
                    if rows != 1 {
                        *slot.lock().unwrap_or_else(PoisonError::into_inner) =
                            Some(NotePatchOutcome::NotApplied { id, rows });
                        // An error is what rolls the unit back.
                        return Err(StorageError::Conflict {
                            capability: StorageCapability::Notes,
                            operation: OPERATION.into(),
                            message: format!(
                                "guarded update of note {id} changed {rows} rows; expected 1"
                            ),
                        });
                    }
                }
                Ok(Box::new(()) as Box<dyn Any + Send>)
            })
        });
        match self.sql().atomic_unit(op).await {
            Ok(_) => Ok(NotePatchOutcome::Applied),
            Err(error) => {
                // The recorded outcome stands only where the error says the unit rolled back.
                if crate::atomic_runner::atomic_unit_error_allows_recorded_refusal(&error) {
                    if let Some(outcome) = not_applied
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .take()
                    {
                        return Ok(outcome);
                    }
                }
                Err(error.into())
            }
        }
    }
}

#[cfg(test)]
#[path = "note_patch_tests.rs"]
mod tests;
