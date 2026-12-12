//! Keyed note pagination is distinct from the ordinary insertion-sequence walk.

use std::collections::HashSet;

use khive_runtime::{KhiveRuntime, MailboxView, NamespaceToken, RuntimeError};
use khive_storage::note::{
    FilterOp, Note, NoteFilter, NoteKeyCursor, NoteStatusSelector, PropertyFilter,
};
use khive_storage::{Direction, NeighborQuery, PageRequest, SqlValue};
use khive_types::EdgeRelation;
use serde_json::Value;
use uuid::Uuid;

use super::common::{
    normalize_entity_timestamps, parse_note_content, remap_note_status, to_json, ListParams,
};
use super::list::{add_list_limit_metadata, note_matches_list_filters, render_list_response};

pub(super) fn note_filter(p: &ListParams, kind: Option<&str>) -> Result<NoteFilter, RuntimeError> {
    fn timestamp(value: Option<&str>, name: &str) -> Result<Option<i64>, RuntimeError> {
        value
            .map(|value| {
                chrono::DateTime::parse_from_rfc3339(value)
                    .map(|time| time.timestamp_micros())
                    .map_err(|error| {
                        RuntimeError::InvalidInput(format!("{name} must be RFC 3339: {error}"))
                    })
            })
            .transpose()
    }
    if let Some(status) = p.status.as_deref() {
        if !matches!(
            status,
            "provisioning" | "pending" | "firing" | "fired" | "cancelled" | "missed" | "failed"
        ) {
            return Err(RuntimeError::InvalidInput(format!(
                "unknown scheduled_event status {status:?}; valid: provisioning | pending | firing | fired | cancelled | missed | failed"
            )));
        }
    }
    if p.created_by_actor
        .as_deref()
        .is_some_and(|actor| actor.trim().is_empty())
    {
        return Err(RuntimeError::InvalidInput(
            "created_by_actor must be a non-blank exact metadata value".into(),
        ));
    }
    // These predicates belong in SQL so every pagination mode counts only
    // matching rows. Creator metadata is a filter, never an authority source.
    let mut property_filters = Vec::new();
    for (path, value) in [
        ("$.status", p.status.as_deref()),
        ("$.created_by_actor", p.created_by_actor.as_deref()),
    ] {
        if let Some(value) = value {
            property_filters.push(PropertyFilter {
                json_path: path.into(),
                op: FilterOp::JsonTypeEq,
                value: SqlValue::Text("text".into()),
            });
            property_filters.push(PropertyFilter {
                json_path: path.into(),
                op: FilterOp::Eq,
                value: SqlValue::Text(value.into()),
            });
        }
    }
    Ok(NoteFilter {
        kind: kind.map(str::to_owned),
        note_status: p.note_status,
        property_filters,
        min_created_at: timestamp(p.created_after.as_deref(), "created_after")?,
        min_updated_at: timestamp(p.updated_after.as_deref(), "updated_after")?,
        tags: p.tags.clone().unwrap_or_default(),
        tag_mode: p.tag_mode.unwrap_or_default(),
        ..Default::default()
    }
    .with_default_note_status(NoteStatusSelector::Active))
}

// Keep every raw row in order for the scan counters and cursor boundaries.
pub(super) async fn note_page_matches<F>(
    runtime: &KhiveRuntime,
    token: &NamespaceToken,
    exclude_superseded: bool,
    page: Vec<Note>,
    matches: F,
) -> Result<impl Iterator<Item = (Note, bool)>, RuntimeError>
where
    F: Fn(&Note) -> bool,
{
    let matched = if exclude_superseded {
        khive_storage::ensure_request_read_active("list")?;
        let mut matched: Vec<_> = page.iter().map(&matches).collect();
        let ids: Vec<_> = page
            .iter()
            .zip(&matched)
            .filter_map(|(note, &matched)| matched.then_some(note.id))
            .collect();
        let superseded = superseded_note_ids(runtime, token, &ids).await?;
        for (note, matched) in page.iter().zip(&mut matched) {
            *matched = *matched && !superseded.contains(&note.id);
        }
        Some(matched)
    } else {
        None
    };
    Ok(page.into_iter().enumerate().map(move |(index, note)| {
        let matched = matched
            .as_ref()
            .map_or_else(|| matches(&note), |matched| matched[index]);
        (note, matched)
    }))
}

async fn superseded_note_ids(
    runtime: &KhiveRuntime,
    token: &NamespaceToken,
    ids: &[Uuid],
) -> Result<HashSet<Uuid>, RuntimeError> {
    let mut superseded = HashSet::new();
    if !ids.is_empty() {
        for namespace in token.visible_namespaces() {
            khive_storage::ensure_request_read_active("list")?;
            let namespace_token = token.with_namespace(namespace.clone());
            superseded.extend(
                runtime
                    .graph(&namespace_token)?
                    .batch_neighbors(
                        ids,
                        NeighborQuery {
                            direction: Direction::In,
                            relations: Some(vec![EdgeRelation::Supersedes]),
                            limit: Some(1),
                            min_weight: None,
                        },
                    )
                    .await?
                    .into_iter()
                    .map(|(candidate_id, _)| candidate_id),
            );
        }
    }
    khive_storage::ensure_request_read_active("list")?;
    Ok(superseded)
}

fn encode_cursor(cursor: &NoteKeyCursor) -> Result<String, RuntimeError> {
    Ok(format!(
        "nk1:{}",
        serde_json::to_string(cursor).map_err(|error| RuntimeError::Internal(error.to_string()))?
    ))
}

fn decode_cursor(raw: &str) -> Result<Option<NoteKeyCursor>, RuntimeError> {
    if raw.is_empty() {
        return Ok(None);
    }
    let invalid =
        || RuntimeError::InvalidInput("after must be a keyed note cursor returned by list".into());
    let cursor: NoteKeyCursor = serde_json::from_str(raw.strip_prefix("nk1:").ok_or_else(invalid)?)
        .map_err(|_| invalid())?;
    if cursor.key.len() > 512 || cursor.key.contains('\0') {
        return Err(invalid());
    }
    Ok(Some(cursor))
}

pub(super) async fn list_keyed_notes(
    runtime: &KhiveRuntime,
    token: &NamespaceToken,
    view: &MailboxView,
    p: &ListParams,
    filter: &NoteFilter,
    requested: u32,
    limit: u32,
) -> Result<Value, RuntimeError> {
    let filter = filter
        .clone()
        .with_default_note_status(NoteStatusSelector::Active);
    let prefix = p.key_prefix.as_deref().expect("keyed list has a prefix");
    if prefix.contains('\0') {
        return Err(RuntimeError::InvalidInput(
            "key_prefix cannot contain U+0000".into(),
        ));
    }
    if p.after_key.is_some() && (p.after.is_some() || p.offset.is_some()) {
        return Err(RuntimeError::InvalidInput(
            "after_key excludes after and offset".into(),
        ));
    }
    if limit == 0 {
        if p.offset.is_some() {
            // A zero-row page can only be complete if the population is empty,
            // and this path never asks. `true` is the answer that cannot be
            // read as "you have seen everything"; reporting `false` here would
            // reintroduce the defect in the one case where no row was examined
            // at all.
            return Ok(render_list_response(
                serde_json::json!([]),
                requested,
                limit,
                true,
            ));
        }
        return Err(RuntimeError::InvalidInput(
            "keyed cursor pagination requires a positive limit".into(),
        ));
    }
    let mut boundary = match p.after_key.as_deref() {
        Some(key) => Some(NoteKeyCursor::from(
            &runtime
                .get_note_by_key_in_scope(
                    token,
                    key,
                    filter.kind.as_deref(),
                    true,
                    filter.mailbox.as_ref(),
                )
                .await?,
        )),
        None => p.after.as_deref().map(decode_cursor).transpose()?.flatten(),
    };
    let mut collected = Vec::new();
    let mut skip = p.offset.unwrap_or_default();
    let mut scanned = 0u32;
    let mut last_scanned = None;
    const MAX_SCAN: u32 = 10_000;
    let raw_more = loop {
        let scan_limit = (MAX_SCAN - scanned).min(200);
        let (page, next) = runtime
            .notes_async(token)
            .await?
            .query_keyed_notes(
                token.namespace().as_str(),
                &filter,
                prefix,
                boundary.as_ref(),
                PageRequest {
                    limit: scan_limit,
                    offset: 0,
                },
            )
            .await?;
        let empty = page.is_empty();
        let rows = note_page_matches(runtime, token, p.exclude_superseded, page, |note| {
            note_matches_list_filters(note, p, token, view)
        })
        .await?;
        if empty {
            break false;
        }
        for (note, matched) in rows {
            scanned += 1;
            if view.permits_message_note(token, &note) {
                last_scanned = Some(NoteKeyCursor::from(&note));
            }
            if matched {
                if skip > 0 {
                    skip -= 1;
                } else {
                    collected.push(note);
                }
                if collected.len() > limit as usize {
                    break;
                }
            }
        }
        if collected.len() > limit as usize {
            break true;
        }
        let Some(next) = next else {
            break false;
        };
        if scanned >= MAX_SCAN {
            break true;
        }
        boundary = Some(next);
    };
    let more_matches = collected.len() > limit as usize;
    collected.truncate(limit as usize);
    let incomplete = raw_more && !more_matches && scanned >= MAX_SCAN;
    let next = if more_matches {
        collected.last().map(NoteKeyCursor::from)
    } else if incomplete {
        last_scanned
    } else {
        None
    };
    let notes = collected
        .iter()
        .map(|note| {
            to_json(note)
                .map(normalize_entity_timestamps)
                .map(remap_note_status)
                .and_then(|note| parse_note_content(note, p.parse_content))
        })
        .collect::<Result<Vec<_>, _>>()?;
    // `more_matches` is computed after the per-note filters run, which is the
    // only place it is correct: the store's page and the caller's page are not
    // the same set. `incomplete` means the scan stopped at its ceiling with
    // rows unexamined, which is also not a complete page.
    let has_more = more_matches || incomplete;
    let mut response = if p.offset.is_some() {
        render_list_response(to_json(&notes)?, requested, limit, has_more)
    } else {
        serde_json::json!({"notes": notes, "next_after": next.as_ref().map(encode_cursor).transpose()?})
    };
    add_list_limit_metadata(&mut response, requested, limit, has_more);
    if incomplete {
        response["scan_incomplete"] = Value::Bool(true);
    }
    Ok(response)
}
