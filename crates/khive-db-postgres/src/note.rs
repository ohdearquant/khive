//! [`NoteStore`] on Postgres. Core writes and every read are served on the pooled handle;
//! filter-based property patches, and reads inside a write unit, refuse by name until the change
//! that serves them.

use async_trait::async_trait;
use khive_storage::note::{validate_note_key_for_store, NoteKeyAssignOutcome};
use khive_storage::{
    BatchWriteSummary, DeleteMode, Note, NoteFilter, NoteStore, Page, PageRequest,
    StorageCapability, StorageError, StorageResult,
};
use serde_json::Value;
use tokio_postgres::error::SqlState;
use tokio_postgres::types::Type;
use tokio_postgres::Client;
use uuid::Uuid;

use crate::pg_error::classify_batch_pg_error;
use crate::schema::NOTE_EXTERNAL_ID_INDEX;
use crate::stores::{unserved, PgTx, PostgresStores};
use crate::write_unit::PgWriteUnit;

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

fn is_note_key_unique_violation(error: &tokio_postgres::Error) -> bool {
    error.as_db_error().is_some_and(|db| {
        *db.code() == SqlState::UNIQUE_VIOLATION
            && db.constraint() == Some("idx_notes_namespace_kind_key")
    })
}

fn is_note_external_id_unique_violation(error: &tokio_postgres::Error) -> bool {
    error.as_db_error().is_some_and(|db| {
        *db.code() == SqlState::UNIQUE_VIOLATION && db.constraint() == Some(NOTE_EXTERNAL_ID_INDEX)
    })
}

async fn execute_note_upsert(
    client: &Client,
    quoted_schema: &str,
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
        notes = PostgresStores::table_for(quoted_schema, "notes")
    );
    let id = note.id.to_string();
    let properties = note
        .properties
        .as_ref()
        .map(|value| serde_json::to_string(value).unwrap_or_default());
    let (due_key, due_source) = note_due_key_values(&note.properties);
    client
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

async fn assign_note_key_if_unset_in_tx(
    tx: &mut PgTx<'_>,
    quoted_schema: &str,
    id: Uuid,
    key: &str,
    namespace: &str,
) -> StorageResult<NoteKeyAssignOutcome> {
    const OP: &str = "assign_note_key_if_unset";
    let id = id.to_string();
    let update_sql = format!(
        "UPDATE {notes} SET key = $1 \
         WHERE id = $2 AND namespace = $3 AND key IS NULL AND deleted_at IS NULL \
         RETURNING 1",
        notes = PostgresStores::table_for(quoted_schema, "notes")
    );
    let select_sql = format!(
        "SELECT key FROM {notes} WHERE id = $1 AND namespace = $2 AND deleted_at IS NULL",
        notes = PostgresStores::table_for(quoted_schema, "notes")
    );
    let savepoint = tx.savepoint("note_assign_key").await.map_err(failed(OP))?;
    match savepoint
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
            Ok(NoteKeyAssignOutcome::Assigned)
        }
        Ok(_) => {
            savepoint.commit().await.map_err(failed(OP))?;
            let rows = tx
                .query_typed(&select_sql, &[(&id, Type::TEXT), (&namespace, Type::TEXT)])
                .await
                .map_err(failed(OP))?;
            match rows.first() {
                None => Ok(NoteKeyAssignOutcome::NotFound),
                Some(row) => match row.try_get::<_, Option<String>>(0).map_err(failed(OP))? {
                    Some(existing) => Ok(NoteKeyAssignOutcome::AlreadyKeyed { existing }),
                    None => Err(StorageError::driver(
                        CAPABILITY,
                        OP,
                        std::io::Error::other("unkeyed live note did not match guarded key update"),
                    )),
                },
            }
        }
        Err(error) if is_note_key_unique_violation(&error) => {
            savepoint.rollback().await.map_err(failed(OP))?;
            Ok(NoteKeyAssignOutcome::KeyTaken)
        }
        Err(error) => {
            let _ = savepoint.rollback().await;
            Err(failed(OP)(error))
        }
    }
}

async fn upsert_note_in_tx(
    tx: &mut PgTx<'_>,
    quoted_schema: &str,
    note: &Note,
) -> StorageResult<()> {
    execute_note_upsert(tx.client(), quoted_schema, note)
        .await
        .map_err(failed("upsert_note"))
}

async fn insert_note_if_absent_in_tx(
    tx: &mut PgTx<'_>,
    quoted_schema: &str,
    note: &Note,
) -> StorageResult<bool> {
    const OP: &str = "insert_note_if_absent";
    let sql = format!(
        "INSERT INTO {notes} \
           (id, namespace, kind, status, name, content, salience, decay_factor, expires_at, \
            properties, created_at, updated_at, deleted_at, key, strict_due_key, due_source) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16) \
         ON CONFLICT (id) DO NOTHING \
         RETURNING 1",
        notes = PostgresStores::table_for(quoted_schema, "notes")
    );
    let id = note.id.to_string();
    let properties = note
        .properties
        .as_ref()
        .map(|value| serde_json::to_string(value).unwrap_or_default());
    let (due_key, due_source) = note_due_key_values(&note.properties);
    let rows = tx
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
    Ok(!rows.is_empty())
}

async fn replace_note_if_unchanged_in_tx(
    tx: &mut PgTx<'_>,
    quoted_schema: &str,
    note: &Note,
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
        notes = PostgresStores::table_for(quoted_schema, "notes")
    );
    let id = note.id.to_string();
    let properties = note
        .properties
        .as_ref()
        .map(|value| serde_json::to_string(value).unwrap_or_default());
    let (due_key, due_source) = note_due_key_values(&note.properties);
    let rows = tx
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
    Ok(!rows.is_empty())
}

async fn upsert_notes_in_tx(
    tx: &mut PgTx<'_>,
    quoted_schema: &str,
    notes: &[Note],
) -> StorageResult<BatchWriteSummary> {
    const OP: &str = "upsert_notes";
    let attempted = notes.len() as u64;
    let mut summary = BatchWriteSummary {
        attempted,
        ..BatchWriteSummary::default()
    };
    for (index, note) in notes.iter().enumerate() {
        let savepoint = tx.savepoint("note_batch_item").await.map_err(failed(OP))?;
        match execute_note_upsert(savepoint.client(), quoted_schema, note).await {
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
    Ok(summary)
}

async fn delete_note_in_tx(
    tx: &mut PgTx<'_>,
    quoted_schema: &str,
    id: Uuid,
    mode: DeleteMode,
) -> StorageResult<bool> {
    const OP: &str = "delete_note";
    let id = id.to_string();
    let rows = match mode {
        DeleteMode::Soft => {
            let now = khive_storage::now_micros();
            let sql = format!(
                "UPDATE {notes} SET status = 'deleted', deleted_at = $1 \
                 WHERE id = $2 AND deleted_at IS NULL \
                 RETURNING 1",
                notes = PostgresStores::table_for(quoted_schema, "notes")
            );
            tx.query_typed(&sql, &[(&now, Type::INT8), (&id, Type::TEXT)])
                .await
                .map_err(failed(OP))?
        }
        DeleteMode::Hard => {
            let sql = format!(
                "DELETE FROM {notes} WHERE id = $1 RETURNING 1",
                notes = PostgresStores::table_for(quoted_schema, "notes")
            );
            tx.query_typed(&sql, &[(&id, Type::TEXT)])
                .await
                .map_err(failed(OP))?
        }
    };
    Ok(!rows.is_empty())
}

async fn update_note_properties_in_tx(
    tx: &mut PgTx<'_>,
    quoted_schema: &str,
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
        notes = PostgresStores::table_for(quoted_schema, "notes")
    );
    let id = id.to_string();
    let properties_str = properties
        .as_ref()
        .map(|value| serde_json::to_string(value).unwrap_or_default());
    let (due_key, due_source) = note_due_key_values(&properties);
    let rows = tx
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
    Ok(!rows.is_empty())
}

async fn set_note_property_in_tx(
    tx: &mut PgTx<'_>,
    quoted_schema: &str,
    id: Uuid,
    key: &str,
    value: Value,
    updated_at: i64,
) -> StorageResult<bool> {
    const OP: &str = "set_note_property";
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
        notes = PostgresStores::table_for(quoted_schema, "notes")
    );
    let rows = tx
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
    Ok(!rows.is_empty())
}

async fn try_insert_note_in_tx(
    tx: &mut PgTx<'_>,
    quoted_schema: &str,
    note: &Note,
) -> StorageResult<bool> {
    const OP: &str = "try_insert_note";
    let id = note.id.to_string();
    let properties = note
        .properties
        .as_ref()
        .map(|value| serde_json::to_string(value).unwrap_or_default());
    let (due_key, due_source) = note_due_key_values(&note.properties);
    let insert_sql = format!(
        "INSERT INTO {notes} \
           (id, namespace, kind, status, name, content, salience, decay_factor, expires_at, \
            properties, created_at, updated_at, deleted_at, key, strict_due_key, due_source) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16)",
        notes = PostgresStores::table_for(quoted_schema, "notes")
    );

    let savepoint = tx.savepoint("note_try_insert").await.map_err(failed(OP))?;
    match savepoint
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
    {
        Ok(_) => {
            savepoint.commit().await.map_err(failed(OP))?;
            Ok(true)
        }
        Err(error) if is_note_external_id_unique_violation(&error) => {
            savepoint.rollback().await.map_err(failed(OP))?;
            Ok(false)
        }
        Err(error) => {
            let _ = savepoint.rollback().await;
            Err(failed(OP)(error))
        }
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
        let mut store = self.store_for_write(OP).await?;
        let transaction = store.begin_write_transaction(OP).await?;
        let mut tx = PgTx::new(transaction.client());
        let outcome =
            assign_note_key_if_unset_in_tx(&mut tx, self.quoted_schema(), id, key, namespace)
                .await?;
        transaction.commit().await.map_err(failed(OP))?;
        Ok(outcome)
    }

    async fn upsert_note(&self, note: Note) -> StorageResult<()> {
        let mut store = self.store_for_write("upsert_note").await?;
        let transaction = store.begin_write_transaction("upsert_note").await?;
        let mut tx = PgTx::new(transaction.client());
        upsert_note_in_tx(&mut tx, self.quoted_schema(), &note).await?;
        transaction.commit().await.map_err(failed("upsert_note"))?;
        Ok(())
    }

    async fn insert_note_if_absent(&self, note: Note) -> StorageResult<bool> {
        const OP: &str = "insert_note_if_absent";
        let mut store = self.store_for_write(OP).await?;
        let transaction = store.begin_write_transaction(OP).await?;
        let mut tx = PgTx::new(transaction.client());
        let inserted = insert_note_if_absent_in_tx(&mut tx, self.quoted_schema(), &note).await?;
        transaction.commit().await.map_err(failed(OP))?;
        Ok(inserted)
    }

    async fn replace_note_if_unchanged(
        &self,
        note: Note,
        expected_updated_at: i64,
        expected_deleted_at: Option<i64>,
    ) -> StorageResult<bool> {
        const OP: &str = "replace_note_if_unchanged";
        let mut store = self.store_for_write(OP).await?;
        let transaction = store.begin_write_transaction(OP).await?;
        let mut tx = PgTx::new(transaction.client());
        let replaced = replace_note_if_unchanged_in_tx(
            &mut tx,
            self.quoted_schema(),
            &note,
            expected_updated_at,
            expected_deleted_at,
        )
        .await?;
        transaction.commit().await.map_err(failed(OP))?;
        Ok(replaced)
    }

    async fn upsert_notes(&self, notes: Vec<Note>) -> StorageResult<BatchWriteSummary> {
        const OP: &str = "upsert_notes";
        let mut store = self.store_for_write(OP).await?;
        let transaction = store.begin_write_transaction(OP).await?;
        let mut tx = PgTx::new(transaction.client());
        let summary = upsert_notes_in_tx(&mut tx, self.quoted_schema(), &notes).await?;
        transaction.commit().await.map_err(failed(OP))?;
        Ok(summary)
    }

    async fn get_note(&self, id: Uuid) -> StorageResult<Option<Note>> {
        Ok(self.notes_by_id("get_note", &[id], true).await?.pop())
    }

    async fn get_note_including_deleted(&self, id: Uuid) -> StorageResult<Option<Note>> {
        Ok(self
            .notes_by_id("get_note_including_deleted", &[id], false)
            .await?
            .pop())
    }

    async fn delete_note(&self, id: Uuid, mode: DeleteMode) -> StorageResult<bool> {
        const OP: &str = "delete_note";
        let mut store = self.store_for_write(OP).await?;
        let transaction = store.begin_write_transaction(OP).await?;
        let mut tx = PgTx::new(transaction.client());
        let deleted = delete_note_in_tx(&mut tx, self.quoted_schema(), id, mode).await?;
        transaction.commit().await.map_err(failed(OP))?;
        Ok(deleted)
    }

    async fn update_note_properties(
        &self,
        id: Uuid,
        properties: Option<Value>,
        updated_at: i64,
    ) -> StorageResult<bool> {
        const OP: &str = "update_note_properties";
        let mut store = self.store_for_write(OP).await?;
        let transaction = store.begin_write_transaction(OP).await?;
        let mut tx = PgTx::new(transaction.client());
        let updated =
            update_note_properties_in_tx(&mut tx, self.quoted_schema(), id, properties, updated_at)
                .await?;
        transaction.commit().await.map_err(failed(OP))?;
        Ok(updated)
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
        let mut store = self.store_for_write(OP).await?;
        let transaction = store.begin_write_transaction(OP).await?;
        let mut tx = PgTx::new(transaction.client());
        let updated =
            set_note_property_in_tx(&mut tx, self.quoted_schema(), id, key, value, updated_at)
                .await?;
        transaction.commit().await.map_err(failed(OP))?;
        Ok(updated)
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
        namespace: &str,
        kind: Option<&str>,
        page: PageRequest,
    ) -> StorageResult<Page<Note>> {
        let filter = NoteFilter {
            kind: kind.map(str::to_owned),
            ..Default::default()
        };
        self.note_page(
            "query_notes",
            namespace,
            &filter,
            page,
            crate::note_query::NoteRead::Counted,
        )
        .await
    }

    async fn query_notes_count_free(
        &self,
        namespace: &str,
        kind: Option<&str>,
        page: PageRequest,
    ) -> StorageResult<Page<Note>> {
        let filter = NoteFilter {
            kind: kind.map(str::to_owned),
            ..Default::default()
        };
        self.note_page(
            "query_notes_count_free",
            namespace,
            &filter,
            page,
            crate::note_query::NoteRead::CountFree,
        )
        .await
    }

    async fn query_notes_filtered(
        &self,
        namespace: &str,
        filter: &NoteFilter,
        page: PageRequest,
    ) -> StorageResult<Page<Note>> {
        self.note_page(
            "query_notes_filtered",
            namespace,
            filter,
            page,
            crate::note_query::NoteRead::Counted,
        )
        .await
    }

    async fn query_notes_filtered_count_free(
        &self,
        namespace: &str,
        filter: &NoteFilter,
        page: PageRequest,
    ) -> StorageResult<Page<Note>> {
        self.note_page(
            "query_notes_filtered_count_free",
            namespace,
            filter,
            page,
            crate::note_query::NoteRead::CountFree,
        )
        .await
    }

    async fn count_notes_filtered_in_snapshot(
        &self,
        namespace: &str,
        filters: &[NoteFilter],
    ) -> StorageResult<Vec<u64>> {
        self.note_counts("count_notes_filtered_in_snapshot", namespace, filters, None)
            .await
    }

    async fn count_notes_filtered_bounded_in_snapshot(
        &self,
        namespace: &str,
        filters: &[NoteFilter],
        cap: u32,
    ) -> StorageResult<Vec<khive_storage::BoundedCount>> {
        self.bounded_note_counts(namespace, filters, cap).await
    }

    async fn note_sequence(&self, id: Uuid) -> StorageResult<Option<i64>> {
        self.note_sequence_of(id).await
    }

    async fn query_notes_filtered_after(
        &self,
        namespace: &str,
        filter: &NoteFilter,
        after: Option<khive_storage::SeekCursor>,
        limit: u32,
    ) -> StorageResult<khive_storage::SeekPage<Note>> {
        self.notes_after_sequence(namespace, filter, after, limit)
            .await
    }

    async fn query_notes_filtered_bounded(
        &self,
        namespace: &str,
        filter: &NoteFilter,
        max_rows: u32,
    ) -> StorageResult<Vec<Note>> {
        self.notes_bounded(namespace, filter, max_rows).await
    }

    async fn count_notes(&self, namespace: &str, kind: Option<&str>) -> StorageResult<u64> {
        self.live_note_count("count_notes", namespace, Vec::new(), kind)
            .await
    }

    async fn count_notes_in_namespaces(
        &self,
        namespaces: &[String],
        kind: Option<&str>,
    ) -> StorageResult<u64> {
        if namespaces.is_empty() {
            return Ok(0);
        }
        self.live_note_count("count_notes_in_namespaces", "", namespaces.to_vec(), kind)
            .await
    }

    async fn count_notes_by_kind(
        &self,
        namespaces: &[String],
        annotates: Option<Uuid>,
    ) -> StorageResult<Option<Vec<(String, u64)>>> {
        Ok(Some(self.note_counts_by_kind(namespaces, annotates).await?))
    }

    async fn get_live_notes_by_key(
        &self,
        namespace: &str,
        key: &str,
        kind: Option<&str>,
    ) -> StorageResult<Vec<Note>> {
        self.live_notes_by_key(namespace, key, kind).await
    }

    async fn get_notes_batch(&self, ids: &[Uuid]) -> StorageResult<Vec<Note>> {
        self.notes_by_id("get_notes_batch", ids, true).await
    }

    async fn get_notes_batch_including_deleted(&self, ids: &[Uuid]) -> StorageResult<Vec<Note>> {
        self.notes_by_id("get_notes_batch_including_deleted", ids, false)
            .await
    }

    async fn get_note_visibility_batch(
        &self,
        ids: &[Uuid],
    ) -> StorageResult<Vec<khive_storage::NoteVisibility>> {
        self.note_visibility(ids).await
    }

    async fn try_insert_note(&self, note: Note) -> StorageResult<bool> {
        const OP: &str = "try_insert_note";
        let mut store = self.store_for_write(OP).await?;
        let transaction = store.begin_write_transaction(OP).await?;
        let mut tx = PgTx::new(transaction.client());
        let inserted = try_insert_note_in_tx(&mut tx, self.quoted_schema(), &note).await?;
        transaction.commit().await.map_err(failed(OP))?;
        Ok(inserted)
    }
}

#[async_trait]
impl NoteStore for PgWriteUnit<'_> {
    async fn assign_note_key_if_unset(
        &self,
        id: Uuid,
        key: &str,
        namespace: &str,
    ) -> StorageResult<NoteKeyAssignOutcome> {
        const OP: &str = "assign_note_key_if_unset";
        validate_note_key_for_store(key, OP)?;
        let mut guard = self.lock_tx().await;
        let mut tx = guard.tx(OP)?;
        assign_note_key_if_unset_in_tx(&mut tx, self.quoted_schema(), id, key, namespace).await
    }

    async fn upsert_note(&self, note: Note) -> StorageResult<()> {
        let mut guard = self.lock_tx().await;
        let mut tx = guard.tx("upsert_note")?;
        upsert_note_in_tx(&mut tx, self.quoted_schema(), &note).await
    }

    async fn insert_note_if_absent(&self, note: Note) -> StorageResult<bool> {
        let mut guard = self.lock_tx().await;
        let mut tx = guard.tx("insert_note_if_absent")?;
        insert_note_if_absent_in_tx(&mut tx, self.quoted_schema(), &note).await
    }

    async fn replace_note_if_unchanged(
        &self,
        note: Note,
        expected_updated_at: i64,
        expected_deleted_at: Option<i64>,
    ) -> StorageResult<bool> {
        let mut guard = self.lock_tx().await;
        let mut tx = guard.tx("replace_note_if_unchanged")?;
        replace_note_if_unchanged_in_tx(
            &mut tx,
            self.quoted_schema(),
            &note,
            expected_updated_at,
            expected_deleted_at,
        )
        .await
    }

    async fn upsert_notes(&self, notes: Vec<Note>) -> StorageResult<BatchWriteSummary> {
        let mut guard = self.lock_tx().await;
        let mut tx = guard.tx("upsert_notes")?;
        upsert_notes_in_tx(&mut tx, self.quoted_schema(), &notes).await
    }

    async fn get_note(&self, _id: Uuid) -> StorageResult<Option<Note>> {
        Err(unserved(CAPABILITY, "get_note"))
    }

    async fn get_note_including_deleted(&self, _id: Uuid) -> StorageResult<Option<Note>> {
        Err(unserved(CAPABILITY, "get_note_including_deleted"))
    }

    async fn delete_note(&self, id: Uuid, mode: DeleteMode) -> StorageResult<bool> {
        let mut guard = self.lock_tx().await;
        let mut tx = guard.tx("delete_note")?;
        delete_note_in_tx(&mut tx, self.quoted_schema(), id, mode).await
    }

    async fn update_note_properties(
        &self,
        id: Uuid,
        properties: Option<Value>,
        updated_at: i64,
    ) -> StorageResult<bool> {
        let mut guard = self.lock_tx().await;
        let mut tx = guard.tx("update_note_properties")?;
        update_note_properties_in_tx(&mut tx, self.quoted_schema(), id, properties, updated_at)
            .await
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
        let mut guard = self.lock_tx().await;
        let mut tx = guard.tx(OP)?;
        set_note_property_in_tx(&mut tx, self.quoted_schema(), id, key, value, updated_at).await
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
        let mut guard = self.lock_tx().await;
        let mut tx = guard.tx("try_insert_note")?;
        try_insert_note_in_tx(&mut tx, self.quoted_schema(), &note).await
    }
}
