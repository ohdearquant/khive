//! Refuse an observed strict pack mismatch before opening the stdio transport.

use std::time::Duration;

use khive_runtime::daemon::{first_config_mismatch_field, DaemonRequestFrame, PROTOCOL_VERSION};
use rmcp::ErrorData as McpError;
use serde_json::json;

use super::forward::{try_forward_before, ForwardOutcome};
use super::{config_mismatch_remedy, daemon_reported_pid, env_truthy, is_daemon_strict_mode};

/// This is only a positive compatibility check. An absent, slow, unreadable or
/// different-protocol peer retains the existing request-time forwarding policy.
/// The probe cannot dispatch a verb, start a daemon, or enter recovery.
pub(crate) async fn ensure_stdio_pack_compatibility(
    config_id: &str,
    namespace: &str,
) -> Result<(), McpError> {
    if env_truthy("KHIVE_NO_DAEMON") || !is_daemon_strict_mode() {
        return Ok(());
    }
    let probe = DaemonRequestFrame {
        save_response: false,
        owned_namespaces: Vec::new(),
        plan: false,
        ops: String::new(),
        presentation: None,
        presentation_per_op: None,
        namespace: namespace.to_owned(),
        actor_id: None,
        process_ref: None,
        client_cwd: None,
        visible_namespaces: Vec::new(),
        config_id: config_id.to_owned(),
        protocol_version: PROTOCOL_VERSION,
        probe_only: true,
        metrics_only: false,
        format: None,
        format_per_op: None,
        from_wire: false,
        request_id: None,
    };
    let deadline = tokio::time::Instant::now() + Duration::from_millis(500);
    let Ok(ForwardOutcome::Response(response)) =
        tokio::time::timeout_at(deadline, try_forward_before(&probe, Some(deadline))).await
    else {
        return Ok(());
    };
    if !response.config_mismatch
        || response.ok
        || response.result.is_some()
        || response.error.is_some()
        || response.version_mismatch
        || response.namespace_mismatch
        || first_config_mismatch_field(config_id, response.served_config_id.as_deref()) != "packs"
    {
        return Ok(());
    }

    let pid = daemon_reported_pid(response.error_detail.as_ref());
    let message = format!(
        "strict daemon startup refused: reason=config_mismatch; pack mismatch with the running \
         daemon. Use the daemon's pack set, or a separate daemon with its own configuration \
         and store for a narrower pack set; {}",
        config_mismatch_remedy(pid)
    );
    let mut error = McpError::internal_error(
        message.clone(),
        Some(json!({
            "reason": "config_mismatch",
            "config_mismatch_field": "packs",
            "domain_disposition": "not_committed",
            "message": message,
        })),
    );
    if let (Some(pid), Some(data)) = (pid, error.data.as_mut()) {
        data["daemon_pid"] = json!(pid);
    }
    Err(error)
}
