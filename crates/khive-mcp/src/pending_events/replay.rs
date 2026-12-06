use std::sync::Arc;

use khive_pack_schedule::pending_events::{PendingEventReplay, ReplayUnavailable};
use khive_runtime::RequestIdentity;
use khive_storage::EventStore;
use serde_json::{json, Value};

use crate::server::KhiveMcpServer;
use crate::tools::request::RequestParams;

#[async_trait::async_trait]
impl PendingEventReplay for KhiveMcpServer {
    async fn replay_operation(
        &self,
        tool: &str,
        args: Value,
        identity: RequestIdentity,
    ) -> Result<Value, ReplayUnavailable> {
        let response = self
            .dispatch_scheduled_request(
                RequestParams {
                    ops: json!([{"tool": tool, "args": args}]).to_string(),
                    ..Default::default()
                },
                identity,
            )
            .await
            .map_err(|error| ReplayUnavailable {
                message: format!("pending-events: dispatch outcome unavailable: {error}"),
                payload: None,
            })?;

        let mut envelope: Value =
            serde_json::from_str(&response).map_err(|error| ReplayUnavailable {
                message: format!("pending-events: dispatch returned invalid JSON: {error}"),
                payload: Some(json!({"raw_response": response})),
            })?;
        if let Some(entry) = envelope
            .get_mut("results")
            .and_then(Value::as_array_mut)
            .and_then(|results| results.first_mut())
            .filter(|entry| entry.get("ok").and_then(Value::as_bool).is_some())
        {
            return Ok(entry.take());
        }
        Err(ReplayUnavailable {
            message: "pending-events: dispatch response omitted per-op results".into(),
            payload: Some(envelope),
        })
    }

    fn event_store(&self) -> Option<Arc<dyn EventStore>> {
        KhiveMcpServer::event_store(self)
    }
}
