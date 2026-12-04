//! One read-only SQLite view of an offline KG sync target.

use std::path::Path;

use chrono::{DateTime, Utc};
use khive_storage::{decode_f32_native, ContentRef, VectorRecord};
use khive_types::SubstrateKind;
use rusqlite::{params, params_from_iter, Connection, OptionalExtension};
use uuid::Uuid;

use super::provenance::{matches_embedding_digest, provenance_sidecar_exists};
use crate::SqliteError;

pub struct EntityVectorSnapshot {
    conn: Connection,
}

impl EntityVectorSnapshot {
    /// Open under the offline sync lock after the caller checks target sidecars.
    pub fn open(path: &Path) -> Result<Self, SqliteError> {
        crate::extension::ensure_extensions_loaded();
        let conn = crate::pool::open_read_only_snapshot_connection(path)?;
        conn.execute_batch("BEGIN; SELECT 1 FROM sqlite_schema LIMIT 1")?;
        Ok(Self { conn })
    }

    pub fn has_model(
        &self,
        model_key: &str,
        model: &str,
        model_id: &str,
        key_version: &str,
        dimensions: usize,
    ) -> Result<bool, SqliteError> {
        let table = vector_table(model_key)?;
        if !self.has_table(&table)?
            || !provenance_sidecar_exists(&self.conn)?
            || !self.has_table("_embedding_models")?
        {
            return Ok(false);
        }
        Ok(self
            .conn
            .query_row(
                "SELECT 1 FROM _embedding_models
                 WHERE engine_name = ?1 AND model_id = ?2 AND key_version = ?3
                   AND COALESCE(output_dim, dim) = ?4 AND status = 'active'",
                params![model, model_id, key_version, dimensions as i64],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// Return a record only when both the current input and the live stored BLOB
    /// agree with the original evidence on the exact entity binding.
    pub fn verified_record(
        &self,
        model_key: &str,
        model: &str,
        dimensions: usize,
        namespace: &str,
        id: Uuid,
        fingerprint: ContentRef,
    ) -> Result<Option<VectorRecord>, SqliteError> {
        let table = vector_table(model_key)?;
        let stored = self
            .conn
            .prepare_cached(&format!(
                "SELECT v.embedding, p.embedding_digest, p.updated_at
                 FROM {table} v
                 JOIN vector_provenance p ON p.model_key = ?1 AND p.subject_id = v.subject_id
                                         AND p.namespace = v.namespace
                 WHERE v.subject_id = ?2 AND v.namespace = ?3 AND v.embedding_model = ?4
                   AND v.kind = 'entity' AND v.field = 'entity.body' AND p.text_fingerprint = ?5
                   AND EXISTS (SELECT 1 FROM entities e WHERE e.id = v.subject_id
                                 AND e.namespace = v.namespace AND e.deleted_at IS NULL)"
            ))?
            .query_row(
                params![
                    model_key,
                    id.to_string(),
                    namespace,
                    model,
                    fingerprint.as_str()
                ],
                |row| {
                    Ok((
                        row.get::<_, Vec<u8>>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, Option<String>>(2)?,
                    ))
                },
            )
            .optional()?;
        let Some((blob, digest, stored_time)) = stored else {
            return Ok(None);
        };
        if !matches_embedding_digest(&blob, digest.as_deref()) {
            return Ok(None);
        }
        let Some(updated_at) = stored_time
            .as_deref()
            .and_then(|time| DateTime::parse_from_rfc3339(time).ok())
        else {
            return Ok(None);
        };
        let Ok(vector) = decode_f32_native(&blob) else {
            return Ok(None);
        };
        if vector.len() != dimensions || vector.iter().any(|value| !value.is_finite()) {
            return Ok(None);
        }
        Ok(Some(VectorRecord {
            subject_id: id,
            kind: SubstrateKind::Entity,
            namespace: namespace.to_owned(),
            field: "entity.body".into(),
            embedding_model: Some(model.to_owned()),
            vectors: vec![vector],
            text_fingerprint: Some(fingerprint),
            updated_at: updated_at.with_timezone(&Utc),
        }))
    }

    pub fn graph_counts(&self) -> Result<(usize, usize), SqliteError> {
        checked_counts(self.conn.query_row(
            "SELECT (SELECT count(*) FROM entities), (SELECT count(*) FROM graph_edges)",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?)
    }

    /// Reconcile the vector report against the published file and its live entities.
    pub fn counts(
        &self,
        namespace: &str,
        models: &[(String, String)],
    ) -> Result<(usize, usize), SqliteError> {
        let mut statements = Vec::new();
        let mut values = vec![namespace];
        for (key, model) in models {
            let table = vector_table(key)?;
            if self.has_table(&table)? {
                values.push(model);
                statements.push(format!(
                    "SELECT v.subject_id FROM {table} v
                     WHERE v.namespace = ?1 AND v.embedding_model = ?{}
                       AND v.kind = 'entity' AND v.field = 'entity.body'
                       AND EXISTS (SELECT 1 FROM entities e WHERE e.id = v.subject_id
                                   AND e.namespace = v.namespace AND e.deleted_at IS NULL)",
                    values.len()
                ));
            }
        }
        if statements.is_empty() {
            return Ok((0, 0));
        }
        checked_counts(self.conn.query_row(
            &format!(
                "SELECT count(*), count(DISTINCT subject_id) FROM ({})",
                statements.join(" UNION ALL ")
            ),
            params_from_iter(values),
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?)
    }

    fn has_table(&self, name: &str) -> Result<bool, rusqlite::Error> {
        Ok(self
            .conn
            .query_row(
                "SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = ?1",
                [name],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }
}

fn checked_counts((first, second): (i64, i64)) -> Result<(usize, usize), SqliteError> {
    let convert = |count| {
        usize::try_from(count)
            .map_err(|_| SqliteError::InvalidData(format!("invalid sync row count: {count}")))
    };
    Ok((convert(first)?, convert(second)?))
}

fn vector_table(key: &str) -> Result<String, SqliteError> {
    if key.is_empty()
        || !key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        return Err(SqliteError::InvalidData(
            "invalid sync vector model key".into(),
        ));
    }
    Ok(format!("vec_{key}"))
}
