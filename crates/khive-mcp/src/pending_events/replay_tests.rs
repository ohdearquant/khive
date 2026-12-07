use std::sync::{Arc, Mutex};

use chrono::{Duration, Utc};
use khive_pack_kg::KgPack;
use khive_pack_schedule::pending_events::{run_pending_events_on_registry, PendingEventReplay};
use khive_pack_schedule::SchedulePack;
use khive_runtime::audit_batch::AuditTerminalReason;
use khive_runtime::error::BatchWriteContext;
use khive_runtime::{
    AllowAllGate, AuditObligationFailure, DomainDisposition, KhiveRuntime, Namespace,
    NamespaceToken, PackRuntime, RequestIdentity, RuntimeConfig, RuntimeError, VerbRegistry,
    VerbRegistryBuilder,
};
use khive_types::{HandlerDef, Pack, VerbCategory, Visibility};
use serde_json::{json, Value};
use uuid::Uuid;

use super::run_pending_events_on;
use crate::server::KhiveMcpServer;

const VERB: &str = "test.committed_schedule_result";

struct CommittedFailurePack {
    runtime: KhiveRuntime,
    writes: Arc<Mutex<Vec<Uuid>>>,
}

impl Pack for CommittedFailurePack {
    const NAME: &'static str = "test";
    const NOTE_KINDS: &'static [&'static str] = &[];
    const ENTITY_KINDS: &'static [&'static str] = &[];
    const HANDLERS: &'static [HandlerDef] = &[HandlerDef {
        name: VERB,
        description: "Commit a note and report a bounded obligation failure",
        category: VerbCategory::Assertive,
        visibility: Visibility::Verb,
        params: &[],
    }];
}

#[async_trait::async_trait]
impl PackRuntime for CommittedFailurePack {
    khive_runtime::pack_runtime_metadata!();

    async fn dispatch(
        &self,
        _: &str,
        _: Value,
        _: &VerbRegistry,
        token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        let written = self
            .runtime
            .create_note(
                token,
                "observation",
                None,
                "scheduled invocation committed",
                None,
                None,
                vec![],
            )
            .await?;
        self.writes.lock().expect("write log").push(written.id);
        let mut result = Value::Bool(true);
        for _ in 0..=khive_runtime::daemon::ERROR_DETAIL_NESTING_DEPTH_LIMIT {
            result = Value::Array(vec![result]);
        }
        Err(RuntimeError::BatchWrite {
            context: Box::new(BatchWriteContext {
                source: Box::new(RuntimeError::AuditObligation {
                    failure: Box::new(AuditObligationFailure::new(
                        VERB,
                        AuditTerminalReason::StoreFailure,
                    )),
                    domain_result: result,
                }),
                disposition: DomainDisposition::Committed,
                admission: None,
            }),
        })
    }
}

async fn run_committed_replay_case(via_mcp: bool) -> (Vec<u8>, Vec<Value>) {
    let rt = KhiveRuntime::new(RuntimeConfig {
        db_path: None,
        actor_id: None,
        packs: vec!["schedule".into()],
        ..RuntimeConfig::no_embeddings()
    })
    .expect("schedule runtime");
    let token = rt.authorize(Namespace::local()).expect("local token");
    let writes = Arc::new(Mutex::new(Vec::new()));
    let mut builder = VerbRegistryBuilder::new();
    builder.with_default_namespace("local");
    builder.with_gate(Arc::new(AllowAllGate));
    builder.register(KgPack::new(rt.clone()));
    builder.register(SchedulePack::new(rt.clone()));
    builder.register(CommittedFailurePack {
        runtime: rt.clone(),
        writes: Arc::clone(&writes),
    });
    let registry = builder.build().expect("fixture registry");
    let mut ids = Vec::new();
    let store = rt.notes(&token).expect("note store");
    for repeat in [None, Some("daily")] {
        let created = registry
            .dispatch(
                "schedule.schedule",
                json!({
                    "at": (Utc::now() + Duration::seconds(60)).to_rfc3339(),
                    "action": format!("{VERB}()"),
                    "repeat": repeat,
                }),
            )
            .await
            .expect("schedule authored fixture action");
        let id = created["full_id"]
            .as_str()
            .expect("event id")
            .parse()
            .unwrap();
        let mut props = store
            .get_note(id)
            .await
            .expect("created event read")
            .expect("created event")
            .properties
            .expect("event properties");
        props["trigger_at"] = json!((Utc::now() - Duration::seconds(1)).to_rfc3339());
        assert!(store
            .update_note_properties(id, Some(props), Utc::now().timestamp_micros())
            .await
            .expect("make fixture due"));
        ids.push(id);
    }

    let identity = RequestIdentity {
        namespace: "local".into(),
        process_ref: khive_runtime::process_ref_from_env(),
        ..Default::default()
    };
    let args = json!({"namespace":"local"});
    let (mut failure, summary) = if via_mcp {
        let server = KhiveMcpServer::from_registry(registry);
        let failure = server.replay_operation(VERB, args, identity).await.unwrap();
        let summary = run_pending_events_on(&rt, &server, false).await.unwrap();
        (failure, summary)
    } else {
        let failure = registry
            .replay_operation(VERB, args, identity)
            .await
            .unwrap();
        let summary = run_pending_events_on_registry(&rt, &registry, false)
            .await
            .unwrap();
        (failure, summary)
    };

    assert_eq!(failure["ok"], false);
    assert_eq!(failure["domain_disposition"], "committed");
    assert_eq!(failure["error"]["code"], "result_too_deep");
    assert!(failure["error"].get("domain_result").is_none());
    assert_eq!(summary.invoked, 2);
    assert_eq!(summary.advanced, 1);
    assert_eq!(summary.indeterminate, 1);
    assert_eq!(summary.retry_pending, 0);

    let committed = writes.lock().expect("write log").clone();
    assert_eq!(
        committed.len(),
        3,
        "direct replay and both occurrences commit once"
    );
    for id in committed {
        assert!(
            store.get_note(id).await.unwrap().is_some(),
            "committed note {id}"
        );
    }
    let mut expected_payload = failure["error"].clone();
    expected_payload["entry_domain_disposition"] = failure["domain_disposition"].clone();
    let mut completions = Vec::new();
    for (id, status, receipt_state) in [
        (ids[0], "failed", "indeterminate"),
        (ids[1], "pending", "failed"),
    ] {
        let event = store.get_note(id).await.unwrap().unwrap();
        let props = event.properties.unwrap();
        let receipt = &props["dispatch_receipt"];
        assert_eq!(props["status"], status);
        assert_eq!(receipt["state"], receipt_state);
        assert_eq!(receipt["error_payload"], expected_payload);
        completions.push(json!({"status":status,"receipt_state":receipt_state,
            "error_payload":receipt["error_payload"]}));
    }

    let usage = failure
        .as_object_mut()
        .expect("failure entry object")
        .remove("usage");
    assert_eq!(usage, via_mcp.then(|| json!({"event_rows": 1})));

    (
        serde_json::to_vec(&failure).expect("bounded failure entry"),
        completions,
    )
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn server_and_registry_replay_agree_on_committed_deep_failure_and_completion() {
    let mcp = run_committed_replay_case(true).await;
    let registry = run_committed_replay_case(false).await;
    assert_eq!(mcp, registry);
}
