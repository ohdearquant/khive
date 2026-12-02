//! `tool.call` arms that need the pack's test seams (ADR-180 Amendment 9
//! acceptance 9 and 15).

use std::sync::Arc;

use khive_pack_kg::KgPack;
use khive_runtime::op_receipt::{self, OpReceipt, ReceiptSlot};
use khive_runtime::VerbRegistryBuilder;
use khive_types::EventKind;

use super::call::AFTER_DECISION;
use super::*;
use crate::policy::FAIL_APPEND;

const CALLER: &str = "agent:caller";

struct Fixture {
    rt: KhiveRuntime,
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
        Self {
            rt: runtime,
            registry,
        }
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
    let slot = ReceiptSlot::new();
    let result = op_receipt::scope(
        slot.clone(),
        FAIL_APPEND.scope(&[EventKind::ToolCalled], f.tool_call("stats", json!({}))),
    )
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

    // The receipt channel reports no receipt, and its advisory names the
    // decision event that records the allow.
    let Some(OpReceipt::Unrecorded { advisory }) = slot.take() else {
        panic!("an unwritten record reports no receipt");
    };
    assert_eq!(advisory["code"], "tool_called_record_failed", "{advisory}");
    assert_eq!(advisory["error_kind"], "internal", "{advisory}");
    let decision_id = decisions[0]
        .get("full_id")
        .or_else(|| decisions[0].get("id"))
        .and_then(Value::as_str)
        .expect("decision event id");
    assert_eq!(advisory["decision_event_id"], decision_id, "{advisory}");

    // Control: the same call with no injected failure leaves its record and
    // reports that record's id.
    let slot = ReceiptSlot::new();
    op_receipt::scope(slot.clone(), f.tool_call("stats", json!({})))
        .await
        .expect("stats");
    let called = f.events("tool_called").await;
    assert_eq!(called.len(), 1);
    let called_id = called[0]
        .get("full_id")
        .or_else(|| called[0].get("id"))
        .and_then(Value::as_str)
        .expect("tool_called event id");
    assert_eq!(
        slot.take(),
        Some(OpReceipt::Written {
            kind: "tool_called",
            id: called_id.to_string(),
        })
    );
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

#[tokio::test]
async fn a_spend_that_fails_records_the_call_and_dispatches_nothing() {
    let f = Fixture::new();
    f.register("create", "khive:kg", "write").await;
    let grant = f.grant("create", 3).await;
    // Control: a spend that succeeds dispatches and counts one use.
    f.tool_call("create", json!({"kind": "concept", "name": "spent-once"}))
        .await
        .expect("the first call runs");
    assert!(f.concept_named("spent-once").await);
    assert_eq!(f.uses_left(&grant).await, 2);

    // Once the count changes, the row moves to another id, so the spend's
    // read-back finds nothing and the spend fails after its write.
    f.rt.backend()
        .apply_pack_ddl_statements(&[
            "CREATE TRIGGER move_spent_grant AFTER UPDATE OF uses_left ON tool_grants \
             BEGIN UPDATE tool_grants SET id = NEW.id || '-moved' WHERE id = NEW.id; END",
        ])
        .unwrap();
    let slot = ReceiptSlot::new();
    let error = op_receipt::scope(
        slot.clone(),
        f.tool_call("create", json!({"kind": "concept", "name": "never-made"})),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(error.refusal_source(), RuntimeError::Internal(_)),
        "the store's error: {error:?}"
    );
    assert!(error.to_string().contains("lost its count"), "{error}");
    assert!(!f.concept_named("never-made").await);
    assert_eq!(f.uses_left(&grant).await, 2);

    let called = f.events("tool_called").await;
    assert_eq!(called.len(), 2, "{called:?}");
    let failed = called
        .iter()
        .find(|row| row["payload"]["outcome"] == "failed")
        .expect("the failed spend is recorded");
    let payload = &failed["payload"];
    assert_eq!(payload["error_class"], "spend_failed", "{payload}");
    assert_eq!(payload["error_reason"], "internal", "{payload}");
    assert!(
        payload["target_verb"].is_null(),
        "nothing dispatched: {payload}"
    );
    assert!(payload["uses_left"].is_null(), "{payload}");
    let failed_id = failed
        .get("full_id")
        .or_else(|| failed.get("id"))
        .and_then(Value::as_str)
        .expect("tool_called event id");
    assert_eq!(
        slot.take(),
        Some(OpReceipt::Written {
            kind: "tool_called",
            id: failed_id.to_string(),
        })
    );
}

#[tokio::test]
async fn a_khive_row_naming_another_packs_verb_is_refused_at_its_source() {
    // Both rows are allowed by a grant, and neither verb is its named pack's.
    for (name, source) in [("stats", "khive:memory"), ("memory.recall", "khive:kg")] {
        let f = Fixture::new();
        f.register(name, source, "read").await;
        let grant = f.grant(name, 1).await;
        let error = f.tool_call(name, json!({})).await.unwrap_err();
        let RuntimeError::RefusedWithReceipt(refusal) = error.refusal_source() else {
            panic!("{name} under {source} is refused with its receipt: {error:?}");
        };
        assert_eq!(refusal.code, "verb_not_served", "{error}");
        let pack = source.trim_start_matches("khive:");
        assert_eq!(refusal.detail["pack"], pack, "{error}");
        assert!(error.to_string().contains(pack), "{error}");
        // Refused before step 4, so the grant's use is not spent.
        assert_eq!(f.uses_left(&grant).await, 1, "{name}");
        let called = f.events("tool_called").await;
        assert_eq!(called.len(), 1, "{called:?}");
        assert_eq!(called[0]["payload"]["outcome"], "refused");
        assert_eq!(called[0]["payload"]["error_class"], "verb_not_served");
    }

    // Control: the same verb under the pack that serves it runs.
    let f = Fixture::new();
    f.register("stats", "khive:kg", "read").await;
    let result = f.tool_call("stats", json!({})).await.expect("stats runs");
    assert!(result.is_object(), "{result}");
}
