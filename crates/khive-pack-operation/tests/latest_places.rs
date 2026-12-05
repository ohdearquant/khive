//! A15.11: current form revisions govern places, including an omitted current line.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use khive_pack_forms as _;
use khive_pack_kg as _;
use khive_pack_operation::OperationPack;
use khive_runtime::{
    AllowAllGate, Gate, GateDecision, GateError, GateRequest, KhiveRuntime, Namespace,
    PackRegistry, RequestIdentity, RuntimeConfig, VerbRegistry, VerbRegistryBuilder,
};
use khive_types::Pack;
use serde_json::{json, Value};

const TYPES: &str = "latest-place-types";
const ROOT: &str = "permit reference";
const MIDDLE: &str = "permit number";
const CHILD: &str = "local permit number";

#[derive(Debug, Default)]
struct SubjectsGate {
    calls: Mutex<Vec<Value>>,
    refuse_current: AtomicBool,
}

impl Gate for SubjectsGate {
    fn check(&self, request: &GateRequest) -> Result<GateDecision, GateError> {
        if request.verb == "forms.subjects" {
            self.calls.lock().unwrap().push(request.args.clone());
            if self.refuse_current.load(Ordering::Relaxed) && request.args.get("revision").is_none()
            {
                return Ok(GateDecision::Deny {
                    reason: "current revision lookup deliberately unavailable".to_owned(),
                });
            }
        }
        AllowAllGate.check(request)
    }
}

struct Store {
    registry: VerbRegistry,
    runtime: KhiveRuntime,
    gate: Arc<SubjectsGate>,
}

impl Store {
    fn new() -> Self {
        let packs = vec!["kg".into(), "forms".into(), OperationPack::NAME.into()];
        let runtime = KhiveRuntime::new(RuntimeConfig {
            db_path: None,
            packs: packs.clone(),
            actor_id: Some("latest-place-reader".into()),
            ..RuntimeConfig::no_embeddings()
        })
        .unwrap();
        let gate = Arc::new(SubjectsGate::default());
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some("latest-place-reader".into()));
        builder.with_gate(gate.clone());
        PackRegistry::register_packs(&packs, runtime.clone(), &mut builder).unwrap();
        let registry = builder.build().unwrap();
        registry
            .apply_schema_plans_with_map(&Default::default(), runtime.backend())
            .unwrap();
        runtime.install_edge_rules(registry.all_edge_rules());
        Self {
            registry,
            runtime,
            gate,
        }
    }

    async fn dispatch(&self, verb: &str, mut args: Value) -> Result<Value, String> {
        let publish = verb.starts_with("forms.") || verb == "operation.define";
        if publish {
            args["namespace"] = json!(TYPES);
        }
        self.registry
            .dispatch_with_identity(
                verb,
                args,
                Some(RequestIdentity {
                    namespace: if publish { TYPES } else { "local" }.into(),
                    actor_id: Some("latest-place-reader".into()),
                    visible_namespaces: vec![TYPES.into()],
                    ..Default::default()
                }),
            )
            .await
            .map_err(|e| e.to_string())
    }

    async fn call(&self, verb: &str, args: Value) -> Value {
        self.dispatch(verb, args.clone())
            .await
            .unwrap_or_else(|e| panic!("{verb} {args}: {e}"))
    }

    async fn load(&self, document: Value, created_at: i64) {
        let form = document["form_id"].clone();
        let revision = document["revision"].clone();
        let loaded = self.call("forms.load", json!({"document": document})).await;
        assert_eq!(loaded["loaded"], true, "{loaded}");
        let declared = self
            .call("forms.subjects", json!({"form":form,"revision":revision}))
            .await;
        let token = self
            .runtime
            .authorize(Namespace::parse(TYPES).unwrap())
            .unwrap();
        let entities = self.runtime.entities(&token).unwrap();
        let id = declared["form"]["id"].as_str().unwrap().parse().unwrap();
        let mut entity = entities.get_entity(id).await.unwrap().unwrap();
        entity.created_at = created_at;
        entities.upsert_entity(entity).await.unwrap();
        assert_eq!(
            entities.get_entity(id).await.unwrap().unwrap().created_at,
            created_at
        );
    }

    async fn open(&self, order: &[&str]) -> String {
        let mut document = json!({"operation_types":[{
            "id":"lookup","version":1,
            "slots":[{"name":"holder","kind":"person","role":"holder"}],
            "steps":[{"name":"renew","by":"holder","outcome":true,
                "requires":[{"field":CHILD,"value_type":"identifier","slot":"holder"}]}]
        }]});
        if !order.is_empty() {
            document["source_order"] = json!({"version":1,"places":order});
        }
        self.call("operation.define", json!({"document":document}))
            .await;
        let opened = self
            .call(
                "operation.open",
                json!({"type":"lookup","observed_at":"2000-01-01T00:00:00Z"}),
            )
            .await;
        let operation = opened["operation_id"].as_str().unwrap().to_owned();
        self.call(
            "operation.record",
            json!({"operation":operation,"items":[{
                "kind":"binding","key":"holder","slot":"holder",
                "identity":{"kind":"person","key":"h1"},"observed_at":"2000-01-01T00:00:00Z"
            }]}),
        )
        .await;
        operation
    }

    async fn frontier(&self, operation: &str, extra: Value) -> Value {
        let mut args = json!({"operation":operation});
        args.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        self.call("operation.frontier", args).await
    }
}

fn form(id: &str, revision: &str, document_type: &str, lines: &[&str]) -> Value {
    let items: Vec<Value> = lines
        .iter()
        .enumerate()
        .map(|(i, field)| {
            json!({
                "label":format!("{field} of holder"),"page":1,"order":i+1,
                "item_kind":"text","relation":"states","about":"holder","field":field
            })
        })
        .collect();
    json!({
        "form_id":id,"revision":revision,"title":format!("Record {id}"),
        "source":{"url":format!("https://forms.example/{id}/{revision}.pdf"),"sha256":"a".repeat(64)},
        "document_type":{"id":document_type,"name":document_type,"system":true},
        "terms":{"kinds":["person"],"roles":["holder","witness"]},
        "subjects":[{"id":"holder","kind":"person","role":"holder"}],
        "fields":[
            {"name":ROOT,"definition":"Any reference assigned to a permit.","value_type":"identifier"},
            {"name":MIDDLE,"definition":"A registry number assigned to a permit.","value_type":"identifier","narrows":ROOT},
            {"name":CHILD,"definition":"A local registry number assigned to a permit.","value_type":"identifier","narrows":MIDDLE}
        ],"items":items
    })
}

fn missing(reply: &Value) -> &Value {
    let rows: Vec<&Value> = reply["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["kind"] == "input_missing")
        .collect();
    assert_eq!(rows.len(), 1, "{reply}");
    assert_eq!(rows[0]["field"], CHILD);
    assert_eq!(rows[0]["slot"], "holder");
    assert_eq!(rows[0]["identity"], json!({"kind":"person","key":"h1"}));
    rows[0]
}

fn place(document_type: &str, form: &str, revision: &str) -> Value {
    json!({"document_type":document_type,"system":true,"lines":[{
        "form":form,"revision":revision,"subject":"holder"
    }]})
}

#[tokio::test]
async fn current_selection_uses_creation_time_then_revision_tie_not_largest_label_alone() {
    let store = Store::new();
    store.load(form("A", "z", "archive", &[CHILD]), 100).await;
    store.load(form("A", "a", "archive", &[CHILD]), 100).await;
    let operation = store.open(&[]).await;
    let tied = store.frontier(&operation, json!({})).await;
    assert_eq!(
        missing(&tied)["places"],
        json!([place("archive", "A", "z")])
    );
    assert_eq!(tied["form_revisions"], json!([{"form":"A","revision":"z"}]));

    // A later stored creation time wins even when its label sorts earlier.
    let declared = store
        .call("forms.subjects", json!({"form":"A","revision":"a"}))
        .await;
    let token = store
        .runtime
        .authorize(Namespace::parse(TYPES).unwrap())
        .unwrap();
    let entities = store.runtime.entities(&token).unwrap();
    let id = declared["form"]["id"].as_str().unwrap().parse().unwrap();
    let mut newer = entities.get_entity(id).await.unwrap().unwrap();
    newer.created_at = 200;
    entities.upsert_entity(newer).await.unwrap();
    assert_eq!(
        entities.get_entity(id).await.unwrap().unwrap().created_at,
        200
    );
    let current = store.frontier(&operation, json!({})).await;
    assert_eq!(
        missing(&current)["places"],
        json!([place("archive", "A", "a")])
    );
    assert_eq!(
        current["form_revisions"],
        json!([{"form":"A","revision":"a"}])
    );
}

#[tokio::test]
async fn an_omitted_current_line_has_no_fallback_and_an_old_reload_does_not_resurrect_it() {
    let store = Store::new();
    let old = form("A", "old", "archive", &[CHILD]);
    store.load(old.clone(), 100).await;
    store.load(form("A", "new", "archive", &[]), 200).await;
    store.load(form("B", "1", "beta", &[CHILD]), 100).await;
    store.load(form("Z", "1", "zeta", &[CHILD]), 100).await;
    let operation = store.open(&["zeta", "beta", "archive"]).await;
    store.gate.calls.lock().unwrap().clear();
    let first = store.frontier(&operation, json!({})).await;
    assert_eq!(
        missing(&first)["places"],
        json!([place("zeta", "Z", "1"), place("beta", "B", "1")])
    );
    assert_eq!(first["source_order"]["version"], 1);
    assert_eq!(
        first["form_revisions"],
        json!([
            {"form":"A","revision":"new"},{"form":"B","revision":"1"},{"form":"Z","revision":"1"}
        ])
    );
    let calls = store.gate.calls.lock().unwrap().clone();
    assert_eq!(
        calls.len(),
        3,
        "one current subjects lookup per candidate form: {calls:?}"
    );
    assert!(
        calls.iter().all(|args| args.get("revision").is_none()),
        "{calls:?}"
    );
    store.call("forms.load", json!({"document":old})).await;
    let after_reload = store.frontier(&operation, json!({})).await;
    assert_eq!(missing(&after_reload), missing(&first));
    assert_eq!(after_reload["form_revisions"], first["form_revisions"]);
    let history = store
        .call("forms.subjects", json!({"form":"A","revision":"old"}))
        .await;
    assert_eq!(history["form"]["revision"], "old");
    let lines = store
        .call("forms.neighbourhood", json!({"node":CHILD}))
        .await;
    assert!(
        lines["stated_by"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["form"] == "A" && row["revision"] == "old"),
        "historical graph line retained: {lines}"
    );
}

#[tokio::test]
async fn omitted_stating_lines_are_filtered_at_every_broader_depth() {
    let store = Store::new();
    store
        .load(form("A", "old", "archive", &[CHILD, MIDDLE, ROOT]), 100)
        .await;
    store.load(form("A", "new", "archive", &[]), 200).await;
    store
        .load(form("B", "1", "ledger", &[MIDDLE, ROOT]), 100)
        .await;
    let operation = store.open(&[]).await;
    store.gate.calls.lock().unwrap().clear();
    let reply = store.frontier(&operation, json!({})).await;
    assert_eq!(missing(&reply)["places"], json!([]));
    let partial: Vec<Value> = [MIDDLE, ROOT]
        .into_iter()
        .map(|field| {
            json!({
                "form":"B","revision":"1","subject":"holder","stated":field,"required":CHILD,
                "document_type":"ledger","system":true
            })
        })
        .collect();
    assert_eq!(missing(&reply)["stated_in_part"], json!(partial));
    assert_eq!(
        reply["form_revisions"],
        json!([{"form":"A","revision":"new"},{"form":"B","revision":"1"}])
    );
    assert_eq!(
        store.gate.calls.lock().unwrap().len(),
        2,
        "reuse current subjects across all depths"
    );
}

#[tokio::test]
async fn current_subject_slot_resolution_cannot_borrow_the_old_revision_subject() {
    let store = Store::new();
    store.load(form("A", "old", "archive", &[CHILD]), 100).await;
    let mut changed = form("A", "new", "archive", &[CHILD]);
    changed["subjects"][0]["role"] = json!("witness");
    store.load(changed, 200).await;
    store.load(form("B", "1", "registry", &[CHILD]), 100).await;
    let operation = store.open(&[]).await;
    let reply = store.frontier(&operation, json!({})).await;
    assert_eq!(
        missing(&reply)["places"],
        json!([place("registry", "B", "1")])
    );
    assert_eq!(
        reply["form_revisions"],
        json!([{"form":"A","revision":"new"},{"form":"B","revision":"1"}])
    );
}

#[tokio::test]
async fn historical_named_document_does_not_pin_current_places_for_either_read_basis() {
    let store = Store::new();
    store.load(form("A", "old", "archive", &[CHILD]), 100).await;
    // The current form was created after the observed operation cutoff below.
    store
        .load(form("A", "new", "archive", &[]), 2_000_000_000_000_000)
        .await;
    store.load(form("B", "1", "archive", &[CHILD]), 100).await;
    let operation = store.open(&[]).await;
    assert_eq!(
        missing(&store.frontier(&operation, json!({})).await)["places"],
        json!([place("archive", "B", "1")])
    );
    store
        .call(
            "operation.record",
            json!({"operation":operation,"items":[{
                "kind":"document","key":"historical-document","document_type":"archive",
                "form":"A","revision":"old","reference":"archive-ref","digest":format!("sha256:{}", "3".repeat(64)),
                "observed_at":"2000-01-01T01:00:00Z"
            }]}),
        )
        .await;
    for (basis, as_of) in [
        ("observed", "2001-01-01T00:00:00Z"),
        ("recorded", "2100-01-01T00:00:00Z"),
    ] {
        let reply = store
            .frontier(&operation, json!({"basis":basis,"as_of":as_of}))
            .await;
        assert_eq!(reply["basis"], basis);
        assert_eq!(missing(&reply)["places"], json!([]), "{reply}");
        assert_eq!(
            reply["form_revisions"],
            json!([{"form":"A","revision":"new"}]),
            "{reply}"
        );
    }
    let exported = store.call("operation.export_records", json!({})).await;
    let records = exported["operations"][0]["records"].as_array().unwrap();
    let historical = records
        .iter()
        .find(|record| record["caller_key"] == "historical-document")
        .unwrap();
    assert_eq!(historical["payload"]["form"], "A");
    assert_eq!(historical["payload"]["revision"], "old");
    let explicit = store
        .call("forms.subjects", json!({"form":"A","revision":"old"}))
        .await;
    assert_eq!(explicit["form"]["revision"], "old");
}

#[tokio::test]
async fn a_failed_current_subjects_lookup_refuses_instead_of_using_historical_lines() {
    let store = Store::new();
    store.load(form("A", "old", "archive", &[CHILD]), 100).await;
    store.load(form("A", "new", "archive", &[]), 200).await;
    let operation = store.open(&[]).await;
    store.gate.refuse_current.store(true, Ordering::Relaxed);
    let error = store
        .dispatch("operation.frontier", json!({"operation":operation}))
        .await
        .unwrap_err();
    assert!(
        error.contains("current revision lookup deliberately unavailable"),
        "{error}"
    );
    store.gate.refuse_current.store(false, Ordering::Relaxed);
    let control = store.frontier(&operation, json!({})).await;
    assert_eq!(missing(&control)["places"], json!([]));
    assert_eq!(
        control["form_revisions"],
        json!([{"form":"A","revision":"new"}])
    );
}
