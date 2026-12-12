//! Preservation-mode NDJSON export, import, and parity reporting for a SQLite
//! [`StorageBackend`] (ADR-228 R11).
//!
//! Every row of the six core tables (`entities`, `entity_keys`, `entity_aliases`,
//! `graph_edges`, `notes`, `events`, plus each event's `event_observations`) is
//! written as one JSON object per line terminated by `\n`, matching the shared
//! wire format in [`khive_storage::transfer`].
//!
//! Exports read the whole database inside one `BEGIN DEFERRED` read transaction
//! in the exact deterministic order used by the Postgres exporter. Imports parse
//! and validate the entire stream first, refuse a read-only or non-empty store
//! before writing any row, and load every record atomically inside one
//! `BEGIN IMMEDIATE` write transaction routed through the pool's existing writer.

use std::collections::{HashMap, HashSet};

use async_trait::async_trait;
use khive_storage::transfer::{
    encode_hex, parity_report_from_ndjson, parse_ndjson, push_record_line,
    verify_attachment_counts, AliasRecord, AttachmentCounts, AttachmentRecord, EdgeRecord,
    EntityRecord, EventObservationRecord, EventRecord, KeyRecord, NoteRecord, ParsedTransfer,
    TransferRecord, TransferStore, EXPORT_NDJSON_OP, IMPORT_NDJSON_OP,
};
pub use khive_storage::transfer::{
    AttachmentParity, ParityReport, TableParity, TransferSummary, TransferTable,
};
use khive_storage::{StorageCapability, StorageError, StorageResult};
use rusqlite::{params, Connection};

use crate::backend::StorageBackend;

const SELECT_ENTITIES_FROM_ATTACHMENTS_AND_COLUMN: &str = "\
SELECT id, namespace, kind, entity_type, name, description, properties, tags, \
       created_at, updated_at, version, deleted_at, merged_into, merge_event_id, \
       COALESCE( \
           (SELECT attachment.content_ref FROM attachments AS attachment \
            WHERE attachment.record_uuid = entities.id \
              AND attachment.substrate = 'entity' AND attachment.role = 'content'), \
           entities.content_ref \
       ) \
FROM entities \
ORDER BY id ASC";

const SELECT_ENTITIES_FROM_ATTACHMENTS: &str = "\
SELECT id, namespace, kind, entity_type, name, description, properties, tags, \
       created_at, updated_at, version, deleted_at, merged_into, merge_event_id, \
       (SELECT attachment.content_ref FROM attachments AS attachment \
        WHERE attachment.record_uuid = entities.id \
          AND attachment.substrate = 'entity' AND attachment.role = 'content') \
FROM entities \
ORDER BY id ASC";

const SELECT_ENTITIES_FROM_COLUMN: &str = "\
SELECT id, namespace, kind, entity_type, name, description, properties, tags, \
       created_at, updated_at, version, deleted_at, merged_into, merge_event_id, \
       content_ref \
FROM entities \
ORDER BY id ASC";

const SELECT_ENTITIES_NO_CONTENT_REF: &str = "\
SELECT id, namespace, kind, entity_type, name, description, properties, tags, \
       created_at, updated_at, version, deleted_at, merged_into, merge_event_id, \
       NULL \
FROM entities \
ORDER BY id ASC";

const INSERT_ENTITY_SQL: &str = "\
INSERT INTO entities \
  (id, namespace, kind, entity_type, name, description, properties, tags, \
   created_at, updated_at, version, deleted_at, merged_into, merge_event_id) \
VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)";

const INSERT_ENTITY_WITH_CONTENT_REF_SQL: &str = "\
INSERT INTO entities \
  (id, namespace, kind, entity_type, name, description, properties, tags, \
   created_at, updated_at, version, deleted_at, merged_into, merge_event_id, content_ref) \
VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)";

const INSERT_ENTITY_CONTENT_ATTACHMENT_SQL: &str = "\
INSERT INTO attachments \
  (record_uuid, substrate, role, content_ref, media_type, size_bytes, created_at) \
VALUES (?1, 'entity', 'content', ?2, NULL, NULL, ?3)";

fn failed(operation: &'static str) -> impl Fn(rusqlite::Error) -> StorageError {
    move |error| StorageError::driver(StorageCapability::Sql, operation, error)
}

fn map_sqlite_attachment_error(
    error: rusqlite::Error,
    record_uuid: &str,
    role: &str,
) -> StorageError {
    if matches!(
        error,
        rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error {
                code: rusqlite::ErrorCode::ConstraintViolation,
                ..
            },
            _
        )
    ) {
        return StorageError::InvalidInput {
            capability: StorageCapability::Sql,
            operation: IMPORT_NDJSON_OP.into(),
            message: format!(
                "attachment record_uuid={record_uuid:?} role={role:?} violates constraint: {error}"
            ),
        };
    }
    StorageError::driver(StorageCapability::Sql, IMPORT_NDJSON_OP, error)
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

fn sqlite_table_exists(conn: &Connection, table: &str) -> Result<bool, rusqlite::Error> {
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
        [table],
        |row| row.get(0),
    )
}

fn sqlite_column_exists(
    conn: &Connection,
    table: &str,
    column: &str,
) -> Result<bool, rusqlite::Error> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let name: String = row.get(1)?;
        if name == column {
            return Ok(true);
        }
    }
    Ok(false)
}

fn normalize_trigger_sql(sql: &str) -> String {
    let mut collapsed = String::with_capacity(sql.len());
    let mut chars = sql.chars().peekable();
    let mut in_single_quote = false;
    let mut pending_space = false;

    while let Some(ch) = chars.next() {
        if in_single_quote {
            collapsed.push(ch);
            if ch == '\'' {
                if chars.peek() == Some(&'\'') {
                    collapsed.push(chars.next().unwrap_or('\''));
                } else {
                    in_single_quote = false;
                }
            }
        } else if ch.is_whitespace() {
            if !collapsed.is_empty() {
                pending_space = true;
            }
        } else {
            if pending_space {
                collapsed.push(' ');
                pending_space = false;
            }
            collapsed.push(ch);
            if ch == '\'' {
                in_single_quote = true;
            }
        }
    }

    if let Some(without_semi) = collapsed.strip_suffix(';') {
        collapsed.truncate(without_semi.trim_end().len());
    }

    const CREATE_TRIGGER: &str = "CREATE TRIGGER ";
    const IF_NOT_EXISTS: &str = "IF NOT EXISTS ";
    if let Some(prefix) = collapsed.get(..CREATE_TRIGGER.len()) {
        if prefix.eq_ignore_ascii_case(CREATE_TRIGGER) {
            let rest = &collapsed[CREATE_TRIGGER.len()..];
            if let Some(clause) = rest.get(..IF_NOT_EXISTS.len()) {
                if clause.eq_ignore_ascii_case(IF_NOT_EXISTS) {
                    return format!("{prefix}{}", &rest[IF_NOT_EXISTS.len()..]);
                }
            }
        }
    }

    collapsed
}

fn verify_entities_version_insert_guard(
    conn: &Connection,
    trusted_ddl: &str,
) -> StorageResult<bool> {
    let mut stmt = conn
        .prepare(
            "SELECT sql FROM sqlite_master \
             WHERE type = 'trigger' AND name = 'entities_version_insert_guard' COLLATE NOCASE",
        )
        .map_err(failed(IMPORT_NDJSON_OP))?;
    let mut rows = stmt.query([]).map_err(failed(IMPORT_NDJSON_OP))?;
    let mut definitions: Vec<Option<String>> = Vec::new();
    while let Some(row) = rows.next().map_err(failed(IMPORT_NDJSON_OP))? {
        definitions.push(row.get(0).map_err(failed(IMPORT_NDJSON_OP))?);
    }

    match definitions.as_slice() {
        [] => Ok(false),
        [Some(catalog_sql)]
            if normalize_trigger_sql(catalog_sql) == normalize_trigger_sql(trusted_ddl) =>
        {
            Ok(true)
        }
        _ => Err(StorageError::Unsupported {
            capability: StorageCapability::Sql,
            operation: IMPORT_NDJSON_OP.into(),
            message: "cannot import into SQLite store: entities_version_insert_guard trigger definition differs from the trusted schema"
                .to_owned(),
        }),
    }
}

fn export_in_tx(conn: &Connection) -> StorageResult<String> {
    let has_attachments =
        sqlite_table_exists(conn, "attachments").map_err(failed(EXPORT_NDJSON_OP))?;
    let has_entity_content_ref =
        sqlite_column_exists(conn, "entities", "content_ref").map_err(failed(EXPORT_NDJSON_OP))?;

    let entities_sql = match (has_attachments, has_entity_content_ref) {
        (true, true) => SELECT_ENTITIES_FROM_ATTACHMENTS_AND_COLUMN,
        (true, false) => SELECT_ENTITIES_FROM_ATTACHMENTS,
        (false, true) => SELECT_ENTITIES_FROM_COLUMN,
        (false, false) => SELECT_ENTITIES_NO_CONTENT_REF,
    };

    let mut out = String::new();

    // 1. Entities
    {
        let mut stmt = conn
            .prepare(entities_sql)
            .map_err(failed(EXPORT_NDJSON_OP))?;
        let mut rows = stmt.query([]).map_err(failed(EXPORT_NDJSON_OP))?;
        while let Some(row) = rows.next().map_err(failed(EXPORT_NDJSON_OP))? {
            let get = failed(EXPORT_NDJSON_OP);
            let properties: Option<String> = row.get(6).map_err(&get)?;
            let tags: String = row.get(7).map_err(&get)?;
            let record = TransferRecord::Entity(EntityRecord {
                id: row.get(0).map_err(&get)?,
                namespace: row.get(1).map_err(&get)?,
                entity_kind: row.get(2).map_err(&get)?,
                entity_type: row.get(3).map_err(&get)?,
                name: row.get(4).map_err(&get)?,
                description: row.get(5).map_err(&get)?,
                properties: properties
                    .map(|text| {
                        serde_json::from_str(&text).map_err(|error| {
                            undecodable(EXPORT_NDJSON_OP, "entities.properties", error)
                        })
                    })
                    .transpose()?,
                tags: serde_json::from_str(&tags)
                    .map_err(|error| undecodable(EXPORT_NDJSON_OP, "entities.tags", error))?,
                created_at: row.get(8).map_err(&get)?,
                updated_at: row.get(9).map_err(&get)?,
                version: row.get(10).map_err(&get)?,
                deleted_at: row.get(11).map_err(&get)?,
                merged_into: row.get(12).map_err(&get)?,
                merge_event_id: row.get(13).map_err(&get)?,
                content_ref: row.get(14).map_err(&get)?,
            });
            push_record_line(&mut out, &record)?;
        }
    }

    // 2. Entity keys
    {
        let mut stmt = conn
            .prepare(
                "SELECT namespace, kind, key, entity_id, created_at, released_at \
                 FROM entity_keys \
                 ORDER BY namespace ASC, entity_id ASC, kind ASC, key ASC",
            )
            .map_err(failed(EXPORT_NDJSON_OP))?;
        let mut rows = stmt.query([]).map_err(failed(EXPORT_NDJSON_OP))?;
        while let Some(row) = rows.next().map_err(failed(EXPORT_NDJSON_OP))? {
            let get = failed(EXPORT_NDJSON_OP);
            let record = TransferRecord::Key(KeyRecord {
                namespace: row.get(0).map_err(&get)?,
                entity_kind: row.get(1).map_err(&get)?,
                key: row.get(2).map_err(&get)?,
                entity_id: row.get(3).map_err(&get)?,
                created_at: row.get(4).map_err(&get)?,
                released_at: row.get(5).map_err(&get)?,
            });
            push_record_line(&mut out, &record)?;
        }
    }

    // 3. Entity aliases
    {
        let mut stmt = conn
            .prepare(
                "SELECT namespace, entity_id, alias, origin, created_at \
                 FROM entity_aliases \
                 ORDER BY namespace ASC, entity_id ASC, alias ASC",
            )
            .map_err(failed(EXPORT_NDJSON_OP))?;
        let mut rows = stmt.query([]).map_err(failed(EXPORT_NDJSON_OP))?;
        while let Some(row) = rows.next().map_err(failed(EXPORT_NDJSON_OP))? {
            let get = failed(EXPORT_NDJSON_OP);
            let record = TransferRecord::Alias(AliasRecord {
                namespace: row.get(0).map_err(&get)?,
                entity_id: row.get(1).map_err(&get)?,
                alias: row.get(2).map_err(&get)?,
                origin: row.get(3).map_err(&get)?,
                created_at: row.get(4).map_err(&get)?,
            });
            push_record_line(&mut out, &record)?;
        }
    }

    // 4. Graph edges
    {
        let mut stmt = conn
            .prepare(
                "SELECT namespace, id, source_id, target_id, relation, weight, \
                        created_at, updated_at, deleted_at, metadata, target_backend \
                 FROM graph_edges \
                 ORDER BY namespace ASC, id ASC",
            )
            .map_err(failed(EXPORT_NDJSON_OP))?;
        let mut rows = stmt.query([]).map_err(failed(EXPORT_NDJSON_OP))?;
        while let Some(row) = rows.next().map_err(failed(EXPORT_NDJSON_OP))? {
            let get = failed(EXPORT_NDJSON_OP);
            let metadata: Option<String> = row.get(9).map_err(&get)?;
            let record = TransferRecord::Edge(EdgeRecord {
                namespace: row.get(0).map_err(&get)?,
                id: row.get(1).map_err(&get)?,
                source_id: row.get(2).map_err(&get)?,
                target_id: row.get(3).map_err(&get)?,
                relation: row.get(4).map_err(&get)?,
                weight: row.get(5).map_err(&get)?,
                created_at: row.get(6).map_err(&get)?,
                updated_at: row.get(7).map_err(&get)?,
                deleted_at: row.get(8).map_err(&get)?,
                metadata: metadata
                    .map(|text| {
                        serde_json::from_str(&text).map_err(|error| {
                            undecodable(EXPORT_NDJSON_OP, "graph_edges.metadata", error)
                        })
                    })
                    .transpose()?,
                target_backend: row.get(10).map_err(&get)?,
            });
            push_record_line(&mut out, &record)?;
        }
    }

    // 5. Notes
    {
        let mut stmt = conn
            .prepare(
                "SELECT id, namespace, kind, status, name, content, salience, decay_factor, \
                        expires_at, properties, created_at, updated_at, deleted_at, key, \
                        version, strict_due_key, due_source \
                 FROM notes \
                 ORDER BY id ASC",
            )
            .map_err(failed(EXPORT_NDJSON_OP))?;
        let mut rows = stmt.query([]).map_err(failed(EXPORT_NDJSON_OP))?;
        while let Some(row) = rows.next().map_err(failed(EXPORT_NDJSON_OP))? {
            let get = failed(EXPORT_NDJSON_OP);
            let properties: Option<String> = row.get(9).map_err(&get)?;
            let strict_due_key: Option<Vec<u8>> = row.get(15).map_err(&get)?;
            let record = TransferRecord::Note(NoteRecord {
                id: row.get(0).map_err(&get)?,
                namespace: row.get(1).map_err(&get)?,
                note_kind: row.get(2).map_err(&get)?,
                status: row.get(3).map_err(&get)?,
                name: row.get(4).map_err(&get)?,
                content: row.get(5).map_err(&get)?,
                salience: row.get(6).map_err(&get)?,
                decay_factor: row.get(7).map_err(&get)?,
                expires_at: row.get(8).map_err(&get)?,
                properties: properties
                    .map(|text| {
                        serde_json::from_str(&text).map_err(|error| {
                            undecodable(EXPORT_NDJSON_OP, "notes.properties", error)
                        })
                    })
                    .transpose()?,
                created_at: row.get(10).map_err(&get)?,
                updated_at: row.get(11).map_err(&get)?,
                deleted_at: row.get(12).map_err(&get)?,
                key: row.get(13).map_err(&get)?,
                version: row.get(14).map_err(&get)?,
                strict_due_key: strict_due_key.as_deref().map(encode_hex),
                due_source: row.get(16).map_err(&get)?,
            });
            push_record_line(&mut out, &record)?;
        }
    }

    // 6. Events and their observations
    let mut observations_by_event: HashMap<String, Vec<EventObservationRecord>> = HashMap::new();
    {
        let mut stmt = conn
            .prepare(
                "SELECT event_id, entity_id, referent_kind, role, position \
                 FROM event_observations \
                 ORDER BY event_id ASC, role ASC, position ASC",
            )
            .map_err(failed(EXPORT_NDJSON_OP))?;
        let mut rows = stmt.query([]).map_err(failed(EXPORT_NDJSON_OP))?;
        while let Some(row) = rows.next().map_err(failed(EXPORT_NDJSON_OP))? {
            let get = failed(EXPORT_NDJSON_OP);
            let event_id: String = row.get(0).map_err(&get)?;
            observations_by_event
                .entry(event_id)
                .or_default()
                .push(EventObservationRecord {
                    entity_id: row.get(1).map_err(&get)?,
                    referent_kind: row.get(2).map_err(&get)?,
                    role: row.get(3).map_err(&get)?,
                    position: row.get(4).map_err(&get)?,
                });
        }
    }

    {
        let mut stmt = conn
            .prepare(
                "SELECT id, namespace, verb, substrate, actor, kind, outcome, payload, \
                        payload_schema_version, profile_state_version, duration_us, target_id, \
                        session_id, aggregate_kind, aggregate_id, created_at, op_index, \
                        ref_resolution \
                 FROM events \
                 ORDER BY created_at ASC, id ASC",
            )
            .map_err(failed(EXPORT_NDJSON_OP))?;
        let mut rows = stmt.query([]).map_err(failed(EXPORT_NDJSON_OP))?;
        while let Some(row) = rows.next().map_err(failed(EXPORT_NDJSON_OP))? {
            let get = failed(EXPORT_NDJSON_OP);
            let id: String = row.get(0).map_err(&get)?;
            let payload: String = row.get(7).map_err(&get)?;
            let observations = observations_by_event.remove(&id).unwrap_or_default();
            let record = TransferRecord::Event(EventRecord {
                id,
                namespace: row.get(1).map_err(&get)?,
                verb: row.get(2).map_err(&get)?,
                substrate: row.get(3).map_err(&get)?,
                actor: row.get(4).map_err(&get)?,
                event_kind: row.get(5).map_err(&get)?,
                outcome: row.get(6).map_err(&get)?,
                payload: serde_json::from_str(&payload)
                    .map_err(|error| undecodable(EXPORT_NDJSON_OP, "events.payload", error))?,
                payload_schema_version: row.get(8).map_err(&get)?,
                profile_state_version: row.get(9).map_err(&get)?,
                duration_us: row.get(10).map_err(&get)?,
                target_id: row.get(11).map_err(&get)?,
                session_id: row.get(12).map_err(&get)?,
                aggregate_kind: row.get(13).map_err(&get)?,
                aggregate_id: row.get(14).map_err(&get)?,
                created_at: row.get(15).map_err(&get)?,
                op_index: row.get(16).map_err(&get)?,
                ref_resolution: row.get(17).map_err(&get)?,
                observations,
            });
            push_record_line(&mut out, &record)?;
        }
    }

    // 7. Attachments
    if has_attachments {
        let mut stmt = conn
            .prepare(
                "SELECT record_uuid, substrate, role, content_ref, media_type, size_bytes, \
                        created_at \
                 FROM attachments \
                 ORDER BY record_uuid ASC, role ASC",
            )
            .map_err(failed(EXPORT_NDJSON_OP))?;
        let mut rows = stmt.query([]).map_err(failed(EXPORT_NDJSON_OP))?;
        while let Some(row) = rows.next().map_err(failed(EXPORT_NDJSON_OP))? {
            let get = failed(EXPORT_NDJSON_OP);
            let record = TransferRecord::Attachment(AttachmentRecord {
                record_uuid: row.get(0).map_err(&get)?,
                substrate: row.get(1).map_err(&get)?,
                role: row.get(2).map_err(&get)?,
                content_ref: row.get(3).map_err(&get)?,
                media_type: row.get(4).map_err(&get)?,
                size_bytes: row.get(5).map_err(&get)?,
                created_at: row.get(6).map_err(&get)?,
            });
            push_record_line(&mut out, &record)?;
        }
    }

    Ok(out)
}

fn import_in_tx(conn: &Connection, parsed: &ParsedTransfer) -> StorageResult<TransferSummary> {
    let has_attachments =
        sqlite_table_exists(conn, "attachments").map_err(failed(IMPORT_NDJSON_OP))?;
    let non_empty_sql = if has_attachments {
        "SELECT EXISTS (SELECT 1 FROM entities) \
             OR EXISTS (SELECT 1 FROM entity_keys) \
             OR EXISTS (SELECT 1 FROM entity_aliases) \
             OR EXISTS (SELECT 1 FROM graph_edges) \
             OR EXISTS (SELECT 1 FROM notes) \
             OR EXISTS (SELECT 1 FROM events) \
             OR EXISTS (SELECT 1 FROM event_observations) \
             OR EXISTS (SELECT 1 FROM attachments)"
    } else {
        "SELECT EXISTS (SELECT 1 FROM entities) \
             OR EXISTS (SELECT 1 FROM entity_keys) \
             OR EXISTS (SELECT 1 FROM entity_aliases) \
             OR EXISTS (SELECT 1 FROM graph_edges) \
             OR EXISTS (SELECT 1 FROM notes) \
             OR EXISTS (SELECT 1 FROM events) \
             OR EXISTS (SELECT 1 FROM event_observations)"
    };
    let non_empty: bool = conn
        .query_row(non_empty_sql, [], |row| row.get(0))
        .map_err(failed(IMPORT_NDJSON_OP))?;
    if non_empty {
        return Err(StorageError::Conflict {
            capability: StorageCapability::Sql,
            operation: IMPORT_NDJSON_OP.into(),
            message: "cannot import into a non-empty store".to_owned(),
        });
    }

    let has_entity_content_ref =
        sqlite_column_exists(conn, "entities", "content_ref").map_err(failed(IMPORT_NDJSON_OP))?;
    if !has_attachments && !parsed.attachments.is_empty() {
        return Err(StorageError::Unsupported {
            capability: StorageCapability::Sql,
            operation: IMPORT_NDJSON_OP.into(),
            message: "cannot import attachments: SQLite store lacks attachments table".to_owned(),
        });
    }
    if !has_attachments
        && !has_entity_content_ref
        && parsed.entities.iter().any(|e| e.content_ref.is_some())
    {
        return Err(StorageError::Unsupported {
            capability: StorageCapability::Sql,
            operation: IMPORT_NDJSON_OP.into(),
            message: "cannot import entity content_ref: SQLite store lacks both attachments table and entities.content_ref column"
                .to_owned(),
        });
    }

    let explicit_attachment_keys: HashSet<(&str, &str)> = parsed
        .attachments
        .iter()
        .map(|attachment| (attachment.record_uuid.as_str(), attachment.role.as_str()))
        .collect();
    let mut synthesized_entity_attachments = 0u64;

    let mut summary = TransferSummary::default();

    // 1. Entities: verify any installed insert-version guard trigger against the
    // crate's trusted definition before temporarily dropping it inside this
    // transaction so imported entities land at their recorded version (>= 1,
    // already validated by parse_ndjson) in one INSERT, then re-create it from
    // the trusted definition before committing. Any failure rolls back both DDL
    // and DML atomically.
    if !parsed.entities.is_empty() {
        let trusted_version_guard_ddl = crate::migrations::entities_version_insert_guard_ddl();
        let restore_version_guard =
            verify_entities_version_insert_guard(conn, trusted_version_guard_ddl)?;
        if restore_version_guard {
            conn.execute("DROP TRIGGER entities_version_insert_guard", [])
                .map_err(failed(IMPORT_NDJSON_OP))?;
        }

        let insert_sql = if has_entity_content_ref {
            INSERT_ENTITY_WITH_CONTENT_REF_SQL
        } else {
            INSERT_ENTITY_SQL
        };
        {
            let mut entity_stmt = conn.prepare(insert_sql).map_err(failed(IMPORT_NDJSON_OP))?;
            let mut attach_stmt = if has_attachments {
                Some(
                    conn.prepare(INSERT_ENTITY_CONTENT_ATTACHMENT_SQL)
                        .map_err(failed(IMPORT_NDJSON_OP))?,
                )
            } else {
                None
            };
            for entity in &parsed.entities {
                let properties = entity
                    .properties
                    .as_ref()
                    .map(|value| serde_json::to_string(value).unwrap_or_default());
                let tags = serde_json::to_string(&entity.tags).unwrap_or_else(|_| "[]".to_owned());
                if has_entity_content_ref {
                    entity_stmt
                        .execute(params![
                            &entity.id,
                            &entity.namespace,
                            &entity.entity_kind,
                            &entity.entity_type,
                            &entity.name,
                            &entity.description,
                            &properties,
                            &tags,
                            entity.created_at,
                            entity.updated_at,
                            entity.version,
                            entity.deleted_at,
                            &entity.merged_into,
                            &entity.merge_event_id,
                            &entity.content_ref,
                        ])
                        .map_err(failed(IMPORT_NDJSON_OP))?;
                } else {
                    entity_stmt
                        .execute(params![
                            &entity.id,
                            &entity.namespace,
                            &entity.entity_kind,
                            &entity.entity_type,
                            &entity.name,
                            &entity.description,
                            &properties,
                            &tags,
                            entity.created_at,
                            entity.updated_at,
                            entity.version,
                            entity.deleted_at,
                            &entity.merged_into,
                            &entity.merge_event_id,
                        ])
                        .map_err(failed(IMPORT_NDJSON_OP))?;
                }
                if let (Some(stmt), Some(content_ref)) = (&mut attach_stmt, &entity.content_ref) {
                    if !explicit_attachment_keys.contains(&(entity.id.as_str(), "content")) {
                        stmt.execute(params![&entity.id, content_ref, entity.created_at])
                            .map_err(|error| {
                                map_sqlite_attachment_error(error, &entity.id, "content")
                            })?;
                        synthesized_entity_attachments += 1;
                    }
                }
                summary.entities += 1;
            }
        }

        if restore_version_guard {
            conn.execute(trusted_version_guard_ddl, [])
                .map_err(failed(IMPORT_NDJSON_OP))?;
        }
    }

    // 2. Entity keys (loaded after entities so released_at is preserved verbatim).
    if !parsed.keys.is_empty() {
        let mut stmt = conn
            .prepare(
                "INSERT INTO entity_keys \
                   (namespace, kind, key, entity_id, created_at, released_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )
            .map_err(failed(IMPORT_NDJSON_OP))?;
        for key in &parsed.keys {
            stmt.execute(params![
                &key.namespace,
                &key.entity_kind,
                &key.key,
                &key.entity_id,
                key.created_at,
                key.released_at,
            ])
            .map_err(failed(IMPORT_NDJSON_OP))?;
            summary.keys += 1;
        }
    }

    // 3. Entity aliases.
    if !parsed.aliases.is_empty() {
        let mut stmt = conn
            .prepare(
                "INSERT INTO entity_aliases \
                   (namespace, entity_id, alias, origin, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )
            .map_err(failed(IMPORT_NDJSON_OP))?;
        for alias in &parsed.aliases {
            stmt.execute(params![
                &alias.namespace,
                &alias.entity_id,
                &alias.alias,
                &alias.origin,
                alias.created_at,
            ])
            .map_err(failed(IMPORT_NDJSON_OP))?;
            summary.aliases += 1;
        }
    }

    // 4. Graph edges.
    if !parsed.edges.is_empty() {
        let mut stmt = conn
            .prepare(
                "INSERT INTO graph_edges \
                   (namespace, id, source_id, target_id, relation, weight, \
                    created_at, updated_at, deleted_at, metadata, target_backend) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            )
            .map_err(failed(IMPORT_NDJSON_OP))?;
        for edge in &parsed.edges {
            let metadata = edge
                .metadata
                .as_ref()
                .map(|value| serde_json::to_string(value).unwrap_or_default());
            stmt.execute(params![
                &edge.namespace,
                &edge.id,
                &edge.source_id,
                &edge.target_id,
                &edge.relation,
                edge.weight,
                edge.created_at,
                edge.updated_at,
                edge.deleted_at,
                &metadata,
                &edge.target_backend,
            ])
            .map_err(failed(IMPORT_NDJSON_OP))?;
            summary.edges += 1;
        }
    }

    // 5. Notes (bump_note_version is AFTER UPDATE only, so INSERT preserves version directly).
    if !parsed.notes.is_empty() {
        let mut stmt = conn
            .prepare(
                "INSERT INTO notes \
                   (id, namespace, kind, status, name, content, salience, decay_factor, \
                    expires_at, properties, created_at, updated_at, deleted_at, key, version, \
                    strict_due_key, due_source) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
            )
            .map_err(failed(IMPORT_NDJSON_OP))?;
        for (note, due_bytes) in &parsed.notes {
            let properties = note
                .properties
                .as_ref()
                .map(|value| serde_json::to_string(value).unwrap_or_default());
            stmt.execute(params![
                &note.id,
                &note.namespace,
                &note.note_kind,
                &note.status,
                &note.name,
                &note.content,
                note.salience,
                note.decay_factor,
                note.expires_at,
                &properties,
                note.created_at,
                note.updated_at,
                note.deleted_at,
                &note.key,
                note.version,
                due_bytes.as_deref(),
                &note.due_source,
            ])
            .map_err(failed(IMPORT_NDJSON_OP))?;
            summary.notes += 1;
        }
    }

    // 6. Events and event observations.
    if !parsed.events.is_empty() {
        let mut event_stmt = conn
            .prepare(
                "INSERT INTO events \
                   (id, namespace, verb, substrate, actor, kind, outcome, payload, \
                    payload_schema_version, profile_state_version, duration_us, target_id, \
                    session_id, aggregate_kind, aggregate_id, created_at, op_index, ref_resolution) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)",
            )
            .map_err(failed(IMPORT_NDJSON_OP))?;
        let mut obs_stmt = conn
            .prepare(
                "INSERT INTO event_observations \
                   (event_id, entity_id, referent_kind, role, position) \
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )
            .map_err(failed(IMPORT_NDJSON_OP))?;
        for event in &parsed.events {
            let payload = event.payload.to_string();
            event_stmt
                .execute(params![
                    &event.id,
                    &event.namespace,
                    &event.verb,
                    &event.substrate,
                    &event.actor,
                    &event.event_kind,
                    &event.outcome,
                    &payload,
                    event.payload_schema_version,
                    event.profile_state_version,
                    event.duration_us,
                    &event.target_id,
                    &event.session_id,
                    &event.aggregate_kind,
                    &event.aggregate_id,
                    event.created_at,
                    event.op_index,
                    &event.ref_resolution,
                ])
                .map_err(failed(IMPORT_NDJSON_OP))?;
            summary.events += 1;
            for obs in &event.observations {
                obs_stmt
                    .execute(params![
                        &event.id,
                        &obs.entity_id,
                        &obs.referent_kind,
                        &obs.role,
                        obs.position,
                    ])
                    .map_err(failed(IMPORT_NDJSON_OP))?;
                summary.event_observations += 1;
            }
        }
    }

    // 7. Attachments.
    if !parsed.attachments.is_empty() {
        let mut stmt = conn
            .prepare(
                "INSERT INTO attachments \
                   (record_uuid, substrate, role, content_ref, media_type, size_bytes, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            )
            .map_err(failed(IMPORT_NDJSON_OP))?;
        for attachment in &parsed.attachments {
            stmt.execute(params![
                &attachment.record_uuid,
                &attachment.substrate,
                &attachment.role,
                &attachment.content_ref,
                &attachment.media_type,
                attachment.size_bytes,
                attachment.created_at,
            ])
            .map_err(|error| {
                map_sqlite_attachment_error(error, &attachment.record_uuid, &attachment.role)
            })?;
            summary.attachments += 1;
        }
    }

    // 8. Verify imported attachment counts (total and per substrate) before committing.
    if has_attachments {
        let mut expected_counts = AttachmentCounts::from_records(&parsed.attachments);
        expected_counts.total += synthesized_entity_attachments;
        expected_counts.entity += synthesized_entity_attachments;
        let actual_counts = conn
            .query_row(
                "SELECT COUNT(*), \
                        COALESCE(SUM(CASE WHEN substrate = 'entity' THEN 1 ELSE 0 END), 0), \
                        COALESCE(SUM(CASE WHEN substrate = 'note' THEN 1 ELSE 0 END), 0) \
                 FROM attachments",
                [],
                |row| {
                    let total: i64 = row.get(0)?;
                    let entity: i64 = row.get(1)?;
                    let note: i64 = row.get(2)?;
                    Ok(AttachmentCounts {
                        total: u64::try_from(total).unwrap_or(0),
                        entity: u64::try_from(entity).unwrap_or(0),
                        note: u64::try_from(note).unwrap_or(0),
                    })
                },
            )
            .map_err(failed(IMPORT_NDJSON_OP))?;
        verify_attachment_counts(expected_counts, actual_counts)?;
    }

    Ok(summary)
}

/// Export every entity, key, alias, edge, note, and event (with observations) of
/// `backend` as deterministic newline-delimited JSON inside one read transaction.
pub async fn export_ndjson(backend: &StorageBackend) -> StorageResult<String> {
    crate::stores::run_stateful_pooled_store_read(
        backend.pool_arc(),
        StorageCapability::Sql,
        EXPORT_NDJSON_OP,
        move |conn| {
            conn.execute_batch("BEGIN DEFERRED")
                .map_err(failed(EXPORT_NDJSON_OP))?;
            let result = export_in_tx(conn);
            let _ = conn.execute_batch("ROLLBACK");
            result
        },
    )
    .await
}

fn preserve_rolled_back_refusal(error: StorageError) -> StorageError {
    match error {
        StorageError::WriterTaskRequestFailed {
            request_state: khive_storage::WriterTaskRequestState::TransactionRolledBack,
            source,
        } if matches!(
            source.without_sqlite_write_stage(),
            StorageError::Conflict { .. }
                | StorageError::Unsupported { .. }
                | StorageError::InvalidInput { .. }
        ) =>
        {
            *source
        }
        other => other,
    }
}

/// Import a newline-delimited JSON stream produced by [`export_ndjson`] into an
/// empty SQLite store atomically. Refuses a read-only or non-empty store before
/// inserting any row.
pub async fn import_ndjson(
    backend: &StorageBackend,
    ndjson: &str,
) -> StorageResult<TransferSummary> {
    let parsed = parse_ndjson(ndjson)?;
    if backend.is_read_only() {
        return Err(StorageError::Unsupported {
            capability: StorageCapability::Sql,
            operation: IMPORT_NDJSON_OP.into(),
            message: "cannot import into a read-only store".to_owned(),
        });
    }

    let pool = backend.pool_arc();
    let cached_writer = pool.writer_task_handle().ok().flatten();
    if let Some(writer_task) =
        pool.writer_task_for_write(cached_writer.as_ref(), IMPORT_NDJSON_OP)?
    {
        return writer_task
            .send_bounded_at(move |conn| import_in_tx(conn, &parsed), IMPORT_NDJSON_OP)
            .await
            .map_err(preserve_rolled_back_refusal);
    }

    let unit_slot = if backend.is_file_backed() {
        None
    } else {
        Some(crate::sql_bridge::acquire_in_memory_write_unit(&pool, IMPORT_NDJSON_OP).await?)
    };
    tokio::task::spawn_blocking(move || {
        let _unit_slot = unit_slot;
        pool.execute_direct_transaction(StorageCapability::Sql, IMPORT_NDJSON_OP, move |conn| {
            import_in_tx(conn, &parsed)
        })
    })
    .await
    .map_err(|error| StorageError::driver(StorageCapability::Sql, IMPORT_NDJSON_OP, error))?
    .map_err(preserve_rolled_back_refusal)
}

/// Compute a per-namespace, per-table [`ParityReport`] over the six core tables
/// in `backend`.
pub async fn parity_report(backend: &StorageBackend) -> StorageResult<ParityReport> {
    let ndjson = export_ndjson(backend).await?;
    parity_report_from_ndjson(&ndjson)
}

impl StorageBackend {
    /// Export the six core tables of this SQLite store as deterministic NDJSON.
    pub async fn export_ndjson(&self) -> StorageResult<String> {
        export_ndjson(self).await
    }

    /// Import an NDJSON stream into this empty SQLite store atomically.
    pub async fn import_ndjson(&self, ndjson: &str) -> StorageResult<TransferSummary> {
        import_ndjson(self, ndjson).await
    }

    /// Compute a per-namespace, per-table parity report over the six core tables.
    pub async fn parity_report(&self) -> StorageResult<ParityReport> {
        parity_report(self).await
    }
}

#[async_trait]
impl TransferStore for StorageBackend {
    async fn export_ndjson(&self) -> StorageResult<String> {
        StorageBackend::export_ndjson(self).await
    }

    async fn import_ndjson(&self, ndjson: &str) -> StorageResult<TransferSummary> {
        StorageBackend::import_ndjson(self, ndjson).await
    }

    async fn parity_report(&self) -> StorageResult<ParityReport> {
        StorageBackend::parity_report(self).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};
    use khive_storage::{
        Attachment, AttachmentSubstrate, ContentRef, DeleteMode, Edge, EdgeRelation, Entity,
        EntityAliasOrigin, Event, EventOutcome, LinkId, Note, SubstrateKind,
    };
    use khive_types::{EventKind, RefResolution};
    use uuid::Uuid;

    fn fresh_sqlite_memory() -> StorageBackend {
        let backend = StorageBackend::memory().expect("memory sqlite");
        backend.prepare_core_schema().expect("prepare core schema");
        backend
    }

    async fn populate_rich_sqlite_fixture(backend: &StorageBackend) -> (Uuid, Uuid, Uuid) {
        let entities = backend
            .entities_for_namespace("ns_alpha")
            .expect("entities");
        let graph = backend.graph_for_namespace("ns_alpha").expect("graph");
        let notes = backend.notes_for_namespace("ns_alpha").expect("notes");
        let events = backend.events_for_namespace("ns_alpha").expect("events");

        // 1. Live entity in ns_alpha updated 3 times (version 4) with non-ASCII,
        // embedded newline, nested properties, and canonical 64-hex content_ref.
        let e_v4_id = Uuid::new_v4();
        let content_ref = ContentRef::from_hex("ab".repeat(32)).expect("valid content_ref");
        let e_v4 = Entity::minimal(e_v4_id, "ns_alpha", "concept", "Alpha — 日本語", 100, 110)
            .with_entity_type(Some("term"))
            .with_description("first line\nsecond line with café")
            .with_properties(serde_json::json!({
                "nested": {"x": 1, "label": "αβγ"},
                "flag": true
            }))
            .with_tags(vec!["tag-1".to_owned(), "tag-2".to_owned()]);
        entities
            .upsert_entity_with_attachments(
                e_v4.clone(),
                vec![Attachment {
                    record_uuid: e_v4_id,
                    substrate: AttachmentSubstrate::Entity,
                    role: "content".to_owned(),
                    content_ref,
                    media_type: None,
                    size_bytes: None,
                    created_at: 100,
                }],
            )
            .await
            .expect("insert v1");
        for (step, ts) in [(2, 120), (3, 130), (4, 140)] {
            let mut updated = e_v4.clone();
            updated.name = format!("Alpha v{step} — 日本語");
            updated.updated_at = ts;
            entities
                .upsert_entity(updated)
                .await
                .expect("update entity");
        }
        assert_eq!(
            entities
                .get_entity(e_v4_id)
                .await
                .expect("get")
                .expect("present")
                .version,
            4
        );

        // 2. Soft-deleted entity in ns_alpha with a released key.
        let e_dead_id = Uuid::new_v4();
        let e_dead = Entity::minimal(e_dead_id, "ns_alpha", "concept", "Gone", 200, 210);
        entities.upsert_entity(e_dead).await.expect("insert dead");

        // 3. Merged entity in ns_beta pointing into a target entity in ns_beta.
        let e_target_id = Uuid::new_v4();
        let e_target = Entity::minimal(e_target_id, "ns_beta", "concept", "Target", 300, 310);
        entities
            .upsert_entity(e_target)
            .await
            .expect("insert target");

        let e_merged_id = Uuid::new_v4();
        let merge_event_id = Uuid::new_v4();
        let mut e_merged = Entity::minimal(e_merged_id, "ns_beta", "concept", "Merged", 320, 330);
        e_merged.merged_into = Some(e_target_id);
        e_merged.merge_event_id = Some(merge_event_id);
        entities
            .upsert_entity(e_merged)
            .await
            .expect("insert merged");
        assert!(entities
            .delete_entity(e_merged_id, DeleteMode::Soft)
            .await
            .expect("soft delete merged"));

        // Keys and aliases across both namespaces.
        {
            let writer = backend.pool().writer().expect("writer");
            writer
                .conn()
                .execute_batch(&format!(
                    "INSERT INTO entity_keys (namespace, kind, key, entity_id, created_at) \
                     VALUES ('ns_alpha', 'concept', 'k-live', '{e_v4_id}', 101), \
                            ('ns_alpha', 'concept', 'k-dead', '{e_dead_id}', 201), \
                            ('ns_beta', 'concept', 'k-target', '{e_target_id}', 301); \
                     INSERT INTO entity_aliases (namespace, entity_id, alias, origin, created_at) \
                     VALUES ('ns_alpha', '{e_v4_id}', 'alpha', 'caller', 102), \
                            ('ns_alpha', '{e_v4_id}', 'Alpha — 日本語', 'rename', 121), \
                            ('ns_beta', '{e_target_id}', 'Merged', 'merge', 340);"
                ))
                .expect("seed keys and aliases");
        }
        assert!(entities
            .delete_entity(e_dead_id, DeleteMode::Soft)
            .await
            .expect("soft delete e_dead"));

        // Notes in both namespaces: nested JSON properties, external_id, non-ASCII + newline,
        // strict_due_key, version > 1, and a soft-deleted note.
        let n_alpha_id = Uuid::new_v4();
        let mut n_alpha = Note::new("ns_alpha", "message", "Hello café\nSecond line — テスト")
            .with_name("Note Alpha");
        n_alpha.id = n_alpha_id;
        n_alpha.created_at = 500;
        n_alpha.updated_at = 510;
        n_alpha.salience = Some(0.875);
        n_alpha.decay_factor = Some(0.25);
        n_alpha.expires_at = Some(9999);
        n_alpha.key = Some("nk-alpha".to_owned());
        n_alpha.properties = Some(serde_json::json!({
            "external_id": "ext-alpha-001",
            "channel_kind": "email",
            "channel_slug": "inbox",
            "next_attempt_at": "2026-12-11T12:30:00Z",
            "meta": {"author": "José", "tags": ["a", "b"], "depth": 2}
        }));
        notes.upsert_note(n_alpha).await.expect("upsert n_alpha");
        assert!(notes
            .set_note_property(n_alpha_id, "reviewed", serde_json::json!(true), 520)
            .await
            .expect("patch n_alpha"));

        let n_beta_id = Uuid::new_v4();
        let mut n_beta = Note::new("ns_beta", "observation", "Beta deleted note");
        n_beta.id = n_beta_id;
        n_beta.created_at = 600;
        n_beta.updated_at = 600;
        notes.upsert_note(n_beta).await.expect("upsert n_beta");
        assert!(notes
            .delete_note(n_beta_id, DeleteMode::Soft)
            .await
            .expect("soft delete n_beta"));

        // Edges in both namespaces with weights, metadata, target_backend, and tombstone.
        let t1 = Utc.timestamp_micros(700).unwrap();
        let t2 = Utc.timestamp_micros(750).unwrap();
        let edge_alpha_id = LinkId::from(Uuid::new_v4());
        let edge_alpha = Edge {
            id: edge_alpha_id,
            namespace: "ns_alpha".to_owned(),
            source_id: e_v4_id,
            target_id: n_alpha_id,
            relation: EdgeRelation::Supports,
            weight: 0.625,
            created_at: t1,
            updated_at: t2,
            deleted_at: None,
            metadata: Some(serde_json::json!({
                "reason": "linked\nwith detail",
                "nested": {"confidence": 0.9}
            })),
            target_backend: Some("primary".to_owned()),
        };
        let edge_beta_id = LinkId::from(Uuid::new_v4());
        let edge_beta = Edge {
            id: edge_beta_id,
            namespace: "ns_beta".to_owned(),
            source_id: e_merged_id,
            target_id: e_target_id,
            relation: EdgeRelation::DerivedFrom,
            weight: 0.5,
            created_at: t1,
            updated_at: t1,
            deleted_at: None,
            metadata: None,
            target_backend: None,
        };
        graph
            .upsert_edges(vec![edge_alpha, edge_beta])
            .await
            .expect("upsert edges");
        assert!(graph
            .delete_edge(edge_beta_id, DeleteMode::Soft)
            .await
            .expect("soft delete edge_beta"));

        // Events in both namespaces with observations, op_index, and ref_resolution.
        let mut ev1 = Event::new(
            "ns_alpha",
            "create",
            EventKind::EntityCreated,
            SubstrateKind::Entity,
            "tester",
        )
        .with_outcome(EventOutcome::Success)
        .with_target(e_v4_id)
        .with_payload(serde_json::json!({"name": "Alpha — 日本語\nv1"}));
        ev1.created_at = 800;
        ev1.op_index = Some(0);
        ev1.ref_resolution = Some(RefResolution::Literal);

        let mut ev2 = Event::new(
            "ns_beta",
            "link",
            EventKind::LinkCreated,
            SubstrateKind::Entity,
            "tester",
        )
        .with_outcome(EventOutcome::Success)
        .with_target(Uuid::from(edge_beta_id))
        .with_profile_state_version(3)
        .with_session_id(Uuid::new_v4())
        .with_aggregate("kg", e_target_id)
        .with_payload(serde_json::json!({
            "source_id": e_merged_id.to_string(),
            "target_id": e_target_id.to_string(),
            "source_kind": "entity",
            "target_kind": "entity"
        }));
        ev2.created_at = 810;

        events
            .append_events(vec![ev1, ev2])
            .await
            .expect("append events");

        (e_v4_id, e_merged_id, n_alpha_id)
    }

    fn dump_all_sqlite_rows(backend: &StorageBackend) -> Vec<Vec<String>> {
        let reader = backend.pool().reader().expect("reader");
        let conn = reader.conn();
        let queries = [
            "SELECT id, namespace, kind, entity_type, name, description, properties, tags, \
                    created_at, updated_at, version, deleted_at, merged_into, merge_event_id, \
                    (SELECT a.content_ref FROM attachments a \
                     WHERE a.record_uuid = entities.id AND a.substrate = 'entity' AND a.role = 'content') \
             FROM entities ORDER BY id ASC",
            "SELECT namespace, kind, key, entity_id, created_at, released_at \
             FROM entity_keys ORDER BY namespace ASC, entity_id ASC, kind ASC, key ASC",
            "SELECT namespace, entity_id, alias, origin, created_at \
             FROM entity_aliases ORDER BY namespace ASC, entity_id ASC, alias ASC",
            "SELECT namespace, id, source_id, target_id, relation, weight, \
                    created_at, updated_at, deleted_at, metadata, target_backend \
             FROM graph_edges ORDER BY namespace ASC, id ASC",
            "SELECT id, namespace, kind, status, name, content, salience, decay_factor, \
                    expires_at, properties, created_at, updated_at, deleted_at, key, \
                    version, hex(strict_due_key), due_source \
             FROM notes ORDER BY id ASC",
            "SELECT id, namespace, verb, substrate, actor, kind, outcome, payload, \
                    payload_schema_version, profile_state_version, duration_us, target_id, \
                    session_id, aggregate_kind, aggregate_id, created_at, op_index, ref_resolution \
             FROM events ORDER BY created_at ASC, id ASC",
            "SELECT event_id, entity_id, referent_kind, role, position \
             FROM event_observations ORDER BY event_id ASC, role ASC, position ASC",
            "SELECT record_uuid, substrate, role, content_ref, media_type, size_bytes, created_at \
             FROM attachments ORDER BY record_uuid ASC, role ASC",
        ];
        queries
            .into_iter()
            .map(|sql| {
                let mut stmt = conn.prepare(sql).expect("prepare dump");
                let col_count = stmt.column_count();
                let mut rows = stmt.query([]).expect("query dump");
                let mut table_rows = Vec::new();
                while let Some(row) = rows.next().expect("next row") {
                    let mut cells = Vec::with_capacity(col_count);
                    for col in 0..col_count {
                        let val = row.get_ref(col).expect("cell");
                        cells.push(format!("{val:?}"));
                    }
                    table_rows.push(cells.join("|"));
                }
                table_rows
            })
            .collect()
    }

    #[tokio::test]
    async fn sqlite_transfer_round_trip_preserves_every_row_and_parity_report() {
        let src = fresh_sqlite_memory();
        let dst = fresh_sqlite_memory();
        let empty = fresh_sqlite_memory();

        // Empty store exports empty string and imports cleanly.
        let empty_ndjson = export_ndjson(&empty).await.expect("export empty");
        assert!(empty_ndjson.is_empty());
        assert_eq!(
            import_ndjson(&empty, &empty_ndjson)
                .await
                .expect("import empty"),
            TransferSummary::default()
        );
        assert!(khive_storage::parity_report(&empty)
            .await
            .expect("empty parity")
            .namespaces
            .is_empty());

        let (e_v4_id, e_merged_id, n_alpha_id) = populate_rich_sqlite_fixture(&src).await;

        let ndjson_src = export_ndjson(&src).await.expect("export src");
        let report_src = khive_storage::parity_report(&src)
            .await
            .expect("parity src");

        let summary = import_ndjson(&dst, &ndjson_src).await.expect("import dst");
        assert_eq!(
            summary,
            TransferSummary {
                entities: 4,
                keys: 3,
                aliases: 3,
                edges: 2,
                notes: 2,
                events: 2,
                event_observations: 4,
                attachments: 1,
            }
        );

        let ndjson_dst = export_ndjson(&dst).await.expect("export dst");
        assert_eq!(
            ndjson_src, ndjson_dst,
            "SQLite round-trip NDJSON must be byte-identical"
        );
        assert_eq!(
            dump_all_sqlite_rows(&src),
            dump_all_sqlite_rows(&dst),
            "SQLite stores must match row for row across all core tables"
        );

        let report_dst = khive_storage::parity_report(&dst)
            .await
            .expect("parity dst");
        assert_eq!(report_src, report_dst);
        assert!(report_src.differences(&report_dst).is_empty());

        // Verify imported entities read cleanly via EntityStore and version guard stays enforced.
        let dst_entities = dst.entities_for_namespace("ns_alpha").expect("entities");
        let restored_v4 = dst_entities
            .get_entity(e_v4_id)
            .await
            .expect("get v4")
            .expect("restored v4");
        assert_eq!(restored_v4.version, 4);
        assert_eq!(
            restored_v4.content_ref.as_deref(),
            Some("ab".repeat(32).as_str())
        );
        assert_eq!(restored_v4.aliases.len(), 2);
        assert!(restored_v4
            .aliases
            .iter()
            .any(|a| a.origin == EntityAliasOrigin::Rename));

        let restored_merged = dst_entities
            .get_entity_including_deleted(e_merged_id)
            .await
            .expect("get merged")
            .expect("restored merged");
        assert!(restored_merged.merged_into.is_some());
        assert!(restored_merged.merge_event_id.is_some());
        assert!(restored_merged.deleted_at.is_some());

        // entities_version_insert_guard must still reject an ordinary insert at version 2.
        {
            let writer = dst.pool().writer().expect("writer");
            let probe_id = Uuid::new_v4();
            let err = writer.conn().execute(
                "INSERT INTO entities (id, namespace, kind, name, created_at, updated_at, version) \
                 VALUES (?1, 'ns_alpha', 'concept', 'Bad', 1, 1, 2)",
                [probe_id.to_string()],
            );
            assert!(
                err.is_err(),
                "entities_version_insert_guard must remain active after import"
            );
        }

        // Refuses import into non-empty store with named Conflict.
        match import_ndjson(&dst, &ndjson_src).await {
            Err(StorageError::Conflict { operation, .. }) => {
                assert_eq!(operation, "import_ndjson")
            }
            other => panic!("expected Conflict refusal on non-empty store, got {other:?}"),
        }

        // Mutate one field in one note in ns_alpha and verify parity report differs
        // in exactly (ns_alpha, Notes).
        let dst_notes = dst.notes_for_namespace("ns_alpha").expect("notes");
        assert!(dst_notes
            .set_note_property(n_alpha_id, "mutated", serde_json::json!(1), 900)
            .await
            .expect("mutate one note"));
        let report_mutated = khive_storage::parity_report(&dst)
            .await
            .expect("parity mutated");
        assert_eq!(
            report_src.differences(&report_mutated),
            vec![("ns_alpha".to_owned(), TransferTable::Notes)]
        );
    }

    /// The import is a restore path into an empty store only: one row in
    /// entities, in notes or in graph_edges is enough to refuse it, and the
    /// refusal comes before any row of the stream lands.
    #[tokio::test]
    async fn sqlite_import_refuses_a_store_holding_one_entity_note_or_edge_before_inserting() {
        let stream_entity = Uuid::new_v4();
        let stream = single_entity_ndjson(stream_entity, 1);
        // Table order of `dump_all_sqlite_rows`.
        for (held, index) in [("entities", 0), ("graph_edges", 3), ("notes", 4)] {
            let store = fresh_sqlite_memory();
            match held {
                "entities" => {
                    store
                        .entities_for_namespace("ns")
                        .expect("entities")
                        .upsert_entity(Entity::minimal(
                            Uuid::new_v4(),
                            "ns",
                            "concept",
                            "Held",
                            1,
                            1,
                        ))
                        .await
                        .expect("one entity");
                }
                "notes" => {
                    store
                        .notes_for_namespace("ns")
                        .expect("notes")
                        .upsert_note(Note::new("ns", "observation", "held"))
                        .await
                        .expect("one note");
                }
                _ => {
                    let at = Utc.timestamp_micros(1).unwrap();
                    store
                        .graph_for_namespace("ns")
                        .expect("graph")
                        .upsert_edges(vec![Edge {
                            id: LinkId::from(Uuid::new_v4()),
                            namespace: "ns".to_owned(),
                            source_id: Uuid::new_v4(),
                            target_id: Uuid::new_v4(),
                            relation: EdgeRelation::Supports,
                            weight: 1.0,
                            created_at: at,
                            updated_at: at,
                            deleted_at: None,
                            metadata: None,
                            target_backend: None,
                        }])
                        .await
                        .expect("one edge");
                }
            }
            let before = dump_all_sqlite_rows(&store);
            let held_rows = before.iter().map(Vec::len).collect::<Vec<_>>();
            let mut expected = vec![0; held_rows.len()];
            expected[index] = 1;
            assert_eq!(
                held_rows, expected,
                "{held}: the store must hold that one row alone"
            );

            match import_ndjson(&store, &stream).await {
                Err(StorageError::Conflict {
                    operation, message, ..
                }) => {
                    assert_eq!(operation, IMPORT_NDJSON_OP);
                    assert_eq!(message, "cannot import into a non-empty store");
                }
                other => panic!("{held}: expected the non-empty refusal, got {other:?}"),
            }
            assert_eq!(
                dump_all_sqlite_rows(&store),
                before,
                "{held}: a refused import must leave the store as it was"
            );
        }
    }

    #[tokio::test]
    async fn sqlite_transfer_preserves_high_versions_and_rolls_back_atomically() {
        // 1. High entity version (5000) imports directly and subsequent upserts advance to 5001.
        let high = fresh_sqlite_memory();
        let high_id = Uuid::new_v4();
        let high_ndjson = format!(
            "{}\n",
            serde_json::json!({
                "kind": "entity",
                "id": high_id.to_string(),
                "namespace": "ns",
                "entity_kind": "concept",
                "entity_type": "term",
                "name": "HighVersion",
                "description": "imported directly",
                "properties": {"v": 5000},
                "tags": ["imported"],
                "created_at": 100,
                "updated_at": 5000,
                "version": 5000,
                "deleted_at": null,
                "merged_into": null,
                "merge_event_id": null,
                "content_ref": null
            })
        );
        let summary = import_ndjson(&high, &high_ndjson)
            .await
            .expect("import version 5000");
        assert_eq!(summary.entities, 1);

        let entities = high.entities_for_namespace("ns").expect("entities");
        let loaded = entities
            .get_entity(high_id)
            .await
            .expect("get")
            .expect("imported");
        assert_eq!(loaded.version, 5000);
        let mut updated = Entity::minimal(high_id, "ns", "concept", "HighVersion+1", 100, 5001);
        updated.version = 5000;
        entities.upsert_entity(updated).await.expect("upsert 5001");
        assert_eq!(
            entities
                .get_entity(high_id)
                .await
                .expect("get")
                .expect("updated")
                .version,
            5001
        );

        // 2. Atomic rollback: an invalid alias origin after a valid entity must leave
        // zero rows and preserve entities_version_insert_guard.
        let rb = fresh_sqlite_memory();
        let bad_stream = format!(
            "{}\n{}\n",
            serde_json::json!({
                "kind": "entity",
                "id": Uuid::new_v4().to_string(),
                "namespace": "ns",
                "entity_kind": "concept",
                "entity_type": null,
                "name": "ShouldRollback",
                "description": null,
                "properties": null,
                "tags": [],
                "created_at": 1,
                "updated_at": 5,
                "version": 5000,
                "deleted_at": null,
                "merged_into": null,
                "merge_event_id": null,
                "content_ref": null
            }),
            serde_json::json!({
                "kind": "alias",
                "namespace": "ns",
                "entity_id": Uuid::new_v4().to_string(),
                "alias": "BadOrigin",
                "origin": "invalid_origin",
                "created_at": 1
            })
        );
        assert!(import_ndjson(&rb, &bad_stream).await.is_err());
        assert!(
            export_ndjson(&rb)
                .await
                .expect("export after rollback")
                .is_empty(),
            "failed import must roll back all inserted rows"
        );
        let writer = rb.pool().writer().expect("writer");
        assert!(
            writer
                .conn()
                .execute(
                    "INSERT INTO entities (id, namespace, kind, name, created_at, updated_at, version) \
                     VALUES (?1, 'ns', 'concept', 'Probe', 1, 1, 2)",
                    [Uuid::new_v4().to_string()],
                )
                .is_err(),
            "entities_version_insert_guard must survive a rolled-back import"
        );
    }

    fn single_entity_ndjson(id: Uuid, version: i64) -> String {
        format!(
            "{}\n",
            serde_json::json!({
                "kind": "entity",
                "id": id.to_string(),
                "namespace": "ns",
                "entity_kind": "concept",
                "entity_type": null,
                "name": "Entity",
                "description": null,
                "properties": null,
                "tags": [],
                "created_at": 10,
                "updated_at": 20,
                "version": version,
                "deleted_at": null,
                "merged_into": null,
                "merge_event_id": null,
                "content_ref": null
            })
        )
    }

    fn read_version_guard_catalog_sql(backend: &StorageBackend) -> Option<String> {
        let reader = backend.pool().reader().expect("reader");
        let mut stmt = reader
            .conn()
            .prepare(
                "SELECT sql FROM sqlite_master \
                 WHERE type = 'trigger' AND name = 'entities_version_insert_guard'",
            )
            .expect("prepare trigger catalog read");
        let mut rows = stmt.query([]).expect("query trigger catalog");
        rows.next()
            .expect("next trigger row")
            .map(|row| row.get::<_, String>(0).expect("trigger sql text"))
    }

    #[tokio::test]
    async fn sqlite_transfer_refuses_altered_version_guard_trigger() {
        let stream = single_entity_ndjson(Uuid::new_v4(), 4);

        // 1. Trigger SQL altered in sqlite_master via PRAGMA writable_schema with an extra statement.
        let tampered = fresh_sqlite_memory();
        {
            let writer = tampered.pool().writer().expect("writer");
            writer
                .conn()
                .execute_batch(
                    "PRAGMA writable_schema = ON; \
                     UPDATE sqlite_master \
                     SET sql = sql || '; CREATE TABLE injected_marker (x INTEGER)' \
                     WHERE type = 'trigger' AND name = 'entities_version_insert_guard'; \
                     PRAGMA writable_schema = OFF;",
                )
                .expect("tamper sqlite_master");
        }
        let tampered_sql_before =
            read_version_guard_catalog_sql(&tampered).expect("tampered trigger sql present");

        match import_ndjson(&tampered, &stream).await {
            Err(StorageError::Unsupported {
                operation, message, ..
            }) => {
                assert_eq!(operation, IMPORT_NDJSON_OP);
                assert!(
                    message.contains("entities_version_insert_guard"),
                    "unexpected error message: {message}"
                );
            }
            other => panic!("expected Unsupported refusal for tampered trigger, got {other:?}"),
        }

        assert!(
            export_ndjson(&tampered)
                .await
                .expect("export tampered")
                .is_empty(),
            "refused import must not import any row"
        );
        {
            let reader = tampered.pool().reader().expect("reader");
            assert!(
                !sqlite_table_exists(reader.conn(), "injected_marker").expect("check marker table"),
                "catalog SQL must never be executed"
            );
        }
        assert_eq!(
            read_version_guard_catalog_sql(&tampered).as_deref(),
            Some(tampered_sql_before.as_str()),
            "refused import must leave the store schema untouched"
        );

        // 2. Trigger dropped and re-created with a different body.
        let weakened = fresh_sqlite_memory();
        {
            let writer = weakened.pool().writer().expect("writer");
            writer
                .conn()
                .execute_batch(
                    "DROP TRIGGER entities_version_insert_guard; \
                     CREATE TRIGGER entities_version_insert_guard \
                     BEFORE INSERT ON entities \
                     WHEN NEW.version < 0 \
                     BEGIN \
                         SELECT RAISE(ABORT, 'weakened guard'); \
                     END;",
                )
                .expect("replace trigger body");
        }
        let weakened_sql_before =
            read_version_guard_catalog_sql(&weakened).expect("weakened trigger sql present");

        match import_ndjson(&weakened, &stream).await {
            Err(StorageError::Unsupported {
                operation, message, ..
            }) => {
                assert_eq!(operation, IMPORT_NDJSON_OP);
                assert!(
                    message.contains("entities_version_insert_guard"),
                    "unexpected error message: {message}"
                );
            }
            other => panic!("expected Unsupported refusal for weakened trigger, got {other:?}"),
        }

        assert!(
            export_ndjson(&weakened)
                .await
                .expect("export weakened")
                .is_empty(),
            "refused import must not import any row"
        );
        assert_eq!(
            read_version_guard_catalog_sql(&weakened).as_deref(),
            Some(weakened_sql_before.as_str()),
            "refused import must leave the altered trigger untouched"
        );
    }

    #[tokio::test]
    async fn sqlite_transfer_restores_trusted_version_guard_catalog_text() {
        let trusted_ddl = crate::migrations::entities_version_insert_guard_ddl();
        let expected_catalog_sql = trusted_ddl
            .replacen("IF NOT EXISTS ", "", 1)
            .trim_end_matches(';')
            .to_owned();

        // Standard store: catalog text after import equals the trusted definition.
        let dst = fresh_sqlite_memory();
        let summary = import_ndjson(&dst, &single_entity_ndjson(Uuid::new_v4(), 7))
            .await
            .expect("normal import");
        assert_eq!(summary.entities, 1);

        let catalog_after =
            read_version_guard_catalog_sql(&dst).expect("trigger must exist after import");
        assert_eq!(catalog_after, expected_catalog_sql);
        assert_eq!(
            normalize_trigger_sql(&catalog_after),
            normalize_trigger_sql(trusted_ddl)
        );

        // Whitespace-equivalent trigger without IF NOT EXISTS is accepted and restored
        // from the crate's trusted definition.
        let reformatted = fresh_sqlite_memory();
        {
            let writer = reformatted.pool().writer().expect("writer");
            writer
                .conn()
                .execute_batch(
                    "DROP TRIGGER entities_version_insert_guard; \
                     CREATE TRIGGER   entities_version_insert_guard   BEFORE INSERT ON entities \
                     WHEN   typeof(NEW.version) != 'integer'   OR   NEW.version != 1 \
                     BEGIN   SELECT RAISE(ABORT, 'entity insert version must be 1');   END;",
                )
                .expect("install whitespace-reformatted trigger");
        }
        let summary = import_ndjson(&reformatted, &single_entity_ndjson(Uuid::new_v4(), 3))
            .await
            .expect("import with normalized-equal trigger");
        assert_eq!(summary.entities, 1);
        assert_eq!(
            read_version_guard_catalog_sql(&reformatted).as_deref(),
            Some(expected_catalog_sql.as_str())
        );
    }

    #[tokio::test]
    async fn sqlite_transfer_absent_version_guard_and_entity_error_rollback() {
        // Absent trigger: keep existing behaviour (import succeeds, trigger stays absent).
        let absent = fresh_sqlite_memory();
        {
            let writer = absent.pool().writer().expect("writer");
            writer
                .conn()
                .execute("DROP TRIGGER entities_version_insert_guard", [])
                .expect("drop trigger");
        }
        let entity_id = Uuid::new_v4();
        let summary = import_ndjson(&absent, &single_entity_ndjson(entity_id, 5))
            .await
            .expect("import without trigger");
        assert_eq!(summary.entities, 1);
        assert_eq!(read_version_guard_catalog_sql(&absent), None);

        // Entity-insert row error (duplicate primary key) after dropping the trigger
        // rolls back DDL and DML atomically, restoring the trigger.
        let dup_store = fresh_sqlite_memory();
        let dup_id = Uuid::new_v4();
        let dup_stream = format!(
            "{}{}",
            single_entity_ndjson(dup_id, 2),
            single_entity_ndjson(dup_id, 3)
        );
        assert!(import_ndjson(&dup_store, &dup_stream).await.is_err());
        assert!(export_ndjson(&dup_store)
            .await
            .expect("export after entity error")
            .is_empty());
        let trusted_ddl = crate::migrations::entities_version_insert_guard_ddl();
        let catalog_after_rb =
            read_version_guard_catalog_sql(&dup_store).expect("trigger restored on rollback");
        assert_eq!(
            normalize_trigger_sql(&catalog_after_rb),
            normalize_trigger_sql(trusted_ddl)
        );
        let writer = dup_store.pool().writer().expect("writer");
        assert!(
            writer
                .conn()
                .execute(
                    "INSERT INTO entities (id, namespace, kind, name, created_at, updated_at, version) \
                     VALUES (?1, 'ns', 'concept', 'Probe', 1, 1, 2)",
                    [Uuid::new_v4().to_string()],
                )
                .is_err(),
            "entities_version_insert_guard must remain active after entity-insert rollback"
        );
    }

    #[tokio::test]
    async fn sqlite_transfer_preserves_all_attachment_columns_roles_substrates_and_old_streams() {
        let src = fresh_sqlite_memory();
        let dst = fresh_sqlite_memory();

        let entities = src.entities_for_namespace("ns").expect("entities");
        let notes = src.notes_for_namespace("ns").expect("notes");
        let attachments = src.attachments().expect("attachments");

        let entity_id = Uuid::new_v4();
        let note_id = Uuid::new_v4();
        let ref_content = ContentRef::from_hex("11".repeat(32)).expect("ref content");
        let ref_thumb = ContentRef::from_hex("22".repeat(32)).expect("ref thumb");
        let ref_note_raw = ContentRef::from_hex("33".repeat(32)).expect("ref note raw");
        let ref_note_nulls = ContentRef::from_hex("44".repeat(32)).expect("ref note nulls");

        let entity = Entity::minimal(entity_id, "ns", "concept", "Doc", 100, 120);
        entities
            .upsert_entity_with_attachments(
                entity,
                vec![
                    Attachment {
                        record_uuid: entity_id,
                        substrate: AttachmentSubstrate::Entity,
                        role: "content".to_owned(),
                        content_ref: ref_content.clone(),
                        media_type: Some("text/markdown; charset=utf-8".to_owned()),
                        size_bytes: Some(2048),
                        created_at: 777, // Distinct from entity.created_at (100)
                    },
                    Attachment {
                        record_uuid: entity_id,
                        substrate: AttachmentSubstrate::Entity,
                        role: "thumbnail".to_owned(),
                        content_ref: ref_thumb.clone(),
                        media_type: Some("image/png".to_owned()),
                        size_bytes: Some(512),
                        created_at: 888,
                    },
                ],
            )
            .await
            .expect("insert entity with attachments");

        let mut note = Note::new("ns", "observation", "note with attachments");
        note.id = note_id;
        note.created_at = 200;
        note.updated_at = 210;
        notes.upsert_note(note).await.expect("insert note");
        attachments
            .upsert_attachment(Attachment {
                record_uuid: note_id,
                substrate: AttachmentSubstrate::Note,
                role: "raw".to_owned(),
                content_ref: ref_note_raw.clone(),
                media_type: Some("application/json".to_owned()),
                size_bytes: Some(99),
                created_at: 999,
            })
            .await
            .expect("insert note raw attachment");
        attachments
            .upsert_attachment(Attachment {
                record_uuid: note_id,
                substrate: AttachmentSubstrate::Note,
                role: "checksum".to_owned(),
                content_ref: ref_note_nulls.clone(),
                media_type: None,
                size_bytes: None,
                created_at: 1111,
            })
            .await
            .expect("insert note null-metadata attachment");

        let ndjson_src = export_ndjson(&src).await.expect("export src");
        let report_src = khive_storage::parity_report(&src)
            .await
            .expect("parity src");
        assert_eq!(report_src.attachments.total, 4);
        assert_eq!(report_src.attachments.entity, 2);
        assert_eq!(report_src.attachments.note, 2);

        let summary = import_ndjson(&dst, &ndjson_src).await.expect("import dst");
        assert_eq!(summary.entities, 1);
        assert_eq!(summary.notes, 1);
        assert_eq!(summary.attachments, 4);

        let ndjson_dst = export_ndjson(&dst).await.expect("export dst");
        assert_eq!(ndjson_src, ndjson_dst);
        assert_eq!(dump_all_sqlite_rows(&src), dump_all_sqlite_rows(&dst));

        let report_dst = khive_storage::parity_report(&dst)
            .await
            .expect("parity dst");
        assert_eq!(report_src, report_dst);
        assert!(report_src.differences(&report_dst).is_empty());

        // Verify all 7 columns explicitly via AttachmentStore.
        let dst_attachments = dst.attachments().expect("dst attachments");
        let entity_rows = dst_attachments
            .list_attachments(entity_id)
            .await
            .expect("list entity attachments");
        assert_eq!(entity_rows.len(), 2);
        assert_eq!(entity_rows[0].role, "content");
        assert_eq!(
            entity_rows[0].media_type.as_deref(),
            Some("text/markdown; charset=utf-8")
        );
        assert_eq!(entity_rows[0].size_bytes, Some(2048));
        assert_eq!(entity_rows[0].created_at, 777);
        assert_eq!(entity_rows[1].role, "thumbnail");
        assert_eq!(entity_rows[1].media_type.as_deref(), Some("image/png"));
        assert_eq!(entity_rows[1].size_bytes, Some(512));
        assert_eq!(entity_rows[1].created_at, 888);

        let note_rows = dst_attachments
            .list_attachments(note_id)
            .await
            .expect("list note attachments");
        assert_eq!(note_rows.len(), 2);
        assert_eq!(note_rows[0].role, "checksum");
        assert_eq!(note_rows[0].substrate, AttachmentSubstrate::Note);
        assert_eq!(note_rows[0].media_type, None);
        assert_eq!(note_rows[0].size_bytes, None);
        assert_eq!(note_rows[0].created_at, 1111);
        assert_eq!(note_rows[1].role, "raw");
        assert_eq!(note_rows[1].media_type.as_deref(), Some("application/json"));
        assert_eq!(note_rows[1].size_bytes, Some(99));
        assert_eq!(note_rows[1].created_at, 999);

        // Altering media_type alone makes parity report differ on TransferTable::Attachments.
        {
            let writer = dst.pool().writer().expect("writer");
            writer
                .conn()
                .execute(
                    "UPDATE attachments SET media_type = 'text/plain' \
                     WHERE record_uuid = ?1 AND role = 'content'",
                    [entity_id.to_string()],
                )
                .expect("alter media_type");
        }
        let report_mutated = khive_storage::parity_report(&dst)
            .await
            .expect("parity mutated");
        assert_ne!(report_src, report_mutated);
        assert_eq!(
            report_src.differences(&report_mutated),
            vec![(String::new(), TransferTable::Attachments)]
        );

        // Old-format stream without attachment lines still imports and synthesizes legacy content row.
        let legacy_target = fresh_sqlite_memory();
        let legacy_id = Uuid::new_v4();
        let legacy_hex = "55".repeat(32);
        let legacy_stream = format!(
            "{}\n",
            serde_json::json!({
                "kind": "entity",
                "id": legacy_id.to_string(),
                "namespace": "ns",
                "entity_kind": "concept",
                "entity_type": null,
                "name": "Legacy",
                "description": null,
                "properties": null,
                "tags": [],
                "created_at": 420,
                "updated_at": 420,
                "version": 1,
                "deleted_at": null,
                "merged_into": null,
                "merge_event_id": null,
                "content_ref": legacy_hex
            })
        );
        let legacy_summary = import_ndjson(&legacy_target, &legacy_stream)
            .await
            .expect("import legacy stream");
        assert_eq!(legacy_summary.entities, 1);
        assert_eq!(legacy_summary.attachments, 0);
        let legacy_rows = legacy_target
            .attachments()
            .expect("legacy attachments")
            .list_attachments(legacy_id)
            .await
            .expect("list legacy attachments");
        assert_eq!(legacy_rows.len(), 1);
        assert_eq!(legacy_rows[0].substrate, AttachmentSubstrate::Entity);
        assert_eq!(legacy_rows[0].role, "content");
        assert_eq!(legacy_rows[0].content_ref.to_string(), legacy_hex);
        assert_eq!(legacy_rows[0].media_type, None);
        assert_eq!(legacy_rows[0].size_bytes, None);
        assert_eq!(legacy_rows[0].created_at, 420);

        // Stream with an invalid attachment row after a valid entity refuses by name and leaves target empty.
        let bad_target = fresh_sqlite_memory();
        let bad_entity_id = Uuid::new_v4();
        let bad_stream = format!(
            "{}\n{}\n",
            serde_json::json!({
                "kind": "entity",
                "id": bad_entity_id.to_string(),
                "namespace": "ns",
                "entity_kind": "concept",
                "entity_type": null,
                "name": "ShouldNotLand",
                "description": null,
                "properties": null,
                "tags": [],
                "created_at": 10,
                "updated_at": 10,
                "version": 1,
                "deleted_at": null,
                "merged_into": null,
                "merge_event_id": null,
                "content_ref": null
            }),
            serde_json::json!({
                "kind": "attachment",
                "record_uuid": bad_entity_id.to_string(),
                "substrate": "entity",
                "role": "bad\nrole",
                "content_ref": "66".repeat(32),
                "media_type": null,
                "size_bytes": 10,
                "created_at": 10
            })
        );
        match import_ndjson(&bad_target, &bad_stream).await {
            Err(StorageError::InvalidInput {
                operation, message, ..
            }) => {
                assert_eq!(operation, IMPORT_NDJSON_OP);
                assert!(message.contains(&bad_entity_id.to_string()), "{message}");
                assert!(message.contains("attachments_role_check"), "{message}");
            }
            other => panic!("expected named InvalidInput refusal, got {other:?}"),
        }
        assert!(export_ndjson(&bad_target)
            .await
            .expect("export bad target")
            .is_empty());

        // A store containing only an attachment row is non-empty and refuses import.
        let non_empty = fresh_sqlite_memory();
        non_empty
            .attachments()
            .expect("non_empty attachments")
            .upsert_attachment(Attachment {
                record_uuid: Uuid::new_v4(),
                substrate: AttachmentSubstrate::Note,
                role: "solo".to_owned(),
                content_ref: ref_note_nulls,
                media_type: None,
                size_bytes: None,
                created_at: 1,
            })
            .await
            .expect("seed solo attachment");
        match import_ndjson(&non_empty, &legacy_stream).await {
            Err(StorageError::Conflict { operation, .. }) => {
                assert_eq!(operation, IMPORT_NDJSON_OP);
            }
            other => panic!("expected Conflict on attachment-only store, got {other:?}"),
        }
    }
}
