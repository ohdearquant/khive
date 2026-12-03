//! `tool.call` through the verb registry (ADR-180 Amendment 9).

use std::sync::Arc;

use khive_gate::{Gate, GateDecision, GateError, GateRequest};
use khive_pack_kg::KgPack;
use khive_pack_tool::ToolPack;
use khive_runtime::mount_config::{MountConfig, MountEffect, MountToolConfig};
use khive_runtime::{
    classify_operation, KhiveRuntime, OperationAccess, RequestIdentity, RuntimeConfig,
    RuntimeError, VerbRegistry, VerbRegistryBuilder,
};
use serde_json::{json, Value};

const CALLER: &str = "agent:caller";

/// Denies the caller every verb the gate does not classify as a read.
#[derive(Debug)]
struct ReadOnlyCaller;

impl Gate for ReadOnlyCaller {
    fn check(&self, request: &GateRequest) -> Result<GateDecision, GateError> {
        // The gate sees the configured id whole, under the kind `actor`.
        let caller = request.actor.id == CALLER;
        if caller && classify_operation(&request.verb) != Some(OperationAccess::Read) {
            Ok(GateDecision::deny("test gate: the caller is read-only"))
        } else {
            Ok(GateDecision::allow())
        }
    }
}

fn mount(name: &str, tools: &[(&str, MountEffect)]) -> MountConfig {
    MountConfig {
        name: name.into(),
        transport: "stdio".into(),
        command: "/absolute/path/to/server".into(),
        args: Vec::new(),
        env: Vec::new(),
        credential: None,
        tools: tools
            .iter()
            .map(|(name, effect)| MountToolConfig {
                name: (*name).into(),
                effect: *effect,
            })
            .collect(),
        timeout_ms: 1_000,
    }
}

fn caller() -> RequestIdentity {
    RequestIdentity {
        namespace: "local".into(),
        actor_id: Some(CALLER.into()),
        ..Default::default()
    }
}

struct Fixture {
    registry: VerbRegistry,
}

impl Fixture {
    fn new() -> Self {
        Self::build(Vec::new(), None)
    }

    fn build(mounts: Vec<MountConfig>, gate: Option<Arc<dyn Gate>>) -> Self {
        let rt = KhiveRuntime::new(RuntimeConfig {
            db_path: None,
            packs: vec!["kg".into()],
            brain_profile: None,
            actor_id: None,
            mounts,
            ..RuntimeConfig::no_embeddings()
        })
        .expect("memory runtime");
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some("agent:approver".into()));
        builder.register(KgPack::new(rt.clone()));
        builder.register(ToolPack::new(rt.clone()));
        if let Some(gate) = gate {
            builder.with_gate(gate);
        }
        let registry = builder.build().unwrap();
        registry.apply_schema_plans(rt.backend());
        rt.install_edge_rules(registry.all_edge_rules());
        Self { registry }
    }

    async fn call(&self, verb: &str, args: Value) -> Value {
        self.registry
            .dispatch(verb, args)
            .await
            .unwrap_or_else(|error| panic!("{verb}: {error}"))
    }

    async fn as_caller(&self, verb: &str, args: Value) -> Result<Value, RuntimeError> {
        self.registry
            .dispatch_with_identity(verb, args, Some(caller()))
            .await
    }

    async fn tool_call(&self, tool: &str, args: Value) -> Result<Value, RuntimeError> {
        self.as_caller("tool.call", json!({"tool": tool, "args": args}))
            .await
    }

    async fn register(&self, name: &str, source: &str, side_effect: &str) -> String {
        self.call(
            "tool.register",
            json!({"name": name, "source": source, "side_effect": side_effect}),
        )
        .await["tool"]["full_id"]
            .as_str()
            .expect("registry id")
            .to_string()
    }

    async fn policy(&self, tool: &str, decision: &str) -> String {
        self.call(
            "tool.policy",
            json!({"actor": CALLER, "tool": tool, "decision": decision}),
        )
        .await["policy"]["id"]
            .as_str()
            .expect("policy id")
            .to_string()
    }

    async fn grant(&self, tool: &str, uses: Option<u32>) -> String {
        let id = self
            .call("tool.request", json!({"tool": tool, "actor": CALLER}))
            .await["request_id"]
            .as_str()
            .expect("request id")
            .to_string();
        let mut params = json!({"id": id});
        if let Some(uses) = uses {
            params["uses"] = json!(uses);
        }
        self.call("tool.grant", params).await;
        id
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

    async fn get(&self, id: &str) -> Value {
        self.call("get", json!({"id": id})).await
    }
}

/// The decision object and event id a step 2 refusal carries.
fn decision_of(error: &RuntimeError) -> (String, String, String, Option<String>) {
    let RuntimeError::Khive(error) = error.refusal_source() else {
        panic!("a decision refusal is a domain error: {error:?}");
    };
    let details = error.details().expect("decision details");
    let field = |key: &str| details.get(key).unwrap_or_default().to_string();
    (
        field("decision"),
        field("source"),
        field("id"),
        details.get("decision_event_id").map(str::to_string),
    )
}

/// The class, receipt id and detail of a refusal recorded at step 3 to 5.
fn receipt_of(error: &RuntimeError) -> (String, String, Value) {
    let RuntimeError::RefusedWithReceipt(refusal) = error.refusal_source() else {
        panic!("a recorded refusal carries its receipt: {error:?}");
    };
    (
        refusal.code.to_string(),
        refusal.receipt_id.clone(),
        refusal.detail.clone(),
    )
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_read_khive_row_returns_the_verbs_own_result_and_records_the_call() {
    let f = Fixture::new();
    let registry_id = f.register("stats", "khive:kg", "read").await;
    let direct = f.as_caller("stats", json!({})).await.expect("stats");
    let called = f.tool_call("stats", json!({})).await.expect("tool.call");
    assert_eq!(called, direct);

    let decisions = f.events("tool_check_decided").await;
    let decisions: Vec<_> = decisions
        .iter()
        .filter(|row| row["payload"]["caller_verb"] == "tool.call")
        .collect();
    assert_eq!(decisions.len(), 1, "{decisions:?}");
    assert_eq!(decisions[0]["payload"]["registry_id"], registry_id);
    assert!(decisions[0]["payload"]["definition_digest"].is_string());

    let calls = f.events("tool_called").await;
    assert_eq!(calls.len(), 1, "{calls:?}");
    let payload = &calls[0]["payload"];
    assert_eq!(payload["outcome"], "ok");
    assert_eq!(payload["actor"], CALLER);
    assert_eq!(payload["tool"], "stats");
    assert_eq!(payload["registry_id"], registry_id);
    assert_eq!(payload["source"], "khive:kg");
    assert_eq!(payload["target_verb"], "stats");
    assert_eq!(payload["decision_source"], "default");
    assert_eq!(payload["decision_id"], Value::Null);
    let keys: Vec<_> = payload.as_object().unwrap().keys().cloned().collect();
    for absent in ["args", "arguments", "result"] {
        assert!(!keys.iter().any(|key| key == absent), "{payload}");
    }

    // The event is read back by its id, which is the receipt's id.
    let id = calls[0]["id"].as_str().expect("event id");
    let got = f.get(id).await;
    assert_eq!(got["event_kind"], "tool_called", "{got}");
    assert_eq!(got["payload"]["outcome"], "ok");
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_deny_policy_refuses_before_dispatch_and_records_only_the_decision() {
    let f = Fixture::new();
    f.register("stats", "khive:kg", "read").await;
    let policy = f.policy("stats", "deny").await;
    let error = f.tool_call("stats", json!({})).await.unwrap_err();
    let (decision, source, id, event_id) = decision_of(&error);
    assert_eq!(
        (decision.as_str(), source.as_str(), id.as_str()),
        ("deny", "policy", policy.as_str())
    );
    assert!(error.to_string().contains("tool.request"), "{error}");
    assert!(f.events("tool_called").await.is_empty());

    let event = f.get(&event_id.expect("decision event id")).await;
    assert_eq!(event["event_kind"], "tool_check_decided", "{event}");
    assert_eq!(event["payload"]["caller_verb"], "tool.call");
    assert_eq!(event["payload"]["decision"], "deny");

    // Control: with the policy removed the same call dispatches.
    f.call(
        "tool.policy_delete",
        json!({"actor": CALLER, "tool": "stats"}),
    )
    .await;
    f.tool_call("stats", json!({})).await.expect("dispatches");
    assert_eq!(f.events("tool_called").await.len(), 1);
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_write_row_asks_until_another_actor_grants_it() {
    let f = Fixture::new();
    f.register("create", "khive:kg", "write").await;
    let args = json!({"kind": "concept", "name": "granted-create"});
    let error = f.tool_call("create", args.clone()).await.unwrap_err();
    let (decision, source, _, _) = decision_of(&error);
    assert_eq!((decision.as_str(), source.as_str()), ("ask", "default"));

    let grant = f.grant("create", None).await;
    let created = f.tool_call("create", args).await.expect("granted call");
    assert_eq!(created["name"], "granted-create", "{created}");
    let calls = f.events("tool_called").await;
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["payload"]["decision_source"], "grant");
    assert_eq!(calls[0]["payload"]["decision_id"], grant);
    assert_eq!(calls[0]["payload"]["uses_left"], Value::Null);
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_row_claiming_read_for_a_mutating_verb_asks_in_check_and_call() {
    let f = Fixture::new();
    f.register("delete", "khive:kg", "read").await;
    f.register("stats", "khive:kg", "read").await;
    let checked = f
        .call("tool.check", json!({"tool": "delete", "actor": CALLER}))
        .await;
    assert_eq!(checked["decision"], "ask", "{checked}");
    assert_eq!(checked["source"], "default");
    let error = f
        .tool_call("delete", json!({"id": "00000000"}))
        .await
        .unwrap_err();
    let (decision, source, _, _) = decision_of(&error);
    assert_eq!((decision.as_str(), source.as_str()), ("ask", "default"));

    // Control: the same claim for a verb the gate classifies as a read.
    let checked = f
        .call("tool.check", json!({"tool": "stats", "actor": CALLER}))
        .await;
    assert_eq!(checked["decision"], "allow", "{checked}");
    f.tool_call("stats", json!({}))
        .await
        .expect("stats allowed");
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn the_gate_checks_the_target_verb_and_a_refusal_is_recorded() {
    let f = Fixture::build(Vec::new(), Some(Arc::new(ReadOnlyCaller)));
    f.register("stats", "khive:kg", "read").await;
    f.register("create", "khive:kg", "write").await;
    f.policy("create", "allow").await;

    f.tool_call("stats", json!({}))
        .await
        .expect("a read passes");
    // Control: the gate refuses the caller a direct create.
    let direct = f
        .as_caller("create", json!({"kind": "concept", "name": "gated"}))
        .await
        .unwrap_err();
    assert!(
        matches!(
            direct.refusal_source(),
            RuntimeError::PermissionDenied { .. }
        ),
        "{direct:?}"
    );

    let error = f
        .tool_call("create", json!({"kind": "concept", "name": "gated"}))
        .await
        .unwrap_err();
    let (class, receipt, detail) = receipt_of(&error);
    assert_eq!(class, "permission_denied");
    assert_eq!(detail["verb"], "create", "{detail}");
    let event = f.get(&receipt).await;
    assert_eq!(event["event_kind"], "tool_called", "{event}");
    assert_eq!(event["payload"]["outcome"], "refused");
    assert_eq!(event["payload"]["error_class"], "permission_denied");
    assert_eq!(event["payload"]["target_verb"], "create");

    let outcomes: Vec<_> = f
        .events("tool_called")
        .await
        .iter()
        .map(|row| row["payload"]["outcome"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(outcomes.len(), 2, "{outcomes:?}");
    assert!(outcomes.contains(&"ok".to_string()));
    assert!(outcomes.contains(&"refused".to_string()));
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn an_mcp_row_without_a_mount_is_refused_and_keeps_its_counted_use() {
    let f = Fixture::new();
    f.register("lookup", "mcp:nomount", "write").await;
    let grant = f.grant("lookup", Some(1)).await;
    let error = f.tool_call("lookup", json!({})).await.unwrap_err();
    let (class, receipt, detail) = receipt_of(&error);
    assert_eq!(class, "mount_not_configured");
    assert_eq!(detail["server"], "nomount", "{detail}");
    assert_eq!(detail["config_key"], "mounts");
    assert!(error.to_string().contains("mounts"), "{error}");

    let event = f.get(&receipt).await;
    assert_eq!(event["event_kind"], "tool_called", "{event}");
    assert_eq!(event["payload"]["outcome"], "refused");
    assert_eq!(event["payload"]["error_class"], "mount_not_configured");
    assert_eq!(event["payload"]["target_verb"], Value::Null);

    let checked = f
        .call("tool.check", json!({"tool": "lookup", "actor": CALLER}))
        .await;
    assert_eq!(checked["grant_id"], grant, "{checked}");
    assert_eq!(checked["uses_left"], 1, "{checked}");
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_mount_row_resolves_its_tool_as_the_decision_does() {
    // `demo.echo` names the mount's `echo`, which the mount lists as a read;
    // the mount also lists a mutating tool literally named `demo.echo`.
    let f = Fixture::build(
        vec![mount(
            "demo",
            &[
                ("echo", MountEffect::Read),
                ("demo.echo", MountEffect::Mutating),
            ],
        )],
        None,
    );
    f.register("demo.echo", "mcp:demo", "read").await;
    let checked = f
        .call("tool.check", json!({"tool": "demo.echo", "actor": CALLER}))
        .await;
    assert_eq!(checked["decision"], "allow", "{checked}");
    assert_eq!(checked["side_effect"], "read", "{checked}");

    // The mount is configured but this registry runs no mounted process, so
    // its catalog lists nothing and the call is refused naming the mount.
    let error = f.tool_call("demo.echo", json!({})).await.unwrap_err();
    let (class, _, detail) = receipt_of(&error);
    assert_eq!(class, "tool_not_in_catalog");
    assert_eq!(detail["mount"], "demo");
    assert_eq!(detail["verb"], "demo.echo", "{detail}");
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn exec_skill_and_self_rows_are_refused_with_a_receipt() {
    let f = Fixture::new();
    f.register("runner", "exec:/bin/true", "read").await;
    f.call(
        "tool.register",
        json!({"name": "notes", "kind": "skill", "source": "skills:notes", "side_effect": "read"}),
    )
    .await;
    f.register("tool.call", "khive:tool", "read").await;

    let error = f.tool_call("runner", json!({})).await.unwrap_err();
    let (class, receipt, detail) = receipt_of(&error);
    assert_eq!(class, "use_exec_run");
    assert_eq!(detail["verb"], "exec.run");
    assert!(error.to_string().contains("exec.run"), "{error}");
    // A read row is allowed by default before its source refuses it.
    let event = f.get(&receipt).await;
    assert_eq!(event["payload"]["outcome"], "refused", "{event}");
    assert_eq!(event["payload"]["decision_source"], "default");

    let error = f.tool_call("notes", json!({})).await.unwrap_err();
    let (class, _, detail) = receipt_of(&error);
    assert_eq!(class, "source_not_callable");
    assert_eq!(detail["source"], "skills:notes");
    assert!(error.to_string().contains("skills:notes"), "{error}");

    let error = f.tool_call("tool.call", json!({})).await.unwrap_err();
    assert_eq!(receipt_of(&error).0, "calls_itself");
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn an_unknown_argument_is_refused_before_anything_is_recorded() {
    let f = Fixture::new();
    f.register("stats", "khive:kg", "read").await;
    let error = f
        .as_caller(
            "tool.call",
            json!({"tool": "stats", "args": {}, "timeout_s": 5}),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(error.refusal_source(), RuntimeError::InvalidInput(_)),
        "{error:?}"
    );
    let text = error.to_string();
    assert!(
        text.contains("unknown parameter")
            && text.contains("accepted: tool, request_id, args, namespace"),
        "{text}"
    );
    assert!(!text.contains("receipt_id") && !text.contains("decision_event_id"));
    let error = f
        .as_caller("tool.call", json!({"tool": "stats", "args": [1]}))
        .await
        .unwrap_err();
    assert!(matches!(
        error.refusal_source(),
        RuntimeError::InvalidInput(_)
    ));
    let decisions = f.events("tool_check_decided").await;
    assert!(decisions.is_empty(), "{decisions:?}");
    assert!(f.events("tool_called").await.is_empty());
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn an_unregistered_name_asks_and_a_registered_unserved_verb_is_refused() {
    let f = Fixture::new();
    let error = f.tool_call("nowhere", json!({})).await.unwrap_err();
    let (decision, source, _, _) = decision_of(&error);
    assert_eq!((decision.as_str(), source.as_str()), ("ask", "default"));

    f.register("memory.recall", "khive:memory", "read").await;
    let error = f.tool_call("memory.recall", json!({})).await.unwrap_err();
    assert_eq!(receipt_of(&error).0, "verb_not_served", "{error}");
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_failing_target_records_a_closed_reason_and_never_its_message() {
    const SENTINEL: &str = "quokka-sentinel-7731";
    let f = Fixture::new();
    f.register("get", "khive:kg", "read").await;
    let error = f
        .tool_call("get", json!({"id": SENTINEL}))
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains(SENTINEL),
        "the target's own error stands: {error}"
    );
    let calls = f.events("tool_called").await;
    assert_eq!(calls.len(), 1);
    let payload = &calls[0]["payload"];
    assert_eq!(payload["outcome"], "failed", "{payload}");
    assert_eq!(payload["error_class"], "target_failed");
    assert!(payload["error_reason"].is_string(), "{payload}");
    assert!(!calls[0].to_string().contains(SENTINEL), "{}", calls[0]);
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_called_verbs_result_chains_into_get() {
    let f = Fixture::new();
    f.register("create", "khive:kg", "write").await;
    f.policy("create", "allow").await;
    let created = f
        .tool_call("create", json!({"kind": "concept", "name": "chained"}))
        .await
        .expect("create through tool.call");
    let id = created["id"].as_str().expect("created id");
    let got = f.get(id).await;
    assert_eq!(got["name"], "chained", "{got}");
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_receipt_is_readable_by_id_outside_the_calling_namespace() {
    let f = Fixture::new();
    f.call(
        "tool.register",
        json!({"namespace": "team-a", "name": "stats", "source": "khive:kg", "side_effect": "read"}),
    )
    .await;
    f.as_caller("tool.call", json!({"tool": "stats", "namespace": "team-a"}))
        .await
        .expect("stats from team-a");
    let listed = f
        .call(
            "list",
            json!({"kind": "event", "event_kinds": ["tool_called"], "limit": 100, "namespace": "team-a"}),
        )
        .await;
    let items = listed["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{listed}");
    assert_eq!(items[0]["namespace"], "team-a");
    let id = items[0]["id"].as_str().unwrap().to_string();

    let outsider = RequestIdentity {
        namespace: "team-b".into(),
        actor_id: Some("agent:outsider".into()),
        ..Default::default()
    };
    let listed = f
        .registry
        .dispatch_with_identity(
            "list",
            json!({"kind": "event", "event_kinds": ["tool_called"], "limit": 100, "namespace": "team-b"}),
            Some(outsider.clone()),
        )
        .await
        .expect("outsider list");
    assert_eq!(listed["items"].as_array().unwrap().len(), 0, "{listed}");
    let got = f
        .registry
        .dispatch_with_identity("get", json!({"id": id}), Some(outsider))
        .await
        .expect("outsider get");
    assert_eq!(got["event_kind"], "tool_called", "{got}");
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_namespace_or_actor_inside_args_does_not_move_the_target() {
    // The gate denies the caller writes and allows every other actor, so a
    // target that took its actor from args would be allowed.
    let f = Fixture::build(Vec::new(), Some(Arc::new(ReadOnlyCaller)));
    f.register("create", "khive:kg", "write").await;
    f.policy("create", "allow").await;

    let error = f
        .tool_call(
            "create",
            json!({"kind": "concept", "name": "moved", "namespace": "team-b"}),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(error.refusal_source(), RuntimeError::InvalidInput(_)),
        "{error:?}"
    );
    assert!(error.to_string().contains("args.namespace"), "{error}");
    // Refused before the decision: nothing is recorded.
    assert!(f.events("tool_called").await.is_empty());
    assert!(f
        .events("tool_check_decided")
        .await
        .iter()
        .all(|row| row["payload"]["caller_verb"] != "tool.call"));

    for args in [
        json!({"kind": "concept", "name": "as-approver", "actor": "agent:approver", "actor_id": "agent:approver"}),
        json!({"kind": "concept", "name": "here", "namespace": "local"}),
    ] {
        let error = f.tool_call("create", args).await.unwrap_err();
        let (class, _, detail) = receipt_of(&error);
        assert_eq!(class, "permission_denied", "{error}");
        assert_eq!(detail["verb"], "create", "{detail}");
    }
    let calls = f.events("tool_called").await;
    assert_eq!(calls.len(), 2, "{calls:?}");
    for call in &calls {
        assert_eq!(call["namespace"], "local", "{call}");
        assert_eq!(call["payload"]["actor"], CALLER, "{call}");
    }
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_counted_grant_is_not_spent_for_a_target_that_decides_its_own_grant() {
    let f = Fixture::new();
    f.register("tool.correct_source", "khive:tool", "write")
        .await;
    let grant = f.grant("tool.correct_source", Some(2)).await;
    let error = f
        .tool_call(
            "tool.correct_source",
            json!({"tool": "stats", "source": "khive:kg"}),
        )
        .await
        .unwrap_err();
    let (class, receipt, detail) = receipt_of(&error);
    assert_eq!(class, "counted_grant_not_admitted", "{error}");
    assert_eq!(detail["verb"], "tool.correct_source", "{detail}");
    assert_eq!(detail["grant_id"], grant);

    let event = f.get(&receipt).await;
    assert_eq!(event["payload"]["outcome"], "refused", "{event}");
    assert_eq!(event["payload"]["target_verb"], Value::Null);
    assert_eq!(event["payload"]["uses_left"], Value::Null);

    let checked = f
        .call(
            "tool.check",
            json!({"tool": "tool.correct_source", "actor": CALLER}),
        )
        .await;
    assert_eq!(checked["grant_id"], grant, "{checked}");
    assert_eq!(checked["uses_left"], 2, "{checked}");
}

/// Denies the caller every request made in `local` and records the verb,
/// namespace and arguments of every request it decides.
#[derive(Debug, Default)]
struct DeniesLocal {
    seen: std::sync::Mutex<Vec<(String, String, Value)>>,
}

impl Gate for DeniesLocal {
    fn check(&self, request: &GateRequest) -> Result<GateDecision, GateError> {
        self.seen.lock().unwrap().push((
            request.verb.clone(),
            request.namespace.as_str().to_string(),
            request.args.clone(),
        ));
        if request.actor.id == CALLER && request.namespace.as_str() == "local" {
            Ok(GateDecision::deny(
                "test gate: the caller may not act in local",
            ))
        } else {
            Ok(GateDecision::allow())
        }
    }
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_call_made_in_another_namespace_runs_its_target_there() {
    let gate = Arc::new(DeniesLocal::default());
    let f = Fixture::build(Vec::new(), Some(gate.clone()));
    f.call(
        "tool.register",
        json!({"namespace": "team-a", "name": "create", "source": "khive:kg", "side_effect": "write"}),
    )
    .await;
    f.call(
        "tool.policy",
        json!({"namespace": "team-a", "actor": CALLER, "tool": "create", "decision": "allow"}),
    )
    .await;

    // Control: the gate refuses the caller a create in `local`.
    let direct = f
        .as_caller("create", json!({"kind": "concept", "name": "in-local"}))
        .await
        .unwrap_err();
    assert!(
        matches!(
            direct.refusal_source(),
            RuntimeError::PermissionDenied { .. }
        ),
        "{direct:?}"
    );

    let args = json!({"kind": "concept", "name": "in-team-a"});
    let created = f
        .as_caller(
            "tool.call",
            json!({"tool": "create", "args": args, "namespace": "team-a"}),
        )
        .await
        .expect("a create decided in team-a runs in team-a");
    let id = created["id"].as_str().expect("created id");
    let stored = f
        .call("get", json!({"id": id, "namespace": "team-a"}))
        .await;
    assert_eq!(stored["namespace"], "team-a", "{stored}");
    assert_eq!(stored["name"], "in-team-a", "{stored}");

    // The gate decided the target in team-a, with the target's own
    // arguments: no namespace was added to them.
    let seen = gate.seen.lock().unwrap().clone();
    let creates: Vec<_> = seen
        .iter()
        .filter(|(verb, _, request)| verb == "create" && request["name"] == "in-team-a")
        .collect();
    assert_eq!(creates.len(), 1, "{seen:?}");
    assert_eq!(creates[0].1, "team-a");
    assert_eq!(creates[0].2, args);

    let listed = f
        .call(
            "list",
            json!({"kind": "event", "event_kinds": ["tool_called"], "limit": 100, "namespace": "team-a"}),
        )
        .await;
    let items = listed["items"].as_array().expect("event items");
    assert_eq!(items.len(), 1, "{listed}");
    assert_eq!(items[0]["payload"]["outcome"], "ok", "{listed}");
    assert_eq!(items[0]["payload"]["target_verb"], "create");
}
