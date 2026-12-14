//! One-time move of quarantined messages stored before the maintainer rule.
//!
//! Ingest addresses every quarantined message to the runtime's configured actor (ADR-200
//! Amendment 1 Decision 6). A quarantined message stored before that rule still names the actor
//! it landed with, and that actor's mailbox reads keep returning it. [`readdress_legacy_quarantine`]
//! moves each such message in one namespace of a store to the configured actor, keeps the actor it
//! named in `quarantine_readdressed_from`, and records in `comm_maintenance` that the namespace is
//! done, so the step runs once per namespace. It reads and changes no message in another namespace.
//!
//! The daemon that ingests from an email or Telegram channel calls it at its start, once for each
//! ingest namespace it is authorized for, whether or not its inbound polling is admitted: the actor
//! it moves rows to is that process's configured actor, the same one ingest addresses new
//! quarantines to. A process with no configured actor moves nothing, records nothing and logs how
//! many quarantined messages in the namespace still name an actor. When two runs with one actor
//! meet on a namespace, the update checks each row again, so a message moves once; the second
//! run's record insert fails on the record the first wrote, and is logged.
//!
//! What it leaves as it is:
//!
//! - A message whose `to_actor` is not text is not selected, so it is neither moved nor counted.
//! - A message that changed between its page read and its update keeps its change. If it is still
//!   a quarantined message naming another actor, the next pass moves it; the step is recorded only
//!   after a pass in which every selected message moved.
//!
//! Neither store holds a live note whose properties do not parse: SQLite's JSON expression
//! indexes on `notes.properties` refuse one, and so does the Postgres external-id index, which
//! casts properties to `jsonb`. The page query still checks that properties parse before it
//! reads them.
//!
//! No quarantined message is a stream member, so no update here meets the stream rewrite trigger.
//! Ingest writes no stream entry, and the only other write to `note_streams` is the runtime's
//! stream append, for a note created in that same append, whose properties pass comm's note-write
//! validator, which refuses `quarantined`.

use chrono::Utc;
use khive_runtime::RuntimeError;
use khive_storage::{SqlAccess, SqlDialect, SqlRow, SqlValue};

use crate::queries::{self, Query};

/// The `comm_maintenance.step` value this module owns.
const STEP: &str = "quarantine_readdress";

/// Messages moved per transaction.
const PAGE_SIZE: i64 = 128;

/// Passes over the store before a run that keeps meeting changed messages stops unrecorded.
const MAX_PASSES: u32 = 3;

/// What one call did on one store.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuarantineReaddress {
    /// The store already records the step for the namespace. Nothing was read past the record or
    /// written.
    AlreadyDone,
    /// No actor is configured. Nothing was written and the step is not recorded, so a later
    /// start with an actor runs it. `remaining` counts the live quarantined messages in the
    /// namespace whose `to_actor` names an actor.
    NoConfiguredActor { remaining: u64 },
    /// `moved` messages now name the configured actor, and the step is recorded.
    Completed { moved: u64 },
    /// `moved` messages now name the configured actor, but in every pass some selected message
    /// changed before its update. The step is not recorded, so the next start runs it again.
    Unsettled { moved: u64 },
}

/// Move every live quarantined message in `namespace` on `sql` that names an actor other than
/// `configured_actor` to that actor, then record the step for `namespace`, unless the store
/// already records it there. No message in another namespace is read or changed.
///
/// The record is read before any message is selected. Messages move in pages of 128, each page
/// in one transaction. A message moved keeps the actor it named in `quarantine_readdressed_from`.
/// An update checks the row again, so a message that changed after its page was read is not
/// changed by it; the pass then counts a miss, and another pass reads every message still
/// eligible. The record is written on its own after a pass with no miss, so a run that stops part
/// way leaves no record and the next start moves what is left. After three passes with misses
/// the run returns [`QuarantineReaddress::Unsettled`] and records nothing.
pub async fn readdress_legacy_quarantine(
    sql: &dyn SqlAccess,
    namespace: &str,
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
                vec![
                    SqlValue::Text(STEP.to_owned()),
                    SqlValue::Text(namespace.to_owned()),
                ],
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
            let rows = page(sql, dialect, namespace, &after, "").await?;
            remaining += rows.len() as u64;
            match rows.last() {
                Some((id, _)) if rows.len() as i64 == PAGE_SIZE => after = id.clone(),
                _ => break,
            }
        }
        tracing::warn!(
            target: "khive_pack_comm::quarantine_readdress",
            namespace,
            remaining,
            "quarantined messages stored before the maintainer rule keep the actor they landed \
             with: no actor is configured, so they were not moved"
        );
        return Ok(QuarantineReaddress::NoConfiguredActor { remaining });
    };

    let mut moved = 0_u64;
    for pass in 1..=MAX_PASSES {
        let mut missed = 0_u64;
        let mut after = String::new();
        loop {
            let rows = page(sql, dialect, namespace, &after, actor).await?;
            if rows.is_empty() {
                break;
            }
            let now = Utc::now().timestamp_micros();
            let batch = rows
                .iter()
                .map(|(id, landed)| {
                    queries::labeled_statement(
                        Query::QuarantineReaddressUpdate,
                        dialect,
                        "comm_quarantine_readdress_update",
                        vec![
                            SqlValue::Text(id.clone()),
                            SqlValue::Text(actor.to_owned()),
                            SqlValue::Text(landed.clone()),
                            SqlValue::Integer(now),
                            SqlValue::Text(namespace.to_owned()),
                        ],
                    )
                })
                .collect();
            let changed = {
                let mut writer = sql.writer().await.map_err(RuntimeError::Storage)?;
                writer
                    .execute_batch(batch)
                    .await
                    .map_err(RuntimeError::Storage)?
            };
            moved += changed;
            missed += (rows.len() as u64).saturating_sub(changed);
            if (rows.len() as i64) < PAGE_SIZE {
                break;
            }
            if let Some((id, _)) = rows.last() {
                after = id.clone();
            }
        }
        if missed == 0 {
            let record = queries::labeled_statement(
                Query::CommMaintenanceInsert,
                dialect,
                "comm_maintenance_insert",
                vec![
                    SqlValue::Text(STEP.to_owned()),
                    SqlValue::Text(namespace.to_owned()),
                    SqlValue::Text(actor.to_owned()),
                    SqlValue::Integer(Utc::now().timestamp_micros()),
                ],
            );
            let mut writer = sql.writer().await.map_err(RuntimeError::Storage)?;
            writer
                .execute_batch(vec![record])
                .await
                .map_err(RuntimeError::Storage)?;
            tracing::info!(
                target: "khive_pack_comm::quarantine_readdress",
                namespace,
                moved,
                actor,
                "quarantined messages stored before the maintainer rule now name the configured actor"
            );
            return Ok(QuarantineReaddress::Completed { moved });
        }
        tracing::warn!(
            target: "khive_pack_comm::quarantine_readdress",
            pass,
            missed,
            "quarantined messages changed between their page read and their update; reading them again"
        );
    }
    tracing::warn!(
        target: "khive_pack_comm::quarantine_readdress",
        namespace,
        moved,
        "quarantined messages kept changing while the step moved them: the step is not recorded, \
         and the next start runs it again"
    );
    Ok(QuarantineReaddress::Unsettled { moved })
}

/// One page of live quarantined messages in `namespace` after `after` whose `to_actor` is text
/// other than `except`, as `(id, to_actor)` in id order.
async fn page(
    sql: &dyn SqlAccess,
    dialect: SqlDialect,
    namespace: &str,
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
                SqlValue::Text(namespace.to_owned()),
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
