//! `tool.call` on the MCP wire does not reach an internal handler (ADR-180
//! Amendment 9 item 4): the wire refuses an internal verb by name, and a
//! registry row naming one is refused at the call's source check.

use super::{DispatchOrigin, KhiveMcpServer};
use crate::tools::request::RequestParams;
use khive_runtime::{KhiveRuntime, RequestIdentity, VerbRegistryBuilder};
use serde_json::Value;

const CALLER: &str = "agent:caller";

struct Fixture {
    server: KhiveMcpServer,
}

impl Fixture {
    fn new() -> Self {
        let runtime = KhiveRuntime::memory().expect("memory runtime");
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some("agent:approver".into()));
        builder.register(khive_pack_kg::KgPack::new(runtime.clone()));
        builder.register_trusted(khive_pack_comm::CommPack::new(runtime.clone()));
        builder.register(khive_pack_tool::ToolPack::new(runtime.clone()));
        let registry = builder.build().expect("registry");
        registry.apply_schema_plans(runtime.backend());
        runtime.install_edge_rules(registry.all_edge_rules());
        Self {
            server: KhiveMcpServer::from_registry(registry),
        }
    }

    async fn send(&self, ops: &str, from_wire: bool, identity: Option<RequestIdentity>) -> Value {
        let output = self
            .server
            .dispatch_request_inner(
                RequestParams {
                    plan: None,
                    ops: ops.into(),
                    presentation: Some("verbose".into()),
                    format: Some("json".into()),
                    ..Default::default()
                },
                from_wire,
                identity,
                DispatchOrigin::Local,
            )
            .await
            .expect("operation errors belong in the request envelope");
        serde_json::from_str(&output).expect("JSON response")
    }

    /// An operator request, off the wire, as the registry's own actor.
    async fn operator(&self, ops: &str) -> Value {
        let response = self.send(ops, false, None).await;
        for entry in response["results"].as_array().expect("results") {
            assert_eq!(entry["ok"], true, "{ops}: {response}");
        }
        response
    }

    /// One op on the MCP wire, as the caller.
    async fn wire(&self, ops: &str) -> Value {
        let identity = RequestIdentity {
            namespace: "local".into(),
            actor_id: Some(CALLER.into()),
            ..Default::default()
        };
        let response = self.send(ops, true, Some(identity)).await;
        response["results"][0].clone()
    }

    async fn calls(&self) -> Vec<Value> {
        let listed = self
            .operator(r#"list(kind="event", event_kinds=["tool_called"], limit=50)"#)
            .await;
        listed["results"][0]["result"]["items"]
            .as_array()
            .expect("event items")
            .clone()
    }
}

/// The one `tool_called` event recorded for `tool`: refused at the source
/// check, with nothing dispatched and no use spent.
fn assert_refused_internal(calls: &[Value], tool: &str) {
    let rows: Vec<&Value> = calls
        .iter()
        .filter(|row| row["payload"]["tool"] == tool)
        .collect();
    assert_eq!(rows.len(), 1, "{calls:?}");
    let payload = &rows[0]["payload"];
    assert_eq!(payload["outcome"], "refused", "{payload}");
    assert_eq!(payload["error_class"], "verb_not_served", "{payload}");
    assert_eq!(payload["target_verb"], Value::Null, "{payload}");
    assert_eq!(payload["uses_left"], Value::Null, "{payload}");
}

#[tokio::test]
async fn a_read_internal_verb_is_refused_through_tool_call_under_the_default_allow() {
    let f = Fixture::new();
    f.operator(r#"tool.register(name="comm.cursor_get", source="khive:comm", side_effect="read")"#)
        .await;
    // The decision allows it by default: a read the gate classifies as one.
    let checked = f
        .operator(r#"tool.check(tool="comm.cursor_get", actor="agent:caller")"#)
        .await;
    assert_eq!(
        checked["results"][0]["result"]["decision"], "allow",
        "{checked}"
    );
    assert_eq!(checked["results"][0]["result"]["source"], "default");

    // Control: the wire refuses the verb by its own name.
    let direct = f
        .wire(r#"comm.cursor_get(channel_kind="email", channel_slug="inbox")"#)
        .await;
    assert_ne!(direct["ok"], true, "{direct}");
    assert!(
        direct.to_string().contains("internal subhandler"),
        "{direct}"
    );

    let called = f
        .wire(r#"tool.call(tool="comm.cursor_get", args={"channel_kind": "email", "channel_slug": "inbox"})"#)
        .await;
    assert_ne!(called["ok"], true, "{called}");
    assert!(called.to_string().contains("verb_not_served"), "{called}");
    assert_refused_internal(&f.calls().await, "comm.cursor_get");
}

#[tokio::test]
async fn a_write_internal_verb_is_refused_through_tool_call_and_keeps_its_counted_use() {
    let f = Fixture::new();
    f.operator(
        r#"tool.register(name="kg.proposal_cleanup", source="khive:kg", side_effect="write")"#,
    )
    .await;
    f.operator(
        r#"tool.request(tool="kg.proposal_cleanup", actor="agent:caller") | tool.grant(id=$prev.request_id, uses=1)"#,
    )
    .await;
    let check = r#"tool.check(tool="kg.proposal_cleanup", actor="agent:caller")"#;
    let before = f.operator(check).await;
    assert_eq!(
        before["results"][0]["result"]["decision"], "allow",
        "{before}"
    );
    assert_eq!(before["results"][0]["result"]["source"], "grant");
    assert_eq!(before["results"][0]["result"]["uses_left"], 1);

    let called = f
        .wire(r#"tool.call(tool="kg.proposal_cleanup", args={"older_than": "30d"})"#)
        .await;
    assert_ne!(called["ok"], true, "{called}");
    assert!(called.to_string().contains("verb_not_served"), "{called}");
    assert_refused_internal(&f.calls().await, "kg.proposal_cleanup");

    // The use the grant allowed was not spent.
    let after = f.operator(check).await;
    assert_eq!(after["results"][0]["result"]["uses_left"], 1, "{after}");
}
