//! Rows of the pack's own tables: source orders, namespace lists, definitions and records.

use khive_storage::{SqlAccess, SqlDialect};
use serde_json::json;

use crate::queries::{statement as query_stmt, Query};

use super::{
    col_bytes, col_i64, col_opt_text, col_text, corrupt, digest, refuse, text, ApproverList,
    GoalList, Prepared, Refusal, RuntimeError, SqlValue, SqlWriter, StorageResult, Stored, Value,
    WordList,
};

pub(super) async fn insert_source_order(
    writer: &mut dyn SqlWriter,
    dialect: SqlDialect,
    namespace: &str,
    stored: &Stored,
    now: i64,
) -> StorageResult<()> {
    writer
        .execute(query_stmt(
            Query::SourceOrderInsert,
            dialect,
            vec![
                text(namespace),
                SqlValue::Integer(stored.version),
                text(&stored.digest),
                SqlValue::Blob(stored.bytes.clone()),
                text(&stored.source),
                SqlValue::Integer(now),
            ],
        ))
        .await?;
    Ok(())
}

/// True when the namespace already holds this source order version with the same digest; a
/// different order under a held version is refused.
pub(super) async fn held_order(
    writer: &mut dyn SqlWriter,
    dialect: SqlDialect,
    verb: &str,
    namespace: &str,
    stored: &Stored,
) -> StorageResult<bool> {
    let held = writer
        .query_row(query_stmt(
            Query::SourceOrderGet,
            dialect,
            vec![text(namespace), SqlValue::Integer(stored.version)],
        ))
        .await?;
    let Some(row) = held else {
        return Ok(false);
    };
    let held_digest = col_text(&row, "digest")?;
    if held_digest != stored.digest {
        return Err(refuse(
            verb,
            Refusal::new(
                "version_conflict",
                format!(
                    "source_order v{} is published with a different order ({held_digest}); publish a new version",
                    stored.version
                ),
            ),
        ));
    }
    Ok(true)
}

pub(super) async fn insert_namespace_list(
    writer: &mut dyn SqlWriter,
    dialect: SqlDialect,
    namespace: &str,
    stored: &Stored,
    now: i64,
) -> StorageResult<()> {
    writer
        .execute(query_stmt(
            Query::NamespaceListInsert,
            dialect,
            vec![
                text(namespace),
                text(stored.kind),
                SqlValue::Integer(stored.version),
                text(&stored.digest),
                SqlValue::Blob(stored.bytes.clone()),
                text(&stored.source),
                SqlValue::Integer(now),
            ],
        ))
        .await?;
    Ok(())
}

/// True when the namespace already holds this version of the goal list or word list with the
/// same digest; a different list under a held version is refused.
pub(super) async fn held_namespace_list(
    writer: &mut dyn SqlWriter,
    dialect: SqlDialect,
    verb: &str,
    namespace: &str,
    stored: &Stored,
) -> StorageResult<bool> {
    let held = writer
        .query_row(query_stmt(
            Query::NamespaceListGet,
            dialect,
            vec![
                text(namespace),
                text(stored.kind),
                SqlValue::Integer(stored.version),
            ],
        ))
        .await?;
    let Some(row) = held else {
        return Ok(false);
    };
    let held_digest = col_text(&row, "digest")?;
    if held_digest != stored.digest {
        return Err(refuse(
            verb,
            Refusal::new(
                "version_conflict",
                format!(
                    "{} v{} is published with a different list ({held_digest}); publish a new version",
                    stored.kind, stored.version
                ),
            ),
        ));
    }
    Ok(true)
}

/// The newest goal list `namespace` publishes, read back against its digest, or none.
pub(super) async fn newest_goal_list(
    sql: &dyn SqlAccess,
    namespace: &str,
) -> Result<Option<(String, GoalList)>, RuntimeError> {
    newest_namespace_list(sql, namespace, "goal_list").await
}

/// The newest word list `namespace` publishes, read back against its digest, or none.
pub(super) async fn newest_word_list(
    sql: &dyn SqlAccess,
    namespace: &str,
) -> Result<Option<(String, WordList)>, RuntimeError> {
    newest_namespace_list(sql, namespace, "word_list").await
}

/// The newest version of `list` that `namespace` publishes, read back against its digest, or
/// none.
pub(super) async fn newest_namespace_list<T: serde::de::DeserializeOwned>(
    sql: &dyn SqlAccess,
    namespace: &str,
    list: &str,
) -> Result<Option<(String, T)>, RuntimeError> {
    let mut reader = sql.reader().await?;
    let Some(row) = reader
        .query_row(query_stmt(
            Query::NamespaceListNewest,
            sql.dialect(),
            vec![text(namespace), text(list)],
        ))
        .await?
    else {
        return Ok(None);
    };
    let held = col_text(&row, "digest")?;
    let bytes = col_bytes(&row, "list_bytes")?;
    if digest(&bytes) != held {
        return Err(corrupt(format!(
            "{list} v{} of {namespace} does not match its digest",
            col_i64(&row, "version")?
        ))
        .into());
    }
    let value: T = serde_json::from_slice(&bytes)
        .map_err(|e| RuntimeError::Internal(format!("{list} of {namespace}: {e}")))?;
    Ok(Some((held, value)))
}

pub(super) fn stored_summary(stored: &Stored) -> Value {
    json!({"id": stored.id, "version": stored.version, "digest": stored.digest})
}

/// Who published a definition and, when an approval published it, through which proposal
/// (ADR-222 A21.3, A23.1).
pub(super) struct Publisher<'a> {
    pub by: &'a str,
    pub proposal: Option<&'a str>,
}

pub(super) async fn insert_definition(
    writer: &mut dyn SqlWriter,
    dialect: SqlDialect,
    namespace: &str,
    stored: &Stored,
    now: i64,
    publisher: &Publisher<'_>,
) -> StorageResult<()> {
    writer
        .execute(query_stmt(
            Query::DefinitionInsert,
            dialect,
            vec![
                text(namespace),
                text(&stored.id),
                SqlValue::Integer(stored.version),
                text(stored.kind),
                text(&stored.digest),
                SqlValue::Blob(stored.bytes.clone()),
                text(&stored.source),
                SqlValue::Integer(now),
                text(publisher.by),
                SqlValue::from_opt_text(publisher.proposal),
            ],
        ))
        .await?;
    Ok(())
}

pub(super) async fn insert_approver_list(
    writer: &mut dyn SqlWriter,
    dialect: SqlDialect,
    namespace: &str,
    stored: &Stored,
    now: i64,
) -> StorageResult<()> {
    writer
        .execute(query_stmt(
            Query::ApproverListInsert,
            dialect,
            vec![
                text(namespace),
                SqlValue::Integer(stored.version),
                text(&stored.digest),
                SqlValue::Blob(stored.bytes.clone()),
                text(&stored.source),
                SqlValue::Integer(now),
            ],
        ))
        .await?;
    Ok(())
}

/// True when the namespace already holds this approver list version with the same digest; a
/// different list under a held version is refused.
pub(super) async fn held_approver_list(
    writer: &mut dyn SqlWriter,
    dialect: SqlDialect,
    verb: &str,
    namespace: &str,
    stored: &Stored,
) -> StorageResult<bool> {
    let held = writer
        .query_row(query_stmt(
            Query::ApproverListGet,
            dialect,
            vec![text(namespace), SqlValue::Integer(stored.version)],
        ))
        .await?;
    let Some(row) = held else {
        return Ok(false);
    };
    let held_digest = col_text(&row, "digest")?;
    if held_digest != stored.digest {
        return Err(refuse(
            verb,
            Refusal::new(
                "version_conflict",
                format!(
                    "approver_list v{} is published with a different list ({held_digest}); publish a new version",
                    stored.version
                ),
            ),
        ));
    }
    Ok(true)
}

/// The newest approver list `namespace` publishes, read back against its digest, or none. A
/// reader inside a write unit passes its writer, so the list read is the one the unit commits
/// against.
pub(super) async fn newest_approver_list(
    writer: &mut dyn SqlWriter,
    dialect: SqlDialect,
    namespace: &str,
) -> StorageResult<Option<ApproverList>> {
    let Some(row) = writer
        .query_row(query_stmt(
            Query::ApproverListNewest,
            dialect,
            vec![text(namespace)],
        ))
        .await?
    else {
        return Ok(None);
    };
    let held = col_text(&row, "digest")?;
    let bytes = col_bytes(&row, "list_bytes")?;
    if digest(&bytes) != held {
        return Err(corrupt(format!(
            "approver_list v{} of {namespace} does not match its digest",
            col_i64(&row, "version")?
        )));
    }
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|e| corrupt(format!("approver_list of {namespace}: {e}")))
}

/// True when the definition is already stored with the same digest; a different digest under
/// the same id and version is refused.
pub(super) async fn held_same(
    writer: &mut dyn SqlWriter,
    dialect: SqlDialect,
    verb: &str,
    namespace: &str,
    stored: &crate::definition::Stored,
) -> StorageResult<bool> {
    let held = writer
        .query_row(query_stmt(
            Query::DefinitionGet,
            dialect,
            vec![
                text(namespace),
                text(&stored.id),
                SqlValue::Integer(stored.version),
            ],
        ))
        .await?;
    let Some(row) = held else {
        return Ok(false);
    };
    if col_text(&row, "kind")? != stored.kind {
        return Err(refuse(
            verb,
            Refusal::new(
                "kind_conflict",
                format!("{} is published in {namespace} as another kind", stored.id),
            ),
        ));
    }
    let held_digest = col_text(&row, "digest")?;
    if held_digest != stored.digest {
        return Err(refuse(
            verb,
            Refusal::new(
                "version_conflict",
                format!(
                    "{} v{} is published with a different definition ({held_digest}); publish a new version",
                    stored.id, stored.version
                ),
            ),
        ));
    }
    // Names in vocabularies are not in the published bytes, so the same digest can come with
    // other names. A version keeps the names it was published with (A2.10).
    let held_source = col_opt_text(&row, "source_bytes")?.unwrap_or_default();
    if source_names(stored.kind, &stored.source) != source_names(stored.kind, &held_source) {
        return Err(refuse(
            verb,
            Refusal::new(
                "version_conflict",
                format!(
                    "{} v{} is published with other names in vocabularies; publish a new version to name it otherwise",
                    stored.id, stored.version
                ),
            ),
        ));
    }
    Ok(true)
}

pub(super) fn source_names(kind: &str, source: &str) -> Vec<crate::graph::NameSpec> {
    serde_json::from_str::<Value>(source)
        .map(|source| crate::graph::names_in_source(kind, &source))
        .unwrap_or_default()
}

/// Parameters for writing one operation record and its recording actor.
pub(super) struct RecordWrite<'a> {
    pub dialect: SqlDialect,
    pub operation_id: &'a str,
    pub namespace: &'a str,
    pub sequence: i64,
    pub record: &'a Prepared,
    pub now: i64,
    pub recorded_by: &'a str,
}

/// Writes a record and the actor whose call wrote it (ADR-222 A11.1), in the caller's unit.
pub(super) async fn insert_record(
    writer: &mut dyn SqlWriter,
    write: &RecordWrite<'_>,
) -> StorageResult<()> {
    writer
        .execute(query_stmt(
            Query::RecordInsert,
            write.dialect,
            vec![
                text(write.operation_id),
                SqlValue::Integer(write.sequence),
                text(write.namespace),
                text(write.record.payload.kind()),
                text(&write.record.key),
                text(&write.record.digest),
                SqlValue::Blob(write.record.bytes.clone()),
                SqlValue::Integer(write.record.observed_at_us.unwrap_or(write.now)),
                SqlValue::Integer(write.now),
            ],
        ))
        .await?;
    writer
        .execute(query_stmt(
            Query::RecordActorInsert,
            write.dialect,
            vec![
                text(write.operation_id),
                SqlValue::Integer(write.sequence),
                text(write.namespace),
                text(write.recorded_by),
            ],
        ))
        .await?;
    Ok(())
}
