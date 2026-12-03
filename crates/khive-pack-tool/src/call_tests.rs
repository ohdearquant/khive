//! `tool.call` arms that need the pack's test seams (ADR-180 Amendment 9
//! acceptance 9 and 15).

use std::sync::Arc;

use khive_pack_kg::KgPack;
use khive_runtime::VerbRegistryBuilder;
use khive_types::EventKind;

use super::call::AFTER_DECISION;
use super::*;
use crate::policy::FAIL_APPEND;

const CALLER: &str = "agent:caller";

struct Fixture {
    registry: VerbRegistry,
}

impl Fixture {
    fn new() -> Self {
        let runtime = KhiveRuntime::memory().expect("memory runtime");
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some("agent:approver".into()));
        builder.register(KgPack::new(runtime.clone()));
        builder.register(crate::ToolPack::new(runtime.clone()));
        let registry = builder.build().expect("registry builds");
        registry.apply_schema_plans(runtime.backend());
        runtime.install_edge_rules(registry.all_edge_rules());
        Self { registry }
    }

    async fn call(&self, verb: &str, args: Value) -> Value {
        self.registry
            .dispatch(verb, args)
            .await
            .unwrap_or_else(|error| panic!("{verb}: {error}"))
    }

    async fn tool_call(&self, tool: &str, args: Value) -> Result<Value, RuntimeError> {
        let identity = RequestIdentity {
            namespace: "local".into(),
            actor_id: Some(CALLER.into()),
            ..Default::default()
        };
        self.registry
            .dispatch_with_identity(
                "tool.call",
                json!({"tool": tool, "args": args}),
                Some(identity),
            )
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

    async fn call_decisions(&self) -> Vec<Value> {
        self.events("tool_check_decided")
            .await
            .into_iter()
            .filter(|row| row["payload"]["caller_verb"] == "tool.call")
            .collect()
    }

    async fn concept_named(&self, name: &str) -> bool {
        self.call("list", json!({"kind": "concept", "limit": 100}))
            .await
            .to_string()
            .contains(name)
    }
}

#[tokio::test]
async fn a_one_use_grant_dispatches_exactly_one_of_two_concurrent_calls() {
    let f = Fixture::new();
    f.register("create", "khive:kg", "write").await;
    let grant = f.grant("create", 1).await;
    let before = f
        .call("tool.check", json!({"tool": "create", "actor": CALLER}))
        .await;
    assert_eq!(before["uses_left"], 1, "{before}");

    // Both calls are decided on the grant before either spends its use.
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let (first, second) = tokio::join!(
        AFTER_DECISION.scope(
            barrier.clone(),
            f.tool_call("create", json!({"kind": "concept", "name": "race-first"}))
        ),
        AFTER_DECISION.scope(
            barrier,
            f.tool_call("create", json!({"kind": "concept", "name": "race-second"}))
        ),
    );
    let (refused, dispatched) = match (first, second) {
        (Ok(_), Err(error)) => (error, "race-first"),
        (Err(error), Ok(_)) => (error, "race-second"),
        other => panic!("exactly one call dispatches: {other:?}"),
    };
    let RuntimeError::RefusedWithReceipt(refusal) = refused.refusal_source() else {
        panic!("the other call is refused with its receipt: {refused:?}");
    };
    assert_eq!(refusal.code, "grant_spent");
    assert_eq!(refusal.detail["grant_id"], grant);
    assert!(refused.to_string().contains(&grant), "{refused}");
    assert!(f.concept_named(dispatched).await);

    assert_eq!(f.call_decisions().await.len(), 2);
    let outcomes: Vec<_> = f
        .events("tool_called")
        .await
        .iter()
        .map(|row| row["payload"]["outcome"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(outcomes.len(), 2, "{outcomes:?}");
    assert!(outcomes.contains(&"ok".to_string()), "{outcomes:?}");
    assert!(outcomes.contains(&"refused".to_string()), "{outcomes:?}");

    assert_eq!(f.uses_left(&grant).await, 0);
    let after = f
        .call("tool.check", json!({"tool": "create", "actor": CALLER}))
        .await;
    assert_eq!(after["source"], "default", "{after}");
    assert_eq!(f.uses_left(&grant).await, 0);
}

#[tokio::test]
async fn a_failed_decision_append_refuses_with_the_stores_error_and_spends_nothing() {
    let f = Fixture::new();
    f.register("create", "khive:kg", "write").await;
    let grant = f.grant("create", 1).await;
    let error = FAIL_APPEND
        .scope(
            &[EventKind::ToolCheckDecided],
            f.tool_call("create", json!({"kind": "concept", "name": "never-made"})),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(error.refusal_source(), RuntimeError::Internal(_)),
        "{error:?}"
    );
    assert!(!error.to_string().contains("decision_event_id"), "{error}");
    assert_eq!(f.uses_left(&grant).await, 1);
    assert!(!f.concept_named("never-made").await);
    assert!(f.events("tool_called").await.is_empty());
    assert!(f.call_decisions().await.is_empty());
}

#[tokio::test]
async fn a_failed_decision_append_on_a_deny_returns_the_stores_error() {
    let f = Fixture::new();
    f.register("stats", "khive:kg", "read").await;
    f.call(
        "tool.policy",
        json!({"actor": CALLER, "tool": "stats", "decision": "deny"}),
    )
    .await;
    let error = FAIL_APPEND
        .scope(
            &[EventKind::ToolCheckDecided],
            f.tool_call("stats", json!({})),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(error.refusal_source(), RuntimeError::Internal(_)),
        "the store's error, not the decision object: {error:?}"
    );
    assert!(!error.to_string().contains("\"deny\""), "{error}");
}

#[tokio::test]
async fn a_failed_call_append_after_dispatch_keeps_the_result_and_the_decision_record() {
    let f = Fixture::new();
    let registry_id = f.register("stats", "khive:kg", "read").await;
    let result = FAIL_APPEND
        .scope(&[EventKind::ToolCalled], f.tool_call("stats", json!({})))
        .await
        .expect("the target ran, so its result stands");
    assert!(result.is_object(), "{result}");
    assert!(f.events("tool_called").await.is_empty());
    let decisions = f.call_decisions().await;
    assert_eq!(decisions.len(), 1);
    let payload = &decisions[0]["payload"];
    assert_eq!(payload["actor"], CALLER);
    assert_eq!(payload["tool"], "stats");
    assert_eq!(payload["registry_id"], registry_id);
    assert_eq!(payload["decision"], "allow");

    // Control: the same call with no injected failure leaves its record.
    f.tool_call("stats", json!({})).await.expect("stats");
    assert_eq!(f.events("tool_called").await.len(), 1);
}

#[tokio::test]
async fn a_refusal_whose_record_fails_returns_the_stores_error() {
    let f = Fixture::new();
    f.register("runner", "exec:/bin/true", "read").await;
    let error = FAIL_APPEND
        .scope(&[EventKind::ToolCalled], f.tool_call("runner", json!({})))
        .await
        .unwrap_err();
    assert!(
        matches!(error.refusal_source(), RuntimeError::Internal(_)),
        "no receipt is reported for an unwritten record: {error:?}"
    );
    // Control: written, the same refusal carries its receipt.
    let error = f.tool_call("runner", json!({})).await.unwrap_err();
    assert!(
        matches!(error.refusal_source(), RuntimeError::RefusedWithReceipt(_)),
        "{error:?}"
    );
}
