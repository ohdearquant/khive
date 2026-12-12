use chrono::{DateTime, Utc};
use khive_runtime::curation::{OutboundHealthSummary, OutboundHoldCounts};
use khive_runtime::{KhiveRuntime, NamespaceToken, RuntimeError};
use serde_json::{json, Value};

use crate::params::HeartbeatParams;

/// Due-page and uncapped backlog observations, before any delivery is attempted.
pub enum OutboxScanOutcome {
    Success {
        pending_rows_seen: u64,
        pending_rows_limit: u32,
        oldest_pending_created_at: Option<DateTime<Utc>>,
        backlog: OutboundHealthSummary,
    },
    Failure {
        error_message: String,
    },
}

/// One completed query attempt; skipped rate-limit pauses are not scans.
pub struct OutboxScan {
    pub completed_at: DateTime<Utc>,
    pub interval_secs: u64,
    pub outcome: OutboxScanOutcome,
}

/// Trusted Rust-only writer using the outbox runtime's authorized namespace.
/// Shares the guarded heartbeat write, without changing inbound poll facts.
/// This function is not registered as an MCP verb.
pub async fn record_outbox_scan(
    runtime: &KhiveRuntime,
    token: &NamespaceToken,
    channel_kind: &str,
    channel_slug: &str,
    scan: OutboxScan,
) -> Result<Value, RuntimeError> {
    record_outbox_scan_with_holds(runtime, token, channel_kind, channel_slug, scan, None).await
}

/// Record hold counts from the same successful snapshot as the scan's backlog.
/// `None` leaves the new successful snapshot's hold counts unknown. A failed
/// scan preserves the previous observation, including its hold counts and date.
/// This trusted Rust-only helper is not registered as an MCP verb.
pub async fn record_outbox_scan_with_holds(
    runtime: &KhiveRuntime,
    token: &NamespaceToken,
    channel_kind: &str,
    channel_slug: &str,
    scan: OutboxScan,
    holds: Option<OutboundHoldCounts>,
) -> Result<Value, RuntimeError> {
    let (outcome, error_class, error_message) = match &scan.outcome {
        OutboxScanOutcome::Success { .. } => ("success", None, None),
        OutboxScanOutcome::Failure { error_message } => (
            "failure",
            Some("storage".into()),
            Some(error_message.clone()),
        ),
    };
    let params = HeartbeatParams {
        channel_kind: channel_kind.into(),
        channel_slug: channel_slug.into(),
        outcome: outcome.into(),
        poll_interval_secs: Some(scan.interval_secs),
        error_class,
        error_message,
        at: Some(scan.completed_at.to_rfc3339()),
        // Inbound poll facts: the outbox branch of `persist_heartbeat` never reads them.
        held_messages: None,
        quarantined_after_hold: None,
        originals_not_retained: None,
        original_not_retained_reason: None,
        original_retention_state: None,
        notices_failed: None,
        notice_config_error: None,
    };
    super::quarantine_heartbeat::persist_heartbeat(runtime, token, params, Some((scan, holds)))
        .await
}

pub(super) fn update_properties(
    props: &mut Value,
    scan: OutboxScan,
    holds: Option<OutboundHoldCounts>,
) -> Result<(), RuntimeError> {
    let mut outbox = props
        .get("outbox")
        .filter(|value| value.is_object())
        .cloned()
        .unwrap_or_else(|| json!({}));
    let at = scan.completed_at.to_rfc3339();
    outbox["last_scan_completed_at"] = json!(at);
    outbox["scan_interval_secs"] = json!(scan.interval_secs);
    match scan.outcome {
        OutboxScanOutcome::Success {
            pending_rows_seen,
            pending_rows_limit,
            oldest_pending_created_at,
            backlog,
        } => {
            if pending_rows_limit == 0 || pending_rows_seen > u64::from(pending_rows_limit) {
                return Err(RuntimeError::InvalidInput(
                    "outbox scan: pending row count must fit its positive page limit".into(),
                ));
            }
            if pending_rows_seen == 0 && oldest_pending_created_at.is_some() {
                return Err(RuntimeError::InvalidInput(
                    "outbox scan: an empty page cannot have an oldest pending row".into(),
                ));
            }
            outbox["last_scan_succeeded"] = json!(true);
            outbox["last_success_at"] = json!(at);
            outbox["consecutive_failures"] = json!(0);
            outbox["pending_rows_seen"] = json!(pending_rows_seen);
            outbox["pending_rows_limit"] = json!(pending_rows_limit);
            outbox["oldest_pending_created_at"] =
                json!(oldest_pending_created_at.map(|time| time.to_rfc3339()));
            outbox["backlog_observed_at"] = json!(backlog.observed_at.to_rfc3339());
            outbox["held_external_id_unverifiable_rows"] =
                json!(holds.as_ref().map(|counts| counts.external_id_unverifiable));
            outbox["held_delivery_unknown_rows"] =
                json!(holds.as_ref().map(|counts| counts.delivery_unknown));
            outbox["unrecorded_delivery_unknown_results"] = json!(holds
                .as_ref()
                .map(|counts| counts.unrecorded_delivery_unknown));
            outbox["undelivered_rows"] = json!(backlog.undelivered_rows);
            outbox["backoff_rows"] = json!(backlog.backoff_rows);
            outbox["oldest_undelivered_created_at"] = json!(backlog
                .oldest_undelivered_created_at
                .map(|time| time.to_rfc3339()));
            outbox["oldest_backoff_created_at"] = json!(backlog
                .oldest_backoff_created_at
                .map(|time| time.to_rfc3339()));
            outbox["earliest_backoff_next_attempt_at"] = json!(backlog
                .earliest_backoff_next_attempt_at
                .map(|time| time.to_rfc3339()));
            outbox["max_backoff_delivery_attempts"] = json!(backlog.max_backoff_delivery_attempts);
        }
        OutboxScanOutcome::Failure { error_message } => {
            outbox["last_scan_succeeded"] = json!(false);
            outbox["last_failure_at"] = json!(at);
            let failures = outbox
                .get("consecutive_failures")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            outbox["consecutive_failures"] = json!(failures.saturating_add(1));
            outbox["last_error"] = json!({"class": "storage", "message": error_message, "at": at});
            // Keep the last successful page and backlog observations with their original dates.
        }
    }
    props["outbox"] = outbox;
    Ok(())
}
