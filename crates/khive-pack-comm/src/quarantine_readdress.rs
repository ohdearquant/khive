//! One-time move of quarantined messages stored before the maintainer rule.
//!
//! Ingest addresses every quarantined message to the runtime's configured actor (ADR-200
//! Amendment 1 Decision 6). A quarantined message stored before that rule still names the actor
//! it landed with, and that actor's mailbox reads keep returning it. [`readdress_legacy_quarantine`]
//! moves each such message on one store to the configured actor, keeps the actor it named in
//! `quarantine_readdressed_from`, and records in `comm_maintenance` that the store is done, so the
//! step runs once per store.
//!
//! Only the process that hosts email ingest calls it, at the start of its poll task: the actor it
//! moves rows to is that process's configured actor, the same one ingest addresses new
//! quarantines to. A process with no configured actor moves nothing, records nothing and logs how
//! many quarantined messages still name another actor.

use chrono::Utc;
use khive_runtime::RuntimeError;
use khive_storage::{SqlAccess, SqlDialect, SqlRow, SqlValue};

use crate::queries::{self, Query};

/// The `comm_maintenance.step` value this module owns.
const STEP: &str = "quarantine_readdress";

/// Messages moved per transaction.
const PAGE_SIZE: i64 = 128;

/// What one call did on one store.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuarantineReaddress {
    /// The store already records the step. Nothing was read past the record or written.
    AlreadyDone,
    /// No actor is configured. Nothing was written and the step is not recorded, so a later
    /// start with an actor runs it. `remaining` counts the live quarantined messages whose
    /// `to_actor` names an actor.
    NoConfiguredActor { remaining: u64 },
    /// `moved` messages now name the configured actor, and the step is recorded.
    Completed { moved: u64 },
}

/// Move every live quarantined message on `sql` that names an actor other than
/// `configured_actor` to that actor, then record the step, unless the store already records it.
///
/// The record is read before any message is selected. Messages move in pages of 128, each page
/// in one transaction, and the record is written in the transaction of the last page, so a run
/// that stops part way leaves no record and the next start moves what is left. A message moved
/// keeps the actor it named in `quarantine_readdressed_from`. An update checks the row again,
/// so a message that changed after its page was read is left as it is.
pub async fn readdress_legacy_quarantine(
    sql: &dyn SqlAccess,
    configured_actor: Option<&str>,
) -> Result<QuarantineReaddress, RuntimeError> {
    let dialect = sql.dialect();
    if dialect == SqlDialect::Sqlite {
        let mut writer = sql.writer().await.map_err(RuntimeError::Storage)?;
        writer
            .execute_script(crate::vocab::COMM_MAINTENANCE_SCHEMA_STMT.to_string())
            .await
            .map_err(RuntimeError::Storage)?;
    }

    let recorded = {
        let mut reader = sql.reader().await.map_err(RuntimeError::Storage)?;
        reader
            .query_row(queries::labeled_statement(
                Query::CommMaintenanceSelect,
                dialect,
                "comm_maintenance_select",
                vec![SqlValue::Text(STEP.to_owned())],
            ))
            .await
            .map_err(RuntimeError::Storage)?
    };
    if recorded.is_some() {
        return Ok(QuarantineReaddress::AlreadyDone);
    }

    let Some(actor) = configured_actor
        .map(str::trim)
        .filter(|actor| !actor.is_empty())
    else {
        let mut remaining = 0_u64;
        let mut after = String::new();
        loop {
            let rows = page(sql, dialect, &after, "").await?;
            remaining += rows.len() as u64;
            match rows.last() {
                Some((id, _)) if rows.len() as i64 == PAGE_SIZE => after = id.clone(),
                _ => break,
            }
        }
        tracing::warn!(
            target: "khive_pack_comm::quarantine_readdress",
            remaining,
            "quarantined messages stored before the maintainer rule keep the actor they landed \
             with: no actor is configured, so they were not moved"
        );
        return Ok(QuarantineReaddress::NoConfiguredActor { remaining });
    };

    let mut moved = 0_u64;
    let mut after = String::new();
    loop {
        let rows = page(sql, dialect, &after, actor).await?;
        let last = (rows.len() as i64) < PAGE_SIZE;
        let now = Utc::now().timestamp_micros();
        let mut batch = Vec::with_capacity(rows.len() + 1);
        for (id, landed) in &rows {
            batch.push(queries::labeled_statement(
                Query::QuarantineReaddressUpdate,
                dialect,
                "comm_quarantine_readdress_update",
                vec![
                    SqlValue::Text(id.clone()),
                    SqlValue::Text(actor.to_owned()),
                    SqlValue::Text(landed.clone()),
                    SqlValue::Integer(now),
                ],
            ));
        }
        if last {
            batch.push(queries::labeled_statement(
                Query::CommMaintenanceInsert,
                dialect,
                "comm_maintenance_insert",
                vec![
                    SqlValue::Text(STEP.to_owned()),
                    SqlValue::Text(actor.to_owned()),
                    SqlValue::Integer(now),
                ],
            ));
        }
        let changed = {
            let mut writer = sql.writer().await.map_err(RuntimeError::Storage)?;
            writer
                .execute_batch(batch)
                .await
                .map_err(RuntimeError::Storage)?
        };
        // The record insert counts one row in the last page's total.
        moved += if last {
            changed.saturating_sub(1)
        } else {
            changed
        };
        if last {
            break;
        }
        if let Some((id, _)) = rows.last() {
            after = id.clone();
        }
    }
    tracing::info!(
        target: "khive_pack_comm::quarantine_readdress",
        moved,
        actor,
        "quarantined messages stored before the maintainer rule now name the configured actor"
    );
    Ok(QuarantineReaddress::Completed { moved })
}

/// One page of live quarantined messages after `after` whose `to_actor` is text other than
/// `except`, as `(id, to_actor)` in id order.
async fn page(
    sql: &dyn SqlAccess,
    dialect: SqlDialect,
    after: &str,
    except: &str,
) -> Result<Vec<(String, String)>, RuntimeError> {
    let mut reader = sql.reader().await.map_err(RuntimeError::Storage)?;
    let rows = reader
        .query_all(queries::labeled_statement(
            Query::QuarantineReaddressPage,
            dialect,
            "comm_quarantine_readdress_page",
            vec![
                SqlValue::Text(after.to_owned()),
                SqlValue::Text(except.to_owned()),
                SqlValue::Integer(PAGE_SIZE),
            ],
        ))
        .await
        .map_err(RuntimeError::Storage)?;
    rows.iter().map(page_row).collect()
}

fn page_row(row: &SqlRow) -> Result<(String, String), RuntimeError> {
    match (row.get("id"), row.get("to_actor")) {
        (Some(SqlValue::Text(id)), Some(SqlValue::Text(to_actor))) => {
            Ok((id.clone(), to_actor.clone()))
        }
        other => Err(RuntimeError::Internal(format!(
            "quarantine readdress: storage returned a malformed page row: {other:?}"
        ))),
    }
}
