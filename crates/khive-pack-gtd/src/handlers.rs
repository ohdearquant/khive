//! Verb handlers for the GTD pack.
//!
//! Each handler: deserialize params from Value → validate → mutate via runtime
//! → serialize a stable response shape (`id` short hex + `full_id` UUID).
//!
//! FILE SIZE JUSTIFICATION: The task-lifecycle verb handlers (`assign`, `next`, `complete`,
//! `tasks`, `transition`; the read-only `census` lives in `census.rs`) share internal helpers (`load_task`, `atomic_gtd_transition`,
//! `ensure_audit_schema`, `write_audit_record_with_status`) that access `pub(crate)` symbols and
//! must stay co-located to avoid circular imports within the crate. Splitting by verb
//! would require either making those helpers `pub` (which widens the API surface) or
//! duplicating them. The file is reviewed against this invariant at each significant
//! change; see docs/design.md for the GTD lifecycle contract.

use std::any::Any;
use std::str::FromStr;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

use khive_runtime::gtd_audit::{
    gtd_writer_failure, note_gtd_no_change, prepare_gtd_write, GtdNoChange, GtdWrite,
};
use khive_runtime::note_write::GtdAssignment;
use khive_runtime::presentation::{project_row_fields, validate_projection_fields};
use khive_runtime::secret_gate::{mask_for_redaction_surface, RedactionSurface};
use khive_runtime::time_anchor::anchor_date_to_earliest_instant;
use khive_runtime::{micros_to_iso, KhiveRuntime, NamespaceToken, Resolved, RuntimeError};
use khive_storage::note::{FilterOp, NoteFilter, NoteTagMode, PropertyFilter};
use khive_storage::types::{LimitReport, PageRequest, SqlStatement, SqlValue};
use khive_storage::{SqlAccess, SqlDialect};
use khive_types::{Details, KhiveError};

use crate::queries::{adapt_prepared_gtd_event, select, statement_labeled, Query};
use crate::schema::{
    allowed_transitions, can_transition, is_terminal, is_valid_priority, is_valid_status,
    normalize_status, TASK_LIFECYCLE_HELP, TASK_STATUSES,
};
use crate::GtdPack;

const TASK_PROJECTION_FIELDS: &[&str] = &[
    "id",
    "full_id",
    "kind",
    "title",
    "status",
    "priority",
    "assignee",
    "due",
    "due_timezone",
    "context_entity_id",
    "namespace",
    "created_at",
    "updated_at",
    "properties",
    "dependency_state",
    "actionable",
    "blocked_by",
    "tags",
    "depends_on",
    "completed_at",
    "result",
    "duplicate_of",
];
const TASK_PROPERTY_ALIASES: &[&str] = &[
    "tags",
    "depends_on",
    "completed_at",
    "result",
    "duplicate_of",
];

fn idempotency_conflict(key: &str, existing_id: Uuid, content_matches: bool) -> RuntimeError {
    note_gtd_no_change(GtdNoChange::RefusedAfterHandler);
    let key = mask_for_redaction_surface(RedactionSurface::GateProbe, key);
    let field = if content_matches {
        "revisit date"
    } else {
        "content"
    };
    KhiveError::conflict(format!(
        "idempotency_key_conflict: key {key:?} already exists; stored {field} differs (existing task {existing_id})"
    ))
    .with_details(Details::new_owned([
        ("reason", "idempotency_key_conflict".into()),
        ("key", key.into_owned()),
        ("existing_id", existing_id.to_string()),
    ]))
    .into()
}

// ── lifecycle audit schema ────────────────────────────────────────────────────

/// Ensure `gtd_lifecycle_audit` and its index exist on the given runtime.
///
/// Idempotent (`CREATE TABLE IF NOT EXISTS`). Called by each real `transition`
/// or `complete` and once before the first accepted `repair` application in a
/// request; never gated by a `OnceLock` (fresh in-memory runtimes each need
/// their own bootstrap).
/// Logs a warning and continues if the DDL fails (e.g. read-only replica).
/// Lifecycle audit remains best-effort; repair's mandatory audit insert fails
/// its atomic commit if the schema is unavailable. `pub`: also called from
/// `kkernel`'s ADR-099 `--atomic` seam. See
/// `docs/api/lifecycle-audit.md#ensure_audit_schema--why-per-call-not-oncelock`.
pub async fn ensure_audit_schema(runtime: &KhiveRuntime) {
    ensure_audit_schema_with_sql(runtime.sql().as_ref()).await;
}

/// Ensure `gtd_lifecycle_audit` and its index exist on `sql`, using its SQL dialect.
pub async fn ensure_audit_schema_with_sql(sql: &dyn SqlAccess) {
    let dialect = sql.dialect();
    let Ok(mut w) = sql.writer().await else {
        tracing::warn!("gtd: failed to acquire SQL writer for audit schema (non-fatal)");
        return;
    };
    for query in [
        Query::TaskLifecycleAuditDdl,
        Query::TaskLifecycleAuditNoteIndex,
    ] {
        let stmt = select(query, dialect);
        if let Err(e) = w.execute_script(stmt.into_owned()).await {
            tracing::warn!(
                error = %e,
                query = query.name(),
                "gtd: failed to apply lifecycle_audit schema stmt (non-fatal)"
            );
        }
    }

    // `CREATE TABLE IF NOT EXISTS` above is a no-op on databases that already
    // have `gtd_lifecycle_audit` from before the `namespace` column existed.
    // Guard-check and upgrade those tables in place so the audit writer's
    // `INSERT ... namespace` doesn't silently fail on legacy schemas.
    let rows = match w
        .query_all(statement_labeled(
            Query::TaskLifecycleAuditTableInfo,
            dialect,
            vec![],
            "gtd_audit_schema_info",
        ))
        .await
    {
        Ok(rows) => rows,
        Err(e) => {
            tracing::warn!(error = %e, "gtd: failed to inspect lifecycle_audit schema (non-fatal)");
            return;
        }
    };

    let has_namespace = rows
        .iter()
        .any(|row| matches!(row.get("name"), Some(SqlValue::Text(name)) if name == "namespace"));

    if !has_namespace {
        if let Err(e) = w
            .execute_script(select(Query::TaskLifecycleAuditAddNamespace, dialect).into_owned())
            .await
        {
            tracing::warn!(
                error = %e,
                "gtd: failed to add lifecycle_audit.namespace column (non-fatal)"
            );
        }
    }
}

/// Append one row to `gtd_lifecycle_audit`, preserving the original public
/// unit-returning API.
///
/// Best-effort failures remain logged and swallowed for compatibility. New
/// lifecycle response builders call [`write_audit_record_with_status`] when
/// they need to expose degradation to the caller.
pub async fn write_audit_record(
    runtime: &KhiveRuntime,
    note_id: Uuid,
    from: &str,
    to: &str,
    transition_note: Option<&str>,
    namespace: &str,
) {
    let _ = write_audit_record_with_status(runtime, note_id, from, to, transition_note, namespace)
        .await;
}

/// Append one lifecycle-audit row and report whether it persisted.
///
/// The task mutation has already committed, so failure remains non-fatal;
/// callers use the boolean to expose that degraded side effect without
/// changing [`write_audit_record`]'s public return contract.
pub async fn write_audit_record_with_status(
    runtime: &KhiveRuntime,
    note_id: Uuid,
    from: &str,
    to: &str,
    transition_note: Option<&str>,
    namespace: &str,
) -> bool {
    write_audit_record_with_sql(
        runtime.sql().as_ref(),
        note_id,
        from,
        to,
        transition_note,
        namespace,
    )
    .await
}

/// Append one lifecycle-audit row through `sql` and report whether it persisted.
pub async fn write_audit_record_with_sql(
    sql: &dyn SqlAccess,
    note_id: Uuid,
    from: &str,
    to: &str,
    transition_note: Option<&str>,
    namespace: &str,
) -> bool {
    let now = Utc::now().timestamp_micros();
    let stmt = statement_labeled(
        Query::TaskLifecycleAuditInsert,
        sql.dialect(),
        vec![
            SqlValue::Text(note_id.as_hyphenated().to_string()),
            SqlValue::Text(from.to_string()),
            SqlValue::Text(to.to_string()),
            match transition_note {
                Some(n) => SqlValue::Text(n.to_string()),
                None => SqlValue::Null,
            },
            SqlValue::Integer(now),
            SqlValue::Text(namespace.to_string()),
        ],
        "gtd_audit",
    );
    match sql.writer().await {
        Ok(mut w) => match w.execute(stmt).await {
            Ok(affected) if affected > 0 => true,
            Ok(_) => {
                tracing::warn!(
                    note_id = %note_id,
                    from,
                    to,
                    "gtd: audit insert affected no rows (non-fatal)"
                );
                false
            }
            Err(e) => {
                tracing::warn!(
                    note_id = %note_id,
                    from,
                    to,
                    error = %e,
                    "gtd: audit write failed (non-fatal)"
                );
                false
            }
        },
        Err(e) => {
            tracing::warn!(
                note_id = %note_id,
                error = %e,
                "gtd: failed to acquire SQL writer for audit write (non-fatal)"
            );
            false
        }
    }
}

// ── param structs ────────────────────────────────────────────────────────────

// ue-errors C1 (cross-pack): deny_unknown_fields so typo kwargs are rejected
// at deserialization rather than silently dropped.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AssignParams {
    title: String,
    /// Optional namespace-scoped replay key for this task create.
    #[serde(default)]
    idempotency_key: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    assignee: Option<String>,
    #[serde(default)]
    priority: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    revisit_at: Option<String>,
    #[serde(default)]
    due: Option<String>,
    /// IANA zone the date-only `due` anchors in; absent means the configured
    /// display timezone. Both task entry points read it, or the two would
    /// disagree about which zone a deadline means.
    #[serde(default)]
    timezone: Option<String>,
    #[serde(default)]
    start: Option<String>,
    #[serde(default)]
    end: Option<String>,
    #[serde(default)]
    depends_on: Option<Vec<String>>,
    #[serde(default)]
    context_entity_id: Option<String>,
    #[serde(default)]
    tags: Option<Vec<String>>,
    #[serde(default)]
    properties: Option<Value>,
}

/// The task fields `gtd.assign` takes as parameters. Inside `properties` each
/// would be a second spelling of one field, so the verb refuses it there.
const ASSIGN_PARAMETER_FIELDS: &[&str] = &[
    "description",
    "assignee",
    "priority",
    "status",
    "due",
    "revisit_at",
    "timezone",
    "start",
    "end",
    "depends_on",
    "context_entity_id",
    "tags",
];

/// The caller's `gtd.assign` properties as the stored property object, refusing
/// a task field the verb takes as a parameter and a reserved key.
fn assign_properties(properties: Option<Value>) -> Result<Value, RuntimeError> {
    let properties = match properties {
        None | Some(Value::Null) => return Ok(json!({})),
        Some(Value::Object(properties)) => properties,
        Some(other) => {
            return Err(RuntimeError::InvalidInput(format!(
                "properties must be an object or null; got {}",
                mask_for_redaction_surface(RedactionSurface::GateProbe, &other.to_string())
            )))
        }
    };
    if let Some(field) = ASSIGN_PARAMETER_FIELDS
        .iter()
        .find(|field| properties.contains_key(**field))
    {
        return Err(RuntimeError::InvalidInput(format!(
            "properties.{field} is a gtd.assign parameter; pass it as {field}"
        )));
    }
    let properties = Value::Object(properties);
    khive_runtime::secret_gate::reject_reserved_secret_gate_property(Some(&properties))?;
    Ok(properties)
}

/// Whether a stored task carries every property a replayed `gtd.assign` supplies,
/// with the same value.
fn holds_supplied_properties(stored: Option<&Value>, supplied: &Value) -> bool {
    let Some(supplied) = supplied.as_object() else {
        return true;
    };
    supplied
        .iter()
        .all(|(key, value)| stored.and_then(|stored| stored.get(key)) == Some(value))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NextParams {
    #[serde(default)]
    fields: Option<Vec<String>>,
    #[serde(default)]
    limit: Option<u32>,
    #[serde(default)]
    assignee: Option<String>,
    #[serde(default)]
    include_blocked: Option<bool>,
    #[serde(default)]
    paged: bool,
    #[serde(default)]
    include_total: bool,
    #[serde(default)]
    offset: Option<u32>,
}

/// `handle_complete`'s deserialization target. `pub` with private fields:
/// `kkernel`'s ADR-099 `--atomic` validation seam reuses this exact struct to
/// validate `gtd.complete` args, needing only the `Result<_, _>` outcome. See
/// `docs/api/lifecycle-audit.md#completeparams--transitionparams--pub-structs-private-fields`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompleteParams {
    id: String,
    #[serde(default)]
    result: Option<String>,
    /// Honors `status` param — accepts "done" (default) or "cancelled".
    /// Silently ignoring an explicit status arg is the worst outcome for callers
    /// who follow the MCP server hint "complete() defaults to 'done'; pass
    /// status='cancelled' for cancellation."
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    ignore_dependencies: bool,
    #[serde(default)]
    duplicate_of: Option<String>,
}

/// Validates the target terminal status for `complete()`.
/// Returns the canonical target (`"done"` or `"cancelled"`) or an error.
fn complete_target_status(status: Option<&str>) -> Result<&'static str, RuntimeError> {
    match status {
        None | Some("done") => Ok("done"),
        Some("cancelled") => Ok("cancelled"),
        Some(other) => Err(RuntimeError::InvalidInput(format!(
            "complete: status must be \"done\" or \"cancelled\"; got {:?}",
            mask_for_redaction_surface(RedactionSurface::GateProbe, other)
        ))),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TasksParams {
    #[serde(default)]
    fields: Option<Vec<String>>,
    #[serde(default)]
    compact: bool,
    #[serde(default)]
    revisit_due: bool,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    assignee: Option<String>,
    #[serde(default)]
    priority: Option<String>,
    #[serde(default)]
    tags: Option<Vec<String>>,
    #[serde(default)]
    tag_mode: Option<NoteTagMode>,
    #[serde(default)]
    context_entity_id: Option<String>,
    #[serde(default)]
    limit: Option<u32>,
    #[serde(default)]
    offset: Option<u32>,
    #[serde(default)]
    duplicate_of: Option<String>,
    #[serde(default)]
    paged: bool,
    #[serde(default)]
    include_total: bool,
}

/// ADR-099 B3: `pub` for the same reason as `CompleteParams` above —
/// reused by the atomic seam to validate `gtd.transition` args.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransitionParams {
    id: String,
    status: String,
    #[serde(default)]
    note: Option<String>,
    #[serde(default, deserialize_with = "crate::revisit::supplied_date")]
    revisit_at: Option<Value>,
    #[serde(default)]
    ignore_dependencies: bool,
    #[serde(default)]
    duplicate_of: Option<String>,
    #[serde(default)]
    expected_version: Option<i64>,
}

#[path = "duplicate.rs"]
pub mod duplicate;

// ── helpers ──────────────────────────────────────────────────────────────────

use khive_runtime::deser_params as deser;

/// #2679: merge the shared `khive_storage::types::LimitReport`
/// (`requested_limit`, `effective_limit`, `limit_clamped = requested >
/// effective`) into an already-built object response — the exact idiom
/// `khive-pack-kg`'s `graph.rs::handle_neighbors` and `proposal.rs` already
/// use to merge the same struct, reused here instead of a second spelling of
/// the same three fields. `response` must already be a JSON object;
/// `handle_next`/`handle_tasks` only call this after deciding to wrap their
/// normally-bare-array result because a clamp fired, so the object is
/// freshly built here and the `expect` documents that invariant rather than
/// guarding a real caller error.
fn insert_limit_report(response: &mut Value, requested: u32, effective: u32) {
    if let Some(fields) = LimitReport::new(requested, effective).value().as_object() {
        response
            .as_object_mut()
            .expect("insert_limit_report requires an object response")
            .extend(fields.clone());
    }
}

fn check_page_options(paged: bool, include_total: bool) -> Result<(), RuntimeError> {
    if include_total && !paged {
        return Err(RuntimeError::InvalidInput(
            "include_total=true requires paged=true".into(),
        ));
    }
    Ok(())
}

fn task_page(
    items: Vec<Value>,
    offset: u32,
    has_more: bool,
    total: Option<u64>,
    requested_limit: u32,
    limit: u32,
) -> Value {
    let next_offset = has_more.then(|| u64::from(offset) + items.len() as u64);
    let mut response = json!({"items": items, "has_more": has_more, "next_offset": next_offset});
    if let Some(total) = total {
        response["total"] = json!(total);
    }
    if requested_limit > limit {
        insert_limit_report(&mut response, requested_limit, limit);
    }
    response
}

pub(crate) fn short_id(uuid: Uuid) -> String {
    uuid.as_hyphenated().to_string().chars().take(8).collect()
}

/// Rename an accepted parameter-name alias to its canonical name.
///
/// Callers repeatedly send the sibling verb's spelling (`gtd.transition(to=)`,
/// `gtd.assign(content=, to=)`, `gtd.complete(note=)`). The rename runs before the
/// strict parameter struct is deserialized, so the struct keeps refusing every
/// other unknown field exactly as before and its field list stays the schema.
/// Supplying both spellings is refused even when the values agree, so a call has
/// one reading; an explicit `null` counts as supplied. A non-object payload is
/// left for the struct's own refusal.
fn fold_alias(params: &mut Value, canonical: &str, alias: &str) -> Result<(), RuntimeError> {
    let Some(map) = params.as_object_mut() else {
        return Ok(());
    };
    if map.contains_key(canonical) && map.contains_key(alias) {
        return Err(RuntimeError::InvalidInput(format!(
            "`{alias}` is an alias for `{canonical}`; supply only one of the two, \
             even when the values agree"
        )));
    }
    if let Some(value) = map.remove(alias) {
        map.insert(canonical.to_string(), value);
    }
    Ok(())
}

/// Resolve a task-create reference as a full UUID or 8+ hex prefix.
/// Prefix lookup stays scoped to the caller's primary namespace per ADR-016;
/// task creation applies its primary-namespace mutation checks after this
/// resolution. Lifecycle by-ID operations use the private
/// `resolve_lifecycle_uuid` helper
/// instead.
pub async fn resolve_uuid(
    s: &str,
    runtime: &KhiveRuntime,
    token: &NamespaceToken,
) -> Result<Uuid, RuntimeError> {
    if let Ok(uuid) = Uuid::from_str(s) {
        return Ok(uuid);
    }
    if s.len() >= 8 && s.chars().all(|c| c.is_ascii_hexdigit()) {
        return match runtime.resolve_prefix(token, s).await? {
            Some(uuid) => Ok(uuid),
            None => Err(RuntimeError::InvalidInput(format!(
                "no record matches prefix: {s:?}"
            ))),
        };
    }
    Err(RuntimeError::InvalidInput(format!(
        "invalid UUID (expected full UUID or 8+ hex prefix): {:?}",
        mask_for_redaction_surface(RedactionSurface::GateProbe, s)
    )))
}

/// Resolve a lifecycle verb's by-ID reference without a namespace filter.
/// `gtd.transition` and `gtd.complete` follow ADR-007's global by-ID contract
/// for both full UUIDs and short prefixes.
async fn resolve_lifecycle_uuid(s: &str, runtime: &KhiveRuntime) -> Result<Uuid, RuntimeError> {
    if let Ok(uuid) = Uuid::from_str(s) {
        return Ok(uuid);
    }
    if s.len() >= 8 && s.chars().all(|c| c.is_ascii_hexdigit()) {
        return match runtime.resolve_prefix_unfiltered(s).await? {
            Some(uuid) => Ok(uuid),
            None => Err(RuntimeError::InvalidInput(format!(
                "no record matches prefix: {s:?}"
            ))),
        };
    }
    Err(RuntimeError::InvalidInput(format!(
        "invalid UUID (expected full UUID or 8+ hex prefix): {:?}",
        mask_for_redaction_surface(RedactionSurface::GateProbe, s)
    )))
}

/// Validate `context_entity_id`: must be a full UUID that resolves to a KG entity.
/// Rejects short prefixes intentionally — prefix resolution would silently canonicalize
/// a field meant to preserve an explicit, stable KG entity ID.
///
/// `pub(crate)` so `task_create::prepare_task_create` (#625/#626 unification)
/// can share this resolver between `gtd.assign` and the generic
/// `create(kind="note", note_kind="task")` path.
pub(crate) async fn resolve_context_entity_id(
    raw: &str,
    runtime: &KhiveRuntime,
    token: &NamespaceToken,
) -> Result<Uuid, RuntimeError> {
    let uuid = Uuid::from_str(raw).map_err(|_| {
        RuntimeError::InvalidInput(format!(
            "context_entity_id must be a full UUID because a short prefix would require a \
             primary-namespace resolution and this field stores an explicit stable entity \
             reference; got {:?}",
            mask_for_redaction_surface(RedactionSurface::GateProbe, raw)
        ))
    })?;

    // ADR-019 Amendment 12: check the caller's full context read set before
    // exposing the substrate; an explicit write namespace does not narrow it.
    let unreadable =
        || RuntimeError::NotFound(format!("context_entity_id {uuid} is not a readable entity"));
    let resolved = runtime.resolve_edge_endpoint(token, uuid).await?;
    let namespace = match &resolved {
        Some(Resolved::Entity(entity)) => Some(entity.namespace.as_str()),
        Some(Resolved::Note(note)) => Some(note.namespace.as_str()),
        Some(Resolved::Event(event)) => Some(event.namespace.as_str()),
        Some(Resolved::PackRecord { data, .. }) => data.get("namespace").and_then(Value::as_str),
        None => None,
    };
    let readable = namespace.is_some_and(|namespace| {
        namespace == token.namespace().as_str()
            || token
                .visible_namespaces()
                .iter()
                .chain(token.default_visible_namespaces())
                .any(|visible| visible.as_str() == namespace)
    });
    if !readable {
        return Err(unreadable());
    }
    match resolved {
        Some(Resolved::Entity(entity))
            if entity.deleted_at.is_none() && entity.merged_into.is_none() =>
        {
            Ok(uuid)
        }
        Some(Resolved::Entity(_)) => Err(unreadable()),
        Some(Resolved::Note(n)) => Err(RuntimeError::InvalidInput(format!(
            "context_entity_id {uuid} must reference a KG entity; got note kind {:?}",
            n.kind
        ))),
        Some(Resolved::Event(_)) => Err(RuntimeError::InvalidInput(format!(
            "context_entity_id {uuid} must reference a KG entity; got event"
        ))),
        Some(Resolved::PackRecord { pack, kind, .. }) => Err(RuntimeError::InvalidInput(format!(
            "context_entity_id {uuid} must reference a KG entity; got pack-private record \
             (pack={pack:?}, kind={kind:?})"
        ))),
        None => Err(unreadable()),
    }
}

/// Status a task is treated as when the `status` property is missing or not a string.
/// Property filters that select this value must use `FilterOp::TextEqOrNonText`
/// (not plain `Eq`) so their SQL predicate mirrors [`task_status`]'s exact
/// `CASE` semantics for absent, JSON-null, and non-text legacy values.
pub(crate) const DEFAULT_STATUS: &str = "inbox";

/// Priority projected when the `priority` property is missing or non-text.
/// An explicit default-priority filter uses `FilterOp::TextEqOrNonText` to
/// match that fallback; empty and unknown strings retain their stored values.
pub(crate) const DEFAULT_PRIORITY: &str = "p2";

/// Status used internally on a task. Defaults to "inbox" when missing or non-string.
fn task_status(props: Option<&Value>) -> String {
    props
        .and_then(|p| p.get("status"))
        .and_then(|v| v.as_str())
        .unwrap_or(DEFAULT_STATUS)
        .to_string()
}

/// Produce a lifecycle-write revision that is strictly newer than the exact
/// note snapshot used to make the transition decision. `updated_at` is the
/// optimistic-concurrency revision for task notes, so equality would let two
/// independently prepared writes appear to share one revision.
pub(crate) fn next_lifecycle_updated_at(snapshot_updated_at: i64) -> Result<i64, RuntimeError> {
    let minimum = snapshot_updated_at.checked_add(1).ok_or_else(|| {
        RuntimeError::Internal(
            "task updated_at is already at i64::MAX and cannot advance".to_string(),
        )
    })?;
    Ok(Utc::now().timestamp_micros().max(minimum))
}

/// A lifecycle call that named a task version the task no longer has.
fn version_conflict(expected: i64, current: i64) -> RuntimeError {
    khive_runtime::note_write::NoteWriteConflict::Version { expected, current }
        .into_error()
        .into()
}

fn lifecycle_write_conflict(
    operation: &str,
    note_id: Uuid,
    expected_status: &str,
    actual_status: &str,
    duplicate_of: Option<Uuid>,
) -> RuntimeError {
    if is_terminal(actual_status) {
        RuntimeError::InvalidInput(format!(
            "task {} is in terminal state {actual_status:?}; no further transitions allowed",
            short_id(note_id)
        ))
    } else if actual_status != expected_status {
        RuntimeError::InvalidInput(format!(
            "{operation}: task {} changed from expected state {expected_status:?} to \
             {actual_status:?}; retry with fresh state",
            short_id(note_id)
        ))
    } else if let Some(partner) = duplicate_of {
        // The partner guard shares the write's predicate, so a zero-row write with the
        // source still in its decided state may mean the partner is gone instead.
        RuntimeError::InvalidInput(format!(
            "{operation}: nothing was written; task {} changed after the lifecycle decision \
             while remaining in state {actual_status:?}, or duplicate partner {} is no longer \
             a live task; retry with fresh state",
            short_id(note_id),
            short_id(partner)
        ))
    } else {
        RuntimeError::InvalidInput(format!(
            "{operation}: task {} changed after the lifecycle decision while remaining in \
             state {actual_status:?}; retry with fresh state",
            short_id(note_id)
        ))
    }
}

/// Priority rank used for sorting actionable tasks (lower = higher priority).
/// Unknown / missing priorities sort to "p2" so they don't dominate p0/p1.
fn priority_rank(props: Option<&Value>) -> u8 {
    let raw = props
        .and_then(|p| p.get("priority"))
        .and_then(|v| v.as_str())
        .unwrap_or(DEFAULT_PRIORITY)
        .to_ascii_lowercase();
    match raw.as_str() {
        "p0" => 0,
        "p1" => 1,
        "p2" => 2,
        "p3" => 3,
        _ => 2,
    }
}

fn task_title(note: &khive_storage::note::Note) -> String {
    note.name
        .clone()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| format!("[{}]", note.kind.as_str()))
}

fn render_compact_task(note: &khive_storage::note::Note) -> Value {
    let props = note.properties.as_ref();
    let field = |name| props.and_then(|props| props.get(name));
    json!({
        "id": short_id(note.id),
        "title": task_title(note),
        "status": task_status(props),
        "priority": field("priority").and_then(Value::as_str).unwrap_or(DEFAULT_PRIORITY),
        "assignee": field("assignee"),
        "tags": field("tags").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default(),
        "updated_at": ts_to_rfc(note.updated_at),
        "description_length": field("description").and_then(Value::as_str).map_or(0, str::len),
    })
}

/// Build the response object for any task-shaped operation.
///
/// `pub` (widened from private, ADR-099 B3): the
/// `--atomic` seam in `kkernel` reuses this exact renderer, post-commit, to
/// build the `result` payload for a committed `gtd.transition`/`gtd.complete`
/// op — matching `handle_transition`/`handle_complete`'s response shape
/// field-for-field without a duplicated renderer.
pub fn render_task(note: &khive_storage::note::Note) -> Value {
    let props = note.properties.clone().unwrap_or(json!({}));
    let title = task_title(note);
    let status = props
        .get("status")
        .and_then(|v| v.as_str())
        .unwrap_or(DEFAULT_STATUS)
        .to_string();
    let priority = props
        .get("priority")
        .and_then(|v| v.as_str())
        .unwrap_or(DEFAULT_PRIORITY)
        .to_string();
    let assignee = props.get("assignee").cloned().unwrap_or(Value::Null);
    let due = props.get("due").cloned().unwrap_or(Value::Null);
    // The zone the deadline was anchored in travels with the deadline. Storing it
    // and not projecting it would leave a reader with the same unreadable instant
    // the argument exists to fix, so the write path and this projection have to
    // agree or neither is worth having.
    let due_timezone = props.get("due_timezone").cloned().unwrap_or(Value::Null);
    let context_entity_id = props
        .get("context_entity_id")
        .cloned()
        .unwrap_or(Value::Null);
    let uuid_str = note.id.as_hyphenated().to_string();
    json!({
        "id": short_id(note.id),
        "full_id": uuid_str,
        "kind": "task",
        "title": title,
        "status": status,
        "priority": priority,
        "assignee": assignee,
        "due": due,
        "due_timezone": due_timezone,
        "context_entity_id": context_entity_id,
        "namespace": note.namespace,
        "created_at": ts_to_rfc(note.created_at),
        "updated_at": ts_to_rfc(note.updated_at),
        "properties": props,
    })
}

/// Parse a user-supplied due-date string as an ISO-8601 / RFC 3339 timestamp.
///
/// Accepts full RFC 3339 (e.g. `2026-06-01T00:00:00Z`) — normalized to UTC and
/// otherwise unaffected by `tz` — or date-only (e.g. `2026-06-01`), which
/// resolves to the earliest instant that belongs to that calendar date in
/// `tz` (ADR-169 D1). Returns the canonical RFC 3339 string stored in
/// `properties.due`, in `tz`'s offset spelling for the date-only case
/// (ADR-169 D5) — the value remains a single absolute instant; the offset
/// records which calendar the date was anchored in.
pub(crate) fn parse_due(value: &str, tz: Tz) -> Result<String, RuntimeError> {
    // Try full RFC 3339 / ISO-8601 with time zone first. Already carries an
    // explicit offset or `Z`, so it is unaffected by `tz` and keeps its
    // existing UTC normalization.
    if let Ok(dt) = DateTime::parse_from_rfc3339(value) {
        return Ok(dt.with_timezone(&Utc).to_rfc3339());
    }
    // Fallback: try date-only "YYYY-MM-DD".
    if let Ok(date) = chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d") {
        // `%Y` accepts the full signed year range chrono can represent, so a
        // caller can name a date whose anchor window runs off the end of
        // `NaiveDateTime`. The resolver absorbs that by clamping, on the one
        // branch that needs the window, and is total over every date `%Y` can
        // produce; it declines only when the zone genuinely has no instant
        // carrying the date. A range check here would ask a question only that
        // one branch needs, and so would reject dates the resolver answers
        // correctly.
        return anchor_date_to_earliest_instant(date, tz)
            .map(|dt| dt.to_rfc3339())
            .ok_or_else(|| {
                RuntimeError::InvalidInput(format!(
                    "due date {date} does not exist in the configured display timezone {tz} \
                     (no representable instant carries that local date); got {value:?}"
                ))
            });
    }
    Err(RuntimeError::InvalidInput(format!(
        "due must be ISO-8601 (e.g., 2026-06-01T00:00:00Z or 2026-06-01); got {:?}",
        mask_for_redaction_surface(RedactionSurface::GateProbe, value)
    )))
}

#[cfg(test)]
#[path = "handlers_parse_due_tests.rs"]
mod parse_due_tests;

fn ts_to_rfc(micros: i64) -> String {
    micros_to_iso(micros)
}

/// Safety cap on matching rows [`fetch_all_matching_tasks`] will accept in a
/// single snapshot query before refusing the request outright. A query
/// matching more than this many rows is rejected before any priority sort
/// runs — sorting a partial candidate set can hide an older, higher-priority
/// task that fell outside the scan window.
const TASK_SCAN_MAX_ROWS: u32 = 20_000;

/// Fetches every `task` note matching `property_filters` in one bounded
/// snapshot query (not a fixed-size unfiltered window — issue #772/#825).
/// Returns `Err(InvalidInput)` rather than a possibly-truncated result if
/// more than `TASK_SCAN_MAX_ROWS` rows match. See
/// `docs/api/task-query.md#fetch_all_matching_tasks--bounded-single-snapshot-scan-issue-772-825`.
async fn fetch_all_matching_tasks(
    runtime: &KhiveRuntime,
    token: &NamespaceToken,
    property_filters: Vec<PropertyFilter>,
) -> Result<Vec<khive_storage::note::Note>, RuntimeError> {
    let namespaces = if token.visible_namespaces().len() > 1 {
        token
            .visible_namespaces()
            .iter()
            .map(|ns| ns.as_str().to_owned())
            .collect()
    } else {
        Vec::new()
    };
    let filter = NoteFilter {
        kind: Some("task".to_string()),
        property_filters,
        namespaces,
        ..Default::default()
    }
    .with_default_note_status(khive_storage::note::NoteStatusSelector::Active);
    let store = runtime.notes_async(token).await?;

    let notes = store
        .query_notes_filtered_bounded(token.namespace().as_str(), &filter, TASK_SCAN_MAX_ROWS)
        .await
        .map_err(|e| RuntimeError::Internal(format!("query_notes_filtered_bounded: {e}")))?;

    if notes.len() as u32 > TASK_SCAN_MAX_ROWS {
        return Err(RuntimeError::InvalidInput(format!(
            "gtd: more than {TASK_SCAN_MAX_ROWS} tasks match this query, which exceeds the \
             {TASK_SCAN_MAX_ROWS}-row scan bound; narrow the filters \
             (e.g. specify assignee) and retry so results stay complete \
             and priority-ordered instead of being silently truncated"
        )));
    }

    Ok(notes)
}

/// Load a task note by global ID and verify it is actually `kind = "task"`.
/// Used by `complete` and `transition`; the task's stored namespace is
/// attribution and therefore does not gate these by-ID lifecycle operations.
pub(crate) async fn load_task(
    runtime: &KhiveRuntime,
    token: &NamespaceToken,
    raw_id: &str,
) -> Result<(khive_storage::note::Note, String), RuntimeError> {
    let uuid = resolve_lifecycle_uuid(raw_id, runtime).await?;
    let store = runtime.notes_async(token).await?;
    let note = store
        .get_note(uuid)
        .await
        .map_err(|e| RuntimeError::Internal(format!("get_note: {e}")))?
        .ok_or_else(|| RuntimeError::NotFound(raw_id.to_string()))?;

    if note.kind != "task" {
        return Err(RuntimeError::InvalidInput(format!(
            "expected kind=\"task\", got {:?}",
            note.kind
        )));
    }
    if note.deleted_at.is_some() {
        return Err(RuntimeError::NotFound(format!("deleted: {raw_id}")));
    }

    let current = task_status(note.properties.as_ref());
    if !TASK_STATUSES.contains(&current.as_str()) {
        return Err(RuntimeError::InvalidInput(format!(
            "task {} has invalid stored status {current:?}; valid stored statuses: {}; \
             legacy state requires explicit gtd.repair, not a lifecycle transition",
            short_id(note.id),
            TASK_STATUSES.join(", ")
        )));
    }
    Ok((note, current))
}

// ── atomic GTD transition ───────────────────────────────────────────────────

/// Apply a lifecycle mutation and its event on one guarded SQLite writer.
///
/// The conditional UPDATE checks the decision snapshot's exact revision,
/// deletion marker, and semantic GTD status. This prevents the lifecycle write
/// from replacing a property document changed by a generic task update even
/// when that update left `properties.status` unchanged. If another writer
/// changes the revision or semantic status or soft-deletes the row, the UPDATE
/// affects zero rows. The caller reports the lost race separately from the
/// errors in `load_task`, and the writer appends no lifecycle event.
#[cfg(test)]
async fn atomic_gtd_transition(
    runtime: &KhiveRuntime,
    token: &NamespaceToken,
    snapshot: &khive_storage::note::Note,
    write: GtdWrite,
    new_props: &serde_json::Value,
    updated_at: i64,
    duplicate_of: Option<Uuid>,
) -> Result<u64, RuntimeError> {
    atomic_gtd_transition_with_sql(
        &runtime.sql(),
        token,
        snapshot,
        write,
        new_props,
        updated_at,
        duplicate_of,
    )
    .await
}

/// Apply a guarded lifecycle mutation and its domain event through `sql`.
pub async fn atomic_gtd_transition_with_sql(
    sql: &Arc<dyn SqlAccess>,
    token: &NamespaceToken,
    snapshot: &khive_storage::note::Note,
    write: GtdWrite,
    new_props: &serde_json::Value,
    updated_at: i64,
    duplicate_of: Option<Uuid>,
) -> Result<u64, RuntimeError> {
    let dialect = sql.dialect();
    let (from, to) = match &write {
        GtdWrite::Transition {
            from_status,
            to_status,
        }
        | GtdWrite::Completion {
            from_status,
            to_status,
        } => (from_status, to_status),
        _ => {
            return Err(RuntimeError::Internal(
                "expected a GTD lifecycle change".into(),
            ))
        }
    };
    let statement = duplicate::transition_statement_for_dialect(
        snapshot,
        from,
        to,
        new_props,
        updated_at,
        duplicate_of,
        dialect,
    )?;
    let mut event = prepare_gtd_write(token, &snapshot.namespace, snapshot.id, write, None)?;
    adapt_prepared_gtd_event(&mut event, dialect)?;
    let receipt = event.receipt();
    let result = sql
        .atomic_unit(Box::new(move |writer| {
            Box::pin(async move {
                let affected = writer.execute(statement).await?;
                // The exact-snapshot UPDATE can only touch this primary key.
                // A lost guard must leave no domain event in the writer.
                if affected == 1 {
                    event.append_on_writer(writer).await?;
                }
                Ok(Box::new(affected) as Box<dyn Any + Send>)
            })
        }))
        .await
        .map_err(gtd_writer_failure)?;
    let affected = *result
        .downcast::<u64>()
        .map_err(|_| RuntimeError::Internal("invalid GTD transition writer outcome".into()))?;
    if affected == 1 {
        receipt.committed();
    } else {
        note_gtd_no_change(GtdNoChange::RefusedAfterHandler);
    }
    Ok(affected)
}

/// The exact conditional-UPDATE DML `atomic_gtd_transition` issues, as a
/// plain [`SqlStatement`] — the single source of truth shared with the
/// ADR-099 `--atomic` `gtd.transition`/`gtd.complete` prepare functions in
/// `kkernel` (`crate::atomic_apply`, that crate — not this one — since
/// `kkernel` depends on both `khive-runtime` and `khive-pack-gtd`). Canonical
/// executes it immediately via the writer above; the atomic path turns it
/// into a `PlanStatement` for the synchronous commit pass instead.
/// The version fence holds even when an intervening write preserves the update time.
pub fn gtd_transition_statement(
    snapshot: &khive_storage::note::Note,
    expected_current: &str,
    target: &str,
    new_props: &serde_json::Value,
    updated_at: i64,
) -> Result<SqlStatement, RuntimeError> {
    if snapshot.deleted_at.is_some() {
        return Err(RuntimeError::NotFound(format!(
            "deleted task {}",
            short_id(snapshot.id)
        )));
    }
    if updated_at <= snapshot.updated_at {
        return Err(RuntimeError::Internal(format!(
            "gtd lifecycle updated_at must strictly advance snapshot revision {} (got {updated_at})",
            snapshot.updated_at
        )));
    }
    khive_runtime::secret_gate::reject_reserved_secret_gate_property(Some(new_props))?;
    let props_str = serde_json::to_string(new_props)
        .map_err(|e| RuntimeError::Internal(format!("serialize props: {e}")))?;
    Ok(SqlStatement {
        sql: khive_runtime::sql!("task-transition-update").to_string(),
        params: vec![
            SqlValue::Text(props_str),
            SqlValue::Integer(updated_at),
            SqlValue::Text(snapshot.id.as_hyphenated().to_string()),
            SqlValue::Integer(snapshot.updated_at),
            match snapshot.deleted_at {
                Some(deleted_at) => SqlValue::Integer(deleted_at),
                None => SqlValue::Null,
            },
            SqlValue::Text(expected_current.to_string()),
            SqlValue::Integer(snapshot.version),
        ],
        label: Some(format!("gtd_atomic_transition_{target}")),
    })
}

/// Dialect-aware counterpart of [`gtd_transition_statement`].
pub fn gtd_transition_statement_for_dialect(
    snapshot: &khive_storage::note::Note,
    expected_current: &str,
    target: &str,
    new_props: &serde_json::Value,
    updated_at: i64,
    dialect: SqlDialect,
) -> Result<SqlStatement, RuntimeError> {
    let mut stmt =
        gtd_transition_statement(snapshot, expected_current, target, new_props, updated_at)?;
    stmt.sql = select(Query::TaskTransitionUpdate, dialect).into_owned();
    Ok(stmt)
}

/// Build the guarded, mutation-free assertion used for an atomic
/// same-status transition.
///
/// Atomic prepare classifies `current == target` from a read snapshot, but a
/// preceding op in the same atomic file may transition, update, or delete the
/// task before this op reaches the commit pass. An empty plan would silently
/// discard the snapshot hypothesis. The runner executes this SELECT on the
/// transaction's writer and guards its result-row count, without invoking note
/// UPDATE triggers. It revalidates the revision, deletion marker, and semantic
/// status; a stale no-op therefore rolls back the whole unit.
pub fn gtd_noop_assertion_statement(
    snapshot: &khive_storage::note::Note,
    expected_current: &str,
) -> Result<SqlStatement, RuntimeError> {
    gtd_noop_assertion_statement_for_dialect(snapshot, expected_current, SqlDialect::Sqlite)
}

/// Dialect-aware counterpart of [`gtd_noop_assertion_statement`].
pub fn gtd_noop_assertion_statement_for_dialect(
    snapshot: &khive_storage::note::Note,
    expected_current: &str,
    dialect: SqlDialect,
) -> Result<SqlStatement, RuntimeError> {
    if snapshot.deleted_at.is_some() {
        return Err(RuntimeError::NotFound(format!(
            "deleted task {}",
            short_id(snapshot.id)
        )));
    }
    Ok(statement_labeled(
        Query::TaskNoopAssertion,
        dialect,
        vec![
            SqlValue::Text(snapshot.id.as_hyphenated().to_string()),
            SqlValue::Integer(snapshot.updated_at),
            match snapshot.deleted_at {
                Some(deleted_at) => SqlValue::Integer(deleted_at),
                None => SqlValue::Null,
            },
            SqlValue::Text(expected_current.to_string()),
            SqlValue::Integer(snapshot.version),
        ],
        "gtd_atomic_noop_assertion",
    ))
}

/// Outcome of [`prepare_transition`]'s decide step: either no status change
/// (the idempotent `current == target` case) or a fully computed patched
/// `properties` value ready to apply — via
/// `atomic_gtd_transition` (canonical, immediate) or
/// [`gtd_transition_statement`] (ADR-099 atomic, deferred to the commit
/// pass). Canonical dispatch may record a caller note after the no-op decision;
/// atomic v1 instead carries a guarded no-effect assertion and deliberately
/// omits both the note mutation and audit side effect.
pub enum TransitionDecision {
    NoOp {
        /// Exact note snapshot used to classify the no-op.
        note: khive_storage::note::Note,
        current: String,
        target: String,
    },
    Write {
        /// Exact note snapshot whose revision/deletion marker guards apply.
        note: khive_storage::note::Note,
        current: String,
        target: String,
        props: Value,
        updated_at: i64,
        transition_note: Option<String>,
    },
}

/// Dependency policy for lifecycle preparation. The default checks readiness
/// before moving to `done`; cancellation and nonterminal moves remain allowed.
#[derive(Default)]
pub struct DependencyOptions {
    pub ignore_dependencies: bool,
}

#[derive(Default)]
pub struct TransitionEdit<'a> {
    pub note: Option<&'a str>,
    pub revisit_at: Option<&'a Value>,
}

/// Decide step of `gtd.transition` (ADR-099 B3 r6 second pass): normalizes
/// and validates the target status, secret-gates the caller-supplied
/// transition note, loads the task, and either returns the idempotent no-op
/// case or the fully computed patch — all WITHOUT writing. `GtdPack::
/// handle_transition` and the ADR-099 `--atomic` `gtd.transition` prepare
/// function in `kkernel` both call this ONE function; only the apply
/// mechanism differs.
pub async fn prepare_transition(
    runtime: &KhiveRuntime,
    token: &NamespaceToken,
    raw_id: &str,
    raw_status: &str,
    edit: TransitionEdit<'_>,
    options: DependencyOptions,
) -> Result<TransitionDecision, RuntimeError> {
    let target = normalize_status(raw_status);
    if !is_valid_status(target) {
        return Err(RuntimeError::InvalidInput(format!(
            "invalid status {:?} — valid: inbox, next, waiting, someday, active, done, cancelled \
             (aliases: in_progress, todo, blocked, later, finished)",
            mask_for_redaction_surface(RedactionSurface::GateProbe, raw_status)
        )));
    }
    let note_arg = edit.note;
    let revisit_at = if let Some(value) = edit.revisit_at {
        crate::revisit::require_parked(target)?;
        Some(crate::revisit::parse_change(value)?)
    } else {
        None
    };
    if let Some(n) = note_arg {
        khive_runtime::secret_gate::check_at(n, "task", "note")?;
    }

    let (note, current) = load_task(runtime, token, raw_id).await?;

    if current == target {
        if revisit_at.is_some() {
            return Err(RuntimeError::InvalidInput(
                "same-status transition is a read assertion; use gtd.revisit to edit revisit_at"
                    .into(),
            ));
        }
        // A same-status transition is a read assertion: ADR-099's mutation-free
        // amendment says it never advances a version, appends an audit row, or
        // records a transition note. A caller that supplies a note is therefore
        // asking for something this path cannot do, and returning success would
        // report the note as delivered. Refuse instead of discarding it. The
        // bare form stays idempotent and silent, which is what the assertion is
        // for.
        // An empty or whitespace-only note carries nothing to discard, and
        // `empty_string_noop_note_is_ignored` pins it as accepted, so the
        // refusal keys on a note with content rather than on the field's
        // presence.
        if note_arg.is_some_and(|n| !n.trim().is_empty()) {
            return Err(RuntimeError::InvalidInput(format!(
                "task {} is already in status {target:?}; a same-status transition asserts the \
                 status and persists nothing, so the supplied note would be discarded. Omit the \
                 note to assert the status, or record the annotation with \
                 update(id, properties={{\"transition_note\": ...}}).",
                short_id(note.id)
            )));
        }
        return Ok(TransitionDecision::NoOp {
            note,
            current,
            target: target.to_string(),
        });
    }
    if is_terminal(&current) {
        return Err(RuntimeError::InvalidInput(format!(
            "task {} is in terminal state {current:?}; no further transitions allowed",
            short_id(note.id)
        )));
    }
    if !can_transition(&current, target) {
        let allowed = allowed_transitions(&current);
        let allowed_display = if allowed.is_empty() {
            "(none)".to_string()
        } else {
            allowed.join(", ")
        };
        return Err(RuntimeError::InvalidInput(format!(
            "cannot transition from {current:?} to {target:?}; \
             allowed from {current:?}: {allowed_display}. Full lifecycle: {TASK_LIFECYCLE_HELP}"
        )));
    }

    crate::dependency::ensure_completion_dependencies_ready(
        runtime,
        token,
        &note,
        target,
        options.ignore_dependencies,
    )
    .await?;

    // Carries forward `note.properties`, which was already reservation-checked
    // at task creation (`gtd.assign` writes through `KhiveRuntime::create_note`);
    // every key inserted below is a fixed literal, so no caller input can
    // create or replace the reserved top-level key through this merge.
    let updated_at = next_lifecycle_updated_at(note.updated_at)?;
    let mut props = note.properties.clone().unwrap_or_else(|| json!({}));
    let obj = props.as_object_mut().ok_or_else(|| {
        RuntimeError::InvalidInput("task properties must be a JSON object".to_string())
    })?;
    obj.insert("status".into(), json!(target.to_string()));
    if let Some(date) = revisit_at {
        crate::revisit::set_date(obj, date);
    } else if !crate::revisit::is_parked(&current) || !crate::revisit::is_parked(target) {
        obj.remove(crate::revisit::PROPERTY);
    }
    if let Some(n) = note_arg {
        obj.insert("transition_note".into(), json!(n));
    }
    if target == "done" {
        obj.insert("completed_at".into(), json!(Utc::now().to_rfc3339()));
    }

    // #95: `transition_note` above is last-write-wins by design (it's the
    // "latest note" quick-read field every existing caller already
    // depends on) — but that means every note before the last one was
    // gone with no trace anywhere in the record. `gtd_lifecycle_audit`
    // (see the lifecycle-audit helpers above) already persists the full
    // from/to/note/at history in SQL, so the storage-side history this
    // issue asks about already exists; it just isn't surfaced back to a
    // caller reading the task. `transition_history` mirrors that same
    // per-transition record onto the note's own `properties` blob (a
    // free-form JSON column — no schema/storage change needed) so a
    // plain `get`/`tasks` read of the task, not just a raw SQL query
    // against the audit table, shows the accumulated history.
    let entry = json!({
        "from": current,
        "to": target,
        "note": note_arg,
        "at": micros_to_iso(updated_at),
    });
    match obj.get_mut("transition_history") {
        Some(Value::Array(history)) => history.push(entry),
        _ => {
            obj.insert("transition_history".into(), json!([entry]));
        }
    }

    Ok(TransitionDecision::Write {
        note,
        current,
        target: target.to_string(),
        props,
        updated_at,
        transition_note: note_arg.map(str::to_string),
    })
}

/// Outcome of [`prepare_complete`]'s decide step: the fully computed patched
/// `properties` value ready to apply. Unlike [`TransitionDecision`], there is
/// no idempotent no-op case — `complete()` always writes when it succeeds.
pub struct CompleteDecision {
    /// Exact note snapshot whose revision/deletion marker guards apply.
    pub note: khive_storage::note::Note,
    pub current: String,
    pub target: &'static str,
    pub props: Value,
    pub updated_at: i64,
    pub completed_at: String,
}

/// Decide step of `gtd.complete` (ADR-099 B3 r6 second pass) — same split as
/// [`prepare_transition`] above: validates the target terminal status,
/// secret-gates the caller-supplied result, loads the task, checks the
/// terminal/lifecycle guards, and computes the patched `properties` value,
/// all WITHOUT writing. `GtdPack::handle_complete` and the ADR-099 `--atomic`
/// `gtd.complete` prepare function in `kkernel` both call this ONE function.
pub async fn prepare_complete(
    runtime: &KhiveRuntime,
    token: &NamespaceToken,
    raw_id: &str,
    status_arg: Option<&str>,
    result_arg: Option<&str>,
    options: DependencyOptions,
) -> Result<CompleteDecision, RuntimeError> {
    let target = complete_target_status(status_arg)?;

    if let Some(result) = result_arg {
        khive_runtime::secret_gate::check_at(result, "task", "result")?;
    }

    let (note, current) = load_task(runtime, token, raw_id).await?;

    if is_terminal(&current) {
        return Err(RuntimeError::InvalidInput(format!(
            "task {} is in terminal state {current:?}; no further transitions allowed",
            short_id(note.id)
        )));
    }
    if !can_transition(&current, target) {
        let allowed = allowed_transitions(&current);
        let allowed_display = if allowed.is_empty() {
            "(none)".to_string()
        } else {
            allowed.join(", ")
        };
        return Err(RuntimeError::InvalidInput(format!(
            "complete: cannot transition from {current:?} to {target:?}; \
             allowed from {current:?}: {allowed_display}. Full lifecycle: {TASK_LIFECYCLE_HELP}"
        )));
    }

    crate::dependency::ensure_completion_dependencies_ready(
        runtime,
        token,
        &note,
        target,
        options.ignore_dependencies,
    )
    .await?;

    // Carries forward `note.properties`, which was already reservation-checked
    // at task creation (`gtd.assign` writes through `KhiveRuntime::create_note`);
    // every key inserted below is a fixed literal, so no caller input can
    // create or replace the reserved top-level key through this merge.
    let completed_at = Utc::now().to_rfc3339();
    let mut props = note.properties.clone().unwrap_or_else(|| json!({}));
    let obj = props.as_object_mut().ok_or_else(|| {
        RuntimeError::InvalidInput("task properties must be a JSON object".to_string())
    })?;
    obj.insert("status".into(), json!(target));
    obj.remove(crate::revisit::PROPERTY);
    obj.insert("completed_at".into(), json!(completed_at));
    if let Some(result) = result_arg {
        obj.insert("result".into(), json!(result));
    }
    let updated_at = next_lifecycle_updated_at(note.updated_at)?;

    Ok(CompleteDecision {
        note,
        current,
        target,
        props,
        updated_at,
        completed_at,
    })
}

// ── handlers ─────────────────────────────────────────────────────────────────

impl GtdPack {
    pub(crate) async fn handle_assign(
        &self,
        token: &NamespaceToken,
        mut params: Value,
    ) -> Result<Value, RuntimeError> {
        fold_alias(&mut params, "description", "content")?;
        fold_alias(&mut params, "assignee", "to")?;
        let p: AssignParams = deser(params)?;
        let supplied_properties = assign_properties(p.properties)?;

        // #625/#626: `gtd.assign` and the generic `create(kind="note",
        // note_kind="task")` path (`TaskHook`, see hook.rs) share one
        // normalization/validation routine so status/priority checks,
        // dependency-target resolution, and context-entity handling can't
        // drift between the two entry points again.
        let input = crate::task_create::TaskCreateInput {
            title: p.title,
            description: p.description,
            assignee: p.assignee,
            priority: p.priority,
            status: p.status,
            revisit_at: p.revisit_at,
            due: p.due,
            timezone: p.timezone,
            start: p.start,
            end: p.end,
            depends_on: p.depends_on,
            context_entity_id: p.context_entity_id,
            tags: p.tags.map(|tags| json!(tags)),
            properties: supplied_properties.clone(),
        };
        let prepared = crate::task_create::prepare_task_create(self.runtime(), token, input)
            .await
            .inspect_err(|_| note_gtd_no_change(GtdNoChange::RefusedAfterHandler))?;

        let mut embedding_truncation =
            khive_runtime::retrieval::EmbeddingTruncationReport::default();
        let (note, replayed) = if let Some(key) = p.idempotency_key.as_deref() {
            khive_runtime::keyed_memory::validate_memory_key(key)?;
            let existing = self
                .runtime()
                .notes_async(token)
                .await?
                .get_live_notes_by_key(token.namespace().as_str(), key, Some("task"))
                .await?
                .into_iter()
                .next();
            if let Some(existing) = existing {
                if prepared.matches_replay(&existing)
                    && holds_supplied_properties(existing.properties.as_ref(), &supplied_properties)
                {
                    (existing, true)
                } else {
                    return Err(idempotency_conflict(
                        key,
                        existing.id,
                        existing.content == prepared.content && !prepared.matches_replay(&existing),
                    ));
                }
            } else {
                match self
                    .runtime()
                    .create_gtd_assignment(
                        token,
                        GtdAssignment {
                            title: &prepared.title,
                            content: &prepared.content,
                            salience: prepared.salience,
                            properties: prepared.properties.clone(),
                            annotates: prepared.annotates.clone(),
                            key: Some(key),
                        },
                    )
                    .await
                {
                    Ok((note, truncation)) => {
                        embedding_truncation = truncation;
                        (note, false)
                    }
                    Err(error) => {
                        let raced = self
                            .runtime()
                            .notes_async(token)
                            .await?
                            .get_live_notes_by_key(token.namespace().as_str(), key, Some("task"))
                            .await?
                            .into_iter()
                            .next();
                        match raced {
                            Some(existing)
                                if prepared.matches_replay(&existing)
                                    && holds_supplied_properties(
                                        existing.properties.as_ref(),
                                        &supplied_properties,
                                    ) =>
                            {
                                (existing, true)
                            }
                            Some(existing) => {
                                return Err(idempotency_conflict(
                                    key,
                                    existing.id,
                                    existing.content == prepared.content
                                        && !prepared.matches_replay(&existing),
                                ));
                            }
                            None => return Err(error),
                        }
                    }
                }
            }
        } else {
            // The report-returning variant keeps a truncated embedding input
            // from failing the call after the task is committed, which would
            // skip the `depends_on` edges recorded below.
            let (note, truncation) = self
                .runtime()
                .create_gtd_assignment(
                    token,
                    GtdAssignment {
                        title: &prepared.title,
                        content: &prepared.content,
                        salience: prepared.salience,
                        properties: prepared.properties.clone(),
                        annotates: prepared.annotates.clone(),
                        key: None,
                    },
                )
                .await?;
            embedding_truncation = truncation;
            (note, false)
        };

        // Record `depends_on` as graph edges (the GTD pack's `EDGE_RULES` extends
        // the entity-default contract to allow task→task). Endpoints were
        // pre-validated above, so the only way this fails is a storage hiccup
        // after the task is already persisted — log and continue rather than
        // mislead the caller with `ok: false` for a task that's already on disk.
        // The property captures the same dependency information for queries that
        // bypass the graph.
        if replayed {
            let key = p
                .idempotency_key
                .as_deref()
                .ok_or_else(|| RuntimeError::Internal("GTD assignment replay has no key".into()))?;
            self.runtime()
                .record_gtd_assignment_replay(token, &note, key)
                .await?;
        } else {
            crate::task_create::link_depends_on_edges(
                self.runtime(),
                token,
                note.id,
                &prepared.properties,
                "assign",
            )
            .await;
        }

        let mut response = render_task(&note);
        if replayed {
            response["replayed"] = json!(true);
        }
        // Replay skips embedding, but an identical retry still needs the
        // disclosure if the stored content exceeds a selected model's budget.
        let replayed_input_truncated = replayed
            && self
                .runtime()
                .embedding_models_for_note_kind(&note.kind)
                .iter()
                .any(|model| {
                    note.content.len() > khive_runtime::retrieval::document_embedding_budget(model)
                });
        if embedding_truncation.any_truncated() || replayed_input_truncated {
            response["warnings"] =
                json!([khive_runtime::retrieval::EMBEDDING_INPUT_TRUNCATED_WARNING]);
        }
        Ok(response)
    }

    pub(crate) async fn handle_next(
        &self,
        token: &NamespaceToken,
        params: Value,
    ) -> Result<Value, RuntimeError> {
        let supplied_offset = params.get("offset").is_some();
        let p: NextParams = deser(params)?;
        validate_projection_fields("gtd.next", p.fields.as_deref(), TASK_PROJECTION_FIELDS)?;
        check_page_options(p.paged, p.include_total)?;
        if supplied_offset && !p.paged {
            return Err(RuntimeError::InvalidInput(
                "gtd.next offset requires paged=true".into(),
            ));
        }
        let offset = p.offset.unwrap_or(0);
        // #744 → #2679: the response shape is a bare JSON array (`Value::Array`),
        // consumed directly via `.as_array()` by every caller in this crate and
        // beyond (kkernel, li surfaces) since long before `limit` existed as a
        // param, so unconditionally wrapping it in an object to carry clamp
        // metadata would break every existing unclamped call — the concern
        // #744 raised. #2679 resolves it the other way: wrap ONLY when a clamp
        // actually fires (`requested_limit > effective_limit`, computed
        // below), so an unclamped caller (including one that passes an
        // under-cap `limit` explicitly) still sees today's bare array
        // byte-for-byte. This differs deliberately from `khive-pack-kg`'s
        // `graph.rs::handle_neighbors`, which wraps whenever the caller
        // supplies `limit` at all, clamped or not — safe there only because
        // `neighbors` gained `limit` in the same change that added the report,
        // so no prior unclamped caller of a bare `limit` exists to break.
        // `insert_limit_report` merges the shared `LimitReport` struct
        // (`khive_storage::types`), the same one `handle_neighbors` and
        // `proposal.rs` already merge into their responses.
        let requested_limit = p.limit.unwrap_or(10);
        let limit = requested_limit.clamp(1, 200);

        // #772: push the actionable-status (+ optional assignee) predicate into
        // SQL via `query_notes_filtered` and scan every matching page, instead
        // of pre-fetching a fixed unfiltered recency window and filtering in
        // Rust — a fixed window silently drops actionable tasks once enough
        // newer non-matching task notes (any status) fill it. The candidate
        // set is now bounded by how many `next`/`active` tasks actually exist.
        let mut property_filters = vec![PropertyFilter {
            json_path: "$.status".to_string(),
            op: FilterOp::In(vec![
                SqlValue::Text("next".to_string()),
                SqlValue::Text("active".to_string()),
            ]),
            value: SqlValue::Null,
        }];
        if let Some(want) = p.assignee.as_deref() {
            property_filters.push(PropertyFilter {
                json_path: "$.assignee".to_string(),
                op: FilterOp::Eq,
                value: SqlValue::Text(want.to_string()),
            });
        }
        let notes = fetch_all_matching_tasks(self.runtime(), token, property_filters).await?;

        let diagnostics = crate::dependency::diagnose_tasks(self.runtime(), token, &notes).await?;
        let include_blocked = p.include_blocked.unwrap_or(false);
        let mut actionable: Vec<_> = notes
            .iter()
            .zip(diagnostics)
            .filter(|(_, diagnostic)| include_blocked || diagnostic.is_ready())
            .collect();

        // Sort: priority ascending (p0 first), then created_at descending (recent first),
        // then UUID ascending as a deterministic tie-breaker for equal-priority equal-timestamp
        // tasks so callers always observe a stable ordering.
        actionable.sort_by(|(a, a_diagnostic), (b, b_diagnostic)| {
            let a_blocked = !a_diagnostic.is_ready();
            let b_blocked = !b_diagnostic.is_ready();
            let ap = priority_rank(a.properties.as_ref());
            let bp = priority_rank(b.properties.as_ref());
            a_blocked
                .cmp(&b_blocked)
                .then(ap.cmp(&bp))
                .then(b.created_at.cmp(&a.created_at))
                .then(a.id.cmp(&b.id))
        });
        let total = actionable.len();
        let result: Vec<Value> = actionable
            .into_iter()
            .skip(offset as usize)
            .take(limit as usize)
            .map(|(note, diagnostic)| {
                project_row_fields(
                    diagnostic.render(note),
                    p.fields.as_deref(),
                    TASK_PROPERTY_ALIASES,
                )
            })
            .collect();
        if p.paged {
            Ok(task_page(
                result,
                offset,
                total.saturating_sub(offset as usize) > limit as usize,
                p.include_total.then_some(total as u64),
                requested_limit,
                limit,
            ))
        } else if requested_limit > limit {
            let mut response = json!({ "tasks": result });
            insert_limit_report(&mut response, requested_limit, limit);
            Ok(response)
        } else {
            Ok(Value::Array(result))
        }
    }

    pub(crate) async fn handle_complete(
        &self,
        token: &NamespaceToken,
        mut params: Value,
    ) -> Result<Value, RuntimeError> {
        fold_alias(&mut params, "result", "note")?;
        let p: CompleteParams = deser(params)?;

        // Decide step (ADR-099 B3 r6 second pass): validates the target
        // terminal status, secret-gates the result, loads the task, checks
        // the terminal/lifecycle guards, and computes the patched
        // `properties` value — the SAME function the ADR-099 `--atomic`
        // `gtd.complete` prepare path in `kkernel` calls.
        let (decision, duplicate_of) = duplicate::prepare_complete(
            self.runtime(),
            token,
            &p.id,
            p.status.as_deref(),
            p.result.as_deref(),
            DependencyOptions {
                ignore_dependencies: p.ignore_dependencies,
            },
            p.duplicate_of.as_deref(),
        )
        .await
        .inspect_err(|_| note_gtd_no_change(GtdNoChange::RefusedAfterHandler))?;
        let CompleteDecision {
            note,
            current,
            target,
            props,
            updated_at,
            completed_at,
        } = decision;

        // Guard the complete against the exact note snapshot that produced
        // `props`, not merely its old GTD status. A concurrent generic update
        // may leave status unchanged while changing description/content or
        // other task properties; replacing its property document would lose
        // that write and can break the task-body mirror invariant.
        let rows_affected = atomic_gtd_transition_with_sql(
            self.sql(),
            token,
            &note,
            GtdWrite::Completion {
                from_status: current.clone(),
                to_status: target.to_owned(),
            },
            &props,
            updated_at,
            duplicate_of,
        )
        .await?;

        if rows_affected == 0 {
            // Re-read status for a precise conflict class. The snapshot guard
            // can also fail while status stays unchanged (for example, a
            // concurrent generic task update advanced the note revision).
            let (_, actual_now) = load_task(self.runtime(), token, &p.id).await?;
            return Err(lifecycle_write_conflict(
                "complete",
                note.id,
                &current,
                &actual_now,
                duplicate_of,
            ));
        }

        // Write lifecycle audit record (best-effort, explicitly reported).
        ensure_audit_schema_with_sql(self.sql().as_ref()).await;
        let audit_persisted = write_audit_record_with_sql(
            self.sql().as_ref(),
            note.id,
            &current,
            target,
            None,
            token.namespace().as_str(),
        )
        .await;

        Ok(json!({
            "completed": true,
            "id": short_id(note.id),
            "full_id": note.id.as_hyphenated().to_string(),
            "from": current,
            "to": target,
            "completed_at": completed_at,
            "is_terminal": is_terminal(target),
            "audit_persisted": audit_persisted,
        }))
    }

    pub(crate) async fn handle_tasks(
        &self,
        token: &NamespaceToken,
        params: Value,
    ) -> Result<Value, RuntimeError> {
        let p: TasksParams = deser(params)?;
        validate_projection_fields("gtd.tasks", p.fields.as_deref(), TASK_PROJECTION_FIELDS)?;
        check_page_options(p.paged, p.include_total)?;
        let revisit_due_at = p.revisit_due.then(Utc::now);
        let requested_limit = p.limit.unwrap_or(50);
        let limit = requested_limit.clamp(1, 200);
        let limit_clamped = requested_limit > limit;
        let offset = p.offset.unwrap_or(0);

        // Normalize status filter once.
        let status_filter: Option<String> = match p
            .status
            .as_deref()
            .or_else(|| p.duplicate_of.as_ref().map(|_| "cancelled"))
        {
            None => None,
            Some(s) => {
                let normalized = normalize_status(s);
                if !is_valid_status(normalized) {
                    return Err(RuntimeError::InvalidInput(format!(
                        "invalid status {:?} — valid: {}",
                        mask_for_redaction_surface(RedactionSurface::GateProbe, s),
                        crate::schema::TASK_STATUSES.join(", ")
                    )));
                }
                Some(normalized.to_string())
            }
        };
        if let Some(ref pri) = p.priority {
            if !is_valid_priority(pri) {
                return Err(RuntimeError::InvalidInput(format!(
                    "invalid priority {:?} — valid: p0, p1, p2, p3",
                    mask_for_redaction_surface(RedactionSurface::GateProbe, pri)
                )));
            }
        }

        // This is a comparison with an already stored canonical reference,
        // not assign's validation of a new reference to a live primary-namespace entity.
        let context_filter = p
            .context_entity_id
            .as_deref()
            .map(|raw| {
                Uuid::parse_str(raw)
                    .map(|id| id.as_hyphenated().to_string())
                    .map_err(|_| {
                        RuntimeError::InvalidInput(
                            "tasks: context_entity_id must be a full UUID; short prefixes are not accepted"
                                .to_string(),
                        )
                    })
            })
            .transpose()?;

        // #772: push status/assignee/priority predicates into SQL via
        // `query_notes_filtered` and use its real `PageRequest{limit, offset}`
        // for pagination. The previous `list_notes(..., window, 0)` always
        // refetched from offset 0 and grew an unfiltered window by a fixed
        // +500 fudge factor — a fixed number of newer non-matching tasks could
        // still hide older matches (e.g. `tasks(status="done")` returning
        // empty even though done tasks exist), and deep pages re-scanned the
        // same rows since the underlying fetch offset never advanced.
        //
        // Only canonical open strings are work. Missing and non-text legacy
        // values retain the same semantic inbox fallback as task_status.
        let open_statuses: Vec<SqlValue> = TASK_STATUSES
            .iter()
            .filter(|status| !is_terminal(status))
            .map(|status| SqlValue::Text((*status).to_string()))
            .collect();
        let mut property_filters = vec![match status_filter.as_deref() {
            Some(want) => PropertyFilter {
                json_path: "$.status".to_string(),
                // A legacy task whose stored `status` is absent OR non-text is
                // treated as `inbox` everywhere else in this pack
                // (`task_status`, `render_task`). Use the storage predicate
                // whose SQL CASE expression reproduces that exact read model;
                // `EqOrMissing` alone would still exclude booleans, numbers,
                // arrays, and objects.
                op: if want == DEFAULT_STATUS {
                    FilterOp::TextEqOrNonText
                } else {
                    FilterOp::Eq
                },
                value: SqlValue::Text(want.to_string()),
            },
            None => PropertyFilter {
                json_path: "$.status".to_string(),
                op: FilterOp::TextInOrNonText(open_statuses.clone()),
                value: SqlValue::Null,
            },
        }];
        if let Some(raw) = p.duplicate_of.as_deref() {
            let id = resolve_lifecycle_uuid(raw, self.runtime()).await?;
            property_filters.push(PropertyFilter {
                json_path: "$.duplicate_of".to_string(),
                op: FilterOp::Eq,
                value: SqlValue::Text(id.to_string()),
            });
        }
        if let Some(want) = p.assignee.as_deref() {
            property_filters.push(PropertyFilter {
                json_path: "$.assignee".to_string(),
                op: FilterOp::Eq,
                value: SqlValue::Text(want.to_string()),
            });
        }
        if let Some(want) = p.priority.as_deref() {
            // Canonical priorities are stored lowercase, so normalize the input.
            // `render_task` defaults missing and non-text priorities to `p2`;
            // match that fallback in SQL before pagination. Other stored strings
            // retain exact matching rather than being treated as `p2`.
            let want = want.to_ascii_lowercase();
            property_filters.push(PropertyFilter {
                json_path: "$.priority".to_string(),
                op: if want == DEFAULT_PRIORITY {
                    FilterOp::TextEqOrNonText
                } else {
                    FilterOp::Eq
                },
                value: SqlValue::Text(want),
            });
        }

        if let Some(want) = context_filter {
            property_filters.push(PropertyFilter {
                json_path: "$.context_entity_id".to_string(),
                op: FilterOp::Eq,
                value: SqlValue::Text(want),
            });
        }
        if let Some(instant) = revisit_due_at {
            property_filters.push(PropertyFilter {
                json_path: "$.status".to_string(),
                op: FilterOp::In(
                    crate::revisit::PARKED_STATUSES
                        .iter()
                        .map(|status| SqlValue::Text((*status).into()))
                        .collect(),
                ),
                value: SqlValue::Null,
            });
            property_filters.push(crate::revisit::date_filter(
                FilterOp::StrictRfc3339Lte,
                SqlValue::Timestamp(instant),
            ));
        }

        let namespaces = if token.visible_namespaces().len() > 1 {
            token
                .visible_namespaces()
                .iter()
                .map(|ns| ns.as_str().to_owned())
                .collect()
        } else {
            Vec::new()
        };
        let filter = NoteFilter {
            kind: Some("task".to_string()),
            property_filters,
            namespaces,
            tags: p.tags.unwrap_or_default(),
            tag_mode: p.tag_mode.unwrap_or_default(),
            ..Default::default()
        }
        .with_default_note_status(khive_storage::note::NoteStatusSelector::Active);
        let store = self.runtime().notes_async(token).await?;
        let namespace = token.namespace().as_str();
        let request = PageRequest {
            limit: limit + 1,
            offset: offset.into(),
        };
        let mut page = if p.include_total {
            store
                .query_notes_filtered(namespace, &filter, request)
                .await
        } else {
            store
                .query_notes_filtered_count_free(namespace, &filter, request)
                .await
        }
        .map_err(|e| RuntimeError::Internal(format!("query_notes_filtered: {e}")))?;
        let total = if p.include_total {
            Some(page.total.ok_or_else(|| {
                RuntimeError::Internal("query_notes_filtered returned no requested total".into())
            })?)
        } else {
            None
        };

        let has_more = page.items.len() > limit as usize;
        // The lookahead only witnesses continuation; it is not part of the
        // caller's page and must not incur dependency diagnostics.
        page.items.truncate(limit as usize);
        let mut result: Vec<Value> = if p.compact {
            page.items.iter().map(render_compact_task).collect()
        } else {
            let diagnostics =
                crate::dependency::diagnose_tasks(self.runtime(), token, &page.items).await?;
            page.items
                .iter()
                .zip(diagnostics.iter())
                .map(|(note, diagnostic)| diagnostic.render(note))
                .collect()
        };

        if let Some(fields) = p.fields.as_deref() {
            for row in &mut result {
                *row = project_row_fields(std::mem::take(row), Some(fields), TASK_PROPERTY_ALIASES);
            }
        }

        // #96: a bare `[]` is indistinguishable from "no such task" when the
        // *default* state exclusion is what emptied the result —
        // the common case a caller hits right after `gtd.complete`. Probe for
        // an excluded task with the same namespace/assignee/priority/tag/context filters
        // before changing the response shape; other empty results keep the
        // established bare array.
        if result.is_empty() && status_filter.is_none() && !p.revisit_due {
            let mut terminal_filter = filter.clone();
            terminal_filter.property_filters[0] = PropertyFilter {
                json_path: "$.status".to_string(),
                op: FilterOp::NotInOrMissing(open_statuses),
                value: SqlValue::Null,
            };
            terminal_filter.property_filters.push(PropertyFilter {
                json_path: "$.status".to_string(),
                op: FilterOp::JsonTypeEq,
                value: SqlValue::Text("text".to_string()),
            });
            let terminal_page = self
                .runtime()
                .notes_async(token)
                .await?
                .query_notes_filtered_count_free(
                    token.namespace().as_str(),
                    &terminal_filter,
                    PageRequest {
                        limit: 1,
                        offset: 0,
                    },
                )
                .await
                .map_err(|e| RuntimeError::Internal(format!("query_notes_filtered: {e}")))?;

            if !terminal_page.items.is_empty() {
                let mut response = if p.paged {
                    task_page(result, offset, has_more, total, requested_limit, limit)
                } else {
                    let mut legacy = json!({"tasks": result});
                    if limit_clamped {
                        insert_limit_report(&mut legacy, requested_limit, limit);
                    }
                    legacy
                };
                response["filter_excluded"] = json!(["done", "cancelled", "unrecognized_status"]);
                response["hint"] = json!(
                    "no tasks matched, but the default filter excludes terminal and \
                              unrecognized stored statuses; pass status=\"done\" or \
                              status=\"cancelled\" for terminal tasks, or use list(kind=\"task\") \
                              to inspect legacy records before explicit gtd.repair"
                );
                return Ok(response);
            }
        }
        if p.paged {
            Ok(task_page(
                result,
                offset,
                has_more,
                total,
                requested_limit,
                limit,
            ))
        } else if limit_clamped || has_more {
            let mut response = json!({ "tasks": result });
            if has_more {
                response["has_more"] = json!(true);
            }
            if limit_clamped {
                insert_limit_report(&mut response, requested_limit, limit);
            }
            Ok(response)
        } else {
            Ok(Value::Array(result))
        }
    }

    pub(crate) async fn handle_transition(
        &self,
        token: &NamespaceToken,
        mut params: Value,
    ) -> Result<Value, RuntimeError> {
        fold_alias(&mut params, "status", "to")?;
        let p: TransitionParams = deser(params)?;

        // Decide step (ADR-099 B3 r6 second pass): normalizes/validates the
        // target status, secret-gates the transition note, loads the task,
        // and either returns the idempotent no-op case or the fully computed
        // patch — the SAME function the ADR-099 `--atomic` `gtd.transition`
        // prepare path in `kkernel` calls.
        let (decision, duplicate_of) = duplicate::prepare_transition(
            self.runtime(),
            token,
            &p.id,
            &p.status,
            TransitionEdit {
                note: p.note.as_deref(),
                revisit_at: p.revisit_at.as_ref(),
            },
            DependencyOptions {
                ignore_dependencies: p.ignore_dependencies,
            },
            p.duplicate_of.as_deref(),
            p.expected_version,
        )
        .await
        .inspect_err(|_| note_gtd_no_change(GtdNoChange::RefusedAfterHandler))?;

        let (note, current, target, audit_persisted) = match decision {
            TransitionDecision::NoOp {
                note,
                current,
                target,
            } => {
                duplicate::assert_noop(self.sql(), &note, &current, duplicate_of).await?;
                note_gtd_no_change(GtdNoChange::SameStatusNoop);
                // Same-status is a read assertion, not a lifecycle event, so
                // nothing is persisted. The explanation is returned under
                // `reason`: it is not the caller's note, and returning it under
                // `note` handed back a different value under the caller's own
                // key. `note_recorded` is unconditional, so a caller reads one
                // field rather than inferring from a key's presence; a note
                // supplied here is refused in `prepare_transition`, so the only
                // value this path can report is false.
                return Ok(json!({
                    "transitioned": false,
                    "note_recorded": false,
                    "id": short_id(note.id),
                    "full_id": note.id.as_hyphenated().to_string(),
                    "from": current,
                    "to": target,
                    "version": note.version,
                    "reason": "already in target status",
                }));
            }
            TransitionDecision::Write {
                mut note,
                current,
                target,
                props,
                updated_at,
                transition_note,
            } => {
                // The shared conditional write guards the exact snapshot
                // revision/deletion marker as well as semantic status, so a
                // concurrent generic update cannot be replaced by stale
                // lifecycle properties.
                let rows_affected = atomic_gtd_transition_with_sql(
                    self.sql(),
                    token,
                    &note,
                    GtdWrite::Transition {
                        from_status: current.clone(),
                        to_status: target.clone(),
                    },
                    &props,
                    updated_at,
                    duplicate_of,
                )
                .await?;

                if rows_affected == 0 {
                    let (actual, actual_now) = load_task(self.runtime(), token, &p.id).await?;
                    if let Some(expected) = p.expected_version {
                        if actual.version != expected {
                            return Err(version_conflict(expected, actual.version));
                        }
                    }
                    return Err(lifecycle_write_conflict(
                        "transition",
                        note.id,
                        &current,
                        &actual_now,
                        duplicate_of,
                    ));
                }

                note.properties = Some(props);
                // notes.status is row-visibility (always "active" for live
                // rows); GTD status lives in properties.status and W1-G's
                // remap surfaces it at data.status in the response.
                note.updated_at = updated_at;
                // The guarded write leaves `version` to the note-version
                // trigger, which advances it by one from the fenced snapshot.
                note.version += 1;

                // Write lifecycle audit record (best-effort, explicitly reported).
                ensure_audit_schema_with_sql(self.sql().as_ref()).await;
                let audit_persisted = write_audit_record_with_sql(
                    self.sql().as_ref(),
                    note.id,
                    &current,
                    &target,
                    transition_note.as_deref(),
                    token.namespace().as_str(),
                )
                .await;

                (note, current, target, audit_persisted)
            }
        };

        let task = render_task(&note);
        Ok(json!({
            "transitioned": true,
            "id": task["id"],
            "full_id": task["full_id"],
            "from": current,
            "to": target,
            "is_terminal": is_terminal(&target),
            "title": task["title"],
            "priority": task["priority"],
            "assignee": task["assignee"],
            "due": task["due"],
            "due_timezone": task["due_timezone"],
            "version": note.version,
            "audit_persisted": audit_persisted,
        }))
    }
}

#[cfg(test)]
#[path = "handlers_lifecycle_snapshot_tests.rs"]
mod lifecycle_snapshot_tests;

#[cfg(test)]
mod archive_visibility_tests {
    use super::*;

    #[tokio::test]
    async fn tasks_and_next_preserve_workflow_filters_but_exclude_archived_notes() {
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            let runtime = KhiveRuntime::memory().unwrap();
            let token = runtime
                .authorize(khive_runtime::Namespace::local())
                .unwrap();
            let mut builder = khive_runtime::VerbRegistryBuilder::new();
            builder.register(khive_pack_kg::KgPack::new(runtime.clone()));
            builder.register(GtdPack::new(runtime.clone()));
            let registry = builder.build().expect("actual GTD schema and hooks");
            runtime.install_edge_rules(registry.all_edge_rules());
            let mut expected = None;
            for (status, priority, timestamp) in [("archived", "p0", 20), ("active", "p2", 10)] {
                let mut note =
                    khive_storage::note::Note::new("local", "task", format!("{status} task"));
                note.status = status.into();
                note.created_at = timestamp;
                note.updated_at = timestamp;
                note.properties =
                    Some(json!({"status": "next", "priority": priority, "depends_on": []}));
                if status == "active" {
                    expected = Some(note.id);
                }
                runtime
                    .notes(&token)
                    .unwrap()
                    .upsert_note(note)
                    .await
                    .unwrap();
            }
            let expected = expected.unwrap().to_string();
            let pack = GtdPack::new(runtime);
            let next = pack.handle_next(&token, json!({"limit": 1})).await.unwrap();
            let next = next.as_array().unwrap();
            assert_eq!(next.len(), 1);
            assert_eq!(
                next[0]["full_id"], expected,
                "next must not prioritize an archived actionable task"
            );
            let tasks = pack
                .handle_tasks(&token, json!({"status": "next", "limit": 1}))
                .await
                .unwrap();
            let tasks = tasks.as_array().unwrap();
            assert_eq!(tasks.len(), 1);
            assert_eq!(
                tasks[0]["full_id"], expected,
                "tasks must apply active note status before pagination"
            );
            assert_eq!(
                tasks[0]["status"], "next",
                "workflow status remains distinct"
            );
        })
        .await
        .expect("bounded actual GTD ordinary-query regression");
    }
}
