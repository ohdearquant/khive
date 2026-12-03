//! Grants bound to one call's arguments (ADR-180 Amendment 14 items 1 to 3,
//! 5 and 6, and the default use of item 4).

use khive_pack_kg::KgPack;
use khive_pack_tool::policy::{args_digest, call_args_digest, canonical_call_args};
use khive_pack_tool::ToolPack;
use khive_runtime::{
    KhiveRuntime, RequestIdentity, RuntimeConfig, RuntimeError, VerbRegistry, VerbRegistryBuilder,
};
use serde_json::{json, Value};

const CALLER: &str = "agent:caller";

fn caller() -> RequestIdentity {
    RequestIdentity {
        namespace: "local".into(),
        actor_id: Some(CALLER.into()),
        ..Default::default()
    }
}

fn digest(args: &Value) -> String {
    args_digest(args).expect("args digest")
}

struct Fixture {
    registry: VerbRegistry,
}

impl Fixture {
    fn new() -> Self {
        let rt = KhiveRuntime::new(RuntimeConfig {
            db_path: None,
            packs: vec!["kg".into()],
            brain_profile: None,
            actor_id: None,
            ..RuntimeConfig::no_embeddings()
        })
        .expect("memory runtime");
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some("agent:approver".into()));
        builder.register(KgPack::new(rt.clone()));
        builder.register(ToolPack::new(rt.clone()));
        let registry = builder.build().unwrap();
        registry.apply_schema_plans(rt.backend());
        rt.install_edge_rules(registry.all_edge_rules());
        Self { registry }
    }

    /// A call by the approver, which must succeed.
    async fn call(&self, verb: &str, args: Value) -> Value {
        self.try_call(verb, args)
            .await
            .unwrap_or_else(|error| panic!("{verb}: {error}"))
    }

    async fn try_call(&self, verb: &str, args: Value) -> Result<Value, RuntimeError> {
        self.registry.dispatch(verb, args).await
    }

    async fn as_caller(&self, verb: &str, args: Value) -> Result<Value, RuntimeError> {
        self.registry
            .dispatch_with_identity(verb, args, Some(caller()))
            .await
    }

    /// `tool.call` by the caller; `None` omits `args`.
    async fn tool_call(&self, tool: &str, args: Option<Value>) -> Result<Value, RuntimeError> {
        let mut params = json!({ "tool": tool });
        if let Some(args) = args {
            params["args"] = args;
        }
        self.as_caller("tool.call", params).await
    }

    /// `tool.check` by the caller; `None` describes no call.
    async fn check(&self, tool: &str, args: Option<Value>) -> Value {
        let mut params = json!({ "tool": tool });
        if let Some(args) = args {
            params["args"] = args;
        }
        self.as_caller("tool.check", params)
            .await
            .unwrap_or_else(|error| panic!("tool.check {tool}: {error}"))
    }

    async fn register(&self, name: &str, source: &str, side_effect: &str) {
        self.call(
            "tool.register",
            json!({"name": name, "source": source, "side_effect": side_effect}),
        )
        .await;
    }

    /// A request for the caller, holding `args` when given.
    async fn request(&self, tool: &str, args: Option<Value>) -> Result<Value, RuntimeError> {
        let mut params = json!({ "tool": tool, "actor": CALLER });
        if let Some(args) = args {
            params["args"] = args;
        }
        self.try_call("tool.request", params).await
    }

    /// Grant request `id`, with `uses` when given, and return the grant row.
    async fn grant(&self, id: &str, uses: Option<u32>) -> Value {
        let mut params = json!({ "id": id });
        if let Some(uses) = uses {
            params["uses"] = json!(uses);
        }
        self.call("tool.grant", params).await["grant"].clone()
    }

    /// A granted request holding `args`, and its id.
    async fn bound_grant(&self, tool: &str, args: Value, uses: Option<u32>) -> String {
        let requested = self.request(tool, Some(args)).await.expect("request");
        let id = requested["request_id"].as_str().expect("request id");
        self.grant(id, uses).await;
        id.to_string()
    }

    /// A granted request holding no call, and its id.
    async fn unbound_grant(&self, tool: &str, uses: Option<u32>) -> String {
        let requested = self.request(tool, None).await.expect("request");
        let id = requested["request_id"].as_str().expect("request id");
        self.grant(id, uses).await;
        id.to_string()
    }

    async fn requests(&self) -> Vec<Value> {
        self.call("tool.requests", json!({})).await["requests"]
            .as_array()
            .expect("request rows")
            .clone()
    }

    async fn row(&self, id: &str) -> Value {
        self.requests()
            .await
            .into_iter()
            .find(|row| row["id"] == id)
            .unwrap_or_else(|| panic!("no request row {id}"))
    }

    async fn events(&self, kind: &str) -> Vec<Value> {
        self.call(
            "list",
            json!({"kind": "event", "event_kinds": [kind], "limit": 100}),
        )
        .await["items"]
            .as_array()
            .expect("event items")
            .clone()
    }

    /// `tool_called` events for `tool`, oldest first.
    async fn calls(&self, tool: &str) -> Vec<Value> {
        let mut calls: Vec<Value> = self
            .events("tool_called")
            .await
            .into_iter()
            .filter(|event| event["payload"]["tool"] == tool)
            .collect();
        calls.reverse();
        calls
    }
}

/// The decision a refusal at step 2 carries: decision, source and id.
fn decision_of(error: &RuntimeError) -> (String, String, String) {
    let RuntimeError::Khive(error) = error.refusal_source() else {
        panic!("a decision refusal is a domain error: {error:?}");
    };
    let details = error.details().expect("decision details");
    let field = |key: &str| details.get(key).unwrap_or_default().to_string();
    (field("decision"), field("source"), field("id"))
}

fn answered(checked: &Value) -> (String, String, Value) {
    (
        checked["decision"].as_str().unwrap_or_default().to_string(),
        checked["source"].as_str().unwrap_or_default().to_string(),
        checked["grant_id"].clone(),
    )
}

fn ask_from_default() -> (String, String, Value) {
    ("ask".into(), "default".into(), Value::Null)
}

fn allow_from(grant: &str) -> (String, String, Value) {
    ("allow".into(), "grant".into(), json!(grant))
}

#[test]
fn a_call_digest_is_taken_over_the_canonical_value() {
    let parsed = |text: &str| serde_json::from_str::<Value>(text).expect("json");
    let first = r#"{"b":[1,{"y":2,"x":1}],"a":"v"}"#;
    let second = r#"{"a":"v","b":[1,{"x":1,"y":2}]}"#;
    let one = digest(&parsed(first));
    assert_eq!(one, digest(&parsed(second)), "key order does not move it");

    // The format: BLAKE3 over the domain, one zero byte and the canonical
    // bytes, written as lowercase hex.
    let canonical = br#"{"a":"v","b":[1,{"x":1,"y":2}]}"#;
    assert_eq!(
        canonical_call_args(&parsed(first)).unwrap(),
        canonical.to_vec()
    );
    let mut framed = b"khive.tool-call-args.v1\0".to_vec();
    framed.extend_from_slice(canonical);
    assert_eq!(one, blake3::hash(&framed).to_hex().to_string());
    assert_eq!(one.len(), 64);
    assert!(one
        .bytes()
        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)));

    // A value, a key and an array order each give another digest.
    for other in [
        r#"{"a":"w","b":[1,{"x":1,"y":2}]}"#,
        r#"{"c":"v","b":[1,{"x":1,"y":2}]}"#,
        r#"{"a":"v","b":[{"x":1,"y":2},1]}"#,
        r#"{"a":"v","b":[1,{"x":1,"y":3}]}"#,
    ] {
        assert_ne!(one, digest(&parsed(other)), "{other}");
    }

    // No args is the call `{}`.
    assert_eq!(digest(&json!({})), call_args_digest(b"{}"));

    // Control: the bytes of the text as a request carried it give two
    // digests for one call.
    assert_ne!(
        call_args_digest(first.as_bytes()),
        call_args_digest(second.as_bytes())
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_grant_on_a_held_call_allows_that_call_and_no_other() {
    let f = Fixture::new();
    f.register("list", "khive:kg", "write").await;
    let a = json!({"kind": "entity", "limit": 1});
    let b = json!({"kind": "entity", "limit": 2});
    let grant = f.bound_grant("list", a.clone(), Some(3)).await;

    // The B arm first, so a broken binding fails here.
    assert_eq!(
        answered(&f.check("list", Some(b.clone())).await),
        ask_from_default()
    );
    let error = f.tool_call("list", Some(b)).await.unwrap_err();
    assert_eq!(
        decision_of(&error),
        ("ask".into(), "default".into(), String::new())
    );
    assert!(f.calls("list").await.is_empty(), "B is not dispatched");

    assert_eq!(answered(&f.check("list", None).await), ask_from_default());
    assert_eq!(
        answered(&f.check("list", Some(a.clone())).await),
        allow_from(&grant)
    );

    f.tool_call("list", Some(a.clone()))
        .await
        .expect("A dispatches");
    let calls = f.calls("list").await;
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0]["payload"]["outcome"], "ok");
    assert_eq!(calls[0]["payload"]["decision_source"], "grant");
    assert_eq!(calls[0]["payload"]["decision_id"], grant.as_str());
    let decided: Vec<Value> = f
        .events("tool_check_decided")
        .await
        .into_iter()
        .filter(|event| {
            event["payload"]["caller_verb"] == "tool.call"
                && event["payload"]["decision"] == "allow"
        })
        .collect();
    assert_eq!(decided.len(), 1, "{decided:?}");
    assert_eq!(decided[0]["payload"]["id"], grant.as_str());
    assert_eq!(decided[0]["payload"]["args_digest"], digest(&a));

    // A grant on a request holding `{}`: an omitted args and `{}` are that
    // call, and a check that describes no call is not.
    f.register("stats", "khive:kg", "write").await;
    let empty = f.bound_grant("stats", json!({}), Some(3)).await;
    assert_eq!(answered(&f.check("stats", None).await), ask_from_default());
    assert_eq!(
        answered(&f.check("stats", Some(json!({}))).await),
        allow_from(&empty)
    );
    f.tool_call("stats", None)
        .await
        .expect("omitted args dispatch");
    f.tool_call("stats", Some(json!({})))
        .await
        .expect("{} dispatches");
    let calls = f.calls("stats").await;
    assert_eq!(calls.len(), 2, "{calls:?}");
    for call in calls {
        assert_eq!(call["payload"]["decision_id"], empty.as_str(), "{call}");
        assert_eq!(call["payload"]["args_digest"], digest(&json!({})), "{call}");
    }
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_grant_without_a_held_call_answers_every_call_as_before() {
    let f = Fixture::new();
    f.register("list", "khive:kg", "write").await;
    let a = json!({"kind": "entity", "limit": 1});
    let b = json!({"kind": "entity", "limit": 2});
    let grant = f.unbound_grant("list", None).await;

    // The B arm first, so a binding written onto this row fails here.
    for args in [Some(b.clone()), Some(a.clone()), None] {
        assert_eq!(
            answered(&f.check("list", args.clone()).await),
            allow_from(&grant),
            "{args:?}"
        );
    }
    for args in [a, b] {
        f.tool_call("list", Some(args.clone()))
            .await
            .unwrap_or_else(|error| panic!("{args}: {error}"));
    }
    let calls = f.calls("list").await;
    assert_eq!(calls.len(), 2, "{calls:?}");
    for call in calls {
        assert_eq!(call["payload"]["decision_id"], grant.as_str(), "{call}");
    }
    let row = f.row(&grant).await;
    assert_eq!(row["args_digest"], Value::Null, "{row}");
    assert_eq!(row["args"], Value::Null, "{row}");
    // A grant without uses on a request holding no call stores no count.
    assert_eq!(row["uses_left"], Value::Null, "{row}");
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn the_receipt_of_a_bound_call_names_its_digest_and_its_grant() {
    let f = Fixture::new();
    f.register("list", "khive:kg", "write").await;
    let requested: Value = serde_json::from_str(r#"{"kind":"entity","limit":1}"#).unwrap();
    let called: Value = serde_json::from_str(r#"{"limit":1,"kind":"entity"}"#).unwrap();
    let grant = f.bound_grant("list", requested.clone(), None).await;
    let row = f.row(&grant).await;
    assert_eq!(row["args_digest"], digest(&requested), "{row}");
    assert_eq!(
        row["args"], requested,
        "tool.requests shows the held call: {row}"
    );

    f.tool_call("list", Some(called.clone()))
        .await
        .expect("the call dispatches");
    let calls = f.calls("list").await;
    assert_eq!(calls.len(), 1, "{calls:?}");
    let receipt = calls[0]["id"].as_str().expect("receipt id");
    let event = f.call("get", json!({ "id": receipt })).await;
    assert_eq!(event["event_kind"], "tool_called", "{event}");
    let payload = &event["payload"];
    assert_eq!(payload["args_digest"], digest(&called), "{payload}");
    assert_eq!(payload["args_digest"], row["args_digest"], "{payload}");
    assert_eq!(payload["decision_id"], grant.as_str(), "{payload}");
    let keys: Vec<&String> = payload.as_object().expect("payload").keys().collect();
    for absent in ["args", "arguments", "result"] {
        assert!(!keys.iter().any(|key| *key == absent), "{payload}");
    }
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_request_holds_a_call_only_for_a_tool_call_runs_within_its_limit_and_screened() {
    let f = Fixture::new();
    f.register("shell", "exec:/bin/sh", "write").await;
    f.register("notes", "skills:notes", "write").await;
    f.register("list", "khive:kg", "write").await;
    f.register("stats", "khive:kg", "read").await;

    for name in ["shell", "notes"] {
        let error = f.request(name, Some(json!({}))).await.unwrap_err();
        let message = error.to_string();
        assert!(
            message.contains("khive:") && message.contains("mcp:"),
            "{name}: {message}"
        );
    }
    assert!(
        f.requests().await.is_empty(),
        "a refused request stores nothing"
    );

    // The canonical text of {"q":"..."} is eight bytes beside the string.
    let at_limit = json!({ "q": "x".repeat(65536 - 8) });
    assert_eq!(canonical_call_args(&at_limit).unwrap().len(), 65536);
    f.request("list", Some(at_limit))
        .await
        .expect("at the limit");
    let over = json!({ "q": "x".repeat(65536 - 7) });
    let error = f.request("list", Some(over)).await.unwrap_err();
    let RuntimeError::Khive(refusal) = error.refusal_source() else {
        panic!("an oversized request is a domain error: {error:?}");
    };
    let details = refusal.details().expect("details");
    assert_eq!(details.get("limit_bytes"), Some("65536"), "{error}");
    assert_eq!(f.requests().await.len(), 1);

    let sentinel = "0123456789abcdef".repeat(2);
    let error = f
        .request(
            "list",
            Some(json!({ "query": "ordinary", "secret": sentinel })),
        )
        .await
        .unwrap_err();
    let RuntimeError::SecretDetected(matched) = &error else {
        panic!("a credential refusal: {error:?}");
    };
    assert_eq!(
        matched.location.as_deref(),
        Some("tool.request.args.secret")
    );
    assert!(!error.to_string().contains(&sentinel), "{error}");
    assert!(!format!("{error:?}").contains(&sentinel), "{error:?}");
    let rows = f.requests().await;
    assert_eq!(rows.len(), 1);
    assert!(!Value::Array(rows).to_string().contains(&sentinel));
    let events = f
        .call("list", json!({"kind": "event", "limit": 1000}))
        .await;
    assert!(!events.to_string().contains(&sentinel));

    // A held call is recorded even when the decision already allows.
    assert_eq!(answered(&f.check("stats", None).await).0, "allow");
    let requested = f.request("stats", Some(json!({}))).await.expect("request");
    assert_eq!(requested["decision"], "allow", "{requested}");
    assert!(requested["request_id"].is_string(), "{requested}");
    assert_eq!(requested["status"], "requested", "{requested}");
    assert_eq!(requested["args_digest"], digest(&json!({})), "{requested}");
    // Without args, an allow from the default still records the ask for the
    // grant (ADR-181 Amendment 19 item 1).
    let asked = f.request("stats", None).await.expect("request");
    let asked_id = asked["request_id"].as_str().expect("request id").to_owned();
    assert_eq!(asked["status"], "requested", "{asked}");
    assert_eq!(f.requests().await.len(), 3);
    // Control: once a grant allows, a request without args returns at once and
    // records nothing.
    f.grant(&asked_id, None).await;
    let fast = f.request("stats", None).await.expect("request");
    assert_eq!(fast["request_id"], Value::Null, "{fast}");
    assert_eq!(f.requests().await.len(), 3);
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_bound_grant_does_not_admit_a_verb_that_decides_its_own_grant() {
    let f = Fixture::new();
    f.register("list", "khive:kg", "read").await;
    f.register("tool.correct_source", "khive:tool", "write")
        .await;
    f.register("tool.restore", "khive:tool", "write").await;
    let correct = json!({"tool": "list", "source": "khive:graph"});
    let restore = json!({"tool": "list"});
    f.bound_grant("tool.correct_source", correct.clone(), Some(3))
        .await;
    f.bound_grant("tool.restore", restore.clone(), Some(3))
        .await;

    for (verb, params) in [
        ("tool.correct_source", &correct),
        ("tool.restore", &restore),
    ] {
        let error = f.as_caller(verb, params.clone()).await.unwrap_err();
        assert!(
            error
                .to_string()
                .contains(&format!("requires an active grant on {verb}")),
            "{verb}: {error}"
        );
    }

    // Control: an unbound grant on each verb admits the caller past the
    // grant check.
    f.unbound_grant("tool.correct_source", None).await;
    f.unbound_grant("tool.restore", None).await;
    for (verb, params) in [("tool.correct_source", correct), ("tool.restore", restore)] {
        let outcome = f.as_caller(verb, params).await;
        if let Err(error) = &outcome {
            assert!(
                !error.to_string().contains("requires an active grant"),
                "{verb}: {error}"
            );
        }
    }
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_grant_on_a_held_call_allows_one_use_unless_the_approver_counts_more() {
    let f = Fixture::new();
    f.register("list", "khive:kg", "write").await;
    let a = json!({"kind": "entity", "limit": 1});
    let grant = f.bound_grant("list", a.clone(), None).await;

    f.tool_call("list", Some(a.clone()))
        .await
        .expect("the first call");
    let error = f.tool_call("list", Some(a.clone())).await.unwrap_err();
    assert_eq!(
        decision_of(&error),
        ("ask".into(), "default".into(), String::new())
    );
    assert_eq!(f.calls("list").await.len(), 1);
    // The one use the grant stored is the one the first call spent.
    assert_eq!(f.calls("list").await[0]["payload"]["uses_left"], 0);
    assert_eq!(f.row(&grant).await["uses_left"], 0);

    let counted = f.bound_grant("list", a.clone(), Some(3)).await;
    assert_eq!(f.row(&counted).await["uses_left"], 3);
    for _ in 0..3 {
        f.tool_call("list", Some(a.clone()))
            .await
            .expect("a counted call");
    }
    assert!(f.tool_call("list", Some(a)).await.is_err());
    assert_eq!(f.calls("list").await.len(), 4);
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_deny_written_after_a_bound_grant_does_not_stop_it_and_a_revoke_does() {
    let f = Fixture::new();
    f.register("list", "khive:kg", "write").await;
    let a = json!({"kind": "entity", "limit": 1});
    let grant = f.bound_grant("list", a.clone(), Some(2)).await;
    let policy = f
        .call(
            "tool.policy",
            json!({"actor": CALLER, "tool": "list", "decision": "deny"}),
        )
        .await["policy"]["id"]
        .as_str()
        .expect("policy id")
        .to_string();

    // Both uses dispatch under the grant although the deny is newer.
    for _ in 0..2 {
        f.tool_call("list", Some(a.clone()))
            .await
            .expect("the grant still allows");
    }
    let calls = f.calls("list").await;
    assert_eq!(calls.len(), 2, "{calls:?}");
    for call in &calls {
        assert_eq!(call["payload"]["decision_id"], grant.as_str(), "{call}");
    }

    // A second such grant, revoked, leaves the call to the policy.
    let second = f.bound_grant("list", a.clone(), Some(2)).await;
    f.call("tool.revoke", json!({ "id": second })).await;
    let error = f.tool_call("list", Some(a)).await.unwrap_err();
    assert_eq!(
        decision_of(&error),
        ("deny".into(), "policy".into(), policy)
    );
    assert_eq!(f.calls("list").await.len(), 2);
}
