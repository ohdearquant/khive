use super::{ContentRef, DateTime, Utc, VectorProvenance};
use rusqlite::OptionalExtension;

pub(super) fn provenance_sidecar_exists(
    conn: &rusqlite::Connection,
) -> Result<bool, rusqlite::Error> {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'vector_provenance'",
        [],
        |row| row.get::<_, i64>(0),
    )
    .optional()
    .map(|row| row.is_some())
}

pub(super) fn provenance_read_sql(table: &str, has_sidecar: bool) -> String {
    if has_sidecar {
        format!(
            "SELECT v.embedding_model, v.field, v.embedding, p.embedding_digest, \
                    p.text_fingerprint, p.updated_at \
             FROM {table} AS v \
             LEFT JOIN vector_provenance AS p \
               ON p.model_key = ?1 AND p.subject_id = v.subject_id \
              AND p.namespace = v.namespace \
             WHERE v.subject_id = ?2 AND v.namespace = ?3"
        )
    } else {
        format!(
            "SELECT v.embedding_model, v.field, v.embedding, NULL, NULL, NULL \
             FROM {table} AS v \
             WHERE v.subject_id = ?1 AND v.namespace = ?2"
        )
    }
}

pub(super) fn matches_embedding_digest(embedding: &[u8], stored: Option<&str>) -> bool {
    stored.is_some_and(|stored| blake3::hash(embedding).to_hex().as_str() == stored)
}

/// Decode the exact same live-row/digest-bound evidence for point and batch reads.
pub(super) fn read_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<VectorProvenance> {
    let embedding_model = row.get(0)?;
    let field = row.get(1)?;
    let live_embedding: Vec<u8> = row.get(2)?;
    let stored_digest: Option<String> = row.get(3)?;
    if !matches_embedding_digest(&live_embedding, stored_digest.as_deref()) {
        return Ok(VectorProvenance {
            embedding_model,
            field,
            text_fingerprint: None,
            updated_at: None,
        });
    }
    let fingerprint: Option<String> = row.get(4)?;
    let text_fingerprint = fingerprint
        .map(|raw| {
            ContentRef::from_hex(raw).map_err(|message| {
                rusqlite::Error::FromSqlConversionFailure(
                    4,
                    rusqlite::types::Type::Text,
                    Box::new(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        message,
                    )),
                )
            })
        })
        .transpose()?;
    let timestamp: Option<String> = row.get(5)?;
    let updated_at = timestamp
        .map(|raw| {
            DateTime::parse_from_rfc3339(&raw)
                .map(|value| value.with_timezone(&Utc))
                .map_err(|error| {
                    rusqlite::Error::FromSqlConversionFailure(
                        5,
                        rusqlite::types::Type::Text,
                        Box::new(error),
                    )
                })
        })
        .transpose()?;
    Ok(VectorProvenance {
        embedding_model,
        field,
        text_fingerprint,
        updated_at,
    })
}
