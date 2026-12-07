//! ADR-106 Amendment I: the host registry is the actual replay executor.
#[path = "pending_registry/support.rs"]
mod support;

use std::sync::Arc;

use async_trait::async_trait;
use khive_pack_schedule::pending_events::{
    run_pending_events_on_registry, run_pending_events_with_replay, PendingEventReplay,
    ReplayUnavailable,
};
use khive_runtime::{Namespace, RequestIdentity};
use khive_storage::EventStore;
use serde_json::{json, Value};
use serial_test::serial;
use support::*;

fn identity(namespace: &str) -> RequestIdentity {
    RequestIdentity {
        namespace: namespace.into(),
        actor_id: None,
        visible_namespaces: vec![],
        owned_namespaces: vec![],
        process_ref: None,
        request_id: None,
        scope: None,
    }
}

#[tokio::test]
#[serial(config_ledger)]
async fn registry_gate_refusal_does_not_enter_handler_and_one_shot_retries() {
    let rt = runtime(Some("lambda:creator"));
    let (registry, probe) = registry(&rt, &rt, Some("probe.capture"));
    let id = scheduled(&rt, "work", "probe.capture()", None, false).await;
    let summary = run_pending_events_on_registry(&rt, &registry, false)
        .await
        .unwrap();
    assert_eq!(summary.invoked, 1);
    assert_eq!(summary.retry_pending, 1);
    assert_eq!(summary.fired, 0);
    assert!(probe.calls.lock().unwrap().is_empty());
    let props = properties(&rt, "work", id).await;
    assert_eq!(props["status"], "pending");
    assert_eq!(props["dispatch_receipt"]["state"], "failed");
    assert_eq!(
        props["dispatch_receipt"]["error_payload"]["domain_disposition"],
        "not_committed"
    );
}

#[tokio::test]
#[serial(config_ledger)]
async fn registry_subhandler_is_blocked_before_dispatch_but_help_is_available() {
    let rt = runtime(Some("lambda:creator"));
    let (registry, probe) = registry(&rt, &rt, None);
    let blocked = scheduled(&rt, "work", "probe.hidden()", None, false).await;
    let help = scheduled(&rt, "work", "probe.hidden(help=true)", None, false).await;
    let summary = run_pending_events_on_registry(&rt, &registry, false)
        .await
        .unwrap();
    assert_eq!(summary.retry_pending, 1);
    assert_eq!(summary.fired, 1);
    assert!(probe.calls.lock().unwrap().is_empty());
    assert!(probe
        .checks
        .lock()
        .unwrap()
        .iter()
        .all(|(verb, _)| verb != "probe.hidden"));
    assert_eq!(properties(&rt, "work", blocked).await["status"], "pending");
    assert_eq!(properties(&rt, "work", help).await["status"], "fired");
    let entry = registry
        .replay_operation("probe.hidden", json!({"help": true}), identity("work"))
        .await
        .unwrap();
    assert_eq!(entry["ok"], true);
    assert_eq!(entry["result"]["description"], "private replay probe");
}

#[tokio::test]
#[serial(config_ledger)]
async fn registry_replay_uses_provenance_creator_exact_namespace_and_no_extra_visibility() {
    let rt = runtime(Some("lambda:creator"));
    let (registry, probe) = registry(&rt, &rt, None);
    let id = scheduled(
        &rt,
        "work",
        "probe.capture(namespace=\"private\")",
        None,
        false,
    )
    .await;
    let summary = run_pending_events_on_registry(&rt, &registry, false)
        .await
        .unwrap();
    assert_eq!(summary.fired, 1);
    assert_eq!(properties(&rt, "work", id).await["status"], "fired");
    assert_eq!(
        *probe.calls.lock().unwrap(),
        vec![json!({
            "verb": "probe.capture", "args": {},
            "namespace": "work", "actor_id": "lambda:creator", "visible": ["work"]
        })]
    );
}

#[tokio::test]
#[serial(config_ledger)]
async fn registry_replay_keeps_a_verified_anonymous_creator_anonymous() {
    let rt = runtime(None);
    let (registry, probe) = registry(&rt, &rt, None);
    scheduled(&rt, "work", "probe.capture()", None, false).await;
    assert_eq!(
        run_pending_events_on_registry(&rt, &registry, false)
            .await
            .unwrap()
            .fired,
        1
    );
    let calls = probe.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["actor_id"], Value::Null);
    assert_eq!(calls[0]["namespace"], "work");
    assert_eq!(calls[0]["visible"], json!(["work"]));
}

#[tokio::test]
#[serial(config_ledger)]
async fn admitted_uncertainty_advances_a_repeat_but_stops_a_one_shot() {
    let rt = runtime(Some("lambda:creator"));
    let (registry, probe) = registry(&rt, &rt, None);
    let once = scheduled(&rt, "work", "probe.fail()", None, false).await;
    let repeat = scheduled(&rt, "work", "probe.fail()", Some("daily"), false).await;
    let summary = run_pending_events_on_registry(&rt, &registry, false)
        .await
        .unwrap();
    assert_eq!(summary.invoked, 2);
    assert_eq!(summary.indeterminate, 1);
    assert_eq!(summary.advanced, 1);
    assert_eq!(summary.retry_pending, 0);
    assert_eq!(probe.calls.lock().unwrap().len(), 2);
    let once = properties(&rt, "work", once).await;
    assert_eq!(once["status"], "failed");
    assert_eq!(once["dispatch_receipt"]["state"], "indeterminate");
    let repeated = properties(&rt, "work", repeat).await;
    assert_eq!(repeated["status"], "pending");
    assert_eq!(
        repeated["dispatch_receipt"]["error_payload"]["domain_disposition"],
        "unknown"
    );
    assert_eq!(
        run_pending_events_on_registry(&rt, &registry, false)
            .await
            .unwrap()
            .invoked,
        0
    );
}

#[tokio::test]
#[serial(config_ledger)]
async fn registry_failure_entry_uses_the_committed_depth_boundary() {
    let rt = runtime(Some("lambda:creator"));
    let (registry, _) = registry(&rt, &rt, None);
    let entry = registry
        .replay_operation("probe.deep", json!({"namespace": "work"}), identity("work"))
        .await
        .unwrap();
    assert_eq!(entry["ok"], false);
    assert_eq!(entry["domain_disposition"], "committed");
    assert_eq!(entry["error"]["domain_disposition"], "committed");
    assert_eq!(entry["error"]["code"], "result_too_deep");
    assert!(entry["error"].get("domain_result").is_none());
    let once = scheduled(&rt, "work", "probe.deep()", None, false).await;
    let summary = run_pending_events_on_registry(&rt, &registry, false)
        .await
        .unwrap();
    assert_eq!(summary.indeterminate, 1);
    assert_eq!(summary.retry_pending, 0);
    let props = properties(&rt, "work", once).await;
    assert_eq!(
        props["dispatch_receipt"]["error_payload"]["code"],
        "result_too_deep"
    );
}

#[tokio::test]
#[serial(config_ledger)]
async fn reminder_failure_uses_the_host_audit_store_and_default_mailbox_namespace() {
    let rt = runtime(Some("lambda:creator"));
    let audit = runtime(None);
    let (registry, probe) = registry(&rt, &audit, Some("comm.send"));
    let id = scheduled(&rt, "work", "unused reminder payload", None, true).await;
    let summary = run_pending_events_on_registry(&rt, &registry, false)
        .await
        .unwrap();
    assert_eq!(summary.retry_pending, 1);
    assert!(registry.event_store().is_some());
    let audit_token = audit.authorize(Namespace::parse("work").unwrap()).unwrap();
    let errors = reminder_errors(audit.events(&audit_token).unwrap()).await;
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].target_id, Some(id));
    assert_eq!(errors[0].namespace, "work");
    assert_eq!(errors[0].payload["recipient_actor"], "lambda:creator");
    assert_eq!(errors[0].outcome, khive_types::EventOutcome::Error);
    let token = rt.authorize(Namespace::parse("work").unwrap()).unwrap();
    assert!(reminder_errors(rt.events(&token).unwrap()).await.is_empty());
    assert!(probe
        .checks
        .lock()
        .unwrap()
        .contains(&("comm.send".into(), "local".into())));
}

struct Unavailable;

#[async_trait]
impl PendingEventReplay for Unavailable {
    async fn replay_operation(
        &self,
        _tool: &str,
        _args: Value,
        _identity: RequestIdentity,
    ) -> Result<Value, ReplayUnavailable> {
        Err(ReplayUnavailable {
            message: "pending-events: dispatch returned invalid JSON: fixture".into(),
            payload: Some(json!({"raw_response": "broken envelope"})),
        })
    }
    fn event_store(&self) -> Option<Arc<dyn EventStore>> {
        None
    }
}

#[tokio::test]
#[serial(config_ledger)]
async fn unavailable_host_outcome_keeps_diagnostic_payload_and_never_retries() {
    let rt = runtime(Some("lambda:creator"));
    let id = scheduled(&rt, "work", "probe.capture()", None, false).await;
    let summary = run_pending_events_with_replay(&rt, &Unavailable, false)
        .await
        .unwrap();
    assert_eq!(summary.indeterminate, 1);
    assert_eq!(summary.retry_pending, 0);
    let props = properties(&rt, "work", id).await;
    assert_eq!(props["status"], "failed");
    assert_eq!(
        props["dispatch_receipt"]["error_payload"],
        json!({"raw_response": "broken envelope"})
    );
    assert_eq!(
        props["dispatch_receipt"]["error"],
        "pending-events: dispatch returned invalid JSON: fixture"
    );
    assert_eq!(
        run_pending_events_with_replay(&rt, &Unavailable, false)
            .await
            .unwrap()
            .invoked,
        0
    );
}
