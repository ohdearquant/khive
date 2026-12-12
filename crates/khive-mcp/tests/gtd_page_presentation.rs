use khive_mcp::{server::KhiveMcpServer, tools::request::RequestParams};
use khive_runtime::{KhiveRuntime, RuntimeConfig};
use serde_json::{json, Value};

fn server() -> KhiveMcpServer {
    server_with_packs(&["kg", "gtd"])
}

fn server_with_packs(packs: &[&str]) -> KhiveMcpServer {
    let runtime = KhiveRuntime::new(RuntimeConfig {
        db_path: None,
        packs: packs.iter().map(|pack| pack.to_string()).collect(),
        ..RuntimeConfig::no_embeddings()
    })
    .unwrap();
    KhiveMcpServer::new(runtime).unwrap()
}

async fn request(server: &KhiveMcpServer, ops: &str, presentation: &str, format: &str) -> Value {
    let response = server
        .dispatch_request_local(RequestParams {
            ops: ops.to_owned(),
            presentation: Some(presentation.into()),
            format: Some(format.into()),
            ..RequestParams::default()
        })
        .await
        .unwrap();
    let response: Value = serde_json::from_str(&response).unwrap();
    let results = response["results"].as_array().unwrap();
    assert!(!results.is_empty());
    assert!(
        results.iter().all(|entry| entry["ok"] == true),
        "{response}"
    );
    response["results"].clone()
}

#[tokio::test]
async fn empty_and_terminal_gtd_page_envelopes_survive_every_presentation() {
    let server = server();
    for verb in ["gtd.tasks", "gtd.next"] {
        for mode in ["agent", "verbose", "human"] {
            for format in ["json", "auto", "table"] {
                let ops = format!("{verb}(paged=true, include_total=true)");
                let rows = request(&server, &ops, mode, format).await;
                let result = &rows[0]["result"];
                let page = if format == "json" {
                    result.clone()
                } else {
                    serde_json::from_str(result.as_str().unwrap()).unwrap()
                };
                assert_eq!(
                    page,
                    json!({"items":[],"has_more":false,"next_offset":null,"total":0})
                );
            }
        }
    }
    for title in ["first paged task", "second paged task"] {
        request(
            &server,
            &format!("gtd.assign(title={title:?}, status=\"next\")"),
            "verbose",
            "json",
        )
        .await;
    }
    for verb in ["gtd.tasks", "gtd.next"] {
        for mode in ["agent", "verbose", "human"] {
            let ops = format!("{verb}(paged=true, include_total=true, limit=2)");
            let rows = request(&server, &ops, mode, "json").await;
            let page = &rows[0]["result"];
            assert_eq!(page["items"].as_array().unwrap().len(), 2);
            assert_eq!(page["has_more"], false);
            assert_eq!(page.get("next_offset"), Some(&Value::Null));
            assert_eq!(page["total"], 2);
            for format in ["auto", "table"] {
                let table = request(&server, &ops, mode, format).await;
                let text = table[0]["result"].as_str().unwrap();
                for expected in [
                    "first paged task",
                    "second paged task",
                    "has_more: false",
                    "next_offset: null",
                    "total: 2",
                ] {
                    assert!(text.contains(expected), "{mode} {format}: {text}");
                }
            }
        }
    }
}

#[tokio::test]
async fn opt_in_page_offset_is_chainable_and_the_legacy_page_stays_an_array() {
    let server = server();
    for title in ["first chained task", "second chained task"] {
        request(
            &server,
            &format!("gtd.assign(title={title:?}, status=\"next\")"),
            "verbose",
            "json",
        )
        .await;
    }
    let legacy = request(&server, "gtd.tasks(limit=10)", "agent", "json").await;
    assert_eq!(legacy[0]["result"].as_array().unwrap().len(), 2);
    let chain = request(
        &server,
        "gtd.tasks(paged=true, limit=1) | gtd.tasks(paged=true, offset=$prev.next_offset, limit=1)",
        "agent",
        "json",
    )
    .await;
    let first = &chain[0]["result"];
    let second = &chain[1]["result"];
    assert_eq!(first["next_offset"], 1);
    assert_eq!(first["has_more"], true);
    assert_eq!(second["has_more"], false);
    assert_eq!(second.get("next_offset"), Some(&Value::Null));
    assert_ne!(first["items"][0]["id"], second["items"][0]["id"]);
}

#[tokio::test]
#[cfg(feature = "pack-session")]
async fn due_task_pagination_and_empty_session_lists_share_agent_presentation() {
    let server = server_with_packs(&["kg", "gtd", "session"]);
    for (title, status, assignee, date) in [
        ("due waiting", "waiting", "compose", "2001-01-01T00:00:00Z"),
        (
            "due someday",
            "someday",
            "compose",
            "2001-01-03T00:00:00+03:00",
        ),
        ("future", "waiting", "compose", "2999-01-01T00:00:00Z"),
        ("other assignee", "waiting", "other", "2001-01-01T00:00:00Z"),
    ] {
        request(
            &server,
            &format!("gtd.assign(title={title:?}, status={status:?}, assignee={assignee:?}, revisit_at={date:?})"),
            "agent",
            "json",
        )
        .await;
    }

    let filter = r#"assignee="compose", revisit_due=true, paged=true, limit=1"#;
    let first = request(&server, &format!("gtd.tasks({filter})"), "agent", "json").await;
    let first = &first[0]["result"];
    assert_eq!(first["items"].as_array().unwrap().len(), 1);
    assert_eq!(first["has_more"], true);
    assert_eq!(first["next_offset"], 1);
    assert!(first.get("total").is_none());

    let next = request(
        &server,
        &format!(
            "gtd.tasks({filter}, offset={}, include_total=true)",
            first["next_offset"]
        ),
        "agent",
        "json",
    )
    .await;
    let next = &next[0]["result"];
    assert_eq!(next["items"].as_array().unwrap().len(), 1);
    assert_eq!(next["total"], 2);
    assert_eq!(next["has_more"], false);
    assert_eq!(next.get("next_offset"), Some(&Value::Null));
    let mut titles = [
        first["items"][0]["title"].as_str().unwrap(),
        next["items"][0]["title"].as_str().unwrap(),
    ];
    titles.sort_unstable();
    assert_eq!(titles, ["due someday", "due waiting"]);

    let terminal = request(
        &server,
        &format!(r#"[gtd.tasks({filter}, offset=2, include_total=true), session.list(provider="composition-terminal", limit=1)]"#),
        "agent",
        "json",
    )
    .await;
    assert_eq!(
        terminal[0]["result"],
        json!({"items":[],"has_more":false,"next_offset":null,"total":2})
    );
    assert_eq!(terminal[1]["result"]["sessions"], json!([]));
    assert_eq!(terminal[1]["result"]["total"], 0);
}
