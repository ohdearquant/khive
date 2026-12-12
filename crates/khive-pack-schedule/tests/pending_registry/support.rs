use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::{Duration, Utc};
use khive_pack_comm::CommPack;
use khive_pack_kg::KgPack;
use khive_pack_schedule::{SchedulePack, CREATOR_PROVENANCE_MARKER_V1, CREATOR_PROVENANCE_VERB};
use khive_runtime::{
    AuditObligationFailure, Gate, GateDecision, GateError, GateRequest, KhiveRuntime, Namespace,
    NamespaceToken, PackRuntime, RuntimeConfig, RuntimeError, VerbRegistry, VerbRegistryBuilder,
};
use khive_storage::{Event, EventFilter, EventStore, PageRequest};
use khive_types::{EventKind, HandlerDef, Pack, SubstrateKind, VerbCategory, Visibility};
use serde_json::{json, Value};
use uuid::Uuid;

#[derive(Debug, Default)]
pub struct Probe {
    pub calls: Mutex<Vec<Value>>,
    pub checks: Mutex<Vec<(String, String)>>,
    pub denied: Option<&'static str>,
}

impl Gate for Probe {
    fn check(&self, request: &GateRequest) -> Result<GateDecision, GateError> {
        self.checks
            .lock()
            .unwrap()
            .push((request.verb.clone(), request.namespace.to_string()));
        Ok(if self.denied == Some(request.verb.as_str()) {
            GateDecision::deny("scheduled operation denied by fixture policy")
        } else {
            GateDecision::allow()
        })
    }
}

struct ProbePack {
    runtime: KhiveRuntime,
    probe: Arc<Probe>,
}

impl Pack for ProbePack {
    const NAME: &'static str = "probe";
    const NOTE_KINDS: &'static [&'static str] = &[];
    const ENTITY_KINDS: &'static [&'static str] = &[];
    const HANDLERS: &'static [HandlerDef] = &[
        HandlerDef {
            name: "probe.capture",
            description: "capture replay identity",
            visibility: Visibility::Verb,
            category: VerbCategory::Assertive,
            params: &[],
        },
        HandlerDef {
            name: "probe.fail",
            description: "return an admitted failure",
            visibility: Visibility::Verb,
            category: VerbCategory::Assertive,
            params: &[],
        },
        HandlerDef {
            name: "probe.deep",
            description: "commit then return a deep obligation failure",
            visibility: Visibility::Verb,
            category: VerbCategory::Assertive,
            params: &[],
        },
        HandlerDef {
            name: "probe.hidden",
            description: "private replay probe",
            visibility: Visibility::Subhandler,
            category: VerbCategory::Assertive,
            params: &[],
        },
    ];
}

#[async_trait]
impl PackRuntime for ProbePack {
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
        verb: &str,
        args: Value,
        _registry: &VerbRegistry,
        token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        let captured = json!({
            "verb": verb, "args": args, "namespace": token.namespace().as_str(),
            "actor_id": (!token.actor().is_anonymous()).then(|| token.actor().id.clone()),
            "visible": token.visible_namespaces().iter().map(|n| n.as_str()).collect::<Vec<_>>()
        });
        self.probe.calls.lock().unwrap().push(captured.clone());
        if verb == "probe.fail" {
            return Err(RuntimeError::Internal(
                "admitted handler outcome unavailable".into(),
            ));
        }
        let note = self
            .runtime
            .create_note(
                token,
                "observation",
                None,
                "replayed probe marker",
                None,
                None,
                vec![],
            )
            .await?;
        if verb == "probe.deep" {
            let mut domain_result = json!({"id": note.id});
            for _ in 0..khive_runtime::daemon::ERROR_DETAIL_NESTING_DEPTH_LIMIT + 1 {
                domain_result = Value::Array(vec![domain_result]);
            }
            // The marker above really committed; attach this operation's
            // explicit proof so the registry does not guess from an error name.
            return Err(RuntimeError::BatchWrite {
                context: Box::new(khive_runtime::error::BatchWriteContext {
                    disposition: khive_runtime::DomainDisposition::Committed,
                    admission: None,
                    source: Box::new(RuntimeError::AuditObligation {
                        failure: Box::new(AuditObligationFailure::new(
                            verb,
                            khive_runtime::audit_batch::AuditTerminalReason::StoreFailure,
                        )),
                        domain_result,
                    }),
                }),
            });
        }
        Ok(captured)
    }
}

pub fn runtime(actor: Option<&str>) -> KhiveRuntime {
    let rt = KhiveRuntime::new(RuntimeConfig {
        db_path: None,
        actor_id: actor.map(str::to_string),
        embedding_model: None,
        additional_embedding_models: vec![],
        ..RuntimeConfig::default()
    })
    .unwrap();
    assert!(!rt.backend().is_file_backed());
    rt
}

pub fn registry(
    rt: &KhiveRuntime,
    audit: &KhiveRuntime,
    denied: Option<&'static str>,
) -> (VerbRegistry, Arc<Probe>) {
    let probe = Arc::new(Probe {
        denied,
        ..Probe::default()
    });
    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(rt.clone()));
    builder.register(SchedulePack::new(rt.clone()));
    builder.register(CommPack::new(rt.clone()));
    builder.register(ProbePack {
        runtime: rt.clone(),
        probe: probe.clone(),
    });
    builder.with_actor_id(Some("lambda:daemon".into()));
    builder.with_default_namespace("daemon");
    builder.with_visible_namespaces(vec![Namespace::parse("private").unwrap()]);
    builder.with_owned_namespaces(vec![Namespace::parse("private").unwrap()]);
    builder.with_gate(probe.clone());
    builder.with_runtime_event_store(audit).unwrap();
    (builder.build().unwrap(), probe)
}

pub async fn scheduled(
    rt: &KhiveRuntime,
    namespace: &str,
    action: &str,
    repeat: Option<&str>,
    reminder: bool,
) -> Uuid {
    let token = rt.authorize(Namespace::parse(namespace).unwrap()).unwrap();
    let event_type = if reminder { "remind" } else { "schedule" };
    let note = rt
        .create_note(
            &token,
            "scheduled_event",
            None,
            "scheduled fixture",
            None,
            Some(json!({
                "trigger_at": (Utc::now() - Duration::seconds(5)).to_rfc3339(),
                "repeat": repeat, "status": "pending", "event_type": event_type,
                "created_by_actor": "lambda:forged-display-only", "payload": action,
                "fired_at": null, "cancelled_at": null
            })),
            vec![],
        )
        .await
        .unwrap();
    rt.events(&token)
        .unwrap()
        .append_event(
            Event::new(
                namespace,
                CREATOR_PROVENANCE_VERB,
                EventKind::Audit,
                SubstrateKind::Note,
                format!("{}:{}", token.actor().kind, token.actor().id),
            )
            .with_target(note.id)
            .with_payload(
                json!({"provenance": CREATOR_PROVENANCE_MARKER_V1, "event_type": event_type}),
            ),
        )
        .await
        .unwrap();
    note.id
}

pub async fn properties(rt: &KhiveRuntime, namespace: &str, id: Uuid) -> Value {
    let token = rt.authorize(Namespace::parse(namespace).unwrap()).unwrap();
    rt.notes(&token)
        .unwrap()
        .get_note(id)
        .await
        .unwrap()
        .unwrap()
        .properties
        .unwrap()
}

pub async fn reminder_errors(store: Arc<dyn EventStore>) -> Vec<Event> {
    store
        .query_events(
            EventFilter {
                verbs: vec!["schedule.remind.fire".into()],
                ..Default::default()
            },
            PageRequest {
                limit: 20,
                offset: 0,
            },
        )
        .await
        .unwrap()
        .items
}
