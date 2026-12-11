//! [`NoteStore`] on Postgres. Core write operations are served; read operations and filter-based
//! property patches refuse by name until the change that serves them.

use async_trait::async_trait;
use khive_storage::note::{validate_note_key_for_store, NoteKeyAssignOutcome};
use khive_storage::{
    BatchWriteErrorClass, BatchWriteRetryability, BatchWriteSummary, DeleteMode, Note, NoteFilter,
    NoteStore, Page, PageRequest, StorageCapability, StorageError, StorageResult,
};
use serde_json::Value;
use tokio_postgres::error::SqlState;
use tokio_postgres::types::Type;
use tokio_postgres::Transaction;
use uuid::Uuid;

use crate::stores::{unserved, PostgresStores};

const CAPABILITY: StorageCapability = StorageCapability::Notes;

fn failed(operation: &'static str) -> impl Fn(tokio_postgres::Error) -> StorageError {
    move |error| StorageError::driver(CAPABILITY, operation, error)
}

fn rfc3339_instant_key(instant: chrono::DateTime<chrono::Utc>) -> Vec<u8> {
    let mut key = Vec::with_capacity(12);
    key.extend_from_slice(&((instant.timestamp() as u64) ^ (1_u64 << 63)).to_be_bytes());
    key.extend_from_slice(&instant.timestamp_subsec_nanos().to_be_bytes());
    key
}

fn strict_rfc3339_key(text: &str) -> Option<Vec<u8>> {
    chrono::DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|instant| rfc3339_instant_key(instant.with_timezone(&chrono::Utc)))
}

fn note_due_key_values(properties: &Option<Value>) -> (Option<Vec<u8>>, Option<String>) {
    let source = properties
        .as_ref()
        .and_then(|value| value.get("next_attempt_at"))
        .and_then(Value::as_str);
    match source.and_then(|text| strict_rfc3339_key(text).map(|key| (key, text))) {
        Some((key, source)) => (Some(key), Some(source.to_owned())),
        None => (None, None),
    }
}

fn classify_batch_pg_error(
    error: &tokio_postgres::Error,
) -> (BatchWriteErrorClass, BatchWriteRetryability) {
    match error.code() {
        Some(code) if code.code().starts_with("23") || *code == SqlState::RAISE_EXCEPTION => (
            BatchWriteErrorClass::Constraint,
            BatchWriteRetryability::Permanent,
        ),
        Some(code)
            if *code == SqlState::T_R_SERIALIZATION_FAILURE
                || *code == SqlState::T_R_DEADLOCK_DETECTED
                || *code == SqlState::LOCK_NOT_AVAILABLE =>
        {
            (
                BatchWriteErrorClass::Busy,
                BatchWriteRetryability::Transient,
            )
        }
        Some(code) if *code == SqlState::QUERY_CANCELED => (
            BatchWriteErrorClass::Cancelled,
            BatchWriteRetryability::Transient,
        ),
        Some(_) => (
            BatchWriteErrorClass::Driver,
            BatchWriteRetryability::Unknown,
        ),
        None => (
            BatchWriteErrorClass::Unknown,
            BatchWriteRetryability::Unknown,
        ),
    }
}

fn is_note_key_unique_violation(error: &tokio_postgres::Error) -> bool {
    error.as_db_error().is_some_and(|db| {
        *db.code() == SqlState::UNIQUE_VIOLATION
            && db.constraint() == Some("idx_notes_namespace_kind_key")
    })
}

impl PostgresStores {
    async fn execute_note_upsert(
        &self,
        transaction: &Transaction<'_>,
        note: &Note,
    ) -> Result<(), tokio_postgres::Error> {
        let sql = format!(
            "INSERT INTO {notes} \
               (id, namespace, kind, status, name, content, salience, decay_factor, expires_at, \
                properties, created_at, updated_at, deleted_at, key, strict_due_key, due_source) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16) \
             ON CONFLICT (id) DO UPDATE SET \
               namespace = excluded.namespace, \
               kind = excluded.kind, \
               status = excluded.status, \
               name = excluded.name, \
               content = excluded.content, \
               salience = excluded.salience, \
               decay_factor = excluded.decay_factor, \
               expires_at = excluded.expires_at, \
               properties = excluded.properties, \
               strict_due_key = excluded.strict_due_key, \
               due_source = excluded.due_source, \
               updated_at = excluded.updated_at, \
               deleted_at = excluded.deleted_at",
            notes = self.table("notes")
        );
        let id = note.id.to_string();
        let properties = note
            .properties
            .as_ref()
            .map(|value| serde_json::to_string(value).unwrap_or_default());
        let (due_key, due_source) = note_due_key_values(&note.properties);
        transaction
            .query_typed(
                &sql,
                &[
                    (&id, Type::TEXT),
                    (&note.namespace, Type::TEXT),
                    (&note.kind, Type::TEXT),
                    (&note.status, Type::TEXT),
                    (&note.name, Type::TEXT),
                    (&note.content, Type::TEXT),
                    (&note.salience, Type::FLOAT8),
                    (&note.decay_factor, Type::FLOAT8),
                    (&note.expires_at, Type::INT8),
                    (&properties, Type::TEXT),
                    (&note.created_at, Type::INT8),
                    (&note.updated_at, Type::INT8),
                    (&note.deleted_at, Type::INT8),
                    (&note.key, Type::TEXT),
                    (&due_key, Type::BYTEA),
                    (&due_source, Type::TEXT),
                ],
            )
            .await?;
        Ok(())
    }
}

#[async_trait]
impl NoteStore for PostgresStores {
    async fn assign_note_key_if_unset(
        &self,
        id: Uuid,
        key: &str,
        namespace: &str,
    ) -> StorageResult<NoteKeyAssignOutcome> {
        const OP: &str = "assign_note_key_if_unset";
        validate_note_key_for_store(key, OP)?;
        let id = id.to_string();
        let update_sql = format!(
            "UPDATE {notes} SET key = $1 \
             WHERE id = $2 AND namespace = $3 AND key IS NULL AND deleted_at IS NULL \
             RETURNING 1",
            notes = self.table("notes")
        );
        let select_sql = format!(
            "SELECT key FROM {notes} WHERE id = $1 AND namespace = $2 AND deleted_at IS NULL",
            notes = self.table("notes")
        );
        let mut store = self.store().await;
        let mut transaction = store.write_transaction(OP).await?;
        let savepoint = transaction
            .savepoint("note_assign_key")
            .await
            .map_err(failed(OP))?;
        let outcome = match savepoint
            .query_typed(
                &update_sql,
                &[
                    (&key, Type::TEXT),
                    (&id, Type::TEXT),
                    (&namespace, Type::TEXT),
                ],
            )
            .await
        {
            Ok(rows) if !rows.is_empty() => {
                savepoint.commit().await.map_err(failed(OP))?;
                NoteKeyAssignOutcome::Assigned
            }
            Ok(_) => {
                savepoint.commit().await.map_err(failed(OP))?;
                let rows = transaction
                    .query_typed(&select_sql, &[(&id, Type::TEXT), (&namespace, Type::TEXT)])
                    .await
                    .map_err(failed(OP))?;
                match rows.first() {
                    None => NoteKeyAssignOutcome::NotFound,
                    Some(row) => match row.try_get::<_, Option<String>>(0).map_err(failed(OP))? {
                        Some(existing) => NoteKeyAssignOutcome::AlreadyKeyed { existing },
                        None => {
                            return Err(StorageError::driver(
                                CAPABILITY,
                                OP,
                                std::io::Error::other(
                                    "unkeyed live note did not match guarded key update",
                                ),
                            ));
                        }
                    },
                }
            }
            Err(error) if is_note_key_unique_violation(&error) => {
                savepoint.rollback().await.map_err(failed(OP))?;
                NoteKeyAssignOutcome::KeyTaken
            }
            Err(error) => return Err(failed(OP)(error)),
        };
        transaction.commit().await.map_err(failed(OP))?;
        Ok(outcome)
    }

    async fn upsert_note(&self, note: Note) -> StorageResult<()> {
        let mut store = self.store().await;
        let transaction = store.write_transaction("upsert_note").await?;
        self.execute_note_upsert(&transaction, &note)
            .await
            .map_err(failed("upsert_note"))?;
        transaction.commit().await.map_err(failed("upsert_note"))?;
        Ok(())
    }

    async fn insert_note_if_absent(&self, note: Note) -> StorageResult<bool> {
        const OP: &str = "insert_note_if_absent";
        let sql = format!(
            "INSERT INTO {notes} \
               (id, namespace, kind, status, name, content, salience, decay_factor, expires_at, \
                properties, created_at, updated_at, deleted_at, key, strict_due_key, due_source) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16) \
             ON CONFLICT (id) DO NOTHING \
             RETURNING 1",
            notes = self.table("notes")
        );
        let id = note.id.to_string();
        let properties = note
            .properties
            .as_ref()
            .map(|value| serde_json::to_string(value).unwrap_or_default());
        let (due_key, due_source) = note_due_key_values(&note.properties);
        let mut store = self.store().await;
        let transaction = store.write_transaction(OP).await?;
        let rows = transaction
            .query_typed(
                &sql,
                &[
                    (&id, Type::TEXT),
                    (&note.namespace, Type::TEXT),
                    (&note.kind, Type::TEXT),
                    (&note.status, Type::TEXT),
                    (&note.name, Type::TEXT),
                    (&note.content, Type::TEXT),
                    (&note.salience, Type::FLOAT8),
                    (&note.decay_factor, Type::FLOAT8),
                    (&note.expires_at, Type::INT8),
                    (&properties, Type::TEXT),
                    (&note.created_at, Type::INT8),
                    (&note.updated_at, Type::INT8),
                    (&note.deleted_at, Type::INT8),
                    (&note.key, Type::TEXT),
                    (&due_key, Type::BYTEA),
                    (&due_source, Type::TEXT),
                ],
            )
            .await
            .map_err(failed(OP))?;
        transaction.commit().await.map_err(failed(OP))?;
        Ok(!rows.is_empty())
    }

    async fn replace_note_if_unchanged(
        &self,
        note: Note,
        expected_updated_at: i64,
        expected_deleted_at: Option<i64>,
    ) -> StorageResult<bool> {
        const OP: &str = "replace_note_if_unchanged";
        let sql = format!(
            "UPDATE {notes} SET \
               namespace = $1, kind = $2, status = $3, name = $4, content = $5, \
               salience = $6, decay_factor = $7, expires_at = $8, properties = $9, \
               updated_at = $10, deleted_at = $11, strict_due_key = $15, due_source = $16 \
             WHERE id = $12 AND updated_at = $13 AND deleted_at IS NOT DISTINCT FROM $14 \
               AND $10 > updated_at \
             RETURNING 1",
            notes = self.table("notes")
        );
        let id = note.id.to_string();
        let properties = note
            .properties
            .as_ref()
            .map(|value| serde_json::to_string(value).unwrap_or_default());
        let (due_key, due_source) = note_due_key_values(&note.properties);
        let mut store = self.store().await;
        let transaction = store.write_transaction(OP).await?;
        let rows = transaction
            .query_typed(
                &sql,
                &[
                    (&note.namespace, Type::TEXT),
                    (&note.kind, Type::TEXT),
                    (&note.status, Type::TEXT),
                    (&note.name, Type::TEXT),
                    (&note.content, Type::TEXT),
                    (&note.salience, Type::FLOAT8),
                    (&note.decay_factor, Type::FLOAT8),
                    (&note.expires_at, Type::INT8),
                    (&properties, Type::TEXT),
                    (&note.updated_at, Type::INT8),
                    (&note.deleted_at, Type::INT8),
                    (&id, Type::TEXT),
                    (&expected_updated_at, Type::INT8),
                    (&expected_deleted_at, Type::INT8),
                    (&due_key, Type::BYTEA),
                    (&due_source, Type::TEXT),
                ],
            )
            .await
            .map_err(failed(OP))?;
        transaction.commit().await.map_err(failed(OP))?;
        Ok(!rows.is_empty())
    }

    async fn upsert_notes(&self, notes: Vec<Note>) -> StorageResult<BatchWriteSummary> {
        const OP: &str = "upsert_notes";
        let attempted = notes.len() as u64;
        let mut summary = BatchWriteSummary {
            attempted,
            ..BatchWriteSummary::default()
        };
        let mut store = self.store().await;
        let mut transaction = store.write_transaction(OP).await?;
        for (index, note) in notes.iter().enumerate() {
            let savepoint = transaction
                .savepoint("note_batch_item")
                .await
                .map_err(failed(OP))?;
            match self.execute_note_upsert(&savepoint, note).await {
                Ok(()) => {
                    savepoint.commit().await.map_err(failed(OP))?;
                    summary.affected = summary.affected.saturating_add(1);
                }
                Err(error) => {
                    let (class, retryability) = classify_batch_pg_error(&error);
                    let message = error.to_string();
                    savepoint.rollback().await.map_err(failed(OP))?;
                    summary.record_failure(
                        index,
                        Some(note.id.to_string()),
                        class,
                        retryability,
                        message,
                    );
                }
            }
        }
        transaction.commit().await.map_err(failed(OP))?;
        Ok(summary)
    }

    async fn get_note(&self, _id: Uuid) -> StorageResult<Option<Note>> {
        Err(unserved(CAPABILITY, "get_note"))
    }

    async fn get_note_including_deleted(&self, _id: Uuid) -> StorageResult<Option<Note>> {
        Err(unserved(CAPABILITY, "get_note_including_deleted"))
    }

    async fn delete_note(&self, id: Uuid, mode: DeleteMode) -> StorageResult<bool> {
        const OP: &str = "delete_note";
        let id = id.to_string();
        let mut store = self.store().await;
        let rows = match mode {
            DeleteMode::Soft => {
                let now = khive_storage::now_micros();
                let sql = format!(
                    "UPDATE {notes} SET status = 'deleted', deleted_at = $1 \
                     WHERE id = $2 AND deleted_at IS NULL \
                     RETURNING 1",
                    notes = self.table("notes")
                );
                let transaction = store.write_transaction(OP).await?;
                let rows = transaction
                    .query_typed(&sql, &[(&now, Type::INT8), (&id, Type::TEXT)])
                    .await
                    .map_err(failed(OP))?;
                transaction.commit().await.map_err(failed(OP))?;
                rows
            }
            DeleteMode::Hard => {
                let sql = format!(
                    "DELETE FROM {notes} WHERE id = $1 RETURNING 1",
                    notes = self.table("notes")
                );
                let transaction = store.write_transaction(OP).await?;
                let rows = transaction
                    .query_typed(&sql, &[(&id, Type::TEXT)])
                    .await
                    .map_err(failed(OP))?;
                transaction.commit().await.map_err(failed(OP))?;
                rows
            }
        };
        Ok(!rows.is_empty())
    }

    async fn update_note_properties(
        &self,
        id: Uuid,
        properties: Option<Value>,
        updated_at: i64,
    ) -> StorageResult<bool> {
        const OP: &str = "update_note_properties";
        let sql = format!(
            "UPDATE {notes} SET properties = $1, updated_at = $2, \
               strict_due_key = $4, due_source = $5 \
             WHERE id = $3 AND deleted_at IS NULL \
             RETURNING 1",
            notes = self.table("notes")
        );
        let id = id.to_string();
        let properties_str = properties
            .as_ref()
            .map(|value| serde_json::to_string(value).unwrap_or_default());
        let (due_key, due_source) = note_due_key_values(&properties);
        let mut store = self.store().await;
        let transaction = store.write_transaction(OP).await?;
        let rows = transaction
            .query_typed(
                &sql,
                &[
                    (&properties_str, Type::TEXT),
                    (&updated_at, Type::INT8),
                    (&id, Type::TEXT),
                    (&due_key, Type::BYTEA),
                    (&due_source, Type::TEXT),
                ],
            )
            .await
            .map_err(failed(OP))?;
        transaction.commit().await.map_err(failed(OP))?;
        Ok(!rows.is_empty())
    }

    async fn set_note_property(
        &self,
        id: Uuid,
        key: &str,
        value: Value,
        updated_at: i64,
    ) -> StorageResult<bool> {
        const OP: &str = "set_note_property";
        if key.contains('\0') {
            return Err(StorageError::InvalidInput {
                capability: CAPABILITY,
                operation: OP.into(),
                message: "property key must not contain U+0000".to_owned(),
            });
        }
        let updating_due = key == "next_attempt_at";
        let (due_key, due_source) = if updating_due {
            note_due_key_values(&Some(serde_json::json!({ "next_attempt_at": value })))
        } else {
            (None, None)
        };
        let value_json = value.to_string();
        let id = id.to_string();
        let sql = format!(
            "UPDATE {notes} \
             SET properties = (COALESCE(properties, '{{}}')::jsonb || jsonb_build_object($1, $2::jsonb))::text, \
                 updated_at = $3, \
                 strict_due_key = CASE WHEN $5 THEN $6 ELSE strict_due_key END, \
                 due_source = CASE WHEN $5 THEN $7 ELSE due_source END \
             WHERE id = $4 AND deleted_at IS NULL \
               AND (properties IS NULL OR jsonb_typeof(properties::jsonb) = 'object') \
             RETURNING 1",
            notes = self.table("notes")
        );
        let mut store = self.store().await;
        let transaction = store.write_transaction(OP).await?;
        let rows = transaction
            .query_typed(
                &sql,
                &[
                    (&key, Type::TEXT),
                    (&value_json, Type::TEXT),
                    (&updated_at, Type::INT8),
                    (&id, Type::TEXT),
                    (&updating_due, Type::BOOL),
                    (&due_key, Type::BYTEA),
                    (&due_source, Type::TEXT),
                ],
            )
            .await
            .map_err(failed(OP))?;
        transaction.commit().await.map_err(failed(OP))?;
        Ok(!rows.is_empty())
    }

    async fn try_patch_note_property(
        &self,
        _id: Uuid,
        _namespace: &str,
        _filter: &NoteFilter,
        _json_path: &str,
        _value: Value,
        _updated_at: i64,
    ) -> StorageResult<bool> {
        Err(unserved(CAPABILITY, "try_patch_note_property"))
    }

    async fn query_notes(
        &self,
        _namespace: &str,
        _kind: Option<&str>,
        _page: PageRequest,
    ) -> StorageResult<Page<Note>> {
        Err(unserved(CAPABILITY, "query_notes"))
    }

    async fn query_notes_filtered(
        &self,
        _namespace: &str,
        _filter: &NoteFilter,
        _page: PageRequest,
    ) -> StorageResult<Page<Note>> {
        Err(unserved(CAPABILITY, "query_notes_filtered"))
    }

    async fn query_notes_filtered_bounded(
        &self,
        _namespace: &str,
        _filter: &NoteFilter,
        _max_rows: u32,
    ) -> StorageResult<Vec<Note>> {
        Err(unserved(CAPABILITY, "query_notes_filtered_bounded"))
    }

    async fn count_notes(&self, _namespace: &str, _kind: Option<&str>) -> StorageResult<u64> {
        Err(unserved(CAPABILITY, "count_notes"))
    }

    async fn try_insert_note(&self, note: Note) -> StorageResult<bool> {
        const OP: &str = "try_insert_note";
        let ext_id_opt = note
            .properties
            .as_ref()
            .and_then(|value| value.get("external_id"))
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        let channel_kind = note
            .properties
            .as_ref()
            .and_then(|value| value.get("channel_kind"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let channel_slug = note
            .properties
            .as_ref()
            .and_then(|value| value.get("channel_slug"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();

        let id = note.id.to_string();
        let properties = note
            .properties
            .as_ref()
            .map(|value| serde_json::to_string(value).unwrap_or_default());
        let (due_key, due_source) = note_due_key_values(&note.properties);
        let notes = self.table("notes");

        let mut store = self.store().await;
        let transaction = store.write_transaction(OP).await?;

        if let Some(ref ext_id) = ext_id_opt {
            let dedup_sql = format!(
                "SELECT 1 FROM {notes} \
                 WHERE namespace = $1 \
                   AND kind = $2 \
                   AND deleted_at IS NULL \
                   AND properties IS NOT NULL \
                   AND jsonb_typeof(properties::jsonb) = 'object' \
                   AND properties::jsonb ->> 'external_id' = $3 \
                   AND COALESCE(properties::jsonb ->> 'channel_kind', '') = $4 \
                   AND COALESCE(properties::jsonb ->> 'channel_slug', '') = $5 \
                 LIMIT 1"
            );
            let existing = transaction
                .query_typed(
                    &dedup_sql,
                    &[
                        (&note.namespace, Type::TEXT),
                        (&note.kind, Type::TEXT),
                        (ext_id, Type::TEXT),
                        (&channel_kind, Type::TEXT),
                        (&channel_slug, Type::TEXT),
                    ],
                )
                .await
                .map_err(failed(OP))?;
            if !existing.is_empty() {
                transaction.commit().await.map_err(failed(OP))?;
                return Ok(false);
            }
        }

        let insert_sql = format!(
            "INSERT INTO {notes} \
               (id, namespace, kind, status, name, content, salience, decay_factor, expires_at, \
                properties, created_at, updated_at, deleted_at, key, strict_due_key, due_source) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16)"
        );
        transaction
            .query_typed(
                &insert_sql,
                &[
                    (&id, Type::TEXT),
                    (&note.namespace, Type::TEXT),
                    (&note.kind, Type::TEXT),
                    (&note.status, Type::TEXT),
                    (&note.name, Type::TEXT),
                    (&note.content, Type::TEXT),
                    (&note.salience, Type::FLOAT8),
                    (&note.decay_factor, Type::FLOAT8),
                    (&note.expires_at, Type::INT8),
                    (&properties, Type::TEXT),
                    (&note.created_at, Type::INT8),
                    (&note.updated_at, Type::INT8),
                    (&note.deleted_at, Type::INT8),
                    (&note.key, Type::TEXT),
                    (&due_key, Type::BYTEA),
                    (&due_source, Type::TEXT),
                ],
            )
            .await
            .map_err(failed(OP))?;
        transaction.commit().await.map_err(failed(OP))?;
        Ok(true)
    }
}
