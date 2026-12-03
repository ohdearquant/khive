//! ADR-180 Amendment 9 item 11: a `tool.call` op's receipt sits beside its
//! `result` in the request response, in every execution mode.

use super::{DispatchOrigin, KhiveMcpServer};
use crate::tools::request::RequestParams;
use khive_runtime::{KhiveRuntime, VerbRegistryBuilder};
use serde_json::Value;

struct Fixture {
    server: KhiveMcpServer,
}

impl Fixture {
    async fn new() -> Self {
        let runtime = KhiveRuntime::memory().expect("memory runtime");
        let mut builder = VerbRegistryBuilder::new();
        builder.register(khive_pack_kg::KgPack::new(runtime.clone()));
        builder.register(khive_pack_tool::ToolPack::new(runtime.clone()));
        let registry = builder.build().expect("registry");
        registry.apply_schema_plans(runtime.backend());
        runtime.install_edge_rules(registry.all_edge_rules());
        let fixture = Self {
            server: KhiveMcpServer::from_registry(registry),
        };
        let registered = fixture
            .request(r#"tool.register(name="stats", source="khive:kg", side_effect="read")"#)
            .await;
        assert_eq!(registered["results"][0]["ok"], true, "{registered}");
        fixture
    }

    async fn request(&self, ops: &str) -> Value {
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
                true,
                None,
                DispatchOrigin::Local,
            )
            .await
            .expect("operation errors belong in the request envelope");
        serde_json::from_str(&output).expect("JSON response")
    }
}

fn receipt_id(entry: &Value) -> String {
    assert_eq!(entry["ok"], true, "{entry}");
    assert_eq!(entry["receipt"]["kind"], "tool_called", "{entry}");
    entry["receipt"]["id"]
        .as_str()
        .expect("receipt id")
        .to_string()
}

fn keys(value: &Value) -> Vec<String> {
    let mut keys: Vec<String> = value
        .as_object()
        .expect("an object result")
        .keys()
        .cloned()
        .collect();
    keys.sort();
    keys
}

#[tokio::test]
async fn a_single_call_carries_its_receipt_beside_the_targets_result() {
    let f = Fixture::new().await;
    let response = f.request(r#"tool.call(tool="stats")"#).await;
    let entry = &response["results"][0];
    let id = receipt_id(entry);

    // `result` is the target's result: the same shape a direct call returns.
    let direct = f.request("stats()").await;
    assert_eq!(
        keys(&entry["result"]),
        keys(&direct["results"][0]["result"])
    );
    assert!(entry["result"].get("receipt").is_none(), "{entry}");
    assert!(direct["results"][0].get("receipt").is_none(), "{direct}");

    // `get` reads the receipt back as the call's tool_called event.
    let read = f.request(&format!(r#"get(id="{id}")"#)).await;
    assert_eq!(read["results"][0]["ok"], true, "{read}");
    let event = read["results"][0]["result"].to_string();
    assert!(event.contains("tool_called"), "{event}");
    assert!(event.contains(r#""outcome":"ok""#), "{event}");
}

#[tokio::test]
async fn a_chain_passes_the_result_and_never_the_receipt_as_prev() {
    let f = Fixture::new().await;
    let response = f
        .request(r#"tool.call(tool="stats") | get(id=$prev.receipt.id)"#)
        .await;
    receipt_id(&response["results"][0]);
    let second = &response["results"][1];
    assert_ne!(second["ok"], true, "{response}");
    // It fails resolving the path, not reading an event.
    assert!(second.to_string().contains("receipt"), "{response}");
}

#[tokio::test]
async fn only_the_call_in_a_parallel_batch_carries_a_receipt() {
    let f = Fixture::new().await;
    let response = f.request(r#"[tool.call(tool="stats"), stats()]"#).await;
    receipt_id(&response["results"][0]);
    assert_eq!(response["results"][1]["ok"], true, "{response}");
    assert!(
        response["results"][1].get("receipt").is_none(),
        "{response}"
    );
}

#[tokio::test]
async fn a_call_inside_a_mixed_batch_carries_its_receipt() {
    let f = Fixture::new().await;
    let response = f
        .request(r#"[tool.call(tool="stats") | stats(), stats()]"#)
        .await;
    let entries = response["results"].as_array().expect("results");
    let with_receipt: Vec<&Value> = entries
        .iter()
        .filter(|entry| entry.get("receipt").is_some())
        .collect();
    assert_eq!(with_receipt.len(), 1, "{response}");
    assert_eq!(with_receipt[0]["tool"], "tool.call", "{response}");
    receipt_id(with_receipt[0]);
}
