//! Real runtime create calls, carried through both registry dispatch audit paths.
use async_trait::async_trait;
use khive_gate::{Gate, GateDecision, GateError, GateRequest};
use khive_runtime::pack::{HandlerDef, PackRuntime, VerbRegistry, VerbRegistryBuilder};
use khive_runtime::runtime::NamespaceToken;
use khive_runtime::{KhiveRuntime, RuntimeError};
use khive_storage::{Event, EventFilter, EventStore, PageRequest};
use khive_types::pack::{Pack, Visibility};
use khive_types::{EventKind, EventOutcome, Namespace, VerbCategory};
use serde_json::{json, Value};
use std::sync::Arc;

struct Create(KhiveRuntime);
impl Pack for Create {
    const NAME: &'static str = "kg";
    const NOTE_KINDS: &'static [&'static str] = &["observation"];
    const ENTITY_KINDS: &'static [&'static str] = &["concept"];
    const HANDLERS: &'static [HandlerDef] = &[HandlerDef {
        name: "create",
        description: "Runtime create audit fixture",
        visibility: Visibility::Verb,
        category: VerbCategory::Commissive,
        params: &[],
    }];
}
#[async_trait]
impl PackRuntime for Create {
    fn name(&self) -> &str {
        Self::NAME
    }
    fn note_kinds(&self) -> &'static [&'static str] {
        Self::NOTE_KINDS
    }
    fn entity_kinds(&self) -> &'static [&'static str] {
        Self::ENTITY_KINDS
    }
    fn handlers(&self) -> &'static [HandlerDef] {
        Self::HANDLERS
    }
    async fn dispatch(
        &self,
        _: &str,
        params: Value,
        _: &VerbRegistry,
        token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        create(&self.0, token, &params).await
    }
}

async fn create(
    runtime: &KhiveRuntime,
    token: &NamespaceToken,
    params: &Value,
) -> Result<Value, RuntimeError> {
    let content = params["content"].as_str().unwrap();
    if params["kind"] == "note" {
        let note = runtime
            .create_note(token, "observation", None, content, None, None, vec![])
            .await?;
        Ok(json!({"id":note.id, "kind":"note"}))
    } else {
        let (entity, _) = runtime
            .create_entity_with_embedding_report(
                token,
                "concept",
                None,
                "audit fixture",
                Some(content),
                None,
                vec![],
            )
            .await?;
        Ok(json!({"id":entity.id, "kind":"entity"}))
    }
}

fn fixture(gate: Option<Arc<dyn Gate>>) -> (KhiveRuntime, VerbRegistry, Arc<dyn EventStore>) {
    let runtime = KhiveRuntime::memory().unwrap();
    let token = runtime.authorize(Namespace::local()).unwrap();
    let events = runtime.events(&token).unwrap();
    let mut builder = VerbRegistryBuilder::new();
    builder.register(Create(runtime.clone()));
    builder.with_event_store(events.clone());
    if let Some(gate) = gate {
        builder.with_gate(gate);
    }
    (runtime, builder.build().unwrap(), events)
}

async fn dispatch(
    runtime: &KhiveRuntime,
    registry: &VerbRegistry,
    params: &Value,
    intercepted: bool,
) -> Result<Value, RuntimeError> {
    if intercepted {
        registry
            .dispatch_intercepted_with_identity("create", params, None, |namespace| async move {
                let token = runtime.authorize(namespace)?;
                create(runtime, &token, params).await
            })
            .await
    } else {
        registry.dispatch("create", params.clone()).await
    }
}

async fn audit(store: &Arc<dyn EventStore>) -> Event {
    let mut rows = store
        .query_events(
            EventFilter {
                kinds: vec![EventKind::Audit],
                verbs: vec!["create".into()],
                ..Default::default()
            },
            PageRequest {
                offset: 0,
                limit: 10,
            },
        )
        .await
        .unwrap()
        .items;
    assert_eq!(rows.len(), 1);
    rows.pop().unwrap()
}

async fn record_count(runtime: &KhiveRuntime) -> usize {
    let token = runtime.authorize(Namespace::local()).unwrap();
    runtime
        .list_entities(&token, None, None, 10, 0)
        .await
        .unwrap()
        .len()
        + runtime.list_notes(&token, None, 10, 0).await.unwrap().len()
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn refused_entity_and_note_creation_record_the_policy_without_unvalidated_rule_text() {
    for intercepted in [false, true] {
        for kind in ["entity", "note"] {
            let (runtime, registry, events) = fixture(None);
            let content = format!("ghp_{}", "A".repeat(40));
            let result = dispatch(
                &runtime,
                &registry,
                &json!({"kind":kind, "content":content}),
                intercepted,
            )
            .await
            .unwrap_err();
            assert!(
                matches!(result.refusal_source(), RuntimeError::SecretDetected(matched)
                if matched.detector == "github-token")
            );
            assert_eq!(record_count(&runtime).await, 0);
            let row = audit(&events).await;
            assert_eq!(row.outcome, EventOutcome::Error);
            assert_eq!(row.payload["error_class"], "policy_refusal");
            assert_eq!(row.payload["policy"], json!({"name":"secret_gate"}));
            assert!(!row.payload.to_string().contains("ghp_"));
            assert!(row.payload["policy"].get("location").is_none());
            assert!(row.payload["policy"].get("masked").is_none());
        }
    }
}

#[derive(Debug)]
struct Deny;
impl Gate for Deny {
    fn check(&self, _: &GateRequest) -> Result<GateDecision, GateError> {
        Ok(GateDecision::deny("secret_gate github-token custom denial"))
    }
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn gate_refusals_and_successful_creates_do_not_claim_a_handler_policy() {
    for intercepted in [false, true] {
        for kind in ["entity", "note"] {
            for denied in [false, true] {
                let gate = denied.then(|| Arc::new(Deny) as Arc<dyn Gate>);
                let (runtime, registry, events) = fixture(gate);
                let result = dispatch(
                    &runtime,
                    &registry,
                    &json!({"kind":kind, "content":"ordinary fixture content"}),
                    intercepted,
                )
                .await;
                let row = audit(&events).await;
                assert!(row.payload.get("policy").is_none());
                if denied {
                    assert!(matches!(result, Err(RuntimeError::PermissionDenied { .. })));
                    assert_eq!(row.outcome, EventOutcome::Denied);
                    assert_eq!(row.payload["error_class"], "gate_refusal");
                    assert_eq!(record_count(&runtime).await, 0);
                } else {
                    assert!(result.is_ok(), "{result:?}");
                    assert_eq!(row.outcome, EventOutcome::Success);
                    assert!(row.payload.get("error_class").is_none());
                    assert_eq!(record_count(&runtime).await, 1);
                }
            }
        }
    }
}
