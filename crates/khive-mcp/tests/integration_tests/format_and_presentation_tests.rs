// ── ADR-078 server-level format tests (server seam coverage) ────────────────
//
// These tests drive `dispatch_request_local` directly so they pin the PUBLIC
// server behaviour that combines `format`, `format_per_op`,
// `presentation_per_op`, ok entries, and error entries.

fn make_format_server() -> KhiveMcpServer {
    std::env::set_var("KHIVE_NO_DAEMON", "1");
    let config = khive_runtime::RuntimeConfig {
        db_path: None,
        default_namespace: khive_runtime::Namespace::parse("test").unwrap(),
        embedding_model: None,
        additional_embedding_models: vec![],
        packs: vec!["kg".to_string(), "gtd".to_string()],
        ..khive_runtime::RuntimeConfig::default()
    };
    let rt = khive_runtime::KhiveRuntime::new(config).expect("in-memory runtime");
    KhiveMcpServer::new(rt).expect("server builds")
}

/// (fmt-1) Mixed ok/error batch under `format=auto`: error entries must always
/// be compact JSON; ok entries must be formatted with the requested format.
///
/// ADR-078 §8.2: error envelopes are never passed through auto/table renderers.
/// ADR-078 §8.4: ok results are rendered per-op.
#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn format_auto_mixed_ok_error_batch_error_stays_compact() {
    use khive_mcp::tools::request::RequestParams;

    let server = make_format_server();

    // Batch: op0 succeeds (stats()), op1 fails (bad verb).
    let params = RequestParams {
        plan: None,
        ops: r#"[stats(), no_such_verb()]"#.to_string(),
        presentation: None,
        presentation_per_op: None,
        save_to: None,
        format: Some("auto".to_string()),
        format_per_op: None,
        request_id: None,
    };

    let raw = server
        .dispatch_request_local(params)
        .await
        .expect("dispatch must not itself fail");

    // The outer envelope must be valid JSON regardless of format.
    let body: serde_json::Value =
        serde_json::from_str(&raw).expect("envelope must be valid JSON under format=auto");

    let results = body["results"]
        .as_array()
        .expect("results array must be present");
    assert_eq!(results.len(), 2, "batch must produce 2 result entries");

    // op0 succeeded — result should have been formatted (rendered as string).
    assert_eq!(
        results[0]["ok"],
        serde_json::json!(true),
        "op0 (stats) must succeed: {}",
        results[0]
    );

    // op1 failed — error envelope must be compact JSON (never reformatted).
    assert_eq!(
        results[1]["ok"],
        serde_json::json!(false),
        "op1 (no_such_verb) must fail: {}",
        results[1]
    );
    // The structured error and its message must remain JSON, not a rendered table.
    assert!(
        results[1]["error"].is_object() && results[1]["error"]["message"].is_string(),
        "error object must retain its plain message without reformatting: {}",
        results[1]
    );
    // Summary must always be present and valid.
    assert_eq!(body["summary"]["total"], serde_json::json!(2));
}

/// (fmt-2) `format_per_op` overrides: op0 gets json, op1 gets auto.
///
/// Pins ADR-078 §8.4: a single `format` applies uniformly; `format_per_op`
/// overrides per position.
#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn format_per_op_override_selects_format_per_position() {
    use khive_mcp::tools::request::RequestParams;

    let server = make_format_server();

    // Create two entities, then list — use gtd.assign so results are non-trivial.
    // First build a state: two assign ops (both json), then one stats op (auto).
    // Simpler: two parallel stats() calls — one forced json, one forced auto.
    let params = RequestParams {
        plan: None,
        ops: r#"[stats(), stats()]"#.to_string(),
        presentation: None,
        presentation_per_op: None,
        save_to: None,
        // Batch default is auto, but op0 overrides to json.
        format: Some("auto".to_string()),
        format_per_op: Some(vec![
            Some("json".to_string()), // op0 → json (compact, parseable)
            None,                     // op1 → inherits batch "auto"
        ]),
        request_id: None,
    };

    let raw = server
        .dispatch_request_local(params)
        .await
        .expect("dispatch must succeed");

    let body: serde_json::Value = serde_json::from_str(&raw).expect("valid JSON envelope");
    let results = body["results"].as_array().expect("results array");
    assert_eq!(results.len(), 2);

    // op0 was forced json → the result stays as the original JSON Value (not
    // wrapped as a string).  When format=json, render_result passes the entry
    // through unchanged (the entry.result remains a JSON object, not a string).
    assert_eq!(results[0]["ok"], serde_json::json!(true));
    let op0_result = &results[0]["result"];
    assert!(
        op0_result.is_object(),
        "json-format op result must remain a JSON object (not reformatted to string): {op0_result}"
    );
    // stats() returns entity/edge/note counts — these fields must be present.
    assert!(
        op0_result.get("entities").is_some() || op0_result.get("total").is_some(),
        "op0 json result must contain stats fields: {op0_result}"
    );

    // op1 inherited auto → result is a rendered string (not a raw json object).
    assert_eq!(results[1]["ok"], serde_json::json!(true));
    assert!(
        results[1]["result"].is_string(),
        "auto-format op result must be a rendered string: {}",
        results[1]
    );

    // Summary envelope must be compact JSON regardless of format.
    assert_eq!(body["summary"]["total"], serde_json::json!(2));
    assert_eq!(body["summary"]["succeeded"], serde_json::json!(2));
}

/// Agent JSON applies ADR-078 redundancy reduction while Verbose JSON retains
/// the canonical shape. Chain substitution must continue to read canonical
/// pre-presentation results under both JSON and auto output.
#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn agent_json_deduplicates_gtd_and_preserves_chain_inputs() {
    use khive_mcp::tools::request::RequestParams;

    let server = make_format_server();

    let agent_raw = server
        .dispatch_request_local(RequestParams {
            plan: None,
            ops: r#"gtd.assign(title="agent-json-dedup", priority="p1", assignee="lambda:test")"#
                .to_string(),
            presentation: Some("agent".to_string()),
            presentation_per_op: None,
            save_to: None,
            format: Some("json".to_string()),
            format_per_op: None,
            request_id: None,
        })
        .await
        .expect("agent/json task creation must succeed");
    let agent_body: serde_json::Value = serde_json::from_str(&agent_raw).unwrap();
    let agent_task = &agent_body["results"][0]["result"];
    for key in ["assignee", "priority", "status"] {
        assert!(agent_task.get(key).is_some(), "top-level {key} must remain");
        assert!(
            agent_task["properties"].get(key).is_none(),
            "agent/json must not duplicate {key} inside properties: {agent_task}"
        );
    }

    let verbose_raw = server
        .dispatch_request_local(RequestParams {
            plan: None,
            ops:
                r#"gtd.assign(title="verbose-json-control", priority="p1", assignee="lambda:test")"#
                    .to_string(),
            presentation: Some("verbose".to_string()),
            presentation_per_op: None,
            save_to: None,
            format: Some("json".to_string()),
            format_per_op: None,
            request_id: None,
        })
        .await
        .expect("verbose/json task creation must succeed");
    let verbose_body: serde_json::Value = serde_json::from_str(&verbose_raw).unwrap();
    let verbose_task = &verbose_body["results"][0]["result"];
    for key in ["assignee", "priority", "status"] {
        assert_eq!(
            verbose_task.get(key),
            verbose_task["properties"].get(key),
            "verbose/json must retain canonical duplicate {key}: {verbose_task}"
        );
    }

    let target_raw = server
        .dispatch_request_local(RequestParams {
            plan: None,
            ops: r#"create(kind="entity", entity_kind="concept", name="AgentJsonChainTarget")"#
                .to_string(),
            presentation: Some("verbose".to_string()),
            presentation_per_op: None,
            save_to: None,
            format: Some("json".to_string()),
            format_per_op: None,
            request_id: None,
        })
        .await
        .expect("chain target creation must succeed");
    let target_body: serde_json::Value = serde_json::from_str(&target_raw).unwrap();
    let target_id = target_body["results"][0]["result"]["id"]
        .as_str()
        .expect("target id")
        .to_string();

    for (format, source_name) in [
        ("json", "AgentJsonChainSource"),
        ("auto", "AgentAutoChainSource"),
    ] {
        let chain_raw = server
            .dispatch_request_local(RequestParams {
                plan: None,
                ops: format!(
                    r#"create(kind="entity", entity_kind="concept", name="{source_name}") | link(source_id=$prev.id, target_id="{target_id}", relation="extends")"#
                ),
                presentation: Some("agent".to_string()),
                presentation_per_op: None,
                save_to: None,
                format: Some(format.to_string()),
                format_per_op: None,
                request_id: None,
            })
            .await
            .unwrap_or_else(|error| panic!("agent/{format} chain request failed: {error}"));
        let chain_body: serde_json::Value = serde_json::from_str(&chain_raw).unwrap();
        assert_eq!(chain_body["summary"]["succeeded"], serde_json::json!(2));
        assert_eq!(chain_body["summary"]["failed"], serde_json::json!(0));
    }
}

/// (fmt-3) `presentation_per_op=verbose` pins a verbose op under
/// `format=auto` must preserve `full_id`, `namespace="local"`, and duplicate
/// `properties` keys — the redundancy-drop pre-pass must be skipped.
///
/// This is the regression pin for the bug fixed in this round: the batch
/// `presentation` was passed to `render_format` instead of the per-op
/// effective presentation, so `full_id`/`namespace`/duplicate-props could
/// be stripped even when that specific op was verbose.
#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn presentation_per_op_verbose_preserves_full_id_namespace_and_props() {
    use khive_mcp::tools::request::RequestParams;

    let server = make_format_server();

    // Create a GTD task so we have a record with duplicated properties
    // (assignee/priority/status echoed in both top-level and `properties`).
    let create_params = RequestParams {
        plan: None,
        ops: r#"gtd.assign(title="verbose-pin-task", priority="p1", assignee="lambda:test")"#
            .to_string(),
        presentation: Some("verbose".to_string()),
        presentation_per_op: None,
        save_to: None,
        format: None,
        format_per_op: None,
        request_id: None,
    };
    let create_raw = server
        .dispatch_request_local(create_params)
        .await
        .expect("task creation must succeed");
    let create_body: serde_json::Value = serde_json::from_str(&create_raw).unwrap();
    let task_id = create_body["results"][0]["result"]["id"]
        .as_str()
        .expect("task id must be present");

    // Now fetch as a 2-op batch: op0 = agent (will be redundancy-dropped),
    // op1 = verbose (must survive the redundancy-drop pre-pass).
    //
    // We use gtd.tasks (which returns records with assignee/priority/status in both
    // top-level AND properties), then get the specific task in verbose mode.
    let batch_params = RequestParams {
        plan: None,
        ops: format!(r#"[gtd.tasks(limit=10), get(id="{task_id}")]"#),
        // Batch default: agent (will apply redundancy drop).
        presentation: Some("agent".to_string()),
        // Op1 overrides to verbose — must skip redundancy drop for that op.
        presentation_per_op: Some(vec![
            None,                        // op0 → inherits agent
            Some("verbose".to_string()), // op1 → verbose
        ]),
        save_to: None,
        format: Some("auto".to_string()),
        format_per_op: None,
        request_id: None,
    };

    let raw = server
        .dispatch_request_local(batch_params)
        .await
        .expect("batch dispatch must succeed");

    let body: serde_json::Value = serde_json::from_str(&raw).expect("valid JSON envelope");
    let results = body["results"].as_array().expect("results array");
    assert_eq!(results.len(), 2, "batch must return 2 results");

    // op0 was agent + auto → redundancy drop applied (namespace="local" elided).
    // The result is a rendered string; just verify it succeeded.
    assert_eq!(
        results[0]["ok"],
        serde_json::json!(true),
        "op0 (gtd.tasks) must succeed: {}",
        results[0]
    );

    // op1 was verbose + auto → redundancy drop MUST be skipped.
    assert_eq!(
        results[1]["ok"],
        serde_json::json!(true),
        "op1 (get task) must succeed: {}",
        results[1]
    );

    // The rendered result for op1 is a string (auto-formatted).
    // Under verbose mode the redundancy-drop pre-pass is skipped.
    //
    // Key differences vs. agent+auto:
    //   - In agent mode `present_response` shortens `id` to 8 chars and adds a
    //     separate `full_id` field; redundancy drop then removes that `full_id`.
    //   - In verbose mode `present_response` keeps the full 36-char UUID in `id`
    //     directly — there is NO separate `full_id` field to strip.
    //
    // What we can assert positively:
    //   - `namespace` appears (in agent+auto it is elided when "local" per §7.3).
    //   - `properties` keys that duplicate top-level fields (assignee, priority,
    //     status) survive (in agent+auto they are deduped away per §7.2).
    let op1_rendered = results[1]["result"]
        .as_str()
        .expect("op1 result must be a rendered string");

    // namespace: elided when "local" in auto+agent mode (§7.3); kept in verbose.
    assert!(
        op1_rendered.contains("namespace"),
        "verbose op: namespace must survive the redundancy-drop pre-pass; rendered: {op1_rendered}"
    );

    // properties: duplicate keys (assignee, priority, status) must survive in
    // verbose mode (§7.2 dedup is skipped).  In agent+auto these are removed.
    assert!(
        op1_rendered.contains("assignee"),
        "verbose op: properties.assignee must survive the redundancy-drop pre-pass; rendered: {op1_rendered}"
    );
    assert!(
        op1_rendered.contains("priority"),
        "verbose op: properties.priority must survive the redundancy-drop pre-pass; rendered: {op1_rendered}"
    );
}

/// (fmt-4) AlwaysVerbose verbs must skip the redundancy-drop pre-pass under
/// `format=auto` even with the DEFAULT Agent presentation and NO per-op override.
///
/// Pins the fix: `render_result` recomputed the format-time
/// presentation only from `presentation_per_op` → batch default, blind to the
/// `VerbPresentationPolicy::AlwaysVerbose` that `run_parsed` applies. So a
/// policy-verbose verb (`get`) under `format=auto` with the default Agent mode
/// was redundancy-dropped, stripping `namespace="local"` and duplicate
/// `properties` keys it is declared AlwaysVerbose to preserve. The fix folds the
/// AlwaysVerbose policy into the format-seam presentation. This is the *implicit
/// policy* sibling of `presentation_per_op_verbose_preserves_*` (explicit override).
#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn format_auto_always_verbose_verb_skips_redundancy_drop_without_override() {
    use khive_mcp::tools::request::RequestParams;

    let server = make_format_server();

    // Create a GTD task: assignee/priority/status are echoed in both top-level
    // and `properties`, and the record carries namespace="local".
    let create_params = RequestParams {
        plan: None,
        ops: r#"gtd.assign(title="always-verbose-pin", priority="p1", assignee="lambda:test")"#
            .to_string(),
        presentation: Some("verbose".to_string()),
        presentation_per_op: None,
        save_to: None,
        format: None,
        format_per_op: None,
        request_id: None,
    };
    let create_raw = server
        .dispatch_request_local(create_params)
        .await
        .expect("task creation must succeed");
    let create_body: serde_json::Value = serde_json::from_str(&create_raw).unwrap();
    let task_id = create_body["results"][0]["result"]["id"]
        .as_str()
        .expect("task id must be present");

    // get() is AlwaysVerbose (ADR-045 §6). Dispatch it under format=auto with the
    // DEFAULT Agent presentation and NO presentation_per_op override. The
    // AlwaysVerbose policy must force Verbose at the format seam, so the
    // redundancy-drop pre-pass is skipped and namespace/properties survive.
    let get_params = RequestParams {
        plan: None,
        ops: format!(r#"get(id="{task_id}")"#),
        presentation: None,        // → default Agent
        presentation_per_op: None, // → no per-op override
        save_to: None,
        format: Some("auto".to_string()),
        format_per_op: None,
        request_id: None,
    };
    let raw = server
        .dispatch_request_local(get_params)
        .await
        .expect("get dispatch must succeed");

    let body: serde_json::Value = serde_json::from_str(&raw).expect("valid JSON envelope");
    let results = body["results"].as_array().expect("results array");
    assert_eq!(results.len(), 1, "single get must produce 1 result");
    assert_eq!(
        results[0]["ok"],
        serde_json::json!(true),
        "get must succeed: {}",
        results[0]
    );

    let rendered = results[0]["result"]
        .as_str()
        .expect("get result must be a rendered string under format=auto");

    // namespace="local" is elided under agent+auto (§7.3) but MUST survive for an
    // AlwaysVerbose verb — this is the regression the fix closes.
    assert!(
        rendered.contains("namespace"),
        "AlwaysVerbose get: namespace must survive redundancy-drop under format=auto + \
         default agent (no override); rendered: {rendered}"
    );
    // Duplicate properties keys (assignee/priority) are deduped under agent+auto
    // but MUST survive for an AlwaysVerbose verb.
    assert!(
        rendered.contains("assignee"),
        "AlwaysVerbose get: properties.assignee must survive redundancy-drop; rendered: {rendered}"
    );
    assert!(
        rendered.contains("priority"),
        "AlwaysVerbose get: properties.priority must survive redundancy-drop; rendered: {rendered}"
    );
}

mod explicit_fields_format_tests {
    use super::{receipt_credentials, KhiveMcpServer};
    use khive_mcp::tools::request::RequestParams;
    use khive_runtime::{KhiveRuntime, Namespace, RuntimeConfig};
    use serde_json::{json, Value};

    const TASK_FIELDS: &str =
        r#"["id","full_id","namespace","priority","status","properties","due","blocked_by"]"#;
    const TASK_KEYS: &[&str] = &[
        "id",
        "full_id",
        "namespace",
        "priority",
        "status",
        "properties",
        "due",
        "blocked_by",
    ];

    fn server() -> KhiveMcpServer {
        std::env::set_var("KHIVE_NO_DAEMON", "1");
        let runtime = KhiveRuntime::new(RuntimeConfig {
            db_path: None,
            actor_id: Some("projection-format-test".to_string()),
            default_namespace: Namespace::parse("local").unwrap(),
            embedding_model: None,
            additional_embedding_models: vec![],
            packs: ["kg", "gtd", "memory", "brain", "session"]
                .into_iter()
                .map(str::to_string)
                .collect(),
            ..RuntimeConfig::default()
        })
        .expect("in-memory runtime without embedding models");
        KhiveMcpServer::new(receipt_credentials::with_receipt_credentials(runtime))
            .expect("projection server")
    }

    async fn request(server: &KhiveMcpServer, ops: String, mode: &str, format: &str) -> Value {
        let raw = server
            .dispatch_request_local(RequestParams {
                plan: None,
                ops,
                presentation: Some(mode.to_string()),
                presentation_per_op: None,
                save_to: None,
                format: Some(format.to_string()),
                format_per_op: None,
                request_id: None,
            })
            .await
            .expect("public local request");
        serde_json::from_str(&raw).expect("JSON outer envelope in every format")
    }

    fn success(body: &Value, index: usize) -> &Value {
        assert_eq!(body["results"][index]["ok"], true, "{body}");
        &body["results"][index]["result"]
    }

    async fn seed_tasks(server: &KhiveMcpServer) {
        for index in 0..2 {
            let body = request(
                server,
                format!(
                    r#"gtd.assign(title="projection-task-{index}", status="next", priority="p1")"#
                ),
                "verbose",
                "json",
            )
            .await;
            success(&body, 0);
        }
    }

    fn assert_projected_rows(actual: &Value, canonical: &Value, keys: &[&str]) {
        let rows = actual.as_array().expect("projected rows");
        let originals = canonical.as_array().expect("canonical rows");
        assert_eq!(rows.len(), originals.len());
        assert_eq!(rows.len(), 2, "two stored rows exercise table rendering");
        for (row, original) in rows.iter().zip(originals) {
            assert_eq!(row.as_object().unwrap().len(), keys.len(), "{row}");
            for key in keys {
                assert_eq!(
                    row.get(*key),
                    Some(original.get(*key).unwrap_or(&Value::Null)),
                    "requested field {key} must survive both presentation stages: {row}"
                );
            }
        }
    }

    fn assert_table_fields(value: &Value, canonical: &Value, keys: &[&str]) {
        let rendered = value
            .as_str()
            .expect("auto/table remains caller-selected text");
        let header = rendered
            .lines()
            .find(|line| line.starts_with('|'))
            .expect("actual table");
        let columns: Vec<_> = header.trim_matches('|').split('|').map(str::trim).collect();
        for key in keys {
            assert!(columns.contains(key), "requested column {key}: {rendered}");
        }
        let namespace_column = columns.iter().position(|key| *key == "namespace").unwrap();
        let uuid_column = columns.iter().position(|key| *key == "full_id").unwrap();
        for row in canonical.as_array().unwrap() {
            let id = row["full_id"].as_str().unwrap();
            let cells = rendered
                .lines()
                .filter(|line| line.starts_with('|'))
                .map(|line| {
                    line.trim_matches('|')
                        .split('|')
                        .map(str::trim)
                        .collect::<Vec<_>>()
                })
                .find(|cells| cells.get(uuid_column) == Some(&id))
                .unwrap_or_else(|| panic!("full UUID {id} missing: {rendered}"));
            assert_eq!(
                cells[namespace_column],
                row["namespace"].as_str().unwrap(),
                "explicit namespace must survive: {rendered}"
            );
        }
    }

    #[tokio::test]
    #[serial_test::serial(config_ledger)]
    async fn explicit_gtd_fields_survive_all_execution_and_presentation_modes() {
        let server = server();
        seed_tasks(&server).await;
        for verb in ["gtd.tasks", "gtd.next"] {
            let baseline = request(&server, format!("{verb}(limit=2)"), "verbose", "json").await;
            let canonical = success(&baseline, 0);
            let row = &canonical[0];
            assert_eq!(row["namespace"], "local");
            assert_eq!(row["properties"]["priority"], "p1");
            assert_eq!(row.get("due"), Some(&Value::Null));
            assert_eq!(row["blocked_by"], json!([]));
            let op = format!("{verb}(limit=2, fields={TASK_FIELDS})");
            let executions = [
                (op.clone(), vec![0]),
                (format!("[{op}, {op}]"), vec![0, 1]),
                (format!("stats() | {op}"), vec![1]),
                (format!("[stats() | {op}, stats() | {op}]"), vec![1, 3]),
            ];
            for mode in ["agent", "human", "verbose"] {
                for format in ["json", "auto", "table"] {
                    for (ops, indices) in &executions {
                        let body = request(&server, ops.clone(), mode, format).await;
                        assert_eq!(body["summary"]["failed"], 0, "{body}");
                        for &index in indices {
                            let page = success(&body, index);
                            if format == "json" {
                                assert_projected_rows(page, canonical, TASK_KEYS);
                            } else {
                                assert_table_fields(page, canonical, TASK_KEYS);
                                assert!(
                                    page.as_str().unwrap().contains("[]"),
                                    "requested empty collection survives"
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    fn without_relative_task_timestamps(page: &Value) -> Value {
        let mut page = page.clone();
        for row in page.as_array_mut().unwrap() {
            let row = row.as_object_mut().unwrap();
            // Agent renders these against each request's clock. They are not
            // projection discriminators and may cross a second between reads.
            row.remove("created_at");
            row.remove("updated_at");
        }
        page
    }

    #[tokio::test]
    #[serial_test::serial(config_ledger)]
    async fn fields_resolve_per_chain_and_null_keeps_default_presentation() {
        let server = server();
        seed_tasks(&server).await;
        let config = request(
            &server,
            format!(r#"create(kind="concept", name="projection arguments", properties={{"selected":{TASK_FIELDS},"no_selection":null}})"#),
            "verbose",
            "json",
        )
        .await;
        let id = success(&config, 0)["id"].as_str().unwrap();
        let explicit =
            format!(r#"get(id="{id}") | gtd.tasks(limit=2, fields=$prev.properties.selected)"#);
        let null =
            format!(r#"get(id="{id}") | gtd.tasks(limit=2, fields=$prev.properties.no_selection)"#);
        let canonical = request(&server, "gtd.tasks(limit=2)".into(), "verbose", "json").await;
        let default = request(&server, "gtd.tasks(limit=2)".into(), "agent", "json").await;
        let default_page = success(&default, 0);
        assert!(default_page[0].get("namespace").is_none());
        assert!(default_page[0]["properties"].get("priority").is_none());
        let literal_null = request(
            &server,
            "gtd.tasks(limit=2, fields=null)".into(),
            "agent",
            "json",
        )
        .await;
        assert_eq!(
            without_relative_task_timestamps(success(&literal_null, 0)),
            without_relative_task_timestamps(default_page)
        );
        let dynamic_null = request(&server, null.clone(), "agent", "json").await;
        assert_eq!(
            without_relative_task_timestamps(success(&dynamic_null, 1)),
            without_relative_task_timestamps(default_page)
        );
        for format in ["json", "auto", "table"] {
            for (ops, index) in [(explicit.clone(), 1), (format!("[{null}, {explicit}]"), 3)] {
                let body = request(&server, ops, "agent", format).await;
                if format == "json" {
                    assert_projected_rows(success(&body, index), success(&canonical, 0), TASK_KEYS);
                    if index == 3 {
                        assert_eq!(
                            without_relative_task_timestamps(success(&body, 1)),
                            without_relative_task_timestamps(default_page),
                            "projection mode is per op, not per batch"
                        );
                    }
                } else {
                    assert_table_fields(success(&body, index), success(&canonical, 0), TASK_KEYS);
                }
            }
        }
    }

    #[tokio::test]
    #[serial_test::serial(config_ledger)]
    async fn explicit_session_and_recall_fields_keep_null_empty_and_full_values() {
        let server = server();
        let contents = [
            format!("amber projection witness {} glacier", "a".repeat(160)),
            format!("violet projection witness {} prairie", "z".repeat(160)),
        ];
        for (index, content) in contents.iter().enumerate() {
            let session = request(&server, format!(r#"session.store(content="session {index}", title="projection session {index}")"#), "verbose", "json").await;
            success(&session, 0);
            let memory = request(
                &server,
                format!(
                    "memory.remember(content={}, salience=0.9)",
                    serde_json::to_string(content).unwrap()
                ),
                "verbose",
                "json",
            )
            .await;
            success(&memory, 0);
        }
        let session_base =
            request(&server, "session.list(limit=2)".into(), "verbose", "json").await;
        let session_rows = &success(&session_base, 0)["sessions"];
        let session_keys = [
            "id",
            "full_id",
            "title",
            "provider_session_id",
            "tags",
            "namespace",
        ];
        let session_op = r#"session.list(limit=2, fields=["id","full_id","title","provider_session_id","tags","namespace"])"#;
        let recall_op = r#"memory.recall(query="projection witness", limit=2, min_score=0.0, fusion_strategy="keyword_only", full_content=true, fields=["full_id","name","namespace","content","tags","properties"])"#;
        let recall_base = request(&server, recall_op.into(), "verbose", "json").await;
        let memory_rows = success(&recall_base, 0);
        let memory_keys = [
            "full_id",
            "name",
            "namespace",
            "content",
            "tags",
            "properties",
        ];
        assert_eq!(
            memory_rows.as_array().unwrap().len(),
            2,
            "distinct stored memories survive ranking"
        );
        assert_eq!(memory_rows[0].get("name"), Some(&Value::Null));
        for mode in ["agent", "human", "verbose"] {
            for format in ["json", "auto", "table"] {
                let sessions = request(&server, session_op.into(), mode, format).await;
                let memories = request(&server, recall_op.into(), mode, format).await;
                if format == "json" {
                    assert_projected_rows(
                        &success(&sessions, 0)["sessions"],
                        session_rows,
                        &session_keys,
                    );
                    // Recall scores are time-sensitive; these selected fields are stable.
                    let actual = success(&memories, 0).as_array().unwrap();
                    for row in actual {
                        let original = memory_rows
                            .as_array()
                            .unwrap()
                            .iter()
                            .find(|candidate| candidate["full_id"] == row["full_id"])
                            .expect("same stored memory");
                        assert_eq!(
                            row, original,
                            "selected canonical values survive presentation"
                        );
                        assert_eq!(row.as_object().unwrap().len(), memory_keys.len());
                    }
                    assert_eq!(actual.len(), 2);
                } else {
                    assert_table_fields(success(&sessions, 0), session_rows, &session_keys);
                    assert_table_fields(success(&memories, 0), memory_rows, &memory_keys);
                    let rendered = success(&memories, 0).as_str().unwrap();
                    for content in &contents {
                        assert!(
                            rendered.contains(content),
                            "explicit content must not be display-truncated: {rendered}"
                        );
                    }
                }
            }
        }
    }

    #[tokio::test]
    #[serial_test::serial(config_ledger)]
    async fn compact_recall_uses_the_actual_per_leaf_json_format() {
        let server = server();
        let ids = [
            "redwood amber mixed format recall",
            "redwood blue mixed format recall",
        ];
        let mut full_ids = Vec::new();
        for content in ids {
            let body = request(
                &server,
                format!("memory.remember(content={content:?}, salience=0.9)"),
                "verbose",
                "json",
            )
            .await;
            full_ids.push(success(&body, 0)["id"].as_str().unwrap().to_owned());
        }

        let args = r#"query="mixed format recall", fusion_strategy="keyword_only", min_score=0.0, limit=2"#;
        let missing = format!("memory.recall({args})");
        let null = format!("memory.recall({args}, fields=null)");
        let explicit = format!(r#"memory.recall({args}, fields=["full_id","content"])"#);
        for (format, overrides) in [
            (
                "json",
                [
                    Some("json"),
                    None,
                    Some("table"),
                    Some("auto"),
                    Some("table"),
                ],
            ),
            (
                "table",
                [Some("json"), Some("json"), None, Some("auto"), None],
            ),
        ] {
            let raw = server
                .dispatch_request_local(RequestParams {
                    plan: None,
                    ops: format!("[{missing}, {null}, {missing}, {null}, {explicit}]"),
                    presentation: Some("agent".into()),
                    presentation_per_op: None,
                    save_to: None,
                    format: Some(format.into()),
                    format_per_op: Some(
                        overrides
                            .into_iter()
                            .map(|format| format.map(str::to_owned))
                            .collect(),
                    ),
                    request_id: None,
                })
                .await
                .expect("mixed format recall request");
            let body: Value = serde_json::from_str(&raw).unwrap();
            let expected = json!(["content", "full_id", "id", "name", "score"]);
            for index in [0, 1] {
                let rows = success(&body, index)
                    .as_array()
                    .expect("Agent JSON recall rows");
                assert_eq!(rows.len(), 2);
                for row in rows {
                    let keys: Vec<_> = row.as_object().unwrap().keys().collect();
                    assert_eq!(json!(keys), expected);
                    assert!(full_ids.iter().any(|id| row["full_id"] == id.as_str()));
                    assert_eq!(row.get("name"), Some(&Value::Null));
                }
            }
            for index in [2, 3] {
                let view = success(&body, index).as_str().expect("text recall view");
                let header = view
                    .lines()
                    .find(|line| line.starts_with('|'))
                    .expect("recall table");
                assert!(
                    header.contains("| rank_score |"),
                    "ordinary preexisting view columns: {view}"
                );
                assert!(
                    !header.contains("| full_id |"),
                    "ordinary view still omits full_id: {view}"
                );
            }
            let view = success(&body, 4).as_str().expect("explicit recall table");
            assert!(view.contains("| full_id |"));
            for id in &full_ids {
                assert!(
                    view.contains(id),
                    "selected full UUID must survive view rendering: {view}"
                );
            }
        }
    }

    #[tokio::test]
    #[serial_test::serial(config_ledger)]
    async fn projected_recall_hook_preserves_wire_chain_and_sink_bytes() {
        use std::sync::{Arc, Mutex};

        use khive_pack_kg::KgPack;
        use khive_pack_memory::MemoryPack;
        use khive_runtime::{DispatchHook, VerbRegistryBuilder};
        use khive_storage::EventView;
        use uuid::Uuid;

        #[derive(Default)]
        struct Observer(Mutex<Vec<(String, Option<Uuid>)>>);

        #[async_trait::async_trait]
        impl DispatchHook for Observer {
            async fn on_dispatch(&self, view: &EventView) {
                if view.event.verb == "memory.recall" {
                    self.0
                        .lock()
                        .unwrap()
                        .push((view.event.namespace.clone(), view.event.target_id));
                }
            }
        }

        const FIRST: &str = "cerulean orchard abacus";
        const SECOND: &str = "granite tundra waterfall";
        let runtime = KhiveRuntime::memory().unwrap();
        let mut note_ids = Vec::new();
        for (namespace, content) in [("local", FIRST), ("recall-other", SECOND)] {
            let scope = runtime
                .authorize(Namespace::parse(namespace).unwrap())
                .unwrap();
            let note = runtime
                .create_note(&scope, "memory", None, content, Some(0.8), None, vec![])
                .await
                .unwrap();
            note_ids.push(note.id);
        }
        let observer = Arc::new(Observer::default());
        let server_for = |hook: Option<Arc<Observer>>| {
            let mut builder = VerbRegistryBuilder::new();
            builder.register(KgPack::new(runtime.clone()));
            builder.register(MemoryPack::new(
                receipt_credentials::with_receipt_credentials(runtime.clone()),
            ));
            if let Some(hook) = hook {
                builder.with_dispatch_hook(hook);
            }
            KhiveMcpServer::from_registry(builder.build().unwrap())
        };
        let plain = server_for(None);
        let observed = server_for(Some(observer.clone()));

        let recall = |query: &str, namespace: &str| {
            format!(
                r#"memory.recall(query={query}, namespace="{namespace}", limit=1, fusion_strategy="keyword_only", min_score=0.0, fields=["content"])"#
            )
        };
        let first = recall(&format!("{FIRST:?}"), "local");
        let second = recall(&format!("{SECOND:?}"), "recall-other");
        let selected = json!([{"content": FIRST}]);
        let linked = format!(r#"{first} | {}"#, recall("$prev[0].content", "local"));

        for (ops, expected) in [
            (first.clone(), vec![selected.clone()]),
            (linked.clone(), vec![selected.clone(), selected.clone()]),
        ] {
            let params = || RequestParams {
                plan: None,
                ops: ops.clone(),
                presentation: Some("agent".into()),
                presentation_per_op: None,
                save_to: None,
                format: Some("json".into()),
                format_per_op: None,
                request_id: None,
            };
            let left = plain.dispatch_request_local(params()).await.unwrap();
            let right = observed.dispatch_request_local(params()).await.unwrap();
            assert_eq!(
                left.as_bytes(),
                right.as_bytes(),
                "observing must preserve inline bytes"
            );
            let envelope: Value = serde_json::from_str(&right).unwrap();
            for (index, expected) in expected.iter().enumerate() {
                assert_eq!(success(&envelope, index), expected);
            }
        }

        let denied = format!(r#"{first} | get(id=$prev[0].id)"#);
        let plain_denial = request(&plain, denied.clone(), "agent", "json").await;
        let observed_denial = request(&observed, denied, "agent", "json").await;
        assert_eq!(
            serde_json::to_vec(&plain_denial).unwrap(),
            serde_json::to_vec(&observed_denial).unwrap()
        );
        assert_eq!(success(&observed_denial, 0), &selected);
        assert_eq!(observed_denial["results"][1]["ok"], false);
        assert!(observed_denial["results"][1]["error"]["message"]
            .as_str()
            .unwrap()
            .contains("id"));

        let directory = tempfile::tempdir().unwrap();
        let mut saved = Vec::new();
        for (server, filename) in [(&plain, "plain.jsonl"), (&observed, "observed.jsonl")] {
            let path = directory.path().join(filename);
            let manifest = server
                .dispatch_request_local(RequestParams {
                    plan: None,
                    ops: linked.clone(),
                    presentation: Some("agent".into()),
                    presentation_per_op: None,
                    save_to: Some(path.to_str().unwrap().into()),
                    format: Some("json".into()),
                    format_per_op: None,
                    request_id: None,
                })
                .await
                .unwrap();
            let manifest: Value = serde_json::from_str(&manifest).unwrap();
            assert_eq!(manifest["rows"], 2);
            saved.push(std::fs::read(path).unwrap());
        }
        assert_eq!(
            saved[0], saved[1],
            "observing must preserve saved JSONL bytes"
        );
        let rows: Vec<Value> = std::str::from_utf8(&saved[1])
            .unwrap()
            .lines()
            .map(|row| serde_json::from_str(row).unwrap())
            .collect();
        assert_eq!(rows.len(), 2);
        for row in rows {
            assert_eq!(row["result"], selected);
        }

        let before = observer.0.lock().unwrap().len();
        let parallel = request(&observed, format!("[{first}, {second}]"), "agent", "json").await;
        assert_eq!(success(&parallel, 0), &selected);
        assert_eq!(success(&parallel, 1), &json!([{"content": SECOND}]));
        let events = observer.0.lock().unwrap();
        let mut new_events = events[before..].to_vec();
        new_events.sort();
        assert_eq!(
            new_events,
            vec![
                ("local".into(), Some(note_ids[0])),
                ("recall-other".into(), Some(note_ids[1])),
            ]
        );
    }

    #[tokio::test]
    #[serial_test::serial(config_ledger)]
    async fn projection_does_not_change_help_or_error_rendering() {
        let server = server();
        for format in ["json", "auto", "table"] {
            let ordinary_help =
                request(&server, "gtd.tasks(help=true)".into(), "agent", format).await;
            let projected_help = request(
                &server,
                format!("gtd.tasks(help=true, fields={TASK_FIELDS})"),
                "agent",
                format,
            )
            .await;
            assert_eq!(success(&ordinary_help, 0), success(&projected_help, 0));
            for fields in [r#"["unknown_projection_field"]"#, "[]", "[1]"] {
                let body = request(
                    &server,
                    format!("gtd.tasks(fields={fields}) | stats()"),
                    "agent",
                    format,
                )
                .await;
                assert_eq!(body["results"][0]["ok"], false, "{body}");
                assert!(
                    body["results"][0]["error"].is_object(),
                    "errors remain structured JSON: {body}"
                );
                assert_eq!(body["results"][1]["aborted"], true, "{body}");
                assert!(body["results"][0].get("result").is_none());
            }
        }
    }
}
