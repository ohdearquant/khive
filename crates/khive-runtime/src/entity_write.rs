//! Entity write preconditions evaluated in the transaction.

use khive_storage::{
    Entity, EntityKeyHolder, SqlReader, SqlStatement, SqlValue, SqlWriter, StorageError,
};
use khive_types::{Details, KhiveError};
use uuid::Uuid;

use crate::{RuntimeError, RuntimeResult};

/// A caller's entity revision did not match the live writer-transaction row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntityVersionConflict {
    pub expected: i64,
    pub current: i64,
}

impl EntityVersionConflict {
    pub fn into_error(self) -> KhiveError {
        KhiveError::conflict("entity version precondition failed").with_details(Details::new_owned(
            vec![
                ("reason", "version_conflict".to_owned()),
                ("expected_version", self.expected.to_string()),
                ("current_version", self.current.to_string()),
            ],
        ))
    }
}

#[derive(Debug, Clone)]
pub(crate) struct EntityWriteGuard {
    pub(crate) id: Uuid,
    pub(crate) expected_version: i64,
}

pub(crate) fn validate_expected_version(expected: Option<i64>) -> RuntimeResult<()> {
    if expected.is_some_and(|value| value < 1) {
        return Err(RuntimeError::InvalidInput(
            "expected_version must be a positive integer".into(),
        ));
    }
    Ok(())
}

impl EntityWriteGuard {
    pub(crate) async fn check(
        &self,
        writer: &mut dyn SqlWriter,
    ) -> Result<Option<EntityVersionConflict>, StorageError> {
        let current = writer
            .query_scalar(SqlStatement {
                sql: "SELECT version FROM entities WHERE id=?1 AND deleted_at IS NULL".into(),
                params: vec![SqlValue::Text(self.id.to_string())],
                label: Some("entity-version-precondition".into()),
            })
            .await?;
        // A missing/deleted row is refused by the following snapshot CAS,
        // matching the note guard's missing-row behavior.
        Ok(match current {
            Some(SqlValue::Integer(current)) if current != self.expected_version => {
                Some(EntityVersionConflict {
                    expected: self.expected_version,
                    current,
                })
            }
            _ => None,
        })
    }
}

#[cfg(test)]
#[path = "entity_write_tests.rs"]
mod tests;

pub(crate) struct ReleasedKeys {
    pub(crate) keys: Vec<String>,
    pub(crate) taken: Vec<EntityKeyHolder>,
}

/// Read all keys the restore trigger reclaims and their current holders.
pub(crate) async fn read_released_keys(
    reader: &mut (impl SqlReader + ?Sized),
    row: &Entity,
) -> Result<Option<ReleasedKeys>, StorageError> {
    // The restore trigger matches every key of this ID, not just keys with
    // the captured kind and namespace. Read and verify the complete set.
    let rows = reader
        .query_all(
            SqlStatement::new(
                "SELECT mine.namespace, mine.kind, mine.key, mine.released_at, \
                        held.entity_id AS holder_id \
                 FROM entity_keys AS mine \
                 LEFT JOIN entity_keys AS held \
                   ON held.namespace = mine.namespace AND held.kind = mine.kind \
                  AND held.key = mine.key AND held.released_at IS NULL \
                  AND held.entity_id <> mine.entity_id \
                 WHERE mine.entity_id = ?1 ORDER BY mine.kind, mine.key",
                vec![SqlValue::Text(row.id.to_string())],
            )
            .labelled("canonical-restore-keys"),
        )
        .await?;
    let column_error =
        |error: khive_storage::types::SqlColumnError| StorageError::Internal(error.to_string());
    let mut keys = Vec::with_capacity(rows.len());
    let mut taken = Vec::new();
    for key_row in rows {
        let kind = key_row.text("kind").map_err(column_error)?;
        if kind != row.kind
            || key_row.text("namespace").map_err(column_error)? != row.namespace
            || key_row
                .opt_i64("released_at")
                .map_err(column_error)?
                .is_none()
        {
            return Ok(None);
        }
        let key = key_row.text("key").map_err(column_error)?;
        keys.push(key.to_owned());
        if let Some(holder) = key_row.opt_text("holder_id").map_err(column_error)? {
            let holder_id = Uuid::parse_str(holder).map_err(|_| {
                StorageError::Internal("canonical restore holder id is invalid".into())
            })?;
            taken.push(EntityKeyHolder {
                kind: kind.to_owned(),
                key: key.to_owned(),
                holder_id,
            });
        }
    }
    Ok(Some(ReleasedKeys { keys, taken }))
}
