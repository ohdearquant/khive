//! Policy rows and grant rows: the two pack-owned tables, and the decision
//! function that turns them into allow, deny or ask for one actor and tool.

use std::any::Any;

use serde_json::{json, Value};
use uuid::Uuid;

use khive_runtime::mount_config::{MountConfig, MountEffect};
use khive_runtime::{
    classify_operation, micros_to_iso, secret_gate, KhiveRuntime, NamespaceToken, OperationAccess,
    RuntimeError, UnitCheck, UnitCheckDecision,
};
use khive_storage::types::{SqlColumnError, SqlRow, SqlStatement, SqlValue};
use khive_storage::SqlReader;
use khive_types::{EventKind, SubstrateKind, ToolCheckDecidedPayload};

use crate::pin::{invalidating_registration, registration_snapshot, visible_registration};
use crate::RegistryPin;

pub(crate) mod restore_cutoff;

/// Read a bounded non-negative integer; absent or null returns the supplied default.
/// The caller supplies a maximum of at least one.
pub fn opt_u32(params: &Value, key: &str, default: u32, max: u32) -> Result<u32, RuntimeError> {
    match params.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(v) => v
            .as_u64()
            .map(|n| u32::try_from(n).unwrap_or(u32::MAX).clamp(1, max))
            .ok_or_else(|| {
                RuntimeError::InvalidInput(format!("{key} must be a non-negative integer"))
            }),
    }
}

pub use khive_storage::now_micros;

/// The bytes a call's argument digest starts with, before one zero byte
/// (ADR-180 Amendment 14 item 1).
const ARGS_DIGEST_DOMAIN: &[u8] = b"khive.tool-call-args.v1";

/// The canonical bytes of the JSON object a call dispatches. Amendment 2's
/// serializer is the only one used, so key order does not move the bytes and
/// any value does.
pub fn canonical_call_args(args: &Value) -> Result<Vec<u8>, RuntimeError> {
    khive_types::canonical_json_bytes(args)
        .map_err(|error| RuntimeError::InvalidInput(format!("args cannot be serialized: {error}")))
}

/// The argument digest of a call whose canonical argument bytes are
/// `canonical`: BLAKE3 over the domain bytes, one zero byte and those bytes,
/// written as lowercase hex (ADR-180 Amendment 14 item 1).
pub fn call_args_digest(canonical: &[u8]) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(ARGS_DIGEST_DOMAIN);
    hasher.update(&[0]);
    hasher.update(canonical);
    hasher.finalize().to_hex().to_string()
}

/// [`call_args_digest`] of the canonical bytes of `args`.
pub fn args_digest(args: &Value) -> Result<String, RuntimeError> {
    canonical_call_args(args).map(|bytes| call_args_digest(&bytes))
}

/// Prepare the namespace-local authorization changes for a captured registry row.
/// Execute these only with the row's guarded retirement in the same writer unit.
pub fn registry_retirement_statements(
    namespace: &str,
    registry_id: Uuid,
    name: &str,
    retired_at: i64,
    actor: &str,
) -> [SqlStatement; 2] {
    [
        SqlStatement::new(
            khive_runtime::sql!("unregister-policies"),
            vec![
                SqlValue::Integer(retired_at),
                SqlValue::Text(actor.into()),
                SqlValue::Text(namespace.into()),
                SqlValue::Text(name.into()),
            ],
        )
        .labelled("tool-unregister-policies"),
        SqlStatement::new(
            khive_runtime::sql!("unregister-grants"),
            vec![
                SqlValue::Integer(retired_at),
                SqlValue::Text(actor.into()),
                SqlValue::Text(namespace.into()),
                SqlValue::Text(registry_id.to_string()),
                SqlValue::Text(name.into()),
            ],
        )
        .labelled("tool-unregister-grants"),
    ]
}

/// Live `allow` rules a source correction retires (ADR-180 Amendment 13):
/// every live `allow` row in the namespace whose tool label holds no `*` and
/// equals `name` under the registry's ASCII fold, for any actor label.
pub(crate) async fn source_correction_policies(
    rt: &KhiveRuntime,
    namespace: &str,
    name: &str,
) -> Result<Vec<PolicyRow>, RuntimeError> {
    let mut reader = rt.sql().reader().await?;
    let rows = reader
        .query_all(
            SqlStatement::new(
                khive_runtime::sql!("correct-source-policies-select"),
                vec![
                    SqlValue::Text(namespace.into()),
                    SqlValue::Text(name.to_ascii_lowercase()),
                ],
            )
            .labelled("tool-correct-source-policies-select"),
        )
        .await?;
    rows.iter().map(PolicyRow::from_row).collect()
}

/// The guarded statements that retire exactly the `listed` rules in the
/// correction's transaction. The first retires the listed rows and must touch
/// all of them; the second covers every matching rule still live and must
/// touch none, so a rule written or retired after the read refuses the unit.
pub(crate) fn source_correction_statements(
    namespace: &str,
    name: &str,
    listed: &[String],
    retired_at: i64,
    actor: &str,
) -> Result<Vec<khive_runtime::atomic_plan::PlanStatement>, RuntimeError> {
    use khive_runtime::atomic_plan::{AffectedRowGuard, PlanStatement};

    let listed_json = serde_json::to_string(listed)
        .map_err(|error| RuntimeError::Internal(format!("policy id list: {error}")))?;
    let count = u64::try_from(listed.len())
        .map_err(|_| RuntimeError::Internal("policy id list is too long".into()))?;
    let retire = |ids: SqlValue, label: &str| {
        SqlStatement::new(
            khive_runtime::sql!("correct-source-policies"),
            vec![
                SqlValue::Integer(retired_at),
                SqlValue::Text(actor.into()),
                SqlValue::Text(namespace.into()),
                SqlValue::Text(name.to_ascii_lowercase()),
                ids,
            ],
        )
        .labelled(label)
    };
    Ok(vec![
        PlanStatement {
            statement: retire(SqlValue::Text(listed_json), "tool-correct-source-policies"),
            guard: Some(AffectedRowGuard::exactly(count)),
        },
        PlanStatement {
            statement: retire(SqlValue::Null, "tool-correct-source-unlisted-policies"),
            guard: Some(AffectedRowGuard::exactly(0)),
        },
    ])
}

/// Granted rows in the namespace pinned to `registry_id` at `digest`.
pub(crate) async fn granted_on_digest(
    rt: &KhiveRuntime,
    namespace: &str,
    registry_id: Uuid,
    digest: &str,
) -> Result<u64, RuntimeError> {
    let mut reader = rt.sql().reader().await?;
    let rows = reader
        .query_all(
            SqlStatement::new(
                khive_runtime::sql!("correct-source-grants-inactive"),
                vec![
                    SqlValue::Text(namespace.into()),
                    SqlValue::Text(registry_id.to_string()),
                    SqlValue::Text(digest.into()),
                ],
            )
            .labelled("tool-correct-source-grants-inactive"),
        )
        .await?;
    let row = rows
        .first()
        .ok_or_else(|| RuntimeError::Internal("grant count returned no row".into()))?;
    let count = row
        .i64("inactive")
        .map_err(|error| RuntimeError::Internal(format!("grant count: {error}")))?;
    u64::try_from(count).map_err(|_| RuntimeError::Internal("grant count is negative".into()))
}

/// One reported row: its id and actor label, with its decision for a policy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ReportedRow {
    pub id: String,
    pub actor: String,
    pub decision: Option<String>,
}

impl ReportedRow {
    fn from_row(row: &SqlRow, with_decision: bool) -> Result<Self, RuntimeError> {
        let column = |name: &str| {
            row.text(name)
                .map(str::to_owned)
                .map_err(|error| RuntimeError::Internal(format!("reported row {name}: {error}")))
        };
        Ok(Self {
            id: column("id")?,
            actor: column("actor")?,
            decision: if with_decision {
                Some(column("decision")?)
            } else {
                None
            },
        })
    }
}

async fn reported_rows(
    reader: &mut dyn SqlReader,
    statement: SqlStatement,
    with_decision: bool,
) -> Result<Vec<ReportedRow>, RuntimeError> {
    let rows = reader.query_all(statement).await?;
    rows.iter()
        .map(|row| ReportedRow::from_row(row, with_decision))
        .collect()
}

/// Unpinned granted rows a restore ends (ADR-180 Amendment 13 item 2): the rows
/// the first-registration invalidation ends for `name` in the namespace.
pub(crate) async fn restore_invalidated_grants(
    rt: &KhiveRuntime,
    namespace: &str,
    name: &str,
) -> Result<Vec<ReportedRow>, RuntimeError> {
    let mut reader = rt.sql().reader().await?;
    reported_rows(
        reader.as_mut(),
        SqlStatement::new(
            khive_runtime::sql!("restore-grants-invalidate-select"),
            vec![
                SqlValue::Text(namespace.into()),
                SqlValue::Text(name.to_ascii_lowercase()),
            ],
        )
        .labelled("tool-restore-grants-select"),
        false,
    )
    .await
}

/// The guarded statements that invalidate exactly the `listed` grants in the
/// restore's transaction, stamped with the restored row's id and `restored_at`.
/// The first must touch every listed row; the second covers every matching
/// grant still active and must touch none, so a grant decided after the read
/// refuses the unit.
pub(crate) fn restore_invalidation_statements(
    namespace: &str,
    registry_id: Uuid,
    name: &str,
    listed: &[String],
    restored_at: i64,
) -> Result<Vec<khive_runtime::atomic_plan::PlanStatement>, RuntimeError> {
    use khive_runtime::atomic_plan::{AffectedRowGuard, PlanStatement};

    let listed_json = serde_json::to_string(listed)
        .map_err(|error| RuntimeError::Internal(format!("grant id list: {error}")))?;
    let count = u64::try_from(listed.len())
        .map_err(|_| RuntimeError::Internal("grant id list is too long".into()))?;
    let invalidate = |ids: SqlValue, label: &str| {
        SqlStatement::new(
            khive_runtime::sql!("restore-grants-invalidate"),
            vec![
                SqlValue::Text(registry_id.to_string()),
                SqlValue::Integer(restored_at),
                SqlValue::Text(namespace.into()),
                SqlValue::Text(name.to_ascii_lowercase()),
                ids,
            ],
        )
        .labelled(label)
    };
    Ok(vec![
        PlanStatement {
            statement: invalidate(SqlValue::Text(listed_json), "tool-restore-grants"),
            guard: Some(AffectedRowGuard::exactly(count)),
        },
        PlanStatement {
            statement: invalidate(SqlValue::Null, "tool-restore-unlisted-grants"),
            guard: Some(AffectedRowGuard::exactly(0)),
        },
    ])
}

/// What a restore reports and does not change: the policies and grants the
/// retirement stamped (matched on its own time and, for grants, its note), and
/// the live exact-name policies that decide the restored name.
pub(crate) struct RestoreReport {
    pub policies_not_reinstated: Vec<ReportedRow>,
    pub grants_not_reinstated: Vec<ReportedRow>,
    pub policies_in_force: Vec<ReportedRow>,
}

pub(crate) async fn restore_report(
    rt: &KhiveRuntime,
    namespace: &str,
    registry_id: Uuid,
    name: &str,
    retired_at: i64,
) -> Result<RestoreReport, RuntimeError> {
    let mut reader = rt.sql().reader().await?;
    let policies_not_reinstated = reported_rows(
        reader.as_mut(),
        SqlStatement::new(
            khive_runtime::sql!("restore-policies-not-reinstated"),
            vec![
                SqlValue::Text(namespace.into()),
                SqlValue::Integer(retired_at),
                SqlValue::Text(name.into()),
            ],
        )
        .labelled("tool-restore-policies-not-reinstated"),
        true,
    )
    .await?;
    let grants_not_reinstated = reported_rows(
        reader.as_mut(),
        SqlStatement::new(
            khive_runtime::sql!("restore-grants-not-reinstated"),
            vec![
                SqlValue::Text(namespace.into()),
                SqlValue::Integer(retired_at),
                SqlValue::Text(registry_id.to_string()),
                SqlValue::Text(name.into()),
            ],
        )
        .labelled("tool-restore-grants-not-reinstated"),
        false,
    )
    .await?;
    let policies_in_force = reported_rows(
        reader.as_mut(),
        SqlStatement::new(
            khive_runtime::sql!("restore-policies-in-force"),
            vec![
                SqlValue::Text(namespace.into()),
                SqlValue::Text(name.to_ascii_lowercase()),
            ],
        )
        .labelled("tool-restore-policies-in-force"),
        true,
    )
    .await?;
    Ok(RestoreReport {
        policies_not_reinstated,
        grants_not_reinstated,
        policies_in_force,
    })
}

/// The caller's actor as one label, `kind:id`, except that the plain `actor`
/// kind collapses to its id so a configured `lambda:khive` reads back as
/// itself.
pub fn actor_label(token: &NamespaceToken) -> String {
    token.actor().label()
}

fn text(row: &SqlRow, col: &str) -> Option<String> {
    match row.get(col) {
        Some(SqlValue::Text(s)) => Some(s.clone()),
        Some(SqlValue::Uuid(u)) => Some(u.to_string()),
        Some(SqlValue::Json(v)) => Some(v.to_string()),
        _ => None,
    }
}

// Accept legacy REAL values only when their conversion to i64 is exact.
// i64::MAX as f64 rounds to 2^63, so the upper bound is exclusive.
fn timestamp(row: &SqlRow, kind: &str, id: &str, col: &str) -> Result<Option<i64>, RuntimeError> {
    let invalid = || {
        RuntimeError::Internal(format!(
            "invalid {kind} row {id}: SQL column {col} must be an integer timestamp or NULL"
        ))
    };
    match row.get(col) {
        Some(SqlValue::Null) => Ok(None),
        Some(SqlValue::Integer(value)) => Ok(Some(*value)),
        Some(SqlValue::Float(value))
            if value.is_finite()
                && value.fract() == 0.0
                && *value >= i64::MIN as f64
                && *value < i64::MAX as f64 =>
        {
            Ok(Some(*value as i64))
        }
        _ => Err(invalid()),
    }
}

fn required_timestamp(row: &SqlRow, kind: &str, id: &str, col: &str) -> Result<i64, RuntimeError> {
    timestamp(row, kind, id, col)?.ok_or_else(|| {
        RuntimeError::Internal(format!(
            "invalid {kind} row {id}: SQL column {col} must not be NULL"
        ))
    })
}

// A counted grant's remaining uses: NULL for an uncounted grant, otherwise a
// non-negative integer. Any other stored value is a malformed row, never a
// count: a grant whose count cannot be read must not allow.
fn uses_left(row: &SqlRow, id: &str) -> Result<Option<i64>, RuntimeError> {
    match row.get("uses_left") {
        Some(SqlValue::Null) => Ok(None),
        Some(SqlValue::Integer(value)) if *value >= 0 => Ok(Some(*value)),
        _ => Err(RuntimeError::Internal(format!(
            "invalid tool_grants row {id}: SQL column uses_left must be a non-negative integer or NULL"
        ))),
    }
}

// The digest an argument-bound grant carries: NULL for an unbound grant,
// otherwise text. Any other stored value is a malformed row, never an unbound
// grant: a grant whose binding cannot be read must not allow every call.
fn bound_digest(row: &SqlRow, id: &str) -> Result<Option<String>, RuntimeError> {
    match row.get("args_digest") {
        None | Some(SqlValue::Null) => Ok(None),
        Some(SqlValue::Text(value)) => Ok(Some(value.clone())),
        _ => Err(RuntimeError::Internal(format!(
            "invalid tool_grants row {id}: SQL column args_digest must be text or NULL"
        ))),
    }
}

// SQLite evaluates activity before Rust sees a row. Rank malformed
// timestamps first so an invalid inactive row cannot disappear into a default
// allow. The bounds match `timestamp` and keep the upper endpoint exclusive.
fn malformed_timestamp_sql(col: &str, required: bool) -> String {
    let accepted = if required {
        "'integer', 'real'"
    } else {
        "'integer', 'real', 'null'"
    };
    format!(
        "(typeof({col}) NOT IN ({accepted}) OR (typeof({col}) = 'real' AND \
         ({col} < -9223372036854775808.0 OR {col} >= 9223372036854775808.0 \
          OR {col} != CAST({col} AS INTEGER))))"
    )
}

fn malformed_policy_timestamp_sql() -> String {
    [
        ("created_at", true),
        ("updated_at", false),
        ("deleted_at", false),
    ]
    .into_iter()
    .map(|(column, required)| malformed_timestamp_sql(column, required))
    .collect::<Vec<_>>()
    .join(" OR ")
}

// Keep this predicate identical to the malformed-grant partial index in 008.
fn malformed_grant_timestamp_sql() -> String {
    [
        ("requested_at", true),
        ("decided_at", false),
        ("expires_at", false),
        ("invalidated_at", false),
    ]
    .into_iter()
    .map(|(column, required)| malformed_timestamp_sql(column, required))
    .collect::<Vec<_>>()
    .join(" OR ")
}

// Both probes are one statement: the read and write lookups must not miss a
// malformed row inserted between checking history and selecting the live row.
fn current_policy_sql() -> String {
    let invalid = malformed_policy_timestamp_sql();
    format!(
        "SELECT {POLICY_COLUMNS} FROM tool_policy WHERE rowid = COALESCE(\
         (SELECT rowid FROM tool_policy \
          WHERE namespace = ?1 AND actor = ?2 AND tool = ?3 AND ({invalid}) \
          ORDER BY id ASC LIMIT 1), \
         (SELECT rowid FROM tool_policy \
          WHERE namespace = ?1 AND actor = ?2 AND tool = ?3 \
          AND deleted_at IS NULL LIMIT 1))"
    )
}

fn opt_text(v: Option<&str>) -> SqlValue {
    SqlValue::from_opt_text(v)
}

fn opt_int(v: Option<i64>) -> SqlValue {
    SqlValue::from_opt_i64(v)
}

fn iso(v: Option<i64>) -> Value {
    match v {
        Some(us) => Value::String(micros_to_iso(us)),
        None => Value::Null,
    }
}

/// `*` matches everything, a trailing `*` matches a prefix, anything else is
/// an exact match.
pub(crate) fn pattern_matches(pattern: &str, value: &str) -> bool {
    if pattern == "*" {
        return true;
    }
    if let Some(prefix) = pattern.strip_suffix('*') {
        return value.starts_with(prefix);
    }
    pattern == value
}

#[derive(Debug, Clone)]
pub(crate) struct PolicyRow {
    pub id: String,
    pub actor: String,
    pub tool: String,
    pub decision: String,
    pub note: Option<String>,
    pub created_at: i64,
    pub created_by: Option<String>,
    pub updated_at: i64,
    pub updated_by: Option<String>,
    pub history: Vec<Value>,
    pub deleted_at: Option<i64>,
    pub deleted_by: Option<String>,
}

impl PolicyRow {
    fn from_row(row: &SqlRow) -> Result<Self, RuntimeError> {
        Self::decode(row, false)
    }

    fn from_deciding_row(row: &SqlRow) -> Result<Self, RuntimeError> {
        Self::decode(row, true)
    }

    fn decode(row: &SqlRow, deciding_projection: bool) -> Result<Self, RuntimeError> {
        let required = |column: &str| {
            text(row, column)
                .ok_or_else(|| RuntimeError::Internal(format!("tool policy row has no {column}")))
        };
        let id = required("id")?;
        let created_at = required_timestamp(row, "tool_policy", &id, "created_at")?;
        let updated_at = if deciding_projection {
            created_at
        } else {
            // Legacy policy rows may have a NULL updated_at until their first
            // correction; a missing or malformed column is still an error.
            timestamp(row, "tool_policy", &id, "updated_at")?.unwrap_or(created_at)
        };
        let deleted_at = if deciding_projection {
            None
        } else {
            timestamp(row, "tool_policy", &id, "deleted_at")?
        };
        let history = text(row, "history")
            .map(|value| serde_json::from_str(&value))
            .transpose()
            .map_err(|error| {
                RuntimeError::Internal(format!("tool policy {id} has invalid history: {error}"))
            })?
            .unwrap_or_default();
        Ok(Self {
            id,
            actor: required("actor")?,
            tool: required("tool")?,
            decision: required("decision")?,
            note: text(row, "note"),
            created_at,
            created_by: text(row, "created_by"),
            updated_at,
            updated_by: text(row, "updated_by").or_else(|| text(row, "created_by")),
            history,
            deleted_at,
            deleted_by: text(row, "deleted_by"),
        })
    }

    pub(crate) fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "actor": self.actor,
            "tool": self.tool,
            "decision": self.decision,
            "note": self.note,
            "created_at": micros_to_iso(self.created_at),
            "created_by": self.created_by,
            "updated_at": micros_to_iso(self.updated_at),
            "updated_by": self.updated_by,
            "history": self.history,
            "deleted_at": iso(self.deleted_at),
            "deleted_by": self.deleted_by,
        })
    }
}

#[derive(Debug, Clone)]
pub(crate) struct GrantRow {
    pub id: String,
    pub actor: String,
    pub tool: String,
    pub scope: Option<String>,
    pub reason: Option<String>,
    pub status: String,
    pub requested_at: i64,
    pub decided_at: Option<i64>,
    pub decided_by: Option<String>,
    pub expires_at: Option<i64>,
    pub decision_note: Option<String>,
    pub registry_id: Option<String>,
    pub definition_digest: Option<String>,
    pub invalidated_by_registry_id: Option<String>,
    pub invalidated_at: Option<i64>,
    pub uses_left: Option<i64>,
    /// The digest of the one call a grant on this row approves, and that
    /// call's canonical arguments, both written once when the request is
    /// inserted (ADR-180 Amendment 14 item 2).
    pub args_digest: Option<String>,
    pub call_args: Option<String>,
    /// When `tool.call(request_id)` consumed the stored call, and the id of
    /// that call's `tool_called` event (ADR-180 Amendment 14 item 4).
    pub call_consumed_at: Option<i64>,
    pub call_receipt_id: Option<String>,
}

impl GrantRow {
    fn from_active_row(row: &SqlRow) -> Result<Self, RuntimeError> {
        let invalid = |error: SqlColumnError| {
            let id = row.text("id").unwrap_or("<unreadable id>");
            RuntimeError::Internal(format!("invalid tool_grants row {id}: {error}"))
        };
        // A selected malformed grant must not become a perpetual grant or fall
        // through to a policy/default decision. Other readers retain their contract.
        Ok(Self {
            id: row.text("id").map_err(invalid)?.to_owned(),
            actor: row.text("actor").map_err(invalid)?.to_owned(),
            tool: row.text("tool").map_err(invalid)?.to_owned(),
            scope: text(row, "scope"),
            reason: text(row, "reason"),
            status: row.text("status").map_err(invalid)?.to_owned(),
            requested_at: required_timestamp(
                row,
                "tool_grants",
                row.text("id").unwrap_or("<unreadable id>"),
                "requested_at",
            )?,
            decided_at: timestamp(
                row,
                "tool_grants",
                row.text("id").unwrap_or("<unreadable id>"),
                "decided_at",
            )?,
            decided_by: text(row, "decided_by"),
            expires_at: timestamp(
                row,
                "tool_grants",
                row.text("id").unwrap_or("<unreadable id>"),
                "expires_at",
            )?,
            decision_note: text(row, "decision_note"),
            registry_id: text(row, "registry_id"),
            definition_digest: text(row, "definition_digest"),
            invalidated_by_registry_id: text(row, "invalidated_by_registry_id"),
            invalidated_at: timestamp(
                row,
                "tool_grants",
                row.text("id").unwrap_or("<unreadable id>"),
                "invalidated_at",
            )?,
            uses_left: uses_left(row, row.text("id").unwrap_or("<unreadable id>"))?,
            args_digest: bound_digest(row, row.text("id").unwrap_or("<unreadable id>"))?,
            call_args: text(row, "call_args"),
            call_consumed_at: timestamp(
                row,
                "tool_grants",
                row.text("id").unwrap_or("<unreadable id>"),
                "call_consumed_at",
            )?,
            call_receipt_id: text(row, "call_receipt_id"),
        })
    }

    fn from_row(row: &SqlRow) -> Result<Self, RuntimeError> {
        let id = text(row, "id").ok_or_else(|| {
            RuntimeError::Internal(
                "invalid tool_grants row <unreadable id>: SQL column id is missing or invalid"
                    .into(),
            )
        })?;
        let required = |column: &str| {
            text(row, column).ok_or_else(|| {
                RuntimeError::Internal(format!(
                    "invalid tool_grants row {id}: SQL column {column} is missing or invalid"
                ))
            })
        };
        Ok(Self {
            id: id.clone(),
            actor: required("actor")?,
            tool: required("tool")?,
            scope: text(row, "scope"),
            reason: text(row, "reason"),
            status: required("status")?,
            requested_at: required_timestamp(row, "tool_grants", &id, "requested_at")?,
            decided_at: timestamp(row, "tool_grants", &id, "decided_at")?,
            decided_by: text(row, "decided_by"),
            expires_at: timestamp(row, "tool_grants", &id, "expires_at")?,
            decision_note: text(row, "decision_note"),
            registry_id: text(row, "registry_id"),
            definition_digest: text(row, "definition_digest"),
            invalidated_by_registry_id: text(row, "invalidated_by_registry_id"),
            invalidated_at: timestamp(row, "tool_grants", &id, "invalidated_at")?,
            uses_left: uses_left(row, &id)?,
            args_digest: bound_digest(row, &id)?,
            call_args: text(row, "call_args"),
            call_consumed_at: timestamp(row, "tool_grants", &id, "call_consumed_at")?,
            call_receipt_id: text(row, "call_receipt_id"),
        })
    }

    pub(crate) fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "actor": self.actor,
            "tool": self.tool,
            "scope": self.scope,
            "reason": self.reason,
            "status": self.status,
            "requested_at": micros_to_iso(self.requested_at),
            "decided_at": iso(self.decided_at),
            "decided_by": self.decided_by,
            "expires_at": iso(self.expires_at),
            "decision_note": self.decision_note,
            "registry_id": self.registry_id,
            "definition_digest": self.definition_digest,
            "invalidated_by_registry_id": self.invalidated_by_registry_id,
            "invalidated_at": iso(self.invalidated_at),
            "uses_left": self.uses_left,
            "args_digest": self.args_digest,
            // The stored call is shown as the object it was, so an approver
            // reads the exact call before deciding.
            "args": self.call_args.as_deref().map(|stored| {
                serde_json::from_str::<Value>(stored)
                    .unwrap_or_else(|_| Value::String(stored.to_string()))
            }),
            "call_consumed_at": iso(self.call_consumed_at),
            "call_receipt_id": self.call_receipt_id,
        })
    }
}

const GRANT_COLUMNS: &str = "id, actor, tool, scope, reason, status, requested_at, decided_at, decided_by, expires_at, decision_note, registry_id, definition_digest, invalidated_by_registry_id, invalidated_at, uses_left, args_digest, call_args, call_consumed_at, call_receipt_id";
const POLICY_COLUMNS: &str = "id, actor, tool, decision, note, created_at, created_by, updated_at, updated_by, history, deleted_at, deleted_by";

pub(crate) async fn list_policies(
    rt: &KhiveRuntime,
    ns: &str,
    actor: Option<&str>,
    policy_id: Option<&str>,
    limit: u32,
) -> Result<Vec<PolicyRow>, RuntimeError> {
    let mut sql = format!("SELECT {POLICY_COLUMNS} FROM tool_policy WHERE namespace = ?1");
    let mut params = vec![SqlValue::Text(ns.to_string())];
    if let Some(policy_id) = policy_id {
        params.push(SqlValue::Text(policy_id.to_string()));
        sql.push_str(&format!(" AND id = ?{}", params.len()));
    }
    if let Some(actor) = actor {
        params.push(SqlValue::Text(actor.to_string()));
        sql.push_str(&format!(
            " AND {}",
            pattern_match_sql("actor", params.len())
        ));
    }
    params.push(SqlValue::Integer(i64::from(limit)));
    sql.push_str(&format!(
        " ORDER BY created_at DESC LIMIT ?{}",
        params.len()
    ));
    let mut reader = rt.sql().reader().await?;
    let rows = reader
        .query_all(SqlStatement {
            sql,
            params,
            label: Some("tool_policy_list".into()),
        })
        .await?;
    rows.iter().map(PolicyRow::from_row).collect()
}

/// One cursor page of policy rows and the cursor of the next page, `None`
/// once the filtered rows are exhausted.
///
/// The order is `created_at DESC, id DESC`. The id breaks ties between rows
/// created in the same microsecond, so every row has exactly one place and a
/// walk visits each row once. The cursor is the id of the last row returned;
/// each page reads that row's creation time again, so the cursor names a row
/// and holds no position of its own. A cursor naming no row in the namespace
/// is refused. The actor filter is applied on every page, so a walk keeps the
/// filter its caller passes with each cursor.
pub(crate) async fn list_policies_after(
    rt: &KhiveRuntime,
    ns: &str,
    actor: Option<&str>,
    after: Option<&str>,
    limit: u32,
) -> Result<(Vec<PolicyRow>, Option<String>), RuntimeError> {
    let mut sql = format!("SELECT {POLICY_COLUMNS} FROM tool_policy WHERE namespace = ?1");
    let mut params = vec![SqlValue::Text(ns.to_string())];
    if let Some(after) = after {
        let boundary = list_policies(rt, ns, None, Some(after), 1)
            .await?
            .into_iter()
            .next()
            .ok_or_else(|| {
                RuntimeError::InvalidInput(format!(
                    "after names no policy row in this namespace: {after}; pass the next_after of the previous page"
                ))
            })?;
        params.push(SqlValue::Integer(boundary.created_at));
        let created = params.len();
        params.push(SqlValue::Text(boundary.id));
        let id = params.len();
        sql.push_str(&format!(
            " AND (created_at < ?{created} OR (created_at = ?{created} AND id < ?{id}))"
        ));
    }
    if let Some(actor) = actor {
        params.push(SqlValue::Text(actor.to_string()));
        sql.push_str(&format!(
            " AND {}",
            pattern_match_sql("actor", params.len())
        ));
    }
    params.push(SqlValue::Integer(i64::from(limit) + 1));
    sql.push_str(&format!(
        " ORDER BY created_at DESC, id DESC LIMIT ?{}",
        params.len()
    ));
    let mut reader = rt.sql().reader().await?;
    let rows = reader
        .query_all(SqlStatement {
            sql,
            params,
            label: Some("tool_policy_page".into()),
        })
        .await?;
    let mut rows = rows
        .iter()
        .map(PolicyRow::from_row)
        .collect::<Result<Vec<_>, _>>()?;
    let next_after = if rows.len() > limit as usize {
        rows.truncate(limit as usize);
        rows.last().map(|row| row.id.clone())
    } else {
        None
    };
    Ok((rows, next_after))
}

/// Match a trusted pattern expression against the bound value. Tool callers
/// pass `lower(tool)` and ASCII-folded bytes; actor callers retain exact bytes.
///
/// It compares bytes, because `pattern_matches` does and SQLite's text
/// functions do not: `LIKE` and `length()` read a TEXT value only up to its
/// first NUL. A stored `a\0b*` then does not end in `*` and never matches
/// `a\0bcd`, and tool names are not NUL-free. SQLite's built-in `lower()` uses
/// the complete byte length, so ASCII folding retains the suffix after NUL.
/// Every comparison therefore runs on `CAST(.. AS BLOB)`, where
/// `length()` counts bytes and `substr(x, -1)` is the last byte, and `X'2A'` is
/// `*`. A lone `*` gets its own arm: `substr` of a zero-length blob is NULL,
/// not an empty blob, so the prefix arm cannot match an empty value, and
/// `pattern_matches("*", "")` is true. No LIKE escaping is involved.
fn pattern_match_sql(col: &str, param: usize) -> String {
    let pattern = format!("CAST({col} AS BLOB)");
    let value = format!("CAST(?{param} AS BLOB)");
    format!(
        "({pattern} = X'2A' OR {pattern} = {value} OR (substr({pattern}, -1) = X'2A' \
         AND substr({value}, 1, length({pattern}) - 1) = substr({pattern}, 1, length({pattern}) - 1)))"
    )
}

/// Resolve the single deciding policy row for `(actor, tool)` in SQL.
///
/// The match predicate and the ranking both live in the statement, so the
/// query returns one row and needs no row cap. The previous form fetched the
/// newest 1,000 rows and ranked them in Rust. Once the table passed
/// the cap an older `deny` stopped being consulted with no error and no
/// marker. On an authorization surface that direction is fail-open (#2596).
///
/// `pattern_matches` admits exactly three shapes -- `*`, `prefix*`, and an
/// exact string -- so the SQL predicate is the same three cases, written in
/// [`pattern_match_sql`]. The specificity rank reads the same bytes: ranked on
/// text, a NUL-bearing prefix pattern would count as exact and tie with a real
/// exact row.
///
/// The trailing `created_at ASC, id ASC` is not decoration. Two different
/// patterns can sum to the same specificity (`lambda:*` with `t.x` against
/// `lambda:a` with `t.*`), and `DECISIONS` is closed and strictly ranked, so
/// such a tie always carries the same decision and only the reported
/// `policy_id` varies. Without a third key SQLite's choice among equals is
/// unspecified and moves with the plan, so one question answered twice can
/// cite different rows and an audit cannot reproduce itself. Oldest-first is
/// also what the previous Rust path did: `max_by_key` returns the LAST
/// maximal element and its input arrived `created_at DESC`.
pub(crate) async fn select_deciding_policy(
    rt: &KhiveRuntime,
    ns: &str,
    actor: &str,
    tool: &str,
) -> Result<Option<PolicyRow>, RuntimeError> {
    let actor_match = pattern_match_sql("actor", 2);
    let tool_match = pattern_match_sql("lower(tool)", 3);
    let rank = |col: &str| {
        format!(
            "CASE WHEN CAST({col} AS BLOB) = X'2A' THEN 0 \
             WHEN substr(CAST({col} AS BLOB), -1) = X'2A' THEN 1 ELSE 2 END"
        )
    };
    let invalid = [
        ("created_at", true),
        ("updated_at", false),
        ("deleted_at", false),
    ]
    .into_iter()
    .map(|(column, required)| {
        format!(
            "WHEN {} THEN '{column}'",
            malformed_timestamp_sql(column, required)
        )
    })
    .collect::<Vec<_>>()
    .join(" ");
    let malformed = malformed_policy_timestamp_sql();
    let specificity = format!("({} + {})", rank("actor"), rank("tool"));
    let policy_order = format!(
        "{specificity} DESC, CASE decision WHEN 'deny' THEN 2 WHEN 'ask' THEN 1 ELSE 0 END DESC, created_at ASC, id ASC"
    );
    let mut reader = rt.sql().reader().await?;
    let rows = reader
        .query_all(SqlStatement {
            sql: format!(
                "WITH bad AS MATERIALIZED (\
                 SELECT id, actor, tool, decision, created_at, \
                 CASE {invalid} ELSE NULL END AS invalid_timestamp, \
                 CASE WHEN deleted_at IS NULL THEN 1 ELSE 0 END AS policy_active \
                 FROM tool_policy WHERE namespace = ?1 AND {actor_match} AND {tool_match} \
                 AND ({malformed}) ORDER BY policy_active DESC, {policy_order} LIMIT 1), \
                 live AS MATERIALIZED (\
                 SELECT id, actor, tool, decision, created_at, NULL AS invalid_timestamp, \
                 1 AS policy_active FROM tool_policy \
                 WHERE namespace = ?1 AND deleted_at IS NULL AND {actor_match} AND {tool_match} \
                 AND NOT EXISTS (SELECT 1 FROM bad) ORDER BY {policy_order} LIMIT 1) \
                 SELECT * FROM bad UNION ALL SELECT * FROM live"
            ),
            params: vec![
                SqlValue::Text(ns.to_string()),
                SqlValue::Text(actor.to_string()),
                SqlValue::Blob(tool.to_ascii_lowercase().into_bytes()),
            ],
            label: Some("tool_policy_decide".into()),
        })
        .await?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    if let Some(column) = text(row, "invalid_timestamp") {
        let id = text(row, "id").unwrap_or_else(|| "<unreadable id>".into());
        return Err(RuntimeError::Internal(format!(
            "invalid tool_policy row {id}: SQL column {column} is not an exact integer timestamp"
        )));
    }
    let active = row.i64("policy_active").map_err(|error| {
        RuntimeError::Internal(format!("invalid tool_policy activity: {error}"))
    })?;
    match active {
        0 => Ok(None),
        1 => PolicyRow::from_deciding_row(row).map(Some),
        _ => Err(RuntimeError::Internal(
            "invalid tool_policy activity flag".into(),
        )),
    }
}

/// Resolve the grant that allows `(actor, tool)`, if any, in SQL.
///
/// `decide()` used to read the newest 500 `granted` rows and test each one in
/// Rust, so an active grant with 500 newer grants in front of it stopped being
/// honoured and the decision fell through to policy or the default (#2596).
/// That direction fails closed, and it is still a wrong answer: the caller holds
/// an approval the decision cannot see. The whole activity test and both
/// pattern matches are in the statement now, so it returns at most one row and
/// no cap bounds the rows it considers.
///
/// The activity clauses are the former in-memory test, one for one: status
/// `granted`, unexpired at `now`, not invalidated by a registration, and a pin
/// that is absent on both the row and the tool or names the tool's current
/// registry id and definition digest. A row carrying half a pin matches
/// neither arm.
///
/// Newest `requested_at` first is the order the capped read had. `id ASC` is
/// the final key here and in [`list_grants`], so a timestamp tie resolves the
/// same way every time and a check cites the grant `tool.requests` lists first.
pub(crate) async fn select_active_grant(
    rt: &KhiveRuntime,
    ns: &str,
    actor: &str,
    tool: &str,
    now: i64,
    registration: Option<&RegistryPin>,
    args_digest: Option<&str>,
) -> Result<Option<GrantRow>, RuntimeError> {
    let mut reader = rt.sql().reader().await?;
    Ok(select_grant_on(
        reader.as_mut(),
        ns,
        actor,
        tool,
        now,
        registration,
        args_digest,
        GrantSelector::ByActor,
    )
    .await?
    .map(|(grant, _)| grant))
}

enum GrantSelector<'a> {
    ByActor,
    Id(&'a str),
}

#[allow(clippy::too_many_arguments)]
async fn select_grant_on(
    reader: &mut dyn SqlReader,
    ns: &str,
    actor: &str,
    tool: &str,
    now: i64,
    registration: Option<&RegistryPin>,
    args_digest: Option<&str>,
    selector: GrantSelector<'_>,
) -> Result<Option<(GrantRow, bool)>, RuntimeError> {
    let (statement, by_id) =
        grant_select_statement(ns, actor, tool, now, registration, args_digest, selector);
    let rows = reader.query_all(statement).await?;
    grant_from_row(rows.first(), by_id)
}

/// The grant read [`select_grant_on`] runs, and whether it names one grant by
/// id. The activity term is written here and nowhere else.
fn grant_select_statement(
    ns: &str,
    actor: &str,
    tool: &str,
    now: i64,
    registration: Option<&RegistryPin>,
    args_digest: Option<&str>,
    selector: GrantSelector<'_>,
) -> (SqlStatement, bool) {
    let actor_match = pattern_match_sql("actor", 2);
    let tool_match = pattern_match_sql("lower(tool)", 3);
    let mut params = vec![
        SqlValue::Text(ns.to_string()),
        SqlValue::Text(actor.to_string()),
        SqlValue::Blob(tool.to_ascii_lowercase().into_bytes()),
        SqlValue::Integer(now),
    ];
    let pinned = match registration {
        None => "registry_id IS NULL AND definition_digest IS NULL",
        Some(pin) => {
            params.push(SqlValue::Text(pin.registry_id().to_string()));
            params.push(SqlValue::Text(pin.definition_digest().to_string()));
            // ADR-180 Amendment 13: a grant decided at or before the row's
            // restore answers for none of it, in any namespace.
            "registry_id = ?5 AND definition_digest = ?6 \
             AND NOT EXISTS (SELECT 1 FROM entities AS restored WHERE restored.id = ?5 \
             AND json_extract(restored.properties, '$.restored_at') >= tool_grants.decided_at)"
        }
    };
    // ADR-180 Amendment 14 item 3: a grant bound to one call's arguments is
    // live only for a call with that digest, and for no question that
    // describes no call.
    let bound = match args_digest {
        None => "args_digest IS NULL".to_string(),
        Some(digest) => {
            params.push(SqlValue::Text(digest.to_string()));
            format!("(args_digest IS NULL OR args_digest = ?{})", params.len())
        }
    };
    let scope = "namespace = ?1";
    let activity = format!(
        "{scope} AND status = 'granted' \
         AND {actor_match} AND {tool_match} \
         AND (expires_at IS NULL OR expires_at > ?4) \
         AND invalidated_by_registry_id IS NULL AND invalidated_at IS NULL \
         AND (uses_left IS NULL OR uses_left > 0) \
         AND {bound} \
         AND {pinned}"
    );
    let invalid = malformed_grant_timestamp_sql();
    let (sql, by_id, label) = match selector {
        GrantSelector::ByActor => (
            format!(
                "WITH bad AS MATERIALIZED (\
                 SELECT {GRANT_COLUMNS}, CASE WHEN ({activity}) THEN 1 ELSE 0 END AS grant_active \
                 FROM tool_grants WHERE {scope} AND {actor_match} AND {tool_match} \
                 AND ({invalid}) ORDER BY grant_active DESC, requested_at DESC, id ASC LIMIT 1), \
                 live AS MATERIALIZED (\
                 SELECT {GRANT_COLUMNS}, 1 AS grant_active FROM tool_grants \
                 WHERE {activity} AND NOT EXISTS (SELECT 1 FROM bad) \
                 ORDER BY requested_at DESC, id ASC LIMIT 1) \
                 SELECT * FROM bad UNION ALL SELECT * FROM live"
            ),
            false,
            "tool_grant_decide",
        ),
        GrantSelector::Id(grant_id) => {
            params.push(SqlValue::Text(grant_id.to_string()));
            let id_param = params.len();
            (
                format!(
                    "SELECT {GRANT_COLUMNS}, \
                     CASE WHEN ({activity}) THEN 1 ELSE 0 END AS grant_active \
                     FROM tool_grants WHERE {scope} AND id = ?{id_param} LIMIT 1"
                ),
                true,
                "tool_grant_active_by_id",
            )
        }
    };
    (
        SqlStatement {
            sql,
            params,
            label: Some(label.into()),
        },
        by_id,
    )
}

/// Decode the first row of a grant read with its `grant_active` term. A
/// by-actor read answers only an active grant; a by-id read answers the named
/// grant either way.
fn grant_from_row(
    row: Option<&SqlRow>,
    by_id: bool,
) -> Result<Option<(GrantRow, bool)>, RuntimeError> {
    let Some(row) = row else {
        return Ok(None);
    };
    // Parse the named row even when an activity term fails. A malformed grant
    // must not be reported as absent or inactive.
    let grant = GrantRow::from_active_row(row)?;
    let value = row.i64("grant_active").map_err(|error| {
        RuntimeError::Internal(format!("invalid tool_grants row {}: {error}", grant.id))
    })?;
    let active = match value {
        0 => false,
        1 => true,
        _ => {
            return Err(RuntimeError::Internal(format!(
                "invalid tool_grants row {}: grant_active must be 0 or 1",
                grant.id
            )))
        }
    };
    if !by_id && !active {
        return Ok(None);
    }
    Ok(Some((grant, active)))
}

/// Check the named grant using the caller's SQL reader and prepared inputs.
///
/// Uses the same activity predicate, pattern matching and strict row decoding as
/// [`decide`], but checks only `grant_id` in `ns`; another matching grant cannot
/// authorize it. A malformed named row is an error even when it is inactive.
/// The caller supplies the authorized namespace, evaluation time and registration
/// pin. Both `now` and the pin are snapshots: this function does not refresh the
/// registration or guarantee validity at consumption or commit time.
///
/// A unit may pass its writer as this reader and perform its dependent write on
/// that same writer. This function issues one statement, awaits nothing else,
/// acquires no connection, opens no transaction and appends no decision event.
/// A new production unit caller must still satisfy ADR-091's transaction audit.
/// See ADR-180 Amendment 7.
///
/// `args_digest` is the digest of the call the grant is consumed for, and
/// `None` describes no call, so a grant bound to one call's arguments is never
/// live for it (ADR-180 Amendment 14 item 3).
#[allow(clippy::too_many_arguments)]
pub async fn grant_is_active_on(
    reader: &mut dyn SqlReader,
    ns: &str,
    grant_id: &str,
    actor: &str,
    tool: &str,
    now: i64,
    registration: Option<&RegistryPin>,
    args_digest: Option<&str>,
) -> Result<bool, RuntimeError> {
    Ok(select_grant_on(
        reader,
        ns,
        actor,
        tool,
        now,
        registration,
        args_digest,
        GrantSelector::Id(grant_id),
    )
    .await?
    .map(|(_, active)| active)
    .unwrap_or(false))
}

pub(crate) struct PolicyWrite<'a> {
    pub actor: &'a str,
    pub tool: &'a str,
    pub decision: &'a str,
    pub note: Option<&'a str>,
    pub replaces: Option<&'a str>,
    pub author: &'a str,
}

pub(crate) async fn upsert_policy(
    rt: &KhiveRuntime,
    ns: &str,
    write: PolicyWrite<'_>,
) -> Result<PolicyRow, RuntimeError> {
    let ns = ns.to_string();
    let actor = write.actor.to_string();
    let tool = write.tool.to_string();
    let decision = write.decision.to_string();
    let note = write.note.map(str::to_string);
    let replaces = write.replaces.map(str::to_string);
    let author = write.author.to_string();
    let result = rt.sql().atomic_unit(Box::new(move |writer| Box::pin(async move {
        let outcome: Result<PolicyRow, RuntimeError> = async {
            let stored = writer.query_row(SqlStatement {
                sql: current_policy_sql(),
                params: vec![SqlValue::Text(ns.clone()), SqlValue::Text(actor.clone()), SqlValue::Text(tool.clone())],
                label: Some("tool_policy_current".into()),
            }).await?;
            let current = stored.as_ref().map(PolicyRow::from_row).transpose()?;
            if let Some(mut row) = current {
                if let Some(replaces) = replaces.as_deref() {
                    if replaces != row.id {
                        return Err(RuntimeError::InvalidInput(format!("policy_replacement_mismatch: {replaces} does not name live policy {}", row.id)));
                    }
                } else if row.decision == "deny" && decision != "deny" {
                    return Err(RuntimeError::InvalidInput(format!("policy_replacement_required: live policy {} is deny; supply replaces={} to change its decision", row.id, row.id)));
                }
                if row.decision == decision && row.note == note {
                    return Err(RuntimeError::InvalidInput(format!("policy_unchanged: policy {} already has decision {} and the same note", row.id, row.decision)));
                }
                let now = now_micros().max(row.updated_at.checked_add(1).ok_or_else(|| RuntimeError::InvalidInput(format!("tool policy {} timestamp is exhausted", row.id)))?);
                row.history.push(json!({
                    "decision": row.decision,
                    "note": row.note,
                    "timestamp": row.updated_at,
                    "author": row.updated_by,
                }));
                row.decision = decision;
                row.note = note;
                row.updated_at = now;
                row.updated_by = Some(author);
                writer.execute(SqlStatement {
                    sql: "UPDATE tool_policy SET decision = ?1, note = ?2, updated_at = ?3, updated_by = ?4, history = ?5 WHERE namespace = ?6 AND id = ?7 AND deleted_at IS NULL".into(),
                    params: vec![SqlValue::Text(row.decision.clone()), opt_text(row.note.as_deref()), SqlValue::Integer(row.updated_at), opt_text(row.updated_by.as_deref()), SqlValue::Text(serde_json::to_string(&row.history).map_err(|error| RuntimeError::Internal(error.to_string()))?), SqlValue::Text(ns), SqlValue::Text(row.id.clone())],
                    label: Some("tool_policy_correct".into()),
                }).await?;
                Ok(row)
            } else {
                if let Some(replaces) = replaces {
                    return Err(RuntimeError::InvalidInput(format!("policy_replacement_missing: {replaces} is not the live policy for actor {actor:?}, tool {tool:?} in namespace {ns:?}")));
                }
                let now = now_micros();
                let row = PolicyRow {
                    id: Uuid::new_v4().to_string(), actor, tool, decision, note,
                    created_at: now, created_by: Some(author.clone()), updated_at: now,
                    updated_by: Some(author), history: Vec::new(), deleted_at: None, deleted_by: None,
                };
                writer.execute(SqlStatement {
                    sql: format!("INSERT INTO tool_policy ({POLICY_COLUMNS}, namespace) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?6, ?7, '[]', NULL, NULL, ?8)"),
                    params: vec![SqlValue::Text(row.id.clone()), SqlValue::Text(row.actor.clone()), SqlValue::Text(row.tool.clone()), SqlValue::Text(row.decision.clone()), opt_text(row.note.as_deref()), SqlValue::Integer(now), opt_text(row.created_by.as_deref()), SqlValue::Text(ns)],
                    label: Some("tool_policy_insert".into()),
                }).await?;
                Ok(row)
            }
        }.await;
        Ok(Box::new(outcome) as Box<dyn Any + Send>)
    }))).await?;
    *result
        .downcast::<Result<PolicyRow, RuntimeError>>()
        .map_err(|_| RuntimeError::Internal("unexpected tool policy transaction result".into()))?
}

pub(crate) async fn delete_policy(
    rt: &KhiveRuntime,
    ns: &str,
    actor: &str,
    tool: &str,
    author: &str,
) -> Result<PolicyRow, RuntimeError> {
    let ns = ns.to_string();
    let actor = actor.to_string();
    let tool = tool.to_string();
    let author = author.to_string();
    let result = rt.sql().atomic_unit(Box::new(move |writer| Box::pin(async move {
        let outcome: Result<PolicyRow, RuntimeError> = async {
            let stored = writer.query_row(SqlStatement {
                sql: current_policy_sql(),
                params: vec![SqlValue::Text(ns.clone()), SqlValue::Text(actor.clone()), SqlValue::Text(tool.clone())],
                label: Some("tool_policy_delete_current".into()),
            }).await?;
            let mut row = stored.as_ref().map(PolicyRow::from_row).transpose()?
                .ok_or_else(|| RuntimeError::NotFound(format!("no live tool policy for actor {actor:?}, tool {tool:?} in namespace {ns:?}")))?;
            row.deleted_at = Some(now_micros());
            row.deleted_by = Some(author);
            writer.execute(SqlStatement {
                sql: "UPDATE tool_policy SET deleted_at = ?1, deleted_by = ?2 WHERE namespace = ?3 AND id = ?4 AND deleted_at IS NULL".into(),
                params: vec![opt_int(row.deleted_at), opt_text(row.deleted_by.as_deref()), SqlValue::Text(ns), SqlValue::Text(row.id.clone())],
                label: Some("tool_policy_delete".into()),
            }).await?;
            Ok(row)
        }.await;
        Ok(Box::new(outcome) as Box<dyn Any + Send>)
    }))).await?;
    *result
        .downcast::<Result<PolicyRow, RuntimeError>>()
        .map_err(|_| RuntimeError::Internal("unexpected tool policy deletion result".into()))?
}

pub(crate) async fn list_grants(
    rt: &KhiveRuntime,
    ns: &str,
    status: Option<&str>,
    actor: Option<&str>,
    tool: Option<&str>,
    limit: u32,
) -> Result<Vec<GrantRow>, RuntimeError> {
    let mut sql = format!("SELECT {GRANT_COLUMNS} FROM tool_grants WHERE namespace = ?1");
    let mut params = vec![SqlValue::Text(ns.to_string())];
    if let Some(status) = status {
        params.push(SqlValue::Text(status.to_string()));
        sql.push_str(&format!(" AND status = ?{}", params.len()));
    }
    if let Some(tool) = tool {
        params.push(SqlValue::Text(tool.to_string()));
        sql.push_str(&format!(" AND tool = ?{}", params.len()));
    }
    if let Some(actor) = actor {
        params.push(SqlValue::Text(actor.to_string()));
        sql.push_str(&format!(" AND actor = ?{}", params.len()));
    }
    params.push(SqlValue::Integer(i64::from(limit)));
    sql.push_str(&format!(
        " ORDER BY requested_at DESC, id ASC LIMIT ?{}",
        params.len()
    ));
    let mut reader = rt.sql().reader().await?;
    let rows = reader
        .query_all(SqlStatement {
            sql,
            params,
            label: Some("tool_grants_list".into()),
        })
        .await?;
    rows.iter().map(GrantRow::from_row).collect()
}

pub(crate) async fn get_grant(
    rt: &KhiveRuntime,
    ns: &str,
    id: &str,
) -> Result<GrantRow, RuntimeError> {
    if id.len() < 8 || !id.chars().all(|ch| ch.is_ascii_hexdigit() || ch == '-') {
        return Err(RuntimeError::InvalidInput(
            "tool grant id must be a UUID or a prefix of at least 8 hex/dash characters".into(),
        ));
    }
    let mut reader = rt.sql().reader().await?;
    let rows = reader
        .query_all(SqlStatement {
            sql: format!(
                "SELECT {GRANT_COLUMNS} FROM tool_grants WHERE namespace = ?1 \
                 AND (id = ?2 OR id LIKE ?3) LIMIT 3"
            ),
            params: vec![
                SqlValue::Text(ns.to_string()),
                SqlValue::Text(id.to_string()),
                SqlValue::Text(format!("{id}%")),
            ],
            label: Some("tool_grants_get".into()),
        })
        .await?;
    let mut found: Vec<GrantRow> = rows
        .iter()
        .map(GrantRow::from_row)
        .collect::<Result<_, _>>()?;
    match found.len() {
        0 => Err(RuntimeError::NotFound(format!(
            "tool grant {id:?} not found"
        ))),
        1 => Ok(found.remove(0)),
        _ => Err(RuntimeError::Ambiguous(format!(
            "tool grant prefix {id:?} matches more than one row"
        ))),
    }
}

/// One call a request holds: its argument digest and canonical arguments
/// (ADR-180 Amendment 14 item 2).
pub(crate) struct StoredCall {
    pub args_digest: String,
    pub call_args: String,
}

pub(crate) async fn insert_grant_request(
    rt: &KhiveRuntime,
    ns: &str,
    actor: &str,
    tool: &str,
    scope: Option<&str>,
    reason: Option<&str>,
    call: Option<StoredCall>,
) -> Result<GrantRow, RuntimeError> {
    let (args_digest, call_args) = match call {
        Some(call) => (Some(call.args_digest), Some(call.call_args)),
        None => (None, None),
    };
    let row = GrantRow {
        id: Uuid::new_v4().to_string(),
        actor: actor.to_string(),
        tool: tool.to_string(),
        scope: scope.map(str::to_string),
        reason: reason.map(str::to_string),
        status: "requested".to_string(),
        requested_at: now_micros(),
        decided_at: None,
        decided_by: None,
        expires_at: None,
        decision_note: None,
        registry_id: None,
        definition_digest: None,
        invalidated_by_registry_id: None,
        invalidated_at: None,
        uses_left: None,
        args_digest,
        call_args,
        call_consumed_at: None,
        call_receipt_id: None,
    };
    let mut writer = rt.sql().writer().await?;
    writer
        .execute(SqlStatement {
            sql: "INSERT INTO tool_grants (id, namespace, actor, tool, scope, reason, status, requested_at, \
                  args_digest, call_args) \
                  VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)"
                .into(),
            params: vec![
                SqlValue::Text(row.id.clone()),
                SqlValue::Text(ns.to_string()),
                SqlValue::Text(row.actor.clone()),
                SqlValue::Text(row.tool.clone()),
                opt_text(row.scope.as_deref()),
                opt_text(row.reason.as_deref()),
                SqlValue::Text(row.status.clone()),
                SqlValue::Integer(row.requested_at),
                opt_text(row.args_digest.as_deref()),
                opt_text(row.call_args.as_deref()),
            ],
            label: Some("tool_grants_insert".into()),
        })
        .await?;
    Ok(row)
}

#[cfg(test)]
tokio::task_local! {
    static GRANT_PREPARED_PAUSE: (
        tokio::sync::mpsc::UnboundedSender<Option<String>>,
        std::sync::Arc<tokio::sync::Semaphore>,
    );
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn set_grant_status(
    rt: &KhiveRuntime,
    token: &NamespaceToken,
    prepared: &GrantRow,
    status: &str,
    decided_by: &str,
    expires_at: Option<i64>,
    uses: Option<i64>,
    note: Option<&str>,
) -> Result<GrantRow, RuntimeError> {
    let now = now_micros();
    let registration = if status == "granted" {
        visible_registration(rt, token, &prepared.tool).await?
    } else {
        None
    };
    let (pin, decided_at) = match registration.as_ref() {
        Some(row) => {
            let (pin, decided_at) = row.pin_and_decision_timestamp(now)?;
            (Some(pin), decided_at)
        }
        None => (None, now),
    };
    #[cfg(test)]
    if let Ok((ready, release)) =
        GRANT_PREPARED_PAUSE.try_with(|(ready, release)| (ready.clone(), release.clone()))
    {
        ready
            .send(pin.as_ref().map(|pin| pin.registry_id().to_string()))
            .expect("grant preparation observer");
        release
            .acquire()
            .await
            .expect("grant preparation release")
            .forget();
    }
    let prepared = prepared.clone();
    let ns = token.namespace().as_str().to_string();
    let visible_namespaces: Vec<String> = token
        .visible_namespace_strs()
        .into_iter()
        .map(str::to_owned)
        .collect();
    let status = status.to_string();
    let decided_by = decided_by.to_string();
    let note = note.map(str::to_string);

    // Only SQL and snapshot comparisons run under the writer. In particular,
    // canonicalizing caller-supplied schemas happens before atomic_unit.
    // An error after the UPDATE (the read-back of the decided row) fails the
    // unit so the writer rolls the decision back, and the caller gets that
    // error. A refusal before the UPDATE has written nothing and is returned
    // from a unit that commits nothing.
    let failure = std::sync::Arc::new(std::sync::Mutex::new(None::<RuntimeError>));
    let unit_failure = std::sync::Arc::clone(&failure);
    let result = rt.sql().atomic_unit(Box::new(move |writer| Box::pin(async move {
        let mut wrote = false;
        let row = writer.query_row(SqlStatement {
            sql: format!("SELECT {GRANT_COLUMNS} FROM tool_grants WHERE namespace = ?1 AND id = ?2"),
            params: vec![SqlValue::Text(ns.clone()), SqlValue::Text(prepared.id.clone())],
            label: Some("tool_grants_revalidate".into()),
        }).await?;
        let outcome: Result<GrantRow, RuntimeError> = async {
        let current = row.as_ref().map(GrantRow::from_row).transpose()?;
        if let Some(current) = current {
            if current.actor != prepared.actor || current.tool != prepared.tool {
                Err(RuntimeError::InvalidInput(format!("grant {} changed while preparing the decision; retry", &current.id[..8])))
            } else if let Err(error) = validate_transition(&current, &status, &decided_by) {
                Err(error)
            } else if status == "granted" && registration_snapshot(writer, &ns, &visible_namespaces, &current.tool).await? != registration {
                Err(RuntimeError::InvalidInput(format!("tool {:?} registration changed while preparing the grant; retry", current.tool)))
            } else {
                let (registry_id, definition_digest) = if status == "granted" {
                    (pin.as_ref().map(|pin| pin.registry_id().to_string()), pin.as_ref().map(|pin| pin.definition_digest().to_string()))
                } else {
                    (current.registry_id, current.definition_digest)
                };
                let (invalidated_by_registry_id, invalidated_at) = if status == "granted" && pin.is_some() {
                    (None, None)
                } else if status == "granted" && current.invalidated_by_registry_id.is_none() && current.invalidated_at.is_none() {
                    match invalidating_registration(writer, &ns, &current.tool).await? {
                        Some((id, at)) => (Some(id), Some(at)),
                        None => (None, None),
                    }
                } else {
                    (current.invalidated_by_registry_id, current.invalidated_at)
                };
                // A grant decision sets the count; a deny or revoke keeps it.
                // A grant on a request that holds one call allows that call
                // once unless the approver passes uses (ADR-180 Amendment 14
                // item 4).
                let uses_left = if status == "granted" {
                    uses.or(current.args_digest.as_ref().map(|_| 1))
                } else {
                    current.uses_left
                };
                writer.execute(SqlStatement {
                    sql: "UPDATE tool_grants SET status = ?1, decided_at = ?2, decided_by = ?3, \
                          expires_at = ?4, decision_note = ?5, registry_id = ?6, definition_digest = ?7, \
                          invalidated_by_registry_id = ?8, invalidated_at = ?9, uses_left = ?10 \
                          WHERE namespace = ?11 AND id = ?12".into(),
                    params: vec![SqlValue::Text(status.clone()), SqlValue::Integer(decided_at),
                        SqlValue::Text(decided_by.clone()), opt_int(expires_at), opt_text(note.as_deref()),
                        opt_text(registry_id.as_deref()), opt_text(definition_digest.as_deref()),
                        opt_text(invalidated_by_registry_id.as_deref()), opt_int(invalidated_at),
                        opt_int(uses_left),
                        SqlValue::Text(ns.clone()), SqlValue::Text(prepared.id.clone())],
                    label: Some("tool_grants_decide".into()),
                }).await?;
                wrote = true;
                let row = writer.query_row(SqlStatement {
                    sql: format!("SELECT {GRANT_COLUMNS} FROM tool_grants WHERE namespace = ?1 AND id = ?2"),
                    params: vec![SqlValue::Text(ns), SqlValue::Text(prepared.id)],
                    label: Some("tool_grants_decided".into()),
                }).await?;
                row.as_ref().map(GrantRow::from_row).transpose()?.ok_or_else(|| RuntimeError::Internal("decided tool grant disappeared".into()))
            }
        } else {
            Err(RuntimeError::NotFound(format!("tool grant {:?} not found", prepared.id)))
        }
        }.await;
        match outcome {
            Err(error) if wrote => {
                let message = format!("tool grant decision rolled back: {error}");
                if let Ok(mut slot) = unit_failure.lock() {
                    *slot = Some(error);
                }
                Err(khive_storage::StorageError::Internal(message))
            }
            outcome => Ok(Box::new(outcome) as Box<dyn Any + Send>),
        }
    }))).await;
    let result = match result {
        Ok(result) => result,
        Err(error) => {
            let failed = failure.lock().ok().and_then(|mut slot| slot.take());
            return Err(failed.unwrap_or_else(|| error.into()));
        }
    };
    *result
        .downcast::<Result<GrantRow, RuntimeError>>()
        .map_err(|_| RuntimeError::Internal("unexpected tool grant transaction result".into()))?
}

pub(crate) fn validate_transition(
    current: &GrantRow,
    status: &str,
    decider: &str,
) -> Result<(), RuntimeError> {
    let allowed = match status {
        "granted" => matches!(current.status.as_str(), "requested" | "denied"),
        "denied" => matches!(current.status.as_str(), "requested" | "granted"),
        "revoked" => current.status == "granted",
        _ => false,
    };
    if !allowed {
        return Err(RuntimeError::InvalidInput(format!(
            "grant {} is {}; cannot move it to {status}",
            &current.id[..8],
            current.status
        )));
    }
    // Grant lookup treats the stored actor as a pattern, including legacy
    // wildcard requests. The decider must not match the grant it is approving.
    if status == "granted" && pattern_matches(&current.actor, decider) {
        return Err(RuntimeError::InvalidInput(format!(
            "grant {} is {} and was requested by {}; a requester cannot grant its own request",
            &current.id[..8],
            current.status,
            current.actor
        )));
    }
    Ok(())
}

/// One policy decision and where it came from.
#[derive(Debug, Clone)]
pub struct Decision {
    pub decision: String,
    pub source: String,
    pub grant_id: Option<String>,
    pub policy_id: Option<String>,
    pub expires_at: Option<i64>,
    pub side_effect: Option<String>,
    /// Uses left on the counted grant that allowed, as of the decision. `None`
    /// for an uncounted grant and for a policy or default decision.
    pub uses_left: Option<i64>,
}

impl Decision {
    pub fn to_json(&self) -> Value {
        let mut value = json!({
            "decision": self.decision,
            "source": self.source,
            "grant_id": self.grant_id,
            "policy_id": self.policy_id,
            "expires_at": iso(self.expires_at),
            "side_effect": self.side_effect,
        });
        if let Some(uses_left) = self.uses_left {
            value["uses_left"] = json!(uses_left);
        }
        value
    }
}

/// The call sites that produce decision receipts.
#[derive(Clone, Copy)]
pub enum DecisionCaller {
    ToolCheck,
    ExecRun,
    ToolCall,
}

impl DecisionCaller {
    fn verb(self) -> &'static str {
        match self {
            Self::ToolCheck => "tool.check",
            Self::ExecRun => "exec.run",
            Self::ToolCall => "tool.call",
        }
    }
}

pub struct DecisionInvocation<'a> {
    pub token: &'a NamespaceToken,
    pub actor: &'a str,
    pub tool: &'a str,
    pub registered: bool,
    pub caller: DecisionCaller,
    /// The digest of the call being decided, or `None` when the caller
    /// described no call (ADR-180 Amendment 14 item 3). `exec.run` passes
    /// `None`.
    pub args_digest: Option<&'a str>,
}

/// Compute and persist one decision for either public caller. Other policy
/// probes use `decide` directly and do not produce decision receipts.
pub async fn decide_with_receipt(
    rt: &KhiveRuntime,
    invocation: DecisionInvocation<'_>,
    side_effect: Option<&str>,
    registration: Option<&RegistryPin>,
) -> Result<Decision, RuntimeError> {
    decide_and_record(rt, invocation, side_effect, registration)
        .await
        .map(|(decision, _)| decision)
}

/// [`decide_with_receipt`], also returning the id of the decision event it wrote.
///
/// The decision is returned only after its event is appended, and a failed
/// append is an error, so no caller acts on a decision that left no record
/// (ADR-180 Amendment 9 item 2). For `tool.call` the event also names the
/// registry row the decision was evaluated against.
pub(crate) async fn decide_and_record(
    rt: &KhiveRuntime,
    invocation: DecisionInvocation<'_>,
    side_effect: Option<&str>,
    registration: Option<&RegistryPin>,
) -> Result<(Decision, Uuid), RuntimeError> {
    // The receipt copies both strings into the namespace event log, so screen
    // both before persisting the decision.
    let record = invocation.caller.verb();
    secret_gate::check_at(invocation.actor, record, "actor")?;
    match invocation.caller {
        DecisionCaller::ToolCheck | DecisionCaller::ToolCall => {
            check_tool_reference_at(invocation.tool, record)?
        }
        DecisionCaller::ExecRun => secret_gate::check_at(invocation.tool, record, "tool")?,
    }
    let decision = decide_for_call(
        rt,
        invocation.token.namespace().as_str(),
        invocation.actor,
        invocation.tool,
        side_effect,
        registration,
        invocation.args_digest,
    )
    .await?;
    let payload = ToolCheckDecidedPayload {
        actor: invocation.actor.to_string(),
        tool: invocation.tool.to_string(),
        registered: invocation.registered,
        decision: decision.decision.clone(),
        source: decision.source.clone(),
        id: decision
            .grant_id
            .clone()
            .or_else(|| decision.policy_id.clone()),
        scope: None,
        caller_verb: invocation.caller.verb().to_string(),
        registry_id: None,
        definition_digest: None,
        args_digest: invocation.args_digest.map(str::to_string),
    };
    let payload = match (invocation.caller, registration) {
        (DecisionCaller::ToolCall, Some(pin)) => ToolCheckDecidedPayload {
            registry_id: Some(pin.registry_id().to_string()),
            definition_digest: Some(pin.definition_digest().to_string()),
            ..payload
        },
        _ => payload,
    };
    let event = khive_storage::Event::new(
        invocation.token.namespace().as_str(),
        "tool.check",
        EventKind::ToolCheckDecided,
        SubstrateKind::Event,
        actor_label(invocation.token),
    )
    .with_payload(json!(payload));
    let id = event.id;
    append_event(rt, invocation.token, event).await?;
    Ok((decision, id))
}

#[cfg(test)]
tokio::task_local! {
    /// Event kinds whose append fails inside this scope. Tests of ADR-180
    /// Amendment 9's record-before-dispatch rule inject the failures here.
    pub(crate) static FAIL_APPEND: &'static [EventKind];
}

/// Append one decision or call event to the caller's namespace event log.
pub(crate) async fn append_event(
    rt: &KhiveRuntime,
    token: &NamespaceToken,
    event: khive_storage::Event,
) -> Result<(), RuntimeError> {
    #[cfg(test)]
    if FAIL_APPEND
        .try_with(|kinds| kinds.contains(&event.kind))
        .unwrap_or(false)
    {
        return Err(RuntimeError::Internal(format!(
            "injected append failure for a {} event",
            event.kind
        )));
    }
    rt.events(token)?.append_event(event).await?;
    Ok(())
}

pub(crate) fn check_tool_reference_at(tool: &str, record: &str) -> Result<(), RuntimeError> {
    if let Some((prefix, name)) = mcp_plugin_identifier_parts(tool) {
        // Keep the repeated plugin namespace from extending a provider-looking
        // prefix across the separator into an ordinary callable name. Each
        // identifier component is still checked independently.
        secret_gate::check_at(prefix, record, "tool")?;
        return secret_gate::check_at(name, record, "tool");
    }
    secret_gate::check_at(tool, record, "tool")
}

fn mcp_plugin_identifier_parts(tool: &str) -> Option<(&str, &str)> {
    let rest = tool.strip_prefix("mcp__plugin_")?;
    let (prefixes, name) = rest.split_once("__")?;
    if !is_ordinary_registry_identifier(name) {
        return None;
    }

    prefixes
        .char_indices()
        .filter(|(_, ch)| *ch == '_')
        .find_map(|(separator, _)| {
            let prefix = &prefixes[..separator];
            let repeated = &prefixes[separator + 1..];
            (prefix == repeated && is_ordinary_registry_identifier(prefix))
                .then_some((prefix, name))
        })
}

fn is_ordinary_registry_identifier(value: &str) -> bool {
    !value.is_empty() && value.split(['_', '-', '.']).all(is_ordinary_registry_run)
}

fn is_ordinary_registry_run(run: &str) -> bool {
    if run.is_empty() || run.len() > 24 || !run.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
        return false;
    }
    if run.bytes().all(|byte| byte.is_ascii_digit()) {
        return true;
    }

    let bytes = run.as_bytes();
    let letter_end = bytes
        .iter()
        .position(|byte| !byte.is_ascii_alphabetic())
        .unwrap_or(bytes.len());
    if letter_end == 0 || !bytes[letter_end..].iter().all(|byte| byte.is_ascii_digit()) {
        return false;
    }

    let letters = &run[..letter_end];
    if letters.len() <= 4 {
        return true;
    }
    let transitions = letters
        .as_bytes()
        .windows(2)
        .filter(|pair| pair[0].is_ascii_uppercase() != pair[1].is_ascii_uppercase())
        .count();
    transitions as f64 / (letters.len() - 1) as f64 <= 0.3
}

/// Resolution order: an active grant allows; otherwise the most specific
/// matching policy row decides (ties: deny over ask over allow); otherwise
/// the side-effect default (read allows, everything else asks).
///
/// This asks about the tool with no call described, so a grant bound to one
/// call's arguments does not answer it; [`decide_for_call`] describes a call.
pub async fn decide(
    rt: &KhiveRuntime,
    ns: &str,
    actor: &str,
    tool: &str,
    side_effect: Option<&str>,
    registration: Option<&RegistryPin>,
) -> Result<Decision, RuntimeError> {
    decide_for_call(rt, ns, actor, tool, side_effect, registration, None).await
}

/// [`decide`] for the call whose argument digest is `args_digest`: a grant
/// bound to that digest answers it, and a grant bound to another does not
/// (ADR-180 Amendment 14 item 3). `None` describes no call.
pub async fn decide_for_call(
    rt: &KhiveRuntime,
    ns: &str,
    actor: &str,
    tool: &str,
    side_effect: Option<&str>,
    registration: Option<&RegistryPin>,
    args_digest: Option<&str>,
) -> Result<Decision, RuntimeError> {
    let now = now_micros();
    if let Some(g) =
        select_active_grant(rt, ns, actor, tool, now, registration, args_digest).await?
    {
        return Ok(Decision {
            decision: "allow".into(),
            source: "grant".into(),
            grant_id: Some(g.id),
            policy_id: None,
            expires_at: g.expires_at,
            side_effect: side_effect.map(str::to_string),
            uses_left: g.uses_left,
        });
    }
    let best = select_deciding_policy(rt, ns, actor, tool).await?;
    if let Some(p) = best.as_ref() {
        return Ok(Decision {
            decision: p.decision.clone(),
            source: "policy".into(),
            grant_id: None,
            policy_id: Some(p.id.clone()),
            expires_at: None,
            side_effect: side_effect.map(str::to_string),
            uses_left: None,
        });
    }
    let decision = if side_effect == Some("read") {
        "allow"
    } else {
        "ask"
    };
    Ok(Decision {
        decision: decision.into(),
        source: "default".into(),
        grant_id: None,
        policy_id: None,
        expires_at: None,
        side_effect: side_effect.map(str::to_string),
        uses_left: None,
    })
}

/// What spending one use of a decision's grant found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrantSpend {
    /// The grant was live and counted: one use was consumed, this many remain.
    Consumed { uses_left: i64 },
    /// The grant was live and uncounted: nothing was consumed.
    Uncounted,
    /// The grant was not live: its last use was spent, or it was revoked,
    /// expired or invalidated after the decision. The caller refuses with
    /// `grant_spent` and does not decide again.
    NotLive,
}

/// Spend one use of the grant a decision cited, before the call it allowed runs.
///
/// One writer unit: `now` is sampled once after the unit is admitted to the
/// writer, [`grant_is_active_on`] checks `grant_id` on that writer, and when it
/// answers `true` a counted grant's `uses_left` is decremented in the same unit,
/// so of two calls racing for the last use exactly one is `Consumed`. The caller
/// passes the registration pin its decision was evaluated against. A use is
/// never returned, including when the call then fails. An error inside the
/// unit fails it, so a decrement made before the error is rolled back with
/// it and the caller gets that error. This unit is listed in
/// ADR-091's write-transaction audit; see ADR-180 Amendment 9 item 7.
/// `args_digest` is the digest of the call the use is spent for, `None` for
/// a caller that describes no call (ADR-180 Amendment 14 item 3).
pub async fn spend_grant_use(
    rt: &KhiveRuntime,
    ns: &str,
    grant_id: &str,
    actor: &str,
    tool: &str,
    registration: Option<&RegistryPin>,
    args_digest: Option<&str>,
) -> Result<GrantSpend, RuntimeError> {
    let ns = ns.to_string();
    let grant_id = grant_id.to_string();
    let actor = actor.to_string();
    let tool = tool.to_string();
    let registration = registration.cloned();
    let args_digest = args_digest.map(str::to_string);
    // An error inside the unit, the read-back after the decrement included,
    // fails the unit so the writer rolls the decrement back; the caller gets
    // that error, not the writer's.
    let failure = std::sync::Arc::new(std::sync::Mutex::new(None::<RuntimeError>));
    let unit_failure = std::sync::Arc::clone(&failure);
    let result = rt.sql().atomic_unit(Box::new(move |writer| Box::pin(async move {
        let outcome: Result<GrantSpend, RuntimeError> = async {
            let now = now_micros();
            if !grant_is_active_on(writer, &ns, &grant_id, &actor, &tool, now, registration.as_ref(), args_digest.as_deref()).await? {
                return Ok(GrantSpend::NotLive);
            }
            let changed = writer.execute(SqlStatement {
                sql: "UPDATE tool_grants SET uses_left = uses_left - 1 \
                      WHERE namespace = ?1 AND id = ?2 AND uses_left IS NOT NULL AND uses_left > 0".into(),
                params: vec![SqlValue::Text(ns.clone()), SqlValue::Text(grant_id.clone())],
                label: Some("tool_grants_spend".into()),
            }).await?;
            if changed == 0 {
                return Ok(GrantSpend::Uncounted);
            }
            let row = writer.query_row(SqlStatement {
                sql: "SELECT id, uses_left FROM tool_grants WHERE namespace = ?1 AND id = ?2".into(),
                params: vec![SqlValue::Text(ns.clone()), SqlValue::Text(grant_id.clone())],
                label: Some("tool_grants_spent".into()),
            }).await?;
            match row.as_ref().map(|row| uses_left(row, &grant_id)).transpose()?.flatten() {
                Some(uses_left) => Ok(GrantSpend::Consumed { uses_left }),
                None => Err(RuntimeError::Internal(format!("tool grant {grant_id} lost its count while spending a use"))),
            }
        }.await;
        match outcome {
            Ok(spend) => Ok(Box::new(spend) as Box<dyn Any + Send>),
            Err(error) => {
                let message = format!("tool grant spend rolled back: {error}");
                if let Ok(mut slot) = unit_failure.lock() {
                    *slot = Some(error);
                }
                Err(khive_storage::StorageError::Internal(message))
            }
        }
    }))).await;
    let result = match result {
        Ok(result) => result,
        Err(error) => {
            let failed = failure.lock().ok().and_then(|mut slot| slot.take());
            return Err(failed.unwrap_or_else(|| error.into()));
        }
    };
    result
        .downcast::<GrantSpend>()
        .map(|spend| *spend)
        .map_err(|_| RuntimeError::Internal("unexpected tool grant spend result".into()))
}

/// What consuming a request's stored call found (ADR-180 Amendment 14 item 4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoredCallConsume {
    /// The row is consumed: its `call_consumed_at` and `call_receipt_id` are
    /// set and, when its grant is counted, one use is spent, leaving
    /// `uses_left`.
    Consumed { uses_left: Option<i64> },
    /// The row's stored call already ran, under this receipt.
    AlreadyRun { call_receipt_id: Option<String> },
    /// The grant on the row does not allow the call; the row's status.
    NotLive { status: String },
}

/// A failure a test injects into [`consume_stored_call`]'s unit.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConsumeFault {
    /// After the consume write and before the use is spent.
    BetweenWrites,
    /// After every write, so the unit does not commit.
    AtCommit,
}

#[cfg(test)]
tokio::task_local! {
    pub(crate) static CONSUME_FAULT: ConsumeFault;
}

/// Consume the stored call a granted request holds, for
/// `tool.call(request_id)` (ADR-180 Amendment 14 item 4).
///
/// One writer unit. It reads the row's `call_consumed_at` first, so a row
/// whose call already ran answers [`StoredCallConsume::AlreadyRun`] without
/// asking the grant. Otherwise `now` is sampled once inside the unit and
/// [`grant_is_active_on`] checks the row by id on that writer, for the calling
/// actor, the tool, the registration pin and the stored call's digest. A live
/// grant has `call_consumed_at` and `call_receipt_id` set and, when counted,
/// one use spent, in the same unit, so the stored call runs at most once and a
/// resume and a direct call cannot both spend the last use. An error after a
/// write fails the unit and rolls every write back, and the caller gets that
/// error. This unit is listed in ADR-091's write-transaction audit
/// (Amendment 27).
#[allow(clippy::too_many_arguments)]
pub async fn consume_stored_call(
    rt: &KhiveRuntime,
    ns: &str,
    request_id: &str,
    actor: &str,
    tool: &str,
    registration: Option<&RegistryPin>,
    args_digest: &str,
    receipt_id: &str,
) -> Result<StoredCallConsume, RuntimeError> {
    let ns = ns.to_string();
    let request_id = request_id.to_string();
    let actor = actor.to_string();
    let tool = tool.to_string();
    let registration = registration.cloned();
    let args_digest = args_digest.to_string();
    let receipt_id = receipt_id.to_string();
    #[cfg(test)]
    let (fail_between, fail_at_commit) = match CONSUME_FAULT.try_with(|fault| *fault) {
        Ok(ConsumeFault::BetweenWrites) => (true, false),
        Ok(ConsumeFault::AtCommit) => (false, true),
        Err(_) => (false, false),
    };
    #[cfg(not(test))]
    let (fail_between, fail_at_commit) = (false, false);
    let failure = std::sync::Arc::new(std::sync::Mutex::new(None::<RuntimeError>));
    let unit_failure = std::sync::Arc::clone(&failure);
    let result = rt.sql().atomic_unit(Box::new(move |writer| Box::pin(async move {
        let outcome: Result<StoredCallConsume, RuntimeError> = async {
            let row = writer.query_row(SqlStatement {
                sql: "SELECT id, status, call_consumed_at, call_receipt_id FROM tool_grants \
                      WHERE namespace = ?1 AND id = ?2".into(),
                params: vec![SqlValue::Text(ns.clone()), SqlValue::Text(request_id.clone())],
                label: Some("tool_grants_stored_call".into()),
            }).await?;
            let Some(row) = row else {
                return Err(RuntimeError::NotFound(format!("tool grant {request_id:?} not found")));
            };
            // A consumed row is answered before the grant is asked: the first
            // resume spent the only use of the default count, so the entry
            // alone would answer that the grant is not live.
            if timestamp(&row, "tool_grants", &request_id, "call_consumed_at")?.is_some() {
                return Ok(StoredCallConsume::AlreadyRun { call_receipt_id: text(&row, "call_receipt_id") });
            }
            let now = now_micros();
            if !grant_is_active_on(writer, &ns, &request_id, &actor, &tool, now, registration.as_ref(), Some(&args_digest)).await? {
                return Ok(StoredCallConsume::NotLive { status: text(&row, "status").unwrap_or_default() });
            }
            let consumed = writer.execute(SqlStatement {
                sql: "UPDATE tool_grants SET call_consumed_at = ?3, call_receipt_id = ?4 \
                      WHERE namespace = ?1 AND id = ?2 AND call_consumed_at IS NULL".into(),
                params: vec![SqlValue::Text(ns.clone()), SqlValue::Text(request_id.clone()),
                    SqlValue::Integer(now), SqlValue::Text(receipt_id.clone())],
                label: Some("tool_grants_consume_call".into()),
            }).await?;
            if consumed != 1 {
                return Err(RuntimeError::Internal(format!("tool grant {request_id} changed while its stored call was consumed")));
            }
            if fail_between {
                return Err(RuntimeError::Internal("injected failure between the consume and the spend".into()));
            }
            let spent = writer.execute(SqlStatement {
                sql: "UPDATE tool_grants SET uses_left = uses_left - 1 \
                      WHERE namespace = ?1 AND id = ?2 AND uses_left IS NOT NULL AND uses_left > 0".into(),
                params: vec![SqlValue::Text(ns.clone()), SqlValue::Text(request_id.clone())],
                label: Some("tool_grants_spend".into()),
            }).await?;
            let remaining = if spent == 0 {
                None
            } else {
                let row = writer.query_row(SqlStatement {
                    sql: "SELECT id, uses_left FROM tool_grants WHERE namespace = ?1 AND id = ?2".into(),
                    params: vec![SqlValue::Text(ns.clone()), SqlValue::Text(request_id.clone())],
                    label: Some("tool_grants_spent".into()),
                }).await?;
                match row.as_ref().map(|row| uses_left(row, &request_id)).transpose()?.flatten() {
                    Some(remaining) => Some(remaining),
                    None => return Err(RuntimeError::Internal(format!("tool grant {request_id} lost its count while spending a use"))),
                }
            };
            if fail_at_commit {
                return Err(RuntimeError::Internal("injected failure before the consume unit commits".into()));
            }
            Ok(StoredCallConsume::Consumed { uses_left: remaining })
        }.await;
        match outcome {
            Ok(consume) => Ok(Box::new(consume) as Box<dyn Any + Send>),
            Err(error) => {
                let message = format!("stored call consume rolled back: {error}");
                if let Ok(mut slot) = unit_failure.lock() {
                    *slot = Some(error);
                }
                Err(khive_storage::StorageError::Internal(message))
            }
        }
    }))).await;
    let result = match result {
        Ok(result) => result,
        Err(error) => {
            let failed = failure.lock().ok().and_then(|mut slot| slot.take());
            return Err(failed.unwrap_or_else(|| error.into()));
        }
    };
    result
        .downcast::<StoredCallConsume>()
        .map(|consume| *consume)
        .map_err(|_| RuntimeError::Internal("unexpected stored call consume result".into()))
}

/// The refusal a call gets when the counted grant its decision cited is no
/// longer live inside the unit that would spend it.
pub(crate) fn grant_spent(grant_id: &str, tool: &str) -> RuntimeError {
    RuntimeError::Khive(
        khive_types::KhiveError::unauthorized(format!(
            "grant_spent: grant {grant_id} no longer admits {tool}: its uses are spent, or it was revoked or expired after the decision"
        ))
        .with_details(khive_types::Details::new_owned([
            ("code", "grant_spent".to_string()),
            ("grant_id", grant_id.to_string()),
        ])),
    )
}

/// Spend one use of the grant a decision cited, inside a registry row's own
/// write unit (ADR-180 Amendment 13, Who is authorized).
///
/// The returned check runs on that unit's writer, after `now` is sampled once
/// inside it, with the same by-id read as [`grant_is_active_on`]. A grant that
/// is not live there refuses the whole unit with `grant_spent`, naming the
/// grant. A live counted grant is decremented by one, guarded on the count the
/// read returned, so of two units racing for the last use exactly one commits.
/// A live uncounted grant writes nothing. See ADR-091 Amendment 26.
pub(crate) fn grant_spend_check(
    ns: &str,
    grant_id: &str,
    actor: &str,
    tool: &str,
    registration: Option<&RegistryPin>,
    args_digest: Option<&str>,
) -> UnitCheck<GrantSpend> {
    let (read_ns, read_id) = (ns.to_string(), grant_id.to_string());
    let (actor, read_tool) = (actor.to_string(), tool.to_string());
    let registration = registration.cloned();
    let args_digest = args_digest.map(str::to_string);
    let (ns, grant_id, tool) = (ns.to_string(), grant_id.to_string(), tool.to_string());
    UnitCheck {
        label: "tool_grants_spend",
        read: Box::new(move |now| {
            grant_select_statement(
                &read_ns,
                &actor,
                &read_tool,
                now,
                registration.as_ref(),
                args_digest.as_deref(),
                GrantSelector::Id(&read_id),
            )
            .0
        }),
        decide: Box::new(move |row| {
            let live = grant_from_row(row.as_ref(), true)?.filter(|(_, active)| *active);
            let Some((grant, _)) = live else {
                return Err(grant_spent(&grant_id, &tool));
            };
            let Some(uses_left) = grant.uses_left else {
                return Ok(UnitCheckDecision {
                    update: None,
                    value: GrantSpend::Uncounted,
                });
            };
            Ok(UnitCheckDecision {
                update: Some(SqlStatement {
                    sql: "UPDATE tool_grants SET uses_left = uses_left - 1 \
                          WHERE namespace = ?1 AND id = ?2 AND uses_left = ?3 AND uses_left > 0"
                        .into(),
                    params: vec![
                        SqlValue::Text(ns),
                        SqlValue::Text(grant_id),
                        SqlValue::Integer(uses_left),
                    ],
                    label: Some("tool_grants_spend".into()),
                }),
                value: GrantSpend::Consumed {
                    uses_left: uses_left - 1,
                },
            })
        }),
    }
}

/// The side effect a decision on a registered tool uses: the stricter of the
/// row's `side_effect` and the target's own class (ADR-180 Amendment 9 item 3).
///
/// A `khive:<pack>` target is `read` only when the verb is one that pack can
/// serve (`served_by_pack`) and the gate's operation classification lists it
/// as a read. An `mcp:<server>` target is `read` only when the mount configured
/// under that name lists the tool (`mount_tool_name`) with effect `read`. A
/// target with no class, such as an unclassified verb, another pack's verb or a
/// server with no mount, counts as `write`. Other sources keep the row's value.
pub fn effective_side_effect(
    mounts: &[MountConfig],
    source: Option<&str>,
    name: &str,
    row: Option<&str>,
) -> Option<String> {
    let target_reads = match source.and_then(|source| source.split_once(':')) {
        Some(("khive", pack)) => {
            served_by_pack(pack, name) && classify_operation(name) == Some(OperationAccess::Read)
        }
        Some(("mcp", server)) => {
            let tool = mount_tool_name(server, name);
            mounts
                .iter()
                .find(|mount| mount.name == server)
                .and_then(|mount| mount.tools.iter().find(|listed| listed.name == tool))
                .is_some_and(|listed| listed.effect == MountEffect::Read)
        }
        _ => return row.map(str::to_string),
    };
    match row {
        Some("read") if !target_reads => Some("write".to_string()),
        row => row.map(str::to_string),
    }
}

/// Whether `pack` can serve the verb `name`, by the registry's own naming
/// rule: a bare name and `stream.<name>` only from `kg`, and a dotted name only
/// under the declaring pack's prefix. A `khive:<pack>` row naming another
/// pack's verb is not that pack's read.
pub(crate) fn served_by_pack(pack: &str, name: &str) -> bool {
    match name.split_once('.') {
        None | Some(("stream", _)) => pack == "kg",
        Some((owner, _)) => owner == pack,
    }
}

/// The tool a row names on the mount `server`: the rest of the row's name when
/// it begins with `<server>.`, and the whole name otherwise. The decision and
/// `tool.call`'s dispatch both resolve the tool through this one function
/// (ADR-180 Amendment 9 items 3 and 4).
pub(crate) fn mount_tool_name<'a>(server: &str, name: &'a str) -> &'a str {
    name.strip_prefix(server)
        .and_then(|rest| rest.strip_prefix('.'))
        .unwrap_or(name)
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    #[serial_test::serial(config_ledger)]
    async fn unregister_refuses_a_grant_prepared_against_the_retired_registration() {
        use khive_pack_kg::KgPack;
        use khive_runtime::{KhiveRuntime, RequestIdentity, RuntimeError, VerbRegistryBuilder};
        use serde_json::{json, Value};
        use std::{sync::Arc, time::Duration};

        async fn stored_grant(rt: &KhiveRuntime, id: &str) -> Value {
            let rows = rt
                .sql()
                .reader()
                .await
                .unwrap()
                .query_all(khive_storage::SqlStatement::new(
                    "SELECT * FROM tool_grants WHERE namespace = ?1 AND id = ?2",
                    vec![SqlValue::Text("local".into()), SqlValue::Text(id.into())],
                ))
                .await
                .unwrap();
            assert_eq!(rows.len(), 1);
            serde_json::to_value(rows).unwrap()
        }

        for retire in [false, true] {
            let rt = KhiveRuntime::memory().unwrap();
            let mut builder = VerbRegistryBuilder::new();
            builder.register(KgPack::new(rt.clone()));
            builder.register(crate::ToolPack::new(rt.clone()));
            let registry = builder.build().unwrap();
            registry.apply_schema_plans(rt.backend());
            rt.install_edge_rules(registry.all_edge_rules());
            let registered = registry
                .dispatch(
                    "tool.register",
                    json!({
                        "name":"prepared-retirement", "namespace":"owner", "source":"mcp:fixture",
                        "side_effect":"write"
                    }),
                )
                .await
                .unwrap();
            let registry_id = registered["tool"]["full_id"].as_str().unwrap().to_owned();
            let identity = RequestIdentity {
                namespace: "local".into(),
                actor_id: Some("agent:decider".into()),
                visible_namespaces: vec!["owner".into()],
                ..Default::default()
            };
            let requested = registry.dispatch_with_identity("tool.request", json!({
                "tool":"prepared-retirement", "actor":"agent:requester", "reason":"retirement race"
            }), Some(identity.clone())).await.unwrap();
            let request_id = requested["request_id"].as_str().unwrap().to_owned();
            let before = stored_grant(&rt, &request_id).await;
            assert_eq!(
                super::get_grant(&rt, "local", &request_id)
                    .await
                    .unwrap()
                    .status,
                "requested"
            );
            let (ready_tx, mut ready_rx) = tokio::sync::mpsc::unbounded_channel();
            let release = Arc::new(tokio::sync::Semaphore::new(0));
            let grant = super::GRANT_PREPARED_PAUSE.scope(
                (ready_tx, release.clone()),
                registry.dispatch_with_identity(
                    "tool.grant",
                    json!({"id":request_id}),
                    Some(identity.clone()),
                ),
            );
            let retire_after_prepare = async {
                let captured_id = ready_rx.recv().await.expect("actual grant preparation");
                assert_eq!(captured_id.as_deref(), Some(registry_id.as_str()));
                if retire {
                    let result = registry
                        .dispatch(
                            "tool.unregister",
                            json!({
                                "tool":registry_id, "namespace":"owner"
                            }),
                        )
                        .await
                        .unwrap();
                    assert_eq!(result["retired"], true);
                    assert_eq!(result["grants_revoked"], 0);
                    assert_eq!(stored_grant(&rt, &request_id).await, before,
                        "foreign request must still permit the ordinary requested-to-granted transition");
                }
                release.add_permits(1);
            };
            let (outcome, ()) = tokio::time::timeout(Duration::from_secs(10), async {
                tokio::join!(grant, retire_after_prepare)
            })
            .await
            .expect("grant preparation and retirement must settle");
            if retire {
                assert_eq!(
                    stored_grant(&rt, &request_id).await,
                    before,
                    "a stale prepared grant must not write its captured pin"
                );
                assert!(
                    matches!(outcome, Err(RuntimeError::InvalidInput(ref message))
                    if message.contains("registration changed while preparing the grant")),
                    "{outcome:?}"
                );
            } else {
                let granted = outcome.unwrap();
                assert_eq!(granted["grant"]["status"], "granted");
                assert_eq!(granted["grant"]["registry_id"], registry_id);
                let check = registry
                    .dispatch_with_identity(
                        "tool.check",
                        json!({
                            "tool":"prepared-retirement", "actor":"agent:requester"
                        }),
                        Some(identity),
                    )
                    .await
                    .unwrap();
                assert_eq!(check["source"], "grant");
                assert_eq!(check["grant_id"], request_id);
            }
        }
    }

    use khive_storage::types::{SqlColumn, SqlRow, SqlValue};

    use super::{
        malformed_grant_timestamp_sql, malformed_policy_timestamp_sql, pattern_matches, GrantRow,
    };

    #[test]
    fn malformed_index_predicates_match_the_lookup_predicates() {
        let migration = include_str!("../sql/008-malformed-history-index.sql");
        let normalize = |value: &str| value.split_whitespace().collect::<Vec<_>>().join(" ");
        for (index, predicate) in [
            (
                "idx_tool_policy_malformed",
                malformed_policy_timestamp_sql(),
            ),
            ("idx_tool_grants_malformed", malformed_grant_timestamp_sql()),
        ] {
            let statement = migration
                .split(';')
                .find(|statement| statement.contains(index))
                .expect("malformed index must be registered in the migration");
            let (_, actual) = statement.split_once("WHERE ").expect("index predicate");
            assert_eq!(normalize(actual), normalize(&predicate), "{index}");
        }
    }

    fn active_row() -> SqlRow {
        SqlRow {
            columns: [
                ("id", SqlValue::Text("grant-id".into())),
                ("actor", SqlValue::Text("actor".into())),
                ("tool", SqlValue::Text("tool".into())),
                ("status", SqlValue::Text("granted".into())),
                ("requested_at", SqlValue::Integer(1)),
                ("decided_at", SqlValue::Null),
                ("expires_at", SqlValue::Null),
                ("invalidated_at", SqlValue::Null),
                ("uses_left", SqlValue::Null),
                ("args_digest", SqlValue::Null),
                ("call_args", SqlValue::Null),
                ("call_consumed_at", SqlValue::Null),
                ("call_receipt_id", SqlValue::Null),
            ]
            .into_iter()
            .map(|(name, value)| SqlColumn {
                name: name.into(),
                value,
            })
            .collect(),
        }
    }

    #[test]
    fn timestamp_decoding_is_lossless_and_names_the_row_and_column() {
        let mut row = active_row();
        for (value, expected) in [
            (SqlValue::Integer(i64::MAX), i64::MAX),
            (SqlValue::Float(-9223372036854775808.0), i64::MIN),
            (SqlValue::Float(9007199254740994.0), 9007199254740994),
            (SqlValue::Float(-0.0), 0),
        ] {
            row.columns
                .iter_mut()
                .find(|field| field.name == "requested_at")
                .unwrap()
                .value = value;
            assert_eq!(
                super::required_timestamp(&row, "tool_grants", "grant-id", "requested_at").unwrap(),
                expected
            );
        }
        for value in [
            1.5,
            -1.5,
            9223372036854775808.0,
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
        ] {
            row.columns
                .iter_mut()
                .find(|field| field.name == "requested_at")
                .unwrap()
                .value = SqlValue::Float(value);
            let error = super::required_timestamp(&row, "tool_grants", "grant-id", "requested_at")
                .unwrap_err()
                .to_string();
            assert!(
                error.contains("grant-id") && error.contains("requested_at"),
                "{error}"
            );
        }
        assert_eq!(
            super::timestamp(&row, "tool_grants", "grant-id", "expires_at").unwrap(),
            None
        );
        row.columns.retain(|field| field.name != "expires_at");
        assert!(super::timestamp(&row, "tool_grants", "grant-id", "expires_at").is_err());
    }

    #[test]
    fn full_and_active_grant_decoders_both_reject_malformed_optional_times() {
        for column in ["decided_at", "expires_at", "invalidated_at"] {
            let mut row = active_row();
            row.columns
                .iter_mut()
                .find(|field| field.name == column)
                .unwrap()
                .value = SqlValue::Float(1.5);
            for error in [
                GrantRow::from_row(&row).unwrap_err(),
                GrantRow::from_active_row(&row).unwrap_err(),
            ] {
                let error = error.to_string();
                assert!(
                    error.contains("grant-id") && error.contains(column),
                    "{error}"
                );
            }
        }
    }

    #[tokio::test]
    async fn sqlite_real_projection_decodes_integral_values_losslessly() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("timestamp.sqlite3");
        let backend =
            std::sync::Arc::new(khive_db::StorageBackend::sqlite_for_test(&path).unwrap());
        backend.prepare_core_schema().unwrap();
        let runtime = khive_runtime::KhiveRuntime::from_backend(
            backend,
            khive_runtime::RuntimeConfig {
                db_path: Some(path),
                events_split: None,
                actor_id: Some("timestamp-test".into()),
                ..khive_runtime::RuntimeConfig::no_embeddings()
            },
        );
        let mut reader = runtime.sql().reader().await.unwrap();
        let rows = reader
            .query_all(khive_storage::types::SqlStatement {
                sql: "SELECT CAST(42 AS REAL) AS requested_at".into(),
                params: vec![],
                label: None,
            })
            .await
            .unwrap();
        assert!(matches!(
            rows[0].get("requested_at"),
            Some(SqlValue::Float(_))
        ));
        assert_eq!(
            super::required_timestamp(&rows[0], "tool_grants", "fixture", "requested_at").unwrap(),
            42
        );
    }

    #[test]
    fn active_grant_decode_refuses_missing_or_mistyped_columns() {
        assert!(GrantRow::from_active_row(&active_row()).is_ok());
        for column in [
            "id",
            "actor",
            "tool",
            "status",
            "requested_at",
            "expires_at",
            "uses_left",
            "call_consumed_at",
        ] {
            for replacement in [None, Some(SqlValue::Blob(vec![0]))] {
                let mut row = active_row();
                row.columns.retain(|field| field.name != column);
                if let Some(value) = replacement {
                    row.columns.push(SqlColumn {
                        name: column.into(),
                        value,
                    });
                }
                let error = GrantRow::from_active_row(&row).unwrap_err().to_string();
                assert!(error.contains("tool_grants"), "{error}");
                assert!(error.contains(&format!("SQL column {column}")), "{error}");
                if column == "id" {
                    assert!(error.contains("<unreadable id>"), "{error}");
                } else {
                    assert!(error.contains("grant-id"), "{error}");
                }
            }
        }
    }

    #[test]
    fn patterns() {
        assert!(pattern_matches("*", "anything"));
        assert!(pattern_matches("mcp.*", "mcp.fetch"));
        assert!(!pattern_matches("mcp.*", "comm.send"));
        assert!(pattern_matches("comm.send", "comm.send"));
        assert!(!pattern_matches("comm.send", "comm.sendx"));
    }

    #[tokio::test]
    async fn selected_grant_modes_refuse_missing_or_mistyped_required_cells() {
        struct FixedGrantReader {
            row: SqlRow,
            calls: usize,
        }

        #[async_trait::async_trait]
        impl khive_storage::SqlReader for FixedGrantReader {
            async fn query_row(
                &mut self,
                _statement: khive_storage::SqlStatement,
            ) -> khive_storage::StorageResult<Option<SqlRow>> {
                self.calls += 1;
                panic!("selected-grant regression must use only query_all");
            }

            async fn query_all(
                &mut self,
                _statement: khive_storage::SqlStatement,
            ) -> khive_storage::StorageResult<Vec<SqlRow>> {
                self.calls += 1;
                Ok(vec![self.row.clone()])
            }

            async fn query_page(
                &mut self,
                _statement: khive_storage::SqlStatement,
                _page: khive_storage::PageRequest,
            ) -> khive_storage::StorageResult<Vec<SqlRow>> {
                self.calls += 1;
                panic!("selected-grant regression must use only query_all");
            }

            async fn query_scalar(
                &mut self,
                _statement: khive_storage::SqlStatement,
            ) -> khive_storage::StorageResult<Option<SqlValue>> {
                self.calls += 1;
                panic!("selected-grant regression must use only query_all");
            }

            async fn count(
                &mut self,
                _statement: khive_storage::SqlStatement,
            ) -> khive_storage::StorageResult<u64> {
                self.calls += 1;
                panic!("selected-grant regression must use only query_all");
            }

            async fn explain(
                &mut self,
                _statement: khive_storage::SqlStatement,
            ) -> khive_storage::StorageResult<Vec<SqlRow>> {
                self.calls += 1;
                panic!("selected-grant regression must use only query_all");
            }
        }

        // ByActor is the exact internal selected-row path called by decide.
        // This supplement does not claim ordinary SQL can select a missing or
        // mistyped status while satisfying its status='granted' filter.
        for by_id in [false, true] {
            let mode = if by_id {
                "Id"
            } else {
                "ByActor/decide-selected"
            };
            let selector = || {
                if by_id {
                    super::GrantSelector::Id("grant-id")
                } else {
                    super::GrantSelector::ByActor
                }
            };
            let mut healthy = active_row();
            healthy.columns.push(SqlColumn {
                name: "grant_active".into(),
                value: SqlValue::Integer(1),
            });
            let mut reader = FixedGrantReader {
                row: healthy.clone(),
                calls: 0,
            };
            let result = super::select_grant_on(
                &mut reader,
                "local",
                "actor",
                "tool",
                100,
                None,
                None,
                selector(),
            )
            .await;
            assert_eq!(reader.calls, 1, "healthy selected-row query count: {mode}");
            let (grant, active) = result
                .expect("healthy selected row decodes")
                .expect("healthy selected row is present");
            assert_eq!(
                grant.id, "grant-id",
                "healthy selected-row identity: {mode}"
            );
            assert!(active, "healthy selected-row activity: {mode}");

            for column in [
                "id",
                "actor",
                "tool",
                "status",
                "requested_at",
                "expires_at",
                "uses_left",
            ] {
                for replacement in [None, Some(SqlValue::Blob(vec![0]))] {
                    let missing = replacement.is_none();
                    let mut row = healthy.clone();
                    row.columns.retain(|field| field.name != column);
                    if let Some(value) = replacement {
                        row.columns.push(SqlColumn {
                            name: column.into(),
                            value,
                        });
                    }
                    let mut reader = FixedGrantReader { row, calls: 0 };
                    let result = super::select_grant_on(
                        &mut reader,
                        "local",
                        "actor",
                        "tool",
                        100,
                        None,
                        None,
                        selector(),
                    )
                    .await;
                    assert_eq!(
                        reader.calls, 1,
                        "malformed selected-row query count: {mode} {column} missing={missing}"
                    );
                    let message = match result {
                        Err(khive_runtime::RuntimeError::Internal(message)) => message,
                        other => panic!("selected-row decode must refuse: {mode} {column} missing={missing}: {other:?}"),
                    };
                    let expected_id = if column == "id" {
                        "<unreadable id>"
                    } else {
                        "grant-id"
                    };
                    assert!(message.contains(expected_id), "selected-row error lost identity: {mode} {column} missing={missing}: {message}");
                    assert!(message.contains(&format!("SQL column {column}")), "selected-row error lost column: {mode} {column} missing={missing}: {message}");
                }
            }

            // A digest that cannot be read refuses, and never decides as an
            // unbound grant (ADR-180 Amendment 14 item 3).
            let mut row = healthy.clone();
            row.columns.retain(|field| field.name != "args_digest");
            row.columns.push(SqlColumn {
                name: "args_digest".into(),
                value: SqlValue::Blob(vec![0]),
            });
            let mut reader = FixedGrantReader { row, calls: 0 };
            let result = super::select_grant_on(
                &mut reader,
                "local",
                "actor",
                "tool",
                100,
                None,
                None,
                selector(),
            )
            .await;
            match result {
                Err(khive_runtime::RuntimeError::Internal(message)) => assert!(
                    message.contains("grant-id") && message.contains("SQL column args_digest"),
                    "{mode}: {message}"
                ),
                other => panic!("an unreadable args_digest must refuse: {mode}: {other:?}"),
            }
        }
    }
}
