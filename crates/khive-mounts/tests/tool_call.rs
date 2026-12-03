//! `tool.call` dispatching a registered `mcp:` row through a running mount
//! (ADR-180 Amendment 9 items 4, 6 and 10, acceptance items 6, 10, 11 and 12).

use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use khive_mounts::MountedPack;
use khive_pack_kg::KgPack;
use khive_pack_tool::ToolPack;
use khive_runtime::mount_config::{MountConfig, MountEffect, MountToolConfig};
use khive_runtime::{
    KhiveRuntime, RequestIdentity, RuntimeConfig, RuntimeError, VerbRegistry, VerbRegistryBuilder,
};
use serde_json::{json, Value};

const CALLER: &str = "agent:caller";
const SENTINEL_VAR: &str = "KHIVE_MOUNTS_TOOL_CALL_SENTINEL";
const SENTINEL: &str = "mount-sentinel-value-7e41";

fn fixture() -> String {
    let current = std::env::current_exe().unwrap();
    fs::read_dir(current.parent().unwrap())
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("fixture-")
                && (path.extension().is_none() || path.extension().is_some_and(|ext| ext == "exe"))
        })
        .max_by_key(|path| path.metadata().unwrap().modified().unwrap())
        .unwrap()
        .to_string_lossy()
        .into_owned()
}

fn read_state(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

fn write_state(path: &Path, state: &Value) {
    let tmp = path.with_extension("new");
    fs::write(&tmp, state.to_string()).unwrap();
    fs::rename(tmp, path).unwrap();
}

fn write_catalog(path: &Path, names: &[&str]) {
    let tools: Vec<_> = names
        .iter()
        .map(|name| json!({"name": name, "description": "fixture tool", "inputSchema": {"type": "object"}}))
        .collect();
    write_state(path, &json!({"tools": tools}));
}

fn calls(path: &Path) -> usize {
    fs::read_to_string(format!("{}.calls", path.display()))
        .unwrap_or_default()
        .lines()
        .count()
}

async fn wait_for_calls(path: &Path, expected: usize) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while calls(path) < expected {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the server did not reach {expected} calls"));
}

fn error_details(error: &RuntimeError) -> Value {
    let RuntimeError::Khive(error) = error.refusal_source() else {
        panic!("a mounted call's error is a khive error: {error:?}");
    };
    serde_json::to_value(error).unwrap()["details"].clone()
}

fn refusal(error: &RuntimeError) -> (&'static str, Value) {
    let RuntimeError::RefusedWithReceipt(refusal) = error.refusal_source() else {
        panic!("a refusal after the decision carries its receipt: {error:?}");
    };
    (refusal.code, refusal.detail.clone())
}

/// Everything an error shows a caller: its message and its details.
fn rendered(error: &RuntimeError) -> String {
    format!("{error}\n{error:?}")
}

struct Fixture {
    rt: KhiveRuntime,
    registry: VerbRegistry,
    path: PathBuf,
    _dir: tempfile::TempDir,
}

impl Fixture {
    async fn new(timeout_ms: u64) -> Self {
        Self::with_credential(timeout_ms, None).await
    }

    /// A mount `demo` listing the mutating tools `A` and `B` and the read
    /// `R`, beside the kg and tool packs, started with the named credential
    /// variable.
    async fn with_credential(timeout_ms: u64, credential: Option<&str>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state");
        write_catalog(&path, &["A", "B", "R"]);
        let mount = MountConfig {
            name: "demo".into(),
            transport: "stdio".into(),
            command: fixture(),
            args: vec![path.to_string_lossy().into_owned()],
            env: vec![],
            credential: credential.map(str::to_string),
            tools: [
                ("A", MountEffect::Mutating),
                ("B", MountEffect::Mutating),
                ("R", MountEffect::Read),
            ]
            .iter()
            .map(|(name, effect)| MountToolConfig {
                name: (*name).into(),
                effect: *effect,
            })
            .collect(),
            timeout_ms,
        };
        let rt = KhiveRuntime::new(RuntimeConfig {
            db_path: None,
            packs: vec!["kg".into()],
            brain_profile: None,
            actor_id: None,
            mounts: vec![mount.clone()],
            ..RuntimeConfig::no_embeddings()
        })
        .expect("memory runtime");
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some("agent:approver".into()));
        builder.with_runtime_event_store(&rt).unwrap();
        builder.register(KgPack::new(rt.clone()));
        builder.register(ToolPack::new(rt.clone()));
        let mounted = MountedPack::start(mount, rt.clone())
            .await
            .expect("the mount starts");
        builder.register_mounted(Box::new(mounted)).unwrap();
        let registry = builder.build().unwrap();
        registry.apply_schema_plans(rt.backend());
        rt.install_edge_rules(registry.all_edge_rules());
        Self {
            rt,
            registry,
            path,
            _dir: dir,
        }
    }

    async fn call(&self, verb: &str, args: Value) -> Value {
        self.registry
            .dispatch(verb, args)
            .await
            .unwrap_or_else(|error| panic!("{verb}: {error}"))
    }

    async fn tool_call(&self, tool: &str, args: Value) -> Result<Value, RuntimeError> {
        let caller = RequestIdentity {
            namespace: "local".into(),
            actor_id: Some(CALLER.into()),
            ..Default::default()
        };
        self.registry
            .dispatch_with_identity(
                "tool.call",
                json!({"tool": tool, "args": args}),
                Some(caller),
            )
            .await
    }

    async fn register(&self, name: &str, source: &str, side_effect: &str) {
        self.call(
            "tool.register",
            json!({"name": name, "source": source, "side_effect": side_effect}),
        )
        .await;
    }

    async fn grant(&self, tool: &str, uses: u32) -> String {
        let id = self
            .call("tool.request", json!({"tool": tool, "actor": CALLER}))
            .await["request_id"]
            .as_str()
            .expect("request id")
            .to_string();
        self.call("tool.grant", json!({"id": id, "uses": uses}))
            .await;
        id
    }

    async fn uses_left(&self, id: &str) -> Value {
        self.call("tool.requests", json!({})).await["requests"]
            .as_array()
            .expect("grant rows")
            .iter()
            .find(|row| row["id"] == id)
            .expect("grant row")["uses_left"]
            .clone()
    }

    /// Each `tool_called` record as (tool, outcome, class, reason, target verb).
    async fn records(&self) -> Vec<[Value; 5]> {
        self.call(
            "list",
            json!({"kind": "event", "event_kinds": ["tool_called"], "limit": 100}),
        )
        .await["items"]
            .as_array()
            .expect("event items")
            .iter()
            .map(|row| {
                let payload = &row["payload"];
                [
                    payload["tool"].clone(),
                    payload["outcome"].clone(),
                    payload["error_class"].clone(),
                    payload["error_reason"].clone(),
                    payload["target_verb"].clone(),
                ]
            })
            .collect()
    }

    /// Every event a caller lists in the calling namespace, and every event
    /// the runtime's store holds there, the gate's audit rows among them.
    async fn events(&self) -> String {
        let listed = self
            .call("list", json!({"kind": "event", "limit": 200}))
            .await;
        let listed_count = listed["items"].as_array().expect("event items").len();
        assert!(listed_count < 200, "the list holds every event");
        for kind in ["tool_called", "tool_check_decided"] {
            assert!(listed.to_string().contains(kind), "the list holds {kind}");
        }
        let token = self
            .rt
            .authorize(khive_runtime::Namespace::local())
            .unwrap();
        let items = self
            .rt
            .events(&token)
            .unwrap()
            .query_events(
                khive_storage::EventFilter::default(),
                khive_storage::PageRequest {
                    limit: 200,
                    offset: 0,
                },
            )
            .await
            .unwrap()
            .items;
        assert!(items.len() < 200, "the read holds every event");
        let stored = format!("{items:?}");
        assert!(
            stored.contains("demo.A"),
            "the store holds the mounted verb's rows"
        );
        format!("{listed}\n{stored}")
    }

    /// Makes every later start of the server exit, calls `tool` until the
    /// mount reports itself down, and returns each error as the caller saw it.
    /// No call on the way is `unknown`: none of them reaches the send.
    async fn take_down(&self, tool: &str) -> (Value, Vec<String>) {
        let mut state = read_state(&self.path);
        state["exit"] = json!(true);
        write_state(&self.path, &state);
        let mut seen = Vec::new();
        let mut details = Value::Null;
        for _ in 0..20 {
            let error = self.tool_call(tool, json!({})).await.unwrap_err();
            seen.push(rendered(&error));
            details = error_details(&error);
            assert!(details.get("outcome").is_none(), "{details}");
            assert_eq!(details["sent"], "false", "{details}");
            if details["reason"] == "mount_down" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(details["reason"], "mount_down", "{details}");
        (details, seen)
    }
}

#[tokio::test]
async fn a_mounted_row_runs_through_its_mount_and_records_the_call() {
    let f = Fixture::new(3_000).await;
    // A bare name, and a name qualified by the server.
    f.register("A", "mcp:demo", "write").await;
    f.register("demo.B", "mcp:demo", "write").await;
    f.grant("A", 1).await;
    f.grant("demo.B", 1).await;
    let before = calls(&f.path);

    for name in ["A", "demo.B"] {
        let result = f
            .tool_call(name, json!({"note": name}))
            .await
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_eq!(result["content"][0]["text"], "ok", "{name}: {result}");
        assert_eq!(result["structuredContent"]["note"], name, "{result}");
    }
    assert_eq!(calls(&f.path), before + 2);

    let records = f.records().await;
    for (tool, verb) in [("A", "demo.A"), ("demo.B", "demo.B")] {
        assert!(
            records.iter().any(|record| record[0] == tool
                && record[1] == "ok"
                && record[2].is_null()
                && record[4] == verb),
            "{tool}: {records:?}"
        );
    }
}

#[tokio::test]
async fn a_tool_the_catalog_does_not_list_is_refused_without_a_call() {
    let f = Fixture::new(3_000).await;
    f.register("Z", "mcp:demo", "write").await;
    let grant = f.grant("Z", 1).await;
    let before = calls(&f.path);

    let error = f.tool_call("Z", json!({})).await.unwrap_err();
    let (code, detail) = refusal(&error);
    assert_eq!(code, "tool_not_in_catalog", "{error}");
    assert_eq!(detail["mount"], "demo", "{detail}");
    assert_eq!(detail["verb"], "demo.Z", "{detail}");
    assert_eq!(calls(&f.path), before, "nothing reached the server");
    assert_eq!(f.uses_left(&grant).await, 1, "no use is spent at step 3");

    // Control: a server with no mount is refused by name, and still nothing
    // falls back to the mount that is configured.
    f.register("Q", "mcp:other", "write").await;
    f.grant("Q", 1).await;
    let error = f.tool_call("Q", json!({})).await.unwrap_err();
    assert_eq!(refusal(&error).0, "mount_not_configured", "{error}");
    assert_eq!(calls(&f.path), before);

    let records = f.records().await;
    assert!(
        records.iter().any(|record| record[0] == "Z"
            && record[1] == "refused"
            && record[2] == "tool_not_in_catalog"),
        "{records:?}"
    );
}

#[tokio::test]
async fn an_end_the_server_may_have_applied_is_unknown() {
    // Each arm on its own mount, since each of these ends restarts it.
    for (mode, class, reason, limit_bytes) in [
        ("timeout", "tool_timeout", "deadline_exceeded", None),
        ("exit", "tool_error", "transport_closed", None),
        ("malformed", "tool_malformed", "invalid_response", None),
        (
            "huge",
            "tool_malformed",
            "response_too_large",
            Some("4194304"),
        ),
    ] {
        let f = Fixture::new(1_500).await;
        f.register("A", "mcp:demo", "write").await;
        let grant = f.grant("A", 1).await;

        let error = f.tool_call("A", json!({"mode": mode})).await.unwrap_err();
        let details = error_details(&error);
        assert_eq!(details["outcome"], "unknown", "{mode}: {details}");
        assert_eq!(details["class"], class, "{mode}: {details}");
        assert_eq!(details["reason"], reason, "{mode}: {details}");
        assert_eq!(details["mount"], "demo", "{mode}: {details}");
        assert_eq!(details["sent"], "true", "{mode}: {details}");
        assert_eq!(details["grant_id"], grant.as_str(), "{mode}: {details}");
        assert_eq!(details["uses_left"], "0", "{mode}: {details}");
        match limit_bytes {
            Some(limit) => assert_eq!(details["limit_bytes"], limit, "{mode}: {details}"),
            None => assert!(details.get("limit_bytes").is_none(), "{mode}: {details}"),
        }
        assert_eq!(f.uses_left(&grant).await, 0, "{mode}: the use stays spent");

        let records = f.records().await;
        assert!(
            records.iter().any(|record| record[0] == "A"
                && record[1] == "unknown"
                && record[2] == class
                && record[3] == reason
                && record[4] == "demo.A"),
            "{mode}: {records:?}"
        );
    }
}

#[tokio::test]
async fn the_same_end_on_a_read_tool_is_failed() {
    for (mode, class, reason) in [
        ("timeout", "tool_timeout", "deadline_exceeded"),
        ("malformed", "tool_malformed", "invalid_response"),
    ] {
        let f = Fixture::new(1_500).await;
        // A read row on a read tool is allowed by default.
        f.register("R", "mcp:demo", "read").await;

        let error = f.tool_call("R", json!({"mode": mode})).await.unwrap_err();
        let details = error_details(&error);
        assert_eq!(details["class"], class, "{mode}: {details}");
        assert_eq!(details["sent"], "true", "{mode}: {details}");
        assert!(details.get("outcome").is_none(), "{mode}: {details}");

        let records = f.records().await;
        assert!(
            records.iter().any(|record| record[0] == "R"
                && record[1] == "failed"
                && record[2] == class
                && record[3] == reason),
            "{mode}: {records:?}"
        );
    }
}

#[tokio::test]
async fn an_end_before_the_send_or_a_definite_error_is_failed() {
    let f = Fixture::new(3_000).await;
    f.register("A", "mcp:demo", "write").await;
    f.grant("A", 2).await;
    let before = calls(&f.path);

    // Refused before anything is written to the server.
    let oversized = "x".repeat(4 * 1024 * 1024);
    let error = f
        .tool_call("A", json!({"padding": oversized}))
        .await
        .unwrap_err();
    let details = error_details(&error);
    assert_eq!(details["reason"], "request_too_large", "{details}");
    assert_eq!(details["limit_bytes"], "4194304", "{details}");
    assert_eq!(details["sent"], "false", "{details}");
    assert!(details.get("outcome").is_none(), "{details}");
    assert_eq!(calls(&f.path), before);

    // Sent, and the server answered with an error. `failed` says only that
    // the answer was an error, not what the server did before it: this
    // fixture records the call before answering.
    let error = f
        .tool_call("A", json!({"mode": "error"}))
        .await
        .unwrap_err();
    let details = error_details(&error);
    assert_eq!(details["reason"], "foreign_error", "{details}");
    assert_eq!(details["sent"], "true", "{details}");
    assert!(details.get("outcome").is_none(), "{details}");
    assert_eq!(calls(&f.path), before + 1, "the server received the call");

    let records = f.records().await;
    for reason in ["request_too_large", "foreign_error"] {
        assert!(
            records.iter().any(|record| record[1] == "failed"
                && record[2] == "tool_error"
                && record[3] == reason),
            "{reason}: {records:?}"
        );
    }
}

#[tokio::test]
async fn a_pin_refusal_is_refused_and_returned_with_its_receipt() {
    let f = Fixture::new(3_000).await;
    f.register("A", "mcp:demo", "write").await;
    let grant = f.grant("A", 2).await;

    // Control: the pinned tool runs while its catalog entry is unchanged.
    f.tool_call("A", json!({}))
        .await
        .expect("the pinned tool runs");
    let before = calls(&f.path);
    assert_eq!(before, 1);

    // The server now lists the tool with another description, so its digest
    // no longer matches the pin.
    let mut state = read_state(&f.path);
    state["tools"][0]["description"] = json!("changed fixture tool");
    write_state(&f.path, &state);

    let error = f.tool_call("A", json!({})).await.unwrap_err();
    let RuntimeError::RefusedWithReceipt(refused) = error.refusal_source() else {
        panic!("a pin refusal carries its receipt: {error:?}");
    };
    assert_eq!(refused.code, "tool_error", "{error}");
    assert_eq!(refused.reason, "catalog_drift", "{error}");
    assert!(
        refused
            .message
            .contains(&format!("receipt_id={}", refused.receipt_id)),
        "{error}"
    );
    assert_eq!(refused.detail["reason"], "catalog_drift", "{error}");
    assert_eq!(refused.detail["mount"], "demo", "{error}");
    assert_eq!(refused.detail["sent"], false, "{error}");
    assert_eq!(refused.detail["verb"], "demo.A", "{error}");
    assert_eq!(refused.detail["grant_id"], grant.as_str(), "{error}");
    assert_eq!(refused.detail["uses_left"], 0, "{error}");
    assert_eq!(calls(&f.path), before, "nothing reached the server");
    assert_eq!(
        f.uses_left(&grant).await,
        0,
        "the use spent at step 5 stays spent"
    );

    // The receipt names the event that records the refusal.
    let listed = f
        .call(
            "list",
            json!({"kind": "event", "event_kinds": ["tool_called"], "limit": 100}),
        )
        .await;
    let event = listed["items"]
        .as_array()
        .expect("event items")
        .iter()
        .find(|row| row["id"] == refused.receipt_id.as_str())
        .unwrap_or_else(|| panic!("the receipt names a tool_called event: {listed}"));
    let payload = &event["payload"];
    assert_eq!(payload["outcome"], "refused", "{payload}");
    assert_eq!(payload["error_class"], "tool_error", "{payload}");
    assert_eq!(payload["error_reason"], "catalog_drift", "{payload}");
    assert_eq!(payload["target_verb"], "demo.A", "{payload}");
}

#[tokio::test]
async fn a_server_that_dies_during_the_catalog_refresh_is_failed_with_its_own_reason() {
    let f = Fixture::new(3_000).await;
    f.register("A", "mcp:demo", "write").await;
    f.grant("A", 3).await;

    // Control: the call runs while the server answers its catalog refresh.
    f.tool_call("A", json!({}))
        .await
        .expect("the pinned tool runs");
    let before = calls(&f.path);
    assert_eq!(before, 1);

    // The server exits while it answers the next refresh, before the call is
    // written to it.
    let mut state = read_state(&f.path);
    state["exit_once_during_catalog"] = json!(true);
    write_state(&f.path, &state);

    let error = f.tool_call("A", json!({})).await.unwrap_err();
    assert!(
        !matches!(error.refusal_source(), RuntimeError::RefusedWithReceipt(_)),
        "a server that stopped answering is not a pin refusal: {error:?}"
    );
    let details = error_details(&error);
    assert_eq!(details["class"], "tool_error", "{details}");
    assert_eq!(details["reason"], "transport_closed", "{details}");
    assert_eq!(details["sent"], "false", "{details}");
    assert!(details.get("outcome").is_none(), "{details}");
    assert_eq!(calls(&f.path), before, "nothing reached the server");

    let records = f.records().await;
    assert!(
        records.iter().any(|record| record[0] == "A"
            && record[1] == "failed"
            && record[2] == "tool_error"
            && record[3] == "transport_closed"),
        "{records:?}"
    );
    assert!(
        records.iter().all(|record| record[3] != "catalog_drift"),
        "{records:?}"
    );
}

#[tokio::test]
async fn a_stored_catalog_the_host_cannot_read_is_failed_with_its_own_reason() {
    let f = Fixture::new(3_000).await;
    f.register("A", "mcp:demo", "write").await;
    f.grant("A", 3).await;

    // Control: the call runs while the host reads the mount's stored catalog.
    f.tool_call("A", json!({}))
        .await
        .expect("the pinned tool runs");
    let before = calls(&f.path);
    assert_eq!(before, 1);

    // The host's own table for the mount's catalog is gone.
    f.rt.sql()
        .writer()
        .await
        .unwrap()
        .execute_script("DROP TABLE tool_source_mounts".into())
        .await
        .unwrap();

    let error = f.tool_call("A", json!({})).await.unwrap_err();
    assert!(
        !matches!(error.refusal_source(), RuntimeError::RefusedWithReceipt(_)),
        "a store the host cannot read is not a pin refusal: {error:?}"
    );
    let details = error_details(&error);
    assert_eq!(details["class"], "tool_error", "{details}");
    assert_eq!(details["reason"], "catalog_unavailable", "{details}");
    assert_eq!(details["sent"], "false", "{details}");
    assert!(details.get("outcome").is_none(), "{details}");
    assert_eq!(calls(&f.path), before, "nothing reached the server");

    let records = f.records().await;
    assert!(
        records.iter().any(|record| record[0] == "A"
            && record[1] == "failed"
            && record[2] == "tool_error"
            && record[3] == "catalog_unavailable"),
        "{records:?}"
    );
    assert!(
        records.iter().all(|record| record[3] != "catalog_drift"),
        "{records:?}"
    );
}

#[tokio::test]
async fn a_call_that_expires_in_the_queue_is_failed() {
    let f = Fixture::new(3_000).await;
    f.register("A", "mcp:demo", "write").await;
    f.grant("A", 2).await;

    // The first call holds the server. The second waits in the mount's queue,
    // and its deadline passes in the catalog refresh before its send.
    let first = f.tool_call("A", json!({"mode": "block"}));
    tokio::pin!(first);
    tokio::select! {
        result = &mut first => panic!("the first call ended before reaching the server: {result:?}"),
        _ = wait_for_calls(&f.path, 1) => {}
    }
    let mut state = read_state(&f.path);
    state["block_catalog"] = json!(true);
    write_state(&f.path, &state);
    let second = f.tool_call("A", json!({}));
    tokio::pin!(second);
    tokio::select! {
        result = &mut second => panic!("the queued call ended before the first was released: {result:?}"),
        _ = tokio::time::sleep(Duration::from_millis(25)) => {}
    }
    fs::write(f.path.with_extension("release_call"), "").unwrap();
    first
        .await
        .expect("the first call finishes inside its deadline");
    let error = tokio::time::timeout(Duration::from_secs(5), second)
        .await
        .expect("the queued call returns by its deadline")
        .unwrap_err();

    let details = error_details(&error);
    assert_eq!(details["class"], "tool_timeout", "{details}");
    assert_eq!(details["sent"], "false", "{details}");
    assert!(details.get("outcome").is_none(), "{details}");
    assert_eq!(calls(&f.path), 1, "the queued call was never sent");

    let records = f.records().await;
    assert!(
        records.iter().any(|record| record[1] == "failed"
            && record[2] == "tool_timeout"
            && record[3] == "deadline_exceeded"),
        "{records:?}"
    );
}

#[tokio::test]
async fn a_call_on_a_mount_that_is_down_is_failed() {
    let f = Fixture::new(3_000).await;
    f.register("A", "mcp:demo", "write").await;
    f.grant("A", 25).await;
    let before = calls(&f.path);

    f.take_down("A").await;
    assert_eq!(calls(&f.path), before, "nothing reached the server");

    let records = f.records().await;
    assert!(
        records.iter().any(|record| record[1] == "failed"
            && record[2] == "tool_error"
            && record[3] == "mount_down"),
        "{records:?}"
    );
}

#[tokio::test]
async fn tool_call_never_emits_the_mount_credential_value() {
    std::env::set_var(SENTINEL_VAR, SENTINEL);
    let f = Fixture::with_credential(1_500, Some(SENTINEL_VAR)).await;
    f.register("A", "mcp:demo", "write").await;
    f.register("B", "mcp:demo", "write").await;
    f.grant("A", 30).await;
    let mut seen = Vec::new();

    // A successful call.
    let result = f.tool_call("A", json!({})).await.expect("the call runs");
    seen.push(result.to_string());

    // A server error whose body carries the value.
    let error = f
        .tool_call("A", json!({"mode": "leak", "var": SENTINEL_VAR}))
        .await
        .unwrap_err();
    assert_eq!(
        fs::read_to_string(format!("{}.leaked", f.path.display())).unwrap(),
        SENTINEL,
        "the server held the value and put it in its error"
    );
    seen.push(rendered(&error));

    // A call refused at its decision: no grant covers `B`.
    let error = f.tool_call("B", json!({})).await.unwrap_err();
    seen.push(rendered(&error));

    // The answer before a call.
    let answer = f
        .call("tool.check", json!({"tool": "A", "actor": CALLER}))
        .await;
    seen.push(answer.to_string());

    // A timeout after the send.
    let error = f
        .tool_call("A", json!({"mode": "timeout"}))
        .await
        .unwrap_err();
    assert_eq!(error_details(&error)["outcome"], "unknown");
    seen.push(rendered(&error));

    // The mount down.
    let (_, errors) = f.take_down("A").await;
    seen.extend(errors);

    seen.push(f.events().await);

    for text in &seen {
        assert!(!text.contains(SENTINEL), "{text}");
    }
}
