#![cfg(feature = "pack-forms")]

use std::collections::HashSet;

use khive_mcp::server::KhiveMcpServer;
use khive_runtime::{KhiveRuntime, Namespace, RuntimeConfig};
use khive_storage::Entity;
use rmcp::{
    model::{CallToolRequestParams, ClientConfig},
    ClientHandler, ServiceExt,
};
use serde_json::{json, Value};
use uuid::Uuid;

#[derive(Clone, Default)]
struct Client;

impl ClientHandler for Client {
    fn get_info(&self) -> ClientConfig {
        ClientConfig::default()
    }
}

async fn request(
    client: &impl std::ops::Deref<Target = rmcp::service::Peer<rmcp::RoleClient>>,
    ops: &str,
    format: &str,
    presentation: Option<&str>,
) -> Value {
    let mut args = json!({"ops": ops, "format": format});
    if let Some(presentation) = presentation {
        args["presentation"] = json!(presentation);
    }
    let params = CallToolRequestParams::new("request")
        .with_arguments(args.as_object().expect("arguments").clone());
    let result = client.call_tool(params).await.expect("request tool");
    let text = &result.content[0].as_text().expect("text content").text;
    let body: Value = serde_json::from_str(text).expect("request envelope");
    assert_eq!(body["results"][0]["ok"], true, "{body}");
    body["results"][0]["result"].clone()
}

async fn seed_fields(runtime: &KhiveRuntime, fields: Vec<(Uuid, String, Vec<String>)>) {
    let token = runtime.authorize(Namespace::local()).expect("namespace");
    let fields = fields
        .into_iter()
        .map(|(id, name, aliases)| {
            let mut field = Entity::minimal(id, token.namespace().as_str(), "concept", name, 1, 1);
            field.entity_type = Some("field".to_owned());
            field.properties = Some(
                json!({"definition": "Fixture field", "value_type": "text", "aliases": aliases}),
            );
            field
        })
        .collect();
    runtime
        .entities(&token)
        .expect("entity store")
        .upsert_entities(fields)
        .await
        .expect("seed fields");
}

fn ids(reply: &Value) -> HashSet<String> {
    reply["fields"]
        .as_array()
        .expect("fields")
        .iter()
        .map(|field| field["full_id"].as_str().expect("full id").to_owned())
        .collect()
}

#[test]
fn fields_budget_stays_below_the_mcp_batch_reply_budget() {
    assert_eq!(khive_pack_forms::FIELDS_BUDGET_BYTES, 1_048_576);
    const { assert!(khive_pack_forms::FIELDS_BUDGET_BYTES < khive_runtime::daemon::MAX_FRAME_BYTES / 2) };
}

#[tokio::test]
async fn exact_field_lookup_survives_the_mcp_request_surface() {
    let runtime = KhiveRuntime::new(RuntimeConfig {
        db_path: None,
        packs: vec!["kg".into(), "forms".into()],
        ..RuntimeConfig::no_embeddings()
    })
    .expect("runtime");
    let server = KhiveMcpServer::new(runtime.clone()).expect("server");
    let (server_transport, client_transport) = tokio::io::duplex(65536);
    tokio::spawn(async move {
        if let Ok(service) = server.serve(server_transport).await {
            let _ = service.waiting().await;
        }
    });
    let client = Client.serve(client_transport).await.expect("MCP client");

    // One field is bound by two forms; other matching fields have no readable form.
    let field = json!({"name": "common", "definition": "A common field", "value_type": "text", "aliases": ["shared"]});
    for (form_id, sha, fields) in [("FIRST", "1", json!([field])), ("SECOND", "2", json!([]))] {
        let document = json!({
            "form_id": form_id, "revision": "1", "title": form_id,
            "source": {"url": format!("https://example.invalid/{form_id}.pdf"), "sha256": sha.repeat(64)},
            "fields": fields,
            "items": [{"label": "Common", "page": 1, "order": 1,
                "item_kind": "text", "filled_by": "applicant", "field": "common"}]
        });
        request(
            &client,
            &format!("forms.load(document={document})"),
            "json",
            Some("verbose"),
        )
        .await;
    }

    let first = Uuid::parse_str("12345678-0000-4000-8000-000000000001").unwrap();
    let second = Uuid::parse_str("12345678-0000-4000-8000-000000000002").unwrap();
    let mut fields = vec![
        (
            first,
            "first collision".to_owned(),
            vec!["shared".to_owned()],
        ),
        (
            second,
            "second collision".to_owned(),
            vec!["shared".to_owned()],
        ),
    ];
    fields.extend((0..997).map(|n| {
        (
            Uuid::new_v4(),
            format!("field {n:04}"),
            vec!["shared".to_owned()],
        )
    }));
    seed_fields(&runtime, fields).await;

    let complete = request(&client, r#"forms.fields(text="shared")"#, "json", None).await;
    assert_eq!(complete["complete"], true, "{complete}");
    assert_eq!(complete["count"], 1000, "{complete}");
    let all = ids(&complete);
    assert_eq!(all.len(), 1000);
    assert!(all.contains(&first.to_string()));
    assert!(all.contains(&second.to_string()));

    seed_fields(
        &runtime,
        vec![(Uuid::new_v4(), "field extra".into(), vec!["shared".into()])],
    )
    .await;
    let incomplete = request(&client, r#"forms.fields(text="shared")"#, "json", None).await;
    assert_eq!(incomplete["complete"], false, "{incomplete}");
    assert_eq!(incomplete["total"], 1001, "{incomplete}");
    assert!(incomplete.get("fields").is_none(), "{incomplete}");
    assert!(incomplete.get("count").is_none(), "{incomplete}");
    let scopes = incomplete["scopes"].as_array().expect("scopes");
    assert_eq!(scopes.len(), 3, "{incomplete}");
    assert_eq!(scopes[0]["form_key"], "FIRST@1");
    assert_eq!(scopes[1]["form_key"], "SECOND@1");
    assert_eq!(scopes[2], json!({"without_form": true, "count": 1000}));
    let mut recovered = HashSet::new();
    for scope in &scopes[..2] {
        let form = scope["form"].as_str().expect("full form id");
        assert!(Uuid::parse_str(form).is_ok());
        let reply = request(
            &client,
            &format!(r#"forms.fields(text="shared", form="{form}")"#),
            "json",
            None,
        )
        .await;
        assert_eq!(reply["complete"], true, "{reply}");
        recovered.extend(ids(&reply));
    }
    let unbound = request(
        &client,
        r#"forms.fields(text="shared", without_form=true)"#,
        "json",
        None,
    )
    .await;
    assert_eq!(unbound["complete"], true, "{unbound}");
    recovered.extend(ids(&unbound));
    assert_eq!(recovered.len(), 1001);

    let timestamp = "2026-01-02T03:04:05-05:00";
    let timestamp_id = Uuid::parse_str("22345678-0000-4000-8000-000000000001").unwrap();
    let timestamp_alias_id = Uuid::parse_str("22345678-0000-4000-8000-000000000002").unwrap();
    seed_fields(
        &runtime,
        vec![
            (timestamp_id, timestamp.into(), vec![]),
            (
                timestamp_alias_id,
                "timestamp alias".into(),
                vec![timestamp.into()],
            ),
        ],
    )
    .await;
    let query = format!("forms.fields(text={})", json!(timestamp));
    for presentation in [None, Some("agent"), Some("verbose")] {
        let reply = request(&client, &query, "json", presentation).await;
        let hits = reply["fields"].as_array().expect("fields");
        assert_eq!(hits.len(), 2, "{reply}");
        for id in [timestamp_id, timestamp_alias_id] {
            let hit = hits
                .iter()
                .find(|hit| hit["full_id"] == id.to_string())
                .expect("full id survives");
            assert_eq!(hit["matched"], json!([timestamp]), "{reply}");
            if id == timestamp_id {
                assert_eq!(hit["name"], timestamp, "{reply}");
            }
        }
    }
    let table = request(&client, &query, "table", Some("agent")).await;
    let table = table.as_str().expect("table");
    assert!(
        table.contains("| full_id |")
            && table.contains(&timestamp_id.to_string())
            && table.contains(&timestamp_alias_id.to_string()),
        "{table}"
    );
    assert!(table.contains("| matched |"), "{table}");

    let empty = request(
        &client,
        r#"forms.fields(text="no such field")"#,
        "json",
        None,
    )
    .await;
    assert_eq!(empty["complete"], true, "{empty}");
    assert_eq!(empty["count"], 0, "{empty}");
}
