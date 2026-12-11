//! Immutable operation definition versions on Postgres (ADR-228, R7).
//!
//! Each row of `operation_definitions` is keyed by `(namespace, definition_id, version)`.
//! Once inserted, a row cannot be updated, deleted, or truncated, and a second insert of the
//! same key fails with a unique violation. Reads match what the operation pack queries on
//! SQLite: exact lookup by `(namespace, definition_id, version)`, the latest version by
//! `(namespace, definition_id)`, and all versions ordered highest first.

use khive_storage::{StorageCapability, StorageError, StorageResult};
use tokio_postgres::error::SqlState;
use tokio_postgres::types::Type;
use tokio_postgres::Row;

use crate::stores::PostgresStores;

const CAPABILITY: StorageCapability = StorageCapability::Sql;

const DEFINITION_COLUMNS: &str = "namespace, definition_id, version, kind, digest, \
    definition_bytes, source_bytes, created_at_us, published_by, proposal_id";

/// One immutable row of the `operation_definitions` table (ADR-228, R7).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperationDefinition {
    pub namespace: String,
    pub definition_id: String,
    pub version: i64,
    pub kind: String,
    pub digest: String,
    pub definition_bytes: Vec<u8>,
    pub source_bytes: String,
    pub created_at_us: i64,
    pub published_by: Option<String>,
    pub proposal_id: Option<String>,
}

fn failed(operation: &'static str) -> impl Fn(tokio_postgres::Error) -> StorageError {
    move |error| StorageError::driver(CAPABILITY, operation, error)
}

fn map_insert_error(
    operation: &'static str,
    definition: &OperationDefinition,
    error: tokio_postgres::Error,
) -> StorageError {
    if let Some(db) = error.as_db_error() {
        if *db.code() == SqlState::UNIQUE_VIOLATION {
            return StorageError::AlreadyExists {
                capability: CAPABILITY,
                resource: "operation_definition",
                key: format!(
                    "{}/{}@v{}",
                    definition.namespace, definition.definition_id, definition.version
                ),
            };
        }
        if *db.code() == SqlState::RAISE_EXCEPTION {
            return StorageError::Conflict {
                capability: CAPABILITY,
                operation: operation.into(),
                message: db.message().to_owned(),
            };
        }
        if *db.code() == SqlState::CHECK_VIOLATION {
            return StorageError::InvalidInput {
                capability: CAPABILITY,
                operation: operation.into(),
                message: db.message().to_owned(),
            };
        }
    }
    StorageError::driver(CAPABILITY, operation, error)
}

fn read_definition(row: &Row, operation: &'static str) -> StorageResult<OperationDefinition> {
    let get = failed(operation);
    Ok(OperationDefinition {
        namespace: row.try_get(0).map_err(&get)?,
        definition_id: row.try_get(1).map_err(&get)?,
        version: row.try_get(2).map_err(&get)?,
        kind: row.try_get(3).map_err(&get)?,
        digest: row.try_get(4).map_err(&get)?,
        definition_bytes: row.try_get(5).map_err(&get)?,
        source_bytes: row.try_get(6).map_err(&get)?,
        created_at_us: row.try_get(7).map_err(&get)?,
        published_by: row.try_get(8).map_err(&get)?,
        proposal_id: row.try_get(9).map_err(&get)?,
    })
}

impl PostgresStores {
    /// Insert one immutable operation definition version.
    ///
    /// A duplicate `(namespace, definition_id, version)` returns [`StorageError::AlreadyExists`];
    /// changing `kind` for an existing `(namespace, definition_id)` returns
    /// [`StorageError::Conflict`]; a check-constraint refusal returns
    /// [`StorageError::InvalidInput`]; a read-only store refuses before any statement runs.
    pub async fn insert_operation_definition(
        &self,
        definition: &OperationDefinition,
    ) -> StorageResult<()> {
        const OPERATION: &str = "insert_operation_definition";
        let sql = format!(
            "INSERT INTO {} ({DEFINITION_COLUMNS}) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
            self.table("operation_definitions")
        );
        let mut store = self.store().await;
        let transaction = store.write_transaction(OPERATION).await?;
        transaction
            .query_typed(
                &sql,
                &[
                    (&definition.namespace, Type::TEXT),
                    (&definition.definition_id, Type::TEXT),
                    (&definition.version, Type::INT8),
                    (&definition.kind, Type::TEXT),
                    (&definition.digest, Type::TEXT),
                    (&definition.definition_bytes, Type::BYTEA),
                    (&definition.source_bytes, Type::TEXT),
                    (&definition.created_at_us, Type::INT8),
                    (&definition.published_by, Type::TEXT),
                    (&definition.proposal_id, Type::TEXT),
                ],
            )
            .await
            .map_err(|error| map_insert_error(OPERATION, definition, error))?;
        transaction.commit().await.map_err(failed(OPERATION))
    }

    /// Read one operation definition by exact `(namespace, definition_id, version)`.
    pub async fn get_operation_definition(
        &self,
        namespace: &str,
        definition_id: &str,
        version: i64,
    ) -> StorageResult<Option<OperationDefinition>> {
        const OPERATION: &str = "get_operation_definition";
        let sql = format!(
            "SELECT {DEFINITION_COLUMNS} FROM {} \
             WHERE namespace = $1 AND definition_id = $2 AND version = $3",
            self.table("operation_definitions")
        );
        let mut store = self.store().await;
        let transaction = store.read_transaction().await?;
        let rows = transaction
            .query_typed(
                &sql,
                &[
                    (&namespace, Type::TEXT),
                    (&definition_id, Type::TEXT),
                    (&version, Type::INT8),
                ],
            )
            .await
            .map_err(failed(OPERATION))?;
        let definition = rows
            .first()
            .map(|row| read_definition(row, OPERATION))
            .transpose()?;
        transaction.commit().await.map_err(failed(OPERATION))?;
        Ok(definition)
    }

    /// Read the highest version of `(namespace, definition_id)`, or `None` when unpublished.
    pub async fn latest_operation_definition(
        &self,
        namespace: &str,
        definition_id: &str,
    ) -> StorageResult<Option<OperationDefinition>> {
        const OPERATION: &str = "latest_operation_definition";
        let sql = format!(
            "SELECT {DEFINITION_COLUMNS} FROM {} \
             WHERE namespace = $1 AND definition_id = $2 \
             ORDER BY version DESC LIMIT 1",
            self.table("operation_definitions")
        );
        let mut store = self.store().await;
        let transaction = store.read_transaction().await?;
        let rows = transaction
            .query_typed(
                &sql,
                &[(&namespace, Type::TEXT), (&definition_id, Type::TEXT)],
            )
            .await
            .map_err(failed(OPERATION))?;
        let definition = rows
            .first()
            .map(|row| read_definition(row, OPERATION))
            .transpose()?;
        transaction.commit().await.map_err(failed(OPERATION))?;
        Ok(definition)
    }

    /// List every version of `(namespace, definition_id)`, highest version first.
    pub async fn list_operation_definition_versions(
        &self,
        namespace: &str,
        definition_id: &str,
    ) -> StorageResult<Vec<OperationDefinition>> {
        const OPERATION: &str = "list_operation_definition_versions";
        let sql = format!(
            "SELECT {DEFINITION_COLUMNS} FROM {} \
             WHERE namespace = $1 AND definition_id = $2 \
             ORDER BY version DESC",
            self.table("operation_definitions")
        );
        let mut store = self.store().await;
        let transaction = store.read_transaction().await?;
        let rows = transaction
            .query_typed(
                &sql,
                &[(&namespace, Type::TEXT), (&definition_id, Type::TEXT)],
            )
            .await
            .map_err(failed(OPERATION))?;
        let definitions = rows
            .iter()
            .map(|row| read_definition(row, OPERATION))
            .collect::<StorageResult<Vec<_>>>()?;
        transaction.commit().await.map_err(failed(OPERATION))?;
        Ok(definitions)
    }
}
