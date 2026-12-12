//! Preservation-mode NDJSON export, import, and parity reporting of one Postgres
//! schema (ADR-228 R11).
//!
//! Every row of the core tables (`entities`, `entity_keys`, `entity_aliases`,
//! `graph_edges`, `notes`, `events`, each event's `event_observations`, and
//! `attachments`) is written as one JSON object per line terminated by `\n`, tagged by
//! `"kind"`: `"entity"`, `"key"`, `"alias"`, `"edge"`, `"note"`, `"event"`, or
//! `"attachment"`.
//!
//! Exports read the whole schema inside one `READ ONLY` transaction in a total,
//! deterministic order. Imports parse and validate the entire stream first, refuse any
//! schema that already holds a row in any core table, and load every record atomically in
//! one `READ COMMITTED` transaction while preserving ids, versions, timestamps, keys,
//! aliases, tombstones, and observations verbatim.

use std::collections::HashMap;

use async_trait::async_trait;
pub use khive_storage::transfer::TransferSummary;
use khive_storage::transfer::{
    encode_hex, parity_report_from_ndjson, parse_ndjson, push_record_line,
    verify_attachment_counts, AliasRecord, AttachmentCounts, EdgeRecord, EntityRecord,
    EventObservationRecord, EventRecord, KeyRecord, NoteRecord, ParityReport, TransferRecord,
    TransferStore, EXPORT_NDJSON_OP, IMPORT_NDJSON_OP,
};
use khive_storage::{StorageCapability, StorageError, StorageResult};
use tokio_postgres::types::Type;

use crate::attachment::{
    count_attachments_in_tx, insert_attachment_record_in_tx, list_attachment_records_in_tx,
};
use crate::schema::quote_ident;
use crate::store::PostgresStore;
use crate::stores::PostgresStores;
use crate::writer_claim::WriterClaimCell;

fn failed(operation: &'static str) -> impl Fn(tokio_postgres::Error) -> StorageError {
    move |error| StorageError::driver(StorageCapability::Sql, operation, error)
}

fn undecodable(
    operation: &'static str,
    column: &str,
    error: impl std::fmt::Display,
) -> StorageError {
    StorageError::driver(
        StorageCapability::Sql,
        operation,
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("{column}: {error}"),
        ),
    )
}

fn table(schema_quoted: &str, name: &str) -> String {
    format!("{schema_quoted}.{name}")
}

/// Export every entity, key, alias, edge, note, and event (with observations) of `store`'s
/// schema as deterministic newline-delimited JSON.
pub async fn export_ndjson(store: &mut PostgresStore) -> StorageResult<String> {
    let schema_quoted = quote_ident(store.schema());
    let entities_tbl = table(&schema_quoted, "entities");
    let keys_tbl = table(&schema_quoted, "entity_keys");
    let aliases_tbl = table(&schema_quoted, "entity_aliases");
    let edges_tbl = table(&schema_quoted, "graph_edges");
    let notes_tbl = table(&schema_quoted, "notes");
    let events_tbl = table(&schema_quoted, "events");
    let obs_tbl = table(&schema_quoted, "event_observations");
    let attachments_tbl = table(&schema_quoted, "attachments");

    let transaction = store.begin_read_transaction().await?;
    let mut out = String::new();

    // 1. Entities
    let entity_rows = transaction
        .query_typed(
            &format!(
                "SELECT id, namespace, kind, entity_type, name, description, properties, tags, \
                        created_at, updated_at, version, deleted_at, merged_into, \
                        merge_event_id, content_ref \
                 FROM {entities_tbl} \
                 ORDER BY id ASC"
            ),
            &[],
        )
        .await
        .map_err(failed(EXPORT_NDJSON_OP))?;
    for row in entity_rows {
        let get = failed(EXPORT_NDJSON_OP);
        let properties: Option<String> = row.try_get(6).map_err(&get)?;
        let tags: String = row.try_get(7).map_err(&get)?;
        let record = TransferRecord::Entity(EntityRecord {
            id: row.try_get(0).map_err(&get)?,
            namespace: row.try_get(1).map_err(&get)?,
            entity_kind: row.try_get(2).map_err(&get)?,
            entity_type: row.try_get(3).map_err(&get)?,
            name: row.try_get(4).map_err(&get)?,
            description: row.try_get(5).map_err(&get)?,
            properties: properties
                .map(|text| {
                    serde_json::from_str(&text).map_err(|error| {
                        undecodable(EXPORT_NDJSON_OP, "entities.properties", error)
                    })
                })
                .transpose()?,
            tags: serde_json::from_str(&tags)
                .map_err(|error| undecodable(EXPORT_NDJSON_OP, "entities.tags", error))?,
            created_at: row.try_get(8).map_err(&get)?,
            updated_at: row.try_get(9).map_err(&get)?,
            version: row.try_get(10).map_err(&get)?,
            deleted_at: row.try_get(11).map_err(&get)?,
            merged_into: row.try_get(12).map_err(&get)?,
            merge_event_id: row.try_get(13).map_err(&get)?,
            content_ref: row.try_get(14).map_err(&get)?,
        });
        push_record_line(&mut out, &record)?;
    }

    // 2. Entity keys
    let key_rows = transaction
        .query_typed(
            &format!(
                "SELECT namespace, kind, key, entity_id, created_at, released_at \
                 FROM {keys_tbl} \
                 ORDER BY namespace ASC, entity_id ASC, kind ASC, key ASC"
            ),
            &[],
        )
        .await
        .map_err(failed(EXPORT_NDJSON_OP))?;
    for row in key_rows {
        let get = failed(EXPORT_NDJSON_OP);
        let record = TransferRecord::Key(KeyRecord {
            namespace: row.try_get(0).map_err(&get)?,
            entity_kind: row.try_get(1).map_err(&get)?,
            key: row.try_get(2).map_err(&get)?,
            entity_id: row.try_get(3).map_err(&get)?,
            created_at: row.try_get(4).map_err(&get)?,
            released_at: row.try_get(5).map_err(&get)?,
        });
        push_record_line(&mut out, &record)?;
    }

    // 3. Entity aliases
    let alias_rows = transaction
        .query_typed(
            &format!(
                "SELECT namespace, entity_id, alias, origin, created_at \
                 FROM {aliases_tbl} \
                 ORDER BY namespace ASC, entity_id ASC, alias ASC"
            ),
            &[],
        )
        .await
        .map_err(failed(EXPORT_NDJSON_OP))?;
    for row in alias_rows {
        let get = failed(EXPORT_NDJSON_OP);
        let record = TransferRecord::Alias(AliasRecord {
            namespace: row.try_get(0).map_err(&get)?,
            entity_id: row.try_get(1).map_err(&get)?,
            alias: row.try_get(2).map_err(&get)?,
            origin: row.try_get(3).map_err(&get)?,
            created_at: row.try_get(4).map_err(&get)?,
        });
        push_record_line(&mut out, &record)?;
    }

    // 4. Graph edges
    let edge_rows = transaction
        .query_typed(
            &format!(
                "SELECT namespace, id, source_id, target_id, relation, weight, \
                        created_at, updated_at, deleted_at, metadata, target_backend \
                 FROM {edges_tbl} \
                 ORDER BY namespace ASC, id ASC"
            ),
            &[],
        )
        .await
        .map_err(failed(EXPORT_NDJSON_OP))?;
    for row in edge_rows {
        let get = failed(EXPORT_NDJSON_OP);
        let metadata: Option<String> = row.try_get(9).map_err(&get)?;
        let record = TransferRecord::Edge(EdgeRecord {
            namespace: row.try_get(0).map_err(&get)?,
            id: row.try_get(1).map_err(&get)?,
            source_id: row.try_get(2).map_err(&get)?,
            target_id: row.try_get(3).map_err(&get)?,
            relation: row.try_get(4).map_err(&get)?,
            weight: row.try_get(5).map_err(&get)?,
            created_at: row.try_get(6).map_err(&get)?,
            updated_at: row.try_get(7).map_err(&get)?,
            deleted_at: row.try_get(8).map_err(&get)?,
            metadata: metadata
                .map(|text| {
                    serde_json::from_str(&text).map_err(|error| {
                        undecodable(EXPORT_NDJSON_OP, "graph_edges.metadata", error)
                    })
                })
                .transpose()?,
            target_backend: row.try_get(10).map_err(&get)?,
        });
        push_record_line(&mut out, &record)?;
    }

    // 5. Notes
    let note_rows = transaction
        .query_typed(
            &format!(
                "SELECT id, namespace, kind, status, name, content, salience, decay_factor, \
                        expires_at, properties, created_at, updated_at, deleted_at, key, \
                        version, strict_due_key, due_source \
                 FROM {notes_tbl} \
                 ORDER BY id ASC"
            ),
            &[],
        )
        .await
        .map_err(failed(EXPORT_NDJSON_OP))?;
    for row in note_rows {
        let get = failed(EXPORT_NDJSON_OP);
        let properties: Option<String> = row.try_get(9).map_err(&get)?;
        let strict_due_key: Option<Vec<u8>> = row.try_get(15).map_err(&get)?;
        let record = TransferRecord::Note(NoteRecord {
            id: row.try_get(0).map_err(&get)?,
            namespace: row.try_get(1).map_err(&get)?,
            note_kind: row.try_get(2).map_err(&get)?,
            status: row.try_get(3).map_err(&get)?,
            name: row.try_get(4).map_err(&get)?,
            content: row.try_get(5).map_err(&get)?,
            salience: row.try_get(6).map_err(&get)?,
            decay_factor: row.try_get(7).map_err(&get)?,
            expires_at: row.try_get(8).map_err(&get)?,
            properties: properties
                .map(|text| {
                    serde_json::from_str(&text)
                        .map_err(|error| undecodable(EXPORT_NDJSON_OP, "notes.properties", error))
                })
                .transpose()?,
            created_at: row.try_get(10).map_err(&get)?,
            updated_at: row.try_get(11).map_err(&get)?,
            deleted_at: row.try_get(12).map_err(&get)?,
            key: row.try_get(13).map_err(&get)?,
            version: row.try_get(14).map_err(&get)?,
            strict_due_key: strict_due_key.as_deref().map(encode_hex),
            due_source: row.try_get(16).map_err(&get)?,
        });
        push_record_line(&mut out, &record)?;
    }

    // 6. Events and their observations
    let obs_rows = transaction
        .query_typed(
            &format!(
                "SELECT event_id, entity_id, referent_kind, role, position \
                 FROM {obs_tbl} \
                 ORDER BY event_id ASC, role ASC, position ASC"
            ),
            &[],
        )
        .await
        .map_err(failed(EXPORT_NDJSON_OP))?;
    let mut observations_by_event: HashMap<String, Vec<EventObservationRecord>> = HashMap::new();
    for row in obs_rows {
        let get = failed(EXPORT_NDJSON_OP);
        let event_id: String = row.try_get(0).map_err(&get)?;
        observations_by_event
            .entry(event_id)
            .or_default()
            .push(EventObservationRecord {
                entity_id: row.try_get(1).map_err(&get)?,
                referent_kind: row.try_get(2).map_err(&get)?,
                role: row.try_get(3).map_err(&get)?,
                position: row.try_get(4).map_err(&get)?,
            });
    }

    let event_rows = transaction
        .query_typed(
            &format!(
                "SELECT id, namespace, verb, substrate, actor, kind, outcome, payload, \
                        payload_schema_version, profile_state_version, duration_us, target_id, \
                        session_id, aggregate_kind, aggregate_id, created_at, op_index, \
                        ref_resolution \
                 FROM {events_tbl} \
                 ORDER BY created_at ASC, id ASC"
            ),
            &[],
        )
        .await
        .map_err(failed(EXPORT_NDJSON_OP))?;
    for row in event_rows {
        let get = failed(EXPORT_NDJSON_OP);
        let id: String = row.try_get(0).map_err(&get)?;
        let payload: String = row.try_get(7).map_err(&get)?;
        let observations = observations_by_event.remove(&id).unwrap_or_default();
        let record = TransferRecord::Event(EventRecord {
            id,
            namespace: row.try_get(1).map_err(&get)?,
            verb: row.try_get(2).map_err(&get)?,
            substrate: row.try_get(3).map_err(&get)?,
            actor: row.try_get(4).map_err(&get)?,
            event_kind: row.try_get(5).map_err(&get)?,
            outcome: row.try_get(6).map_err(&get)?,
            payload: serde_json::from_str(&payload)
                .map_err(|error| undecodable(EXPORT_NDJSON_OP, "events.payload", error))?,
            payload_schema_version: row.try_get(8).map_err(&get)?,
            profile_state_version: row.try_get(9).map_err(&get)?,
            duration_us: row.try_get(10).map_err(&get)?,
            target_id: row.try_get(11).map_err(&get)?,
            session_id: row.try_get(12).map_err(&get)?,
            aggregate_kind: row.try_get(13).map_err(&get)?,
            aggregate_id: row.try_get(14).map_err(&get)?,
            created_at: row.try_get(15).map_err(&get)?,
            op_index: row.try_get(16).map_err(&get)?,
            ref_resolution: row.try_get(17).map_err(&get)?,
            observations,
        });
        push_record_line(&mut out, &record)?;
    }

    // 7. Attachments
    let attachment_records = list_attachment_records_in_tx(
        transaction.as_transaction(),
        &attachments_tbl,
        EXPORT_NDJSON_OP,
    )
    .await?;
    for attachment in attachment_records {
        push_record_line(&mut out, &TransferRecord::Attachment(attachment))?;
    }

    transaction
        .commit()
        .await
        .map_err(failed(EXPORT_NDJSON_OP))?;
    Ok(out)
}

/// Import a newline-delimited JSON stream produced by [`export_ndjson`] into an empty
/// schema. Refuses a non-empty schema before inserting any row. A standalone store holds no
/// writer claim, so none is checked.
pub async fn import_ndjson(
    store: &mut PostgresStore,
    ndjson: &str,
) -> StorageResult<TransferSummary> {
    import_ndjson_claimed(store, None, ndjson).await
}

/// [`import_ndjson`], with its write transaction checking `claim` when one is given.
async fn import_ndjson_claimed(
    store: &mut PostgresStore,
    claim: Option<&WriterClaimCell>,
    ndjson: &str,
) -> StorageResult<TransferSummary> {
    let parsed = parse_ndjson(ndjson)?;
    let schema_quoted = quote_ident(store.schema());
    let entities_tbl = table(&schema_quoted, "entities");
    let keys_tbl = table(&schema_quoted, "entity_keys");
    let aliases_tbl = table(&schema_quoted, "entity_aliases");
    let edges_tbl = table(&schema_quoted, "graph_edges");
    let notes_tbl = table(&schema_quoted, "notes");
    let events_tbl = table(&schema_quoted, "events");
    let obs_tbl = table(&schema_quoted, "event_observations");
    let attachments_tbl = table(&schema_quoted, "attachments");

    let transaction = store
        .begin_write_transaction_claimed(claim, IMPORT_NDJSON_OP)
        .await?;

    let non_empty_rows = transaction
        .query_typed(
            &format!(
                "SELECT EXISTS (SELECT 1 FROM {entities_tbl}) \
                     OR EXISTS (SELECT 1 FROM {keys_tbl}) \
                     OR EXISTS (SELECT 1 FROM {aliases_tbl}) \
                     OR EXISTS (SELECT 1 FROM {edges_tbl}) \
                     OR EXISTS (SELECT 1 FROM {notes_tbl}) \
                     OR EXISTS (SELECT 1 FROM {events_tbl}) \
                     OR EXISTS (SELECT 1 FROM {obs_tbl}) \
                     OR EXISTS (SELECT 1 FROM {attachments_tbl})"
            ),
            &[],
        )
        .await
        .map_err(failed(IMPORT_NDJSON_OP))?;
    let non_empty: bool = non_empty_rows
        .first()
        .map(|row| row.try_get(0))
        .transpose()
        .map_err(failed(IMPORT_NDJSON_OP))?
        .unwrap_or(false);
    if non_empty {
        let _ = transaction.rollback().await;
        return Err(StorageError::Conflict {
            capability: StorageCapability::Sql,
            operation: IMPORT_NDJSON_OP.into(),
            message: "cannot import into a non-empty schema".to_owned(),
        });
    }

    let mut summary = TransferSummary::default();

    // 1. Entities: enable transaction-local import version admission so each entity lands at its
    // recorded version in a single INSERT without stepping.
    if !parsed.entities.is_empty() {
        transaction
            .batch_execute("SET LOCAL khive.import_versions = 'on'")
            .await
            .map_err(failed(IMPORT_NDJSON_OP))?;
    }
    let entity_insert_sql = format!(
        "INSERT INTO {entities_tbl} \
           (id, namespace, kind, entity_type, name, description, properties, tags, \
            created_at, updated_at, version, deleted_at, merged_into, merge_event_id, \
            content_ref) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)"
    );
    for entity in &parsed.entities {
        let properties = entity
            .properties
            .as_ref()
            .map(|value| serde_json::to_string(value).unwrap_or_default());
        let tags = serde_json::to_string(&entity.tags).unwrap_or_else(|_| "[]".to_owned());
        transaction
            .query_typed(
                &entity_insert_sql,
                &[
                    (&entity.id, Type::TEXT),
                    (&entity.namespace, Type::TEXT),
                    (&entity.entity_kind, Type::TEXT),
                    (&entity.entity_type, Type::TEXT),
                    (&entity.name, Type::TEXT),
                    (&entity.description, Type::TEXT),
                    (&properties, Type::TEXT),
                    (&tags, Type::TEXT),
                    (&entity.created_at, Type::INT8),
                    (&entity.updated_at, Type::INT8),
                    (&entity.version, Type::INT8),
                    (&entity.deleted_at, Type::INT8),
                    (&entity.merged_into, Type::TEXT),
                    (&entity.merge_event_id, Type::TEXT),
                    (&entity.content_ref, Type::TEXT),
                ],
            )
            .await
            .map_err(failed(IMPORT_NDJSON_OP))?;
        summary.entities += 1;
    }

    // 2. Entity keys (loaded after entities so released_at is preserved verbatim).
    let key_insert_sql = format!(
        "INSERT INTO {keys_tbl} \
           (namespace, kind, key, entity_id, created_at, released_at) \
         VALUES ($1, $2, $3, $4, $5, $6)"
    );
    for key in &parsed.keys {
        transaction
            .query_typed(
                &key_insert_sql,
                &[
                    (&key.namespace, Type::TEXT),
                    (&key.entity_kind, Type::TEXT),
                    (&key.key, Type::TEXT),
                    (&key.entity_id, Type::TEXT),
                    (&key.created_at, Type::INT8),
                    (&key.released_at, Type::INT8),
                ],
            )
            .await
            .map_err(failed(IMPORT_NDJSON_OP))?;
        summary.keys += 1;
    }

    // 3. Entity aliases.
    let alias_insert_sql = format!(
        "INSERT INTO {aliases_tbl} \
           (namespace, entity_id, alias, origin, created_at) \
         VALUES ($1, $2, $3, $4, $5)"
    );
    for alias in &parsed.aliases {
        transaction
            .query_typed(
                &alias_insert_sql,
                &[
                    (&alias.namespace, Type::TEXT),
                    (&alias.entity_id, Type::TEXT),
                    (&alias.alias, Type::TEXT),
                    (&alias.origin, Type::TEXT),
                    (&alias.created_at, Type::INT8),
                ],
            )
            .await
            .map_err(failed(IMPORT_NDJSON_OP))?;
        summary.aliases += 1;
    }

    // 4. Graph edges.
    let edge_insert_sql = format!(
        "INSERT INTO {edges_tbl} \
           (namespace, id, source_id, target_id, relation, weight, \
            created_at, updated_at, deleted_at, metadata, target_backend) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)"
    );
    for edge in &parsed.edges {
        let metadata = edge
            .metadata
            .as_ref()
            .map(|value| serde_json::to_string(value).unwrap_or_default());
        transaction
            .query_typed(
                &edge_insert_sql,
                &[
                    (&edge.namespace, Type::TEXT),
                    (&edge.id, Type::TEXT),
                    (&edge.source_id, Type::TEXT),
                    (&edge.target_id, Type::TEXT),
                    (&edge.relation, Type::TEXT),
                    (&edge.weight, Type::FLOAT8),
                    (&edge.created_at, Type::INT8),
                    (&edge.updated_at, Type::INT8),
                    (&edge.deleted_at, Type::INT8),
                    (&metadata, Type::TEXT),
                    (&edge.target_backend, Type::TEXT),
                ],
            )
            .await
            .map_err(failed(IMPORT_NDJSON_OP))?;
        summary.edges += 1;
    }

    // 5. Notes (bump_note_version is BEFORE UPDATE only, so INSERT preserves version directly).
    let note_insert_sql = format!(
        "INSERT INTO {notes_tbl} \
           (id, namespace, kind, status, name, content, salience, decay_factor, \
            expires_at, properties, created_at, updated_at, deleted_at, key, version, \
            strict_due_key, due_source) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17)"
    );
    for (note, due_bytes) in &parsed.notes {
        let properties = note
            .properties
            .as_ref()
            .map(|value| serde_json::to_string(value).unwrap_or_default());
        transaction
            .query_typed(
                &note_insert_sql,
                &[
                    (&note.id, Type::TEXT),
                    (&note.namespace, Type::TEXT),
                    (&note.note_kind, Type::TEXT),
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
                    (&note.version, Type::INT8),
                    (due_bytes, Type::BYTEA),
                    (&note.due_source, Type::TEXT),
                ],
            )
            .await
            .map_err(failed(IMPORT_NDJSON_OP))?;
        summary.notes += 1;
    }

    // 6. Events and event observations.
    let event_insert_sql = format!(
        "INSERT INTO {events_tbl} \
           (id, namespace, verb, substrate, actor, kind, outcome, payload, \
            payload_schema_version, profile_state_version, duration_us, target_id, \
            session_id, aggregate_kind, aggregate_id, created_at, op_index, ref_resolution) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18)"
    );
    let obs_insert_sql = format!(
        "INSERT INTO {obs_tbl} \
           (event_id, entity_id, referent_kind, role, position) \
         VALUES ($1, $2, $3, $4, $5)"
    );
    for event in &parsed.events {
        let payload = event.payload.to_string();
        transaction
            .query_typed(
                &event_insert_sql,
                &[
                    (&event.id, Type::TEXT),
                    (&event.namespace, Type::TEXT),
                    (&event.verb, Type::TEXT),
                    (&event.substrate, Type::TEXT),
                    (&event.actor, Type::TEXT),
                    (&event.event_kind, Type::TEXT),
                    (&event.outcome, Type::TEXT),
                    (&payload, Type::TEXT),
                    (&event.payload_schema_version, Type::INT8),
                    (&event.profile_state_version, Type::INT8),
                    (&event.duration_us, Type::INT8),
                    (&event.target_id, Type::TEXT),
                    (&event.session_id, Type::TEXT),
                    (&event.aggregate_kind, Type::TEXT),
                    (&event.aggregate_id, Type::TEXT),
                    (&event.created_at, Type::INT8),
                    (&event.op_index, Type::INT8),
                    (&event.ref_resolution, Type::TEXT),
                ],
            )
            .await
            .map_err(failed(IMPORT_NDJSON_OP))?;
        summary.events += 1;
        for obs in &event.observations {
            transaction
                .query_typed(
                    &obs_insert_sql,
                    &[
                        (&event.id, Type::TEXT),
                        (&obs.entity_id, Type::TEXT),
                        (&obs.referent_kind, Type::TEXT),
                        (&obs.role, Type::TEXT),
                        (&obs.position, Type::INT8),
                    ],
                )
                .await
                .map_err(failed(IMPORT_NDJSON_OP))?;
            summary.event_observations += 1;
        }
    }

    // 7. Attachments.
    for attachment in &parsed.attachments {
        insert_attachment_record_in_tx(
            transaction.as_transaction(),
            &attachments_tbl,
            attachment,
            IMPORT_NDJSON_OP,
        )
        .await?;
        summary.attachments += 1;
    }

    // 8. Verify imported attachment counts (total and per substrate) before committing.
    let expected_counts = AttachmentCounts::from_records(&parsed.attachments);
    let actual_counts = count_attachments_in_tx(
        transaction.as_transaction(),
        &attachments_tbl,
        IMPORT_NDJSON_OP,
    )
    .await?;
    verify_attachment_counts(expected_counts, actual_counts)?;

    transaction
        .commit()
        .await
        .map_err(failed(IMPORT_NDJSON_OP))?;
    Ok(summary)
}

/// Compute a per-namespace, per-table [`ParityReport`] over the six core tables
/// in `store`'s schema.
pub async fn parity_report(store: &mut PostgresStore) -> StorageResult<ParityReport> {
    let ndjson = export_ndjson(store).await?;
    parity_report_from_ndjson(&ndjson)
}

impl PostgresStores {
    /// Export the schema behind this handle as deterministic NDJSON.
    pub async fn export_ndjson(&self) -> StorageResult<String> {
        let mut store = self.store().await?;
        export_ndjson(&mut store).await
    }

    /// Import an NDJSON stream into the empty schema behind this handle.
    ///
    /// Refuses before touching the database if the handle is read-only or does not hold an active
    /// writer claim.
    pub async fn import_ndjson(&self, ndjson: &str) -> StorageResult<TransferSummary> {
        let mut store = self.store_for_write(IMPORT_NDJSON_OP).await?;
        import_ndjson_claimed(&mut store, Some(self.writer_claim()), ndjson).await
    }

    /// Compute a per-namespace, per-table parity report over the schema behind this handle.
    pub async fn parity_report(&self) -> StorageResult<ParityReport> {
        let mut store = self.store().await?;
        parity_report(&mut store).await
    }
}

#[async_trait]
impl TransferStore for PostgresStores {
    async fn export_ndjson(&self) -> StorageResult<String> {
        PostgresStores::export_ndjson(self).await
    }

    async fn import_ndjson(&self, ndjson: &str) -> StorageResult<TransferSummary> {
        PostgresStores::import_ndjson(self, ndjson).await
    }

    async fn parity_report(&self) -> StorageResult<ParityReport> {
        PostgresStores::parity_report(self).await
    }
}
