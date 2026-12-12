use std::sync::Arc;

use anyhow::Result;
use async_trait::async_trait;
use khive_runtime::{
    failure_entry_parts, DomainDisposition, FailureEntrySource, KhiveRuntime, RequestIdentity,
    VerbRegistry,
};
use khive_storage::EventStore;
use serde_json::{json, Value};

use super::{run_pending_events_with_replay, DrainSummary};

/// No per-operation outcome was available from the host executor.
///
/// `message` and optional diagnostic `payload` are preserved in the existing
/// indeterminate receipt, including malformed or missing host envelopes.
#[derive(Debug)]
pub struct ReplayUnavailable {
    pub message: String,
    pub payload: Option<Value>,
}

impl std::fmt::Display for ReplayUnavailable {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for ReplayUnavailable {}

/// A host's existing operation executor and reminder audit store.
///
/// Return one canonical per-operation entry (`ok`, `tool`, and `result` or
/// `error`). Return `Err` only when no per-operation outcome is available; the
/// drain conservatively treats that case as indeterminate. An envelope adapter
/// must reject an invalid/missing entry instead of manufacturing a known failure.
#[async_trait]
pub trait PendingEventReplay: Send + Sync {
    async fn replay_operation(
        &self,
        tool: &str,
        args: Value,
        identity: RequestIdentity,
    ) -> std::result::Result<Value, ReplayUnavailable>;

    fn event_store(&self) -> Option<Arc<dyn EventStore>>;
}

#[async_trait]
impl PendingEventReplay for VerbRegistry {
    async fn replay_operation(
        &self,
        tool: &str,
        args: Value,
        identity: RequestIdentity,
    ) -> std::result::Result<Value, ReplayUnavailable> {
        if args.get("help").and_then(Value::as_bool) != Some(true) && self.is_subhandler_verb(tool)
        {
            return Ok(failure_entry_parts(FailureEntrySource::Value {
                error: json!(format!(
                    "permission denied for verb {tool:?}: verb '{tool}' is an internal \
                     subhandler and cannot be invoked via the MCP request surface"
                )),
                disposition: DomainDisposition::NotCommitted,
            })
            .into_entry(tool));
        }
        Ok(
            match self
                .dispatch_with_disposition(tool, args, Some(identity))
                .await
            {
                Ok(result) => json!({"ok": true, "tool": tool, "result": result}),
                Err(error) => {
                    let (error, boundary) = error.into_parts();
                    failure_entry_parts(FailureEntrySource::Runtime { error, boundary })
                        .into_entry(tool)
                }
            },
        )
    }

    fn event_store(&self) -> Option<Arc<dyn EventStore>> {
        VerbRegistry::event_store(self)
    }
}

/// Fire due schedules through the host's admitted registry and installed gate.
///
/// `rt` supplies the schedule store; it need not be the registry's default
/// runtime. Each action is dispatched once with its provenance-bound creator,
/// event namespace and no inherited visibility or namespace ownership.
pub async fn run_pending_events_on_registry(
    rt: &KhiveRuntime,
    registry: &VerbRegistry,
    verbose: bool,
) -> Result<DrainSummary> {
    run_pending_events_with_replay(rt, registry, verbose).await
}
