//! The empty arrays an operation read returns stay in its reply under every presentation,
//! the agent presentation included, which drops an empty array a verb does not declare.

use khive_mcp::{server::KhiveMcpServer, tools::request::RequestParams};
use khive_runtime::{KhiveRuntime, RuntimeConfig};
use serde_json::{json, Value};

fn server() -> KhiveMcpServer {
    let runtime = KhiveRuntime::new(RuntimeConfig {
        db_path: None,
        packs: ["kg", "forms", "operation"]
            .iter()
            .map(|pack| pack.to_string())
            .collect(),
        ..RuntimeConfig::no_embeddings()
    })
    .unwrap();
    KhiveMcpServer::new(runtime).unwrap()
}

async fn result(server: &KhiveMcpServer, ops: &str, presentation: &str) -> Value {
    let response = server
        .dispatch_request_local(RequestParams {
            ops: ops.to_owned(),
            presentation: Some(presentation.into()),
            format: Some("json".into()),
            ..RequestParams::default()
        })
        .await
        .unwrap();
    let response: Value = serde_json::from_str(&response).unwrap();
    assert_eq!(response["results"][0]["ok"], true, "{response}");
    response["results"][0]["result"].clone()
}

async fn assert_empty(server: &KhiveMcpServer, ops: &str, members: &[&str]) {
    for presentation in ["agent", "verbose", "human"] {
        let reply = result(server, ops, presentation).await;
        for member in members {
            assert_eq!(
                reply.get(*member),
                Some(&json!([])),
                "{ops} under {presentation} gives {member} empty: {reply}"
            );
        }
    }
}

#[tokio::test]
async fn empty_operation_read_arrays_survive_every_presentation() {
    let server = server();
    // A store with no operation: no header, no group, no refusal.
    assert_empty(&server, "operation.list()", &["headers"]).await;
    assert_empty(&server, "operation.traces()", &["groups", "refused"]).await;
    assert_empty(
        &server,
        r#"operation.traces(voided="drop")"#,
        &["groups", "refused"],
    )
    .await;

    // An operation with no record: no element, and nothing sent back or left out.
    let opened = result(&server, "operation.open()", "verbose").await;
    let operation = opened["operation_id"].as_str().expect("operation id");
    assert_empty(
        &server,
        &format!(r#"operation.trace(operation="{operation}")"#),
        &["elements", "sent_back"],
    )
    .await;
    assert_empty(
        &server,
        &format!(r#"operation.trace(operation="{operation}", voided="drop")"#),
        &["elements", "left_out"],
    )
    .await;
}
