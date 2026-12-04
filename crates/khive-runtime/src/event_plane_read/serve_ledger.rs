use chrono::DateTime;
use khive_storage::types::{SqlStatement, SqlValue};

use crate::{KhiveRuntime, NamespaceToken, RuntimeError};

const SERVE_LEDGER_WINDOW_LIMIT: i64 = 50_000;
const SECONDS_PER_DAY: i64 = 86_400;

struct ServeLedgerGroup {
    date: String,
    actor: Option<String>,
    profile: Option<String>,
    attribution: Option<String>,
    count: i64,
}

struct ServeLedgerWindow {
    groups: Vec<ServeLedgerGroup>,
    committed_rows: i64,
    missing_actor: i64,
    missing_attribution: i64,
    missing_accounting_profile: i64,
}

async fn read_serve_ledger_window(
    runtime: &KhiveRuntime,
    token: &NamespaceToken,
    actors: &[String],
    since: i64,
    until: i64,
    limit: i64,
) -> Result<ServeLedgerWindow, RuntimeError> {
    // Only the already-authorized fleet selection has an empty actor filter.
    let actor_filter = if actors.is_empty() {
        SqlValue::Null
    } else {
        SqlValue::Json(serde_json::json!(actors))
    };
    let mut reader = runtime
        .sql()
        .reader()
        .await
        .map_err(super::counts::event_counts_storage_error)?;
    let rows = reader
        .query_all(SqlStatement::new(
            crate::sql!("brain_serve_ledger_counts"),
            vec![
                SqlValue::Text(token.namespace().as_str().to_owned()),
                SqlValue::Integer(since),
                SqlValue::Integer(until),
                actor_filter,
                SqlValue::Integer(limit + 1),
            ],
        ))
        .await
        .map_err(super::counts::event_counts_storage_error)?;

    let mut window = ServeLedgerWindow {
        groups: Vec::with_capacity(rows.len()),
        committed_rows: 0,
        missing_actor: 0,
        missing_attribution: 0,
        missing_accounting_profile: 0,
    };
    for row in rows {
        let integer = |field| {
            row.i64(field).map_err(|error| {
                RuntimeError::internal_with_context("brain.event_counts serve ledger", error)
            })
        };
        let count = integer("served_targets")?;
        window.committed_rows += count;
        if window.committed_rows > limit {
            return Err(RuntimeError::InvalidInput(format!(
                "brain.event_counts serve ledger window exceeds {limit} committed rows; narrow since/until or select one actor"
            )));
        }

        let day = integer("utc_day")?;
        let date = DateTime::from_timestamp(day * SECONDS_PER_DAY, 0)
            .ok_or_else(|| RuntimeError::Internal("serve ledger UTC date is out of range".into()))?
            .date_naive()
            .to_string();
        let actor = row.text_or_none("served_to_actor").map(str::to_owned);
        let profile = row.text_or_none("accounting_profile_id").map(str::to_owned);
        let attribution = row.text_or_none("serve_attribution").map(str::to_owned);
        if actor.is_none() {
            window.missing_actor += count;
        }
        if attribution.is_none() {
            window.missing_attribution += count;
        }
        if profile.is_none() {
            window.missing_accounting_profile += count;
        }
        window.groups.push(ServeLedgerGroup {
            date,
            actor,
            profile,
            attribution,
            count,
        });
    }
    Ok(window)
}

pub(super) async fn serve_ledger_summary(
    runtime: &KhiveRuntime,
    token: &NamespaceToken,
    actors: &[String],
    since: i64,
    until: i64,
) -> Result<serde_json::Value, RuntimeError> {
    use serde_json::json;

    let window = read_serve_ledger_window(
        runtime,
        token,
        actors,
        since,
        until,
        SERVE_LEDGER_WINDOW_LIMIT,
    )
    .await?;
    let groups: Vec<_> = window
        .groups
        .into_iter()
        .map(|group| {
            let mut unknown_dimensions = Vec::new();
            if group.actor.is_none() {
                unknown_dimensions.push("served_to_actor");
            }
            if group.attribution.is_none() {
                unknown_dimensions.push("serve_attribution");
            }
            let mut value = json!({
                "date": group.date,
                "served_to_actor": group.actor,
                "accounting_profile_id": group.profile,
                "serve_attribution": group.attribution,
                "count": group.count,
            });
            if !unknown_dimensions.is_empty() {
                value["unknown_dimensions"] = json!(unknown_dimensions);
            }
            value
        })
        .collect();
    Ok(json!({
        "unit": "committed_recall_target_row",
        "window": {
            "since": crate::micros_to_iso(since),
            "until": crate::micros_to_iso(until),
        },
        "namespace": token.namespace().as_str(),
        "groups": groups,
        "coverage": {
            "committed_rows": window.committed_rows,
            "missing_actor_rows": window.missing_actor,
            "missing_attribution_rows": window.missing_attribution,
            "no_accounting_profile_rows": window.missing_accounting_profile,
            "returned_hit_coverage": "unknown",
            "returned_hit_count": null,
        },
    }))
}
