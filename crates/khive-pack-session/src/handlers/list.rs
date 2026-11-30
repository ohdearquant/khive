//! `session.list` - list stored sessions, newest first.

use chrono::DateTime;
use serde_json::Value;

use khive_runtime::presentation::{project_row_fields, validate_projection_fields};
use khive_runtime::secret_gate::{mask_for_redaction_surface, RedactionSurface};
use khive_runtime::{KhiveRuntime, NamespaceToken, RuntimeError};
use khive_storage::note::{FilterOp, NoteFilter, PropertyFilter};
use khive_storage::types::{PageRequest, SqlValue};

use super::{deser, require_non_empty_if_present, to_session_summary, ListParams, ListResult};
use crate::vocab::{DEFAULT_LIMIT, MAX_LIMIT, SESSION_KIND};

const VERB: &str = "session.list";
const SESSION_PROJECTION_FIELDS: &[&str] = &[
    "id",
    "full_id",
    "kind",
    "title",
    "provider",
    "provider_session_id",
    "tags",
    "created_at",
    "updated_at",
    "namespace",
];

/// Round a parsed timestamp up to the nearest whole microsecond.
///
/// Storage records `created_at` at microsecond precision, but RFC 3339 permits
/// finer sub-microsecond fractions. Flooring (`timestamp_micros`) would let a
/// `since` value that falls strictly after a stored microsecond boundary still
/// match that boundary, silently admitting a session older than the requested
/// instant. Ceiling instead preserves the documented inclusive lower bound:
/// the resulting bound equals the boundary exactly when `since` lands on it,
/// and moves past it otherwise.
fn ceil_to_micros<Tz: chrono::TimeZone>(value: &DateTime<Tz>) -> i64 {
    let secs = value.timestamp();
    let subsec_nanos = i64::from(value.timestamp_subsec_nanos());
    secs * 1_000_000 + (subsec_nanos + 999) / 1000
}

pub(crate) async fn handle_list(
    runtime: &KhiveRuntime,
    token: &NamespaceToken,
    params: Value,
) -> Result<Value, RuntimeError> {
    let p: ListParams = deser(params)?;
    validate_projection_fields(VERB, p.fields.as_deref(), SESSION_PROJECTION_FIELDS)?;
    require_non_empty_if_present(&p.provider, "provider", VERB)?;
    require_non_empty_if_present(&p.agent_id, "agent_id", VERB)?;

    let limit = super::validate_limit(p.limit, DEFAULT_LIMIT, MAX_LIMIT).map_err(|l| {
        RuntimeError::InvalidInput(format!(
            "{VERB}: limit must be in 1..={MAX_LIMIT}; valid values: integers 1 through {MAX_LIMIT}; got {l}"
        ))
    })?;
    let offset = p.offset.unwrap_or(0) as u64;

    let mut property_filters = Vec::new();
    if let Some(provider) = &p.provider {
        property_filters.push(PropertyFilter {
            json_path: "$.provider".to_string(),
            op: FilterOp::Eq,
            value: SqlValue::Text(provider.clone()),
        });
    }
    if let Some(agent_id) = &p.agent_id {
        property_filters.push(PropertyFilter {
            json_path: "$.agent_id".to_string(),
            op: FilterOp::Eq,
            value: SqlValue::Text(agent_id.clone()),
        });
    }

    let min_created_at = p
        .since
        .as_deref()
        .map(|raw| DateTime::parse_from_rfc3339(raw).map(|value| ceil_to_micros(&value)))
        .transpose()
        .map_err(|_| {
            RuntimeError::InvalidInput(format!(
                "{VERB}: since must be an RFC 3339 timestamp; valid example: \
                 2026-01-01T00:00:00Z; got {:?}",
                mask_for_redaction_surface(
                    RedactionSurface::GateProbe,
                    p.since.as_deref().unwrap_or_default(),
                )
            ))
        })?;

    let filter = NoteFilter {
        kind: Some(SESSION_KIND.to_string()),
        property_filters,
        min_created_at,
        ..Default::default()
    }
    .with_default_note_status(khive_storage::note::NoteStatusSelector::Active);

    let core = runtime.core();
    let page = core
        .notes(token)?
        .query_notes_filtered(
            token.namespace().as_str(),
            &filter,
            PageRequest { offset, limit },
        )
        .await?;

    let sessions: Vec<_> = page.items.iter().map(to_session_summary).collect();
    let result = ListResult {
        ok: true,
        count: sessions.len(),
        sessions,
        total: page.total,
        limit,
        offset,
    };
    let mut result = serde_json::to_value(result).expect("ListResult serializes");
    if let (Some(fields), Some(rows)) = (
        p.fields.as_deref(),
        result.get_mut("sessions").and_then(Value::as_array_mut),
    ) {
        for row in rows {
            *row = project_row_fields(std::mem::take(row), Some(fields), &[]);
        }
    }
    Ok(result)
}

#[cfg(test)]
#[path = "list_tests.rs"]
mod tests;

#[cfg(test)]
mod archive_visibility_tests {
    use super::*;

    #[tokio::test]
    async fn session_active_default_shapes_items_total_and_offsets() {
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            let runtime = KhiveRuntime::memory().unwrap();
            let token = runtime.authorize(khive_runtime::Namespace::local()).unwrap();
            let mut active_ids = Vec::new();
            for (index, status) in ["archived", "active", "archived", "active"].into_iter().enumerate() {
                let mut note = khive_storage::note::Note::new("local", SESSION_KIND, "session archive fixture");
                note.status = status.into();
                note.created_at = 40 - index as i64 * 10;
                note.updated_at = note.created_at;
                note.properties = Some(serde_json::json!({"provider": "fixture-provider", "agent_id": "fixture-agent"}));
                if status == "active" { active_ids.push(note.id.to_string()); }
                runtime.core().notes(&token).unwrap().upsert_note(note).await.unwrap();
            }
            for offset in [0usize, 1] {
                let result = handle_list(&runtime, &token, serde_json::json!({
                    "limit": 1, "offset": offset, "provider": "fixture-provider", "agent_id": "fixture-agent",
                })).await.unwrap();
                assert_eq!(result["count"], 1);
                assert_eq!(result["sessions"][0]["full_id"], active_ids[offset], "session list must default active before offset");
                assert_eq!(result["total"], 2, "counted population must use the same active predicate");
            }
        }).await.expect("bounded actual session list regression");
    }
}
