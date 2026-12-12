// #6960: real dispatch pairs. Verbose is the canonical JSON control; Agent may
// compact ordinary rows, but may not erase a handler's declared empty roots.

async fn structural_result(server: &KhiveMcpServer, ops: &str, mode: &str) -> Value {
    use khive_mcp::tools::request::RequestParams;
    let raw = server
        .dispatch_request_local(RequestParams {
            plan: None,
            ops: ops.to_owned(),
            presentation: Some(mode.to_owned()),
            presentation_per_op: None,
            save_to: None,
            format: Some("json".to_owned()),
            format_per_op: None,
            request_id: None,
        })
        .await
        .expect("local request dispatch");
    let envelope: Value = serde_json::from_str(&raw).expect("JSON request envelope");
    let results = envelope["results"].as_array().expect("results array");
    assert_eq!(results.len(), 1, "{ops}: {envelope}");
    assert_eq!(results[0]["ok"], true, "{ops}: {envelope}");
    results[0]["result"].clone()
}

async fn structural_pair(server: &KhiveMcpServer, ops: &str) -> [Value; 2] {
    [
        structural_result(server, ops, "verbose").await,
        structural_result(server, ops, "agent").await,
    ]
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn structural_collections_filtered_registry_empty_has_nonempty_control() {
    let server = make_format_server();
    let empty = structural_pair(&server, r#"verbs(pack="no-such-census-pack")"#).await;
    for result in &empty {
        assert_eq!(result.get("verbs"), Some(&json!([])), "{result}");
    }
    let populated = structural_pair(&server, r#"verbs(pack="gtd")"#).await;
    let canonical = populated[0]["verbs"].as_array().unwrap();
    let agent = populated[1]["verbs"].as_array().unwrap();
    assert!(
        !canonical.is_empty(),
        "the real linked registry is populated"
    );
    assert_eq!(agent.len(), canonical.len());
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn structural_collections_gtd_bare_clamped_and_paged_empty_modes() {
    let server = make_format_server();
    for verb in ["gtd.next", "gtd.tasks"] {
        for result in structural_pair(&server, &format!("{verb}()")).await {
            assert_eq!(result, json!([]), "ordinary bare mode for {verb}");
        }
        for result in structural_pair(&server, &format!("{verb}(limit=201)")).await {
            assert_eq!(result.get("tasks"), Some(&json!([])), "{result}");
            assert_eq!(result["requested_limit"], 201);
            assert_eq!(result["effective_limit"], 200);
            assert_eq!(result["limit_clamped"], true);
            assert!(
                result.get("items").is_none(),
                "no fabricated alternate mode"
            );
        }
        for result in structural_pair(&server, &format!("{verb}(paged=true, limit=1)")).await {
            assert_eq!(result.get("items"), Some(&json!([])), "{result}");
            assert_eq!(result["has_more"], false);
            assert!(result.get("next_offset").is_some_and(Value::is_null));
            assert!(
                result.get("tasks").is_none(),
                "no fabricated legacy wrapper"
            );
        }
    }
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn structural_collections_gtd_filtered_empty_keeps_hint_and_live_rows() {
    let server = make_format_server();
    let assigned = structural_result(
        &server,
        r#"gtd.assign(title="collection control", status="next")"#,
        "verbose",
    )
    .await;
    let id = assigned["id"].as_str().expect("assigned task id");
    for result in structural_pair(&server, "gtd.tasks(limit=201)").await {
        assert_eq!(result["tasks"].as_array().unwrap().len(), 1, "{result}");
        assert_eq!(result["limit_clamped"], true);
    }
    structural_result(&server, &format!(r#"gtd.complete(id="{id}")"#), "verbose").await;
    for result in structural_pair(&server, "gtd.tasks(limit=201)").await {
        assert_eq!(result.get("tasks"), Some(&json!([])), "{result}");
        assert_eq!(
            result["filter_excluded"],
            json!(["done", "cancelled", "unrecognized_status"])
        );
        assert!(result["hint"].as_str().is_some_and(|hint| !hint.is_empty()));
        assert_eq!(result["limit_clamped"], true);
    }
    for result in structural_pair(&server, r#"gtd.tasks(status="done", limit=201)"#).await {
        assert_eq!(result["tasks"].as_array().unwrap().len(), 1, "{result}");
    }
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn structural_collections_timed_recall_retains_results_and_timings() {
    let server = make_full_server();
    for result in structural_pair(
        &server,
        r#"memory.recall(query="unwritten-census-memory", fusion_strategy="keyword_only", min_score=0.0, limit=1, include_timings=true)"#,
    )
    .await
    {
        assert_eq!(result.get("results"), Some(&json!([])), "{result}");
        assert!(result["timings"].is_object(), "{result}");
        assert!(result["timings"]["total_us"].is_u64(), "{result}");
    }
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn structural_collections_knowledge_offset_and_cursor_modes_stay_distinct() {
    let server = make_knowledge_server();
    for result in structural_pair(&server, "knowledge.list(limit=1)").await {
        assert_eq!(result.get("results"), Some(&json!([])), "{result}");
        assert!(result.get("next_after").is_none(), "offset mode: {result}");
    }
    for result in structural_pair(&server, r#"knowledge.list(after="", limit=1)"#).await {
        assert_eq!(result.get("results"), Some(&json!([])), "{result}");
        assert!(
            result.get("next_after").is_some_and(Value::is_null),
            "cursor mode: {result}"
        );
    }
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn structural_collections_forms_empty_roots_keep_nonempty_siblings_compact() {
    disable_daemon();
    let runtime = KhiveRuntime::new(RuntimeConfig {
        db_path: None,
        actor_id: Some("collection-reader".to_owned()),
        default_namespace: Namespace::parse("test").unwrap(),
        packs: vec!["kg".to_owned(), "forms".to_owned()],
        ..RuntimeConfig::no_embeddings()
    })
    .expect("isolated Forms runtime");
    let server = KhiveMcpServer::new(runtime).expect("real Forms server");
    let document = json!({
        "form_id":"Collection", "revision":"1", "title":"Collection fixture",
        "source":{"url":"https://example.invalid/collection.pdf", "sha256":"1".repeat(64)},
        "terms":{"roles":["applicant"]},
        "fields":[{"name":"Detail", "definition":"A supporting detail", "value_type":"text"}],
        "items":[{"label":"Detail", "page":1, "order":1, "item_kind":"text",
            "filled_by":"applicant", "field":"Detail", "necessity":"optional"}],
        "rules":[]
    });
    structural_result(
        &server,
        &json!([{"tool":"forms.load", "args":{"document":document}}]).to_string(),
        "verbose",
    )
    .await;
    let [canonical, agent] =
        structural_pair(&server, r#"forms.neighbourhood(node="Collection@1")"#).await;
    for key in ["subjects", "purposes", "constraints", "rules"] {
        assert_eq!(
            canonical.get(key),
            Some(&json!([])),
            "canonical {key}: {canonical}"
        );
        assert_eq!(agent.get(key), Some(&json!([])), "Agent {key}: {agent}");
    }
    for key in ["nodes", "edges", "outline"] {
        let original = canonical[key].as_array().expect("canonical sibling array");
        assert!(!original.is_empty(), "nonempty sibling {key}: {canonical}");
        assert_eq!(
            agent[key].as_array().unwrap().len(),
            original.len(),
            "{key}"
        );
    }
    assert_eq!(canonical["relations_pending"], json!([]));
    assert!(
        agent.get("relations_pending").is_none(),
        "optional diagnostics still compact"
    );
    assert!(canonical["related"].is_object());
    assert!(
        agent["related"]
            .as_object()
            .is_some_and(|related| related.is_empty()),
        "nested empty arrays are not root declarations"
    );
    let original_id = canonical["node"]["id"]
        .as_str()
        .expect("canonical node UUID");
    assert_eq!(original_id.len(), 36);
    assert_eq!(
        agent["node"]["id"],
        &original_id[..8],
        "ordinary node compaction stays active"
    );
}
