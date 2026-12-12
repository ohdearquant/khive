//! Role-keyed attachment reads and writes on Postgres.
//!
//! Serves the minimal table surface required by preservation-mode transfer
//! (`insert_attachment` and `list_all_attachments`), plus transaction-scoped
//! helpers shared with [`crate::transfer`].

use std::io::{Error, ErrorKind};
use std::str::FromStr;

use khive_storage::attachment::validate_attachment_role;
use khive_storage::transfer::{AttachmentCounts, AttachmentRecord};
use khive_storage::{
    Attachment, AttachmentSubstrate, ContentRef, StorageCapability, StorageError, StorageResult,
};
use tokio_postgres::error::SqlState;
use tokio_postgres::types::Type;
use tokio_postgres::{Row, Transaction};
use uuid::Uuid;

use crate::stores::PostgresStores;

const CAPABILITY: StorageCapability = StorageCapability::Attachments;

fn failed(operation: &'static str) -> impl Fn(tokio_postgres::Error) -> StorageError {
    move |error| StorageError::driver(CAPABILITY, operation, error)
}

fn undecodable(
    operation: &'static str,
    column: &str,
    error: impl std::fmt::Display,
) -> StorageError {
    let message = format!("attachments.{column}: {error}");
    let source = Error::new(ErrorKind::InvalidData, message);
    StorageError::driver(CAPABILITY, operation, source)
}

fn read_attachment(row: &Row, operation: &'static str) -> StorageResult<Attachment> {
    let get = failed(operation);
    let record_uuid_raw: String = row.try_get(0).map_err(&get)?;
    let substrate_raw: String = row.try_get(1).map_err(&get)?;
    let role: String = row.try_get(2).map_err(&get)?;
    let content_ref_raw: String = row.try_get(3).map_err(&get)?;
    let media_type: Option<String> = row.try_get(4).map_err(&get)?;
    let size_bytes_raw: Option<i64> = row.try_get(5).map_err(&get)?;
    let created_at: i64 = row.try_get(6).map_err(&get)?;

    let record_uuid =
        Uuid::parse_str(&record_uuid_raw).map_err(|e| undecodable(operation, "record_uuid", e))?;
    let substrate = AttachmentSubstrate::from_str(&substrate_raw)
        .map_err(|e| undecodable(operation, "substrate", e))?;
    validate_attachment_role(&role).map_err(|e| undecodable(operation, "role", e))?;
    let content_ref = ContentRef::from_hex(content_ref_raw)
        .map_err(|e| undecodable(operation, "content_ref", e))?;
    let size_bytes = size_bytes_raw
        .map(|size| {
            u64::try_from(size).map_err(|_| {
                let message = format!("must not be negative, got {size}");
                undecodable(operation, "size_bytes", message)
            })
        })
        .transpose()?;

    Ok(Attachment {
        record_uuid,
        substrate,
        role,
        content_ref,
        media_type,
        size_bytes,
        created_at,
    })
}

fn map_attachment_insert_error(
    error: tokio_postgres::Error,
    record_uuid: &str,
    role: &str,
    operation: &'static str,
    capability: StorageCapability,
) -> StorageError {
    if let Some(db) = error.as_db_error() {
        let code = db.code();
        if *code == SqlState::CHECK_VIOLATION || *code == SqlState::UNIQUE_VIOLATION {
            let constraint = db.constraint().unwrap_or("attachments_constraint");
            return StorageError::InvalidInput {
                capability,
                operation: operation.into(),
                message: format!(
                    "attachment record_uuid={record_uuid:?} role={role:?} violates constraint {constraint}: {}",
                    db.message()
                ),
            };
        }
    }
    StorageError::driver(capability, operation, error)
}

#[allow(clippy::too_many_arguments)]
async fn insert_attachment_fields_in_tx(
    transaction: &Transaction<'_>,
    attachments_table: &str,
    record_uuid: &str,
    substrate: &str,
    role: &str,
    content_ref: &str,
    media_type: &Option<String>,
    size_bytes: &Option<i64>,
    created_at: i64,
) -> Result<(), tokio_postgres::Error> {
    let sql = format!(
        "INSERT INTO {attachments_table} \
           (record_uuid, substrate, role, content_ref, media_type, size_bytes, created_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7)"
    );
    transaction
        .query_typed(
            &sql,
            &[
                (&record_uuid, Type::TEXT),
                (&substrate, Type::TEXT),
                (&role, Type::TEXT),
                (&content_ref, Type::TEXT),
                (media_type, Type::TEXT),
                (size_bytes, Type::INT8),
                (&created_at, Type::INT8),
            ],
        )
        .await?;
    Ok(())
}

/// Insert one transfer [`AttachmentRecord`] inside an open write transaction.
pub(crate) async fn insert_attachment_record_in_tx(
    transaction: &Transaction<'_>,
    attachments_table: &str,
    record: &AttachmentRecord,
    operation: &'static str,
) -> StorageResult<()> {
    insert_attachment_fields_in_tx(
        transaction,
        attachments_table,
        &record.record_uuid,
        &record.substrate,
        &record.role,
        &record.content_ref,
        &record.media_type,
        &record.size_bytes,
        record.created_at,
    )
    .await
    .map_err(|error| {
        map_attachment_insert_error(
            error,
            &record.record_uuid,
            &record.role,
            operation,
            StorageCapability::Sql,
        )
    })
}

/// List every row of `attachments_table` in canonical `(record_uuid, role) ASC` order
/// inside an open read transaction.
pub(crate) async fn list_attachment_records_in_tx(
    transaction: &Transaction<'_>,
    attachments_table: &str,
    operation: &'static str,
) -> StorageResult<Vec<AttachmentRecord>> {
    let sql = format!(
        "SELECT record_uuid, substrate, role, content_ref, media_type, size_bytes, created_at \
         FROM {attachments_table} \
         ORDER BY record_uuid ASC, role ASC"
    );
    let rows = transaction
        .query_typed(&sql, &[])
        .await
        .map_err(|error| StorageError::driver(StorageCapability::Sql, operation, error))?;
    let mut records = Vec::with_capacity(rows.len());
    for row in rows {
        let get = |error| StorageError::driver(StorageCapability::Sql, operation, error);
        records.push(AttachmentRecord {
            record_uuid: row.try_get(0).map_err(get)?,
            substrate: row.try_get(1).map_err(get)?,
            role: row.try_get(2).map_err(get)?,
            content_ref: row.try_get(3).map_err(get)?,
            media_type: row.try_get(4).map_err(get)?,
            size_bytes: row.try_get(5).map_err(get)?,
            created_at: row.try_get(6).map_err(get)?,
        });
    }
    Ok(records)
}

/// Count total and per-substrate rows in `attachments_table` inside an open transaction.
pub(crate) async fn count_attachments_in_tx(
    transaction: &Transaction<'_>,
    attachments_table: &str,
    operation: &'static str,
) -> StorageResult<AttachmentCounts> {
    let sql = format!(
        "SELECT count(*)::bigint, \
                count(*) FILTER (WHERE substrate = 'entity')::bigint, \
                count(*) FILTER (WHERE substrate = 'note')::bigint \
         FROM {attachments_table}"
    );
    let driver = crate::store::driver(operation);
    let rows = transaction.query_typed(&sql, &[]).await.map_err(&driver)?;
    let row = rows.first().ok_or_else(|| {
        let message = "attachment count query returned no row";
        let error = Error::new(ErrorKind::UnexpectedEof, message);
        StorageError::driver(StorageCapability::Sql, operation, error)
    })?;
    let get = |index: usize| row.try_get(index).map_err(&driver);
    checked_counts(operation, [get(0)?, get(1)?, get(2)?])
}

fn checked_counts(operation: &'static str, row: [i64; 3]) -> StorageResult<AttachmentCounts> {
    let count = |column: &str, value: i64| {
        u64::try_from(value).map_err(|_| {
            let message = format!("negative attachment count in {column}: {value}");
            let error = Error::new(ErrorKind::InvalidData, message);
            StorageError::driver(StorageCapability::Sql, operation, error)
        })
    };
    Ok(AttachmentCounts {
        total: count("total", row[0])?,
        entity: count("entity", row[1])?,
        note: count("note", row[2])?,
    })
}

impl PostgresStores {
    /// Insert one attachment row into `{schema}.attachments`. Refuses on read-only stores,
    /// handles without an active writer claim, invalid attachment metadata, or duplicate
    /// `(record_uuid, role)`.
    pub async fn insert_attachment(&self, attachment: Attachment) -> StorageResult<()> {
        const OP: &str = "insert_attachment";
        attachment.validate()?;
        let size_bytes = attachment
            .size_bytes
            .map(|size| {
                i64::try_from(size).map_err(|_| StorageError::InvalidInput {
                    capability: CAPABILITY,
                    operation: OP.into(),
                    message: format!("attachment size_bytes must fit BIGINT (max {})", i64::MAX),
                })
            })
            .transpose()?;
        let record_uuid = attachment.record_uuid.to_string();
        let substrate = attachment.substrate.as_str();
        let content_ref = attachment.content_ref.to_string();
        let attachments_table = Self::table_for(self.quoted_schema(), "attachments");

        let mut store = self.store_for_write(OP).await?;
        let transaction = store.begin_write_transaction(OP).await?;
        insert_attachment_fields_in_tx(
            transaction.as_transaction(),
            &attachments_table,
            &record_uuid,
            substrate,
            &attachment.role,
            &content_ref,
            &attachment.media_type,
            &size_bytes,
            attachment.created_at,
        )
        .await
        .map_err(|error| {
            map_attachment_insert_error(error, &record_uuid, &attachment.role, OP, CAPABILITY)
        })?;
        transaction.commit().await.map_err(failed(OP))?;
        Ok(())
    }

    /// List every attachment row of the schema in stable `(record_uuid, role) ASC` order.
    pub async fn list_all_attachments(&self) -> StorageResult<Vec<Attachment>> {
        const OP: &str = "list_all_attachments";
        let sql = format!(
            "SELECT record_uuid, substrate, role, content_ref, media_type, size_bytes, created_at \
             FROM {attachments} \
             ORDER BY record_uuid ASC, role ASC",
            attachments = Self::table_for(self.quoted_schema(), "attachments")
        );
        let mut store = self.store().await?;
        let transaction = store.begin_read_transaction().await?;
        let rows = transaction
            .query_typed(&sql, &[])
            .await
            .map_err(failed(OP))?;
        let mut out = Vec::with_capacity(rows.len());
        for row in &rows {
            out.push(read_attachment(row, OP)?);
        }
        transaction.commit().await.map_err(failed(OP))?;
        Ok(out)
    }
}

#[cfg(test)]
#[path = "attachment_tests.rs"]
mod tests;
