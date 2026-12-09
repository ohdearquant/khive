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

#[tokio::test]
async fn empty_propose_arrays_survive_every_presentation() {
    let server = server();
    let form = json!({
        "form_id": "PR-1",
        "revision": "2030-01",
        "title": "Permit",
        "source": {"url": "https://forms.example/PR-1.pdf", "sha256": "6".repeat(64)},
        "document_type": {"id": "permit", "name": "Permit", "origin": "applicant"},
        "subjects": [{"id": "applicant", "kind": "person", "role": "applicant"}],
        "terms": {"kinds": ["person"], "roles": ["applicant"]},
        "fields": [{"name": "parcel number", "definition": "The number of the parcel.",
            "value_type": "text"}],
        "items": [{"label": "Field", "page": 1, "order": 1, "item_kind": "text",
            "about": "applicant", "filled_by": "applicant", "field": "parcel number"}]
    });
    result(&server, &format!("forms.load(document={form})"), "verbose").await;
    for document in [
        json!({"goal_list": {"version": 1, "goals": [{"term": "zoning permit"}]}}),
        json!({"word_list": {"version": 1, "words": [{"word": "granted", "means": "reached"}]}}),
    ] {
        result(
            &server,
            &format!("operation.define(document={document})"),
            "verbose",
        )
        .await;
    }
    let opened = result(
        &server,
        r#"operation.open(goals=["zoning permit"])"#,
        "verbose",
    )
    .await;
    let operation = opened["operation_id"].as_str().expect("operation id");
    let items = json!([
        {"kind": "binding", "key": "b1", "slot": "applicant",
            "identity": {"kind": "person", "key": "a1"}, "role": "applicant",
            "observed_at": "2030-01-01T00:00:00Z"},
        {"kind": "act", "key": "a1", "act_type": "submit", "by": "applicant",
            "observed_at": "2030-01-02T00:00:00Z"},
        {"kind": "observation", "key": "o1", "word": "granted", "producer": "registry",
            "observed_at": "2030-01-03T00:00:00Z"},
    ]);
    result(
        &server,
        &format!(r#"operation.record(operation="{operation}", items={items})"#),
        "verbose",
    )
    .await;
    let traces = result(
        &server,
        r#"operation.traces(goal="zoning permit")"#,
        "verbose",
    )
    .await;
    let key = traces["groups"][0]["key"].as_str().expect("trace key");
    // A whole group, no unbound fact and a single step: three of the four roots are empty. Each
    // presentation proposes another type, as the same proposal made again is refused.
    for presentation in ["agent", "verbose", "human"] {
        let reply = result(
            &server,
            &format!(
                r#"operation.propose(goal="zoning permit", trace="{key}", type="permit-{presentation}", approvers={{"slot:applicant": ["clerk"], "outcome": ["clerk"]}})"#
            ),
            presentation,
        )
        .await;
        for member in ["order_not_observed", "partial", "unbound"] {
            assert_eq!(
                reply.get(member),
                Some(&json!([])),
                "propose under {presentation} gives {member} empty: {reply}"
            );
        }
    }
}

#[tokio::test]
async fn printed_form_identifiers_keep_their_text_in_default_presentation() {
    let source = server();
    let form = json!({
        "form_id": "PRINT-1",
        "revision": "1",
        "title": "Printed form",
        "printed_number": "2026-01-02T03:04:05-05:00",
        "printed_edition": "",
        "source": {"url": "https://forms.example/print-1.pdf", "sha256": "6".repeat(64)}
    });
    result(&source, &format!("forms.load(document={form})"), "verbose").await;

    for (ops, member) in [
        (r#"forms.subjects(form="PRINT-1")"#, "form"),
        (r#"forms.neighbourhood(node="PRINT-1")"#, "node"),
    ] {
        let response = source
            .dispatch_request_local(RequestParams {
                ops: ops.to_owned(),
                format: Some("json".into()),
                ..RequestParams::default()
            })
            .await
            .unwrap();
        let response: Value = serde_json::from_str(&response).unwrap();
        assert_eq!(response["results"][0]["ok"], true, "{response}");
        let view = &response["results"][0]["result"][member];
        assert_eq!(
            view["printed_number"], "2026-01-02T03:04:05-05:00",
            "{view}"
        );
        assert_eq!(view["printed_edition"], "", "{view}");
    }

    let response = source
        .dispatch_request_local(RequestParams {
            ops: "forms.export()".to_owned(),
            format: Some("json".into()),
            ..RequestParams::default()
        })
        .await
        .unwrap();
    let response: Value = serde_json::from_str(&response).unwrap();
    assert_eq!(response["results"][0]["ok"], true, "{response}");
    let exported = &response["results"][0]["result"];
    let form = exported["nodes"]
        .as_array()
        .expect("export nodes")
        .iter()
        .find(|node| node["type"] == "form")
        .expect("exported form");
    assert_eq!(
        form["properties"]["printed_number"],
        "2026-01-02T03:04:05-05:00"
    );
    assert_eq!(form["properties"]["printed_edition"], "");

    let target = server();
    let replayed = result(
        &target,
        &format!("forms.replay(document={exported})"),
        "verbose",
    )
    .await;
    assert_eq!(replayed["replayed"], true, "{replayed}");
    let subjects = result(&target, r#"forms.subjects(form="PRINT-1")"#, "verbose").await;
    assert_eq!(
        subjects["form"]["printed_number"],
        "2026-01-02T03:04:05-05:00"
    );
    assert_eq!(subjects["form"]["printed_edition"], "");
}
