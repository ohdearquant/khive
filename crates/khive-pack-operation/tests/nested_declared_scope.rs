//! A Forms read that `operation.record`, `operation.resolve`, `operation.propose` or
//! `operation.approve` dispatches with no namespace of its own, inside a call that names one, is
//! checked by the gate with the dispatching call's scope: the namespace it writes, the declared
//! flag and the read set (ADR-007, declared verbs).

use std::sync::{Arc, Mutex};

use khive_pack_forms as _;
use khive_pack_kg as _;
use khive_pack_operation::OperationPack;
use khive_runtime::{
    AllowAllGate, Gate, GateDecision, GateError, GateRequest, KhiveRuntime, PackRegistry,
    RequestIdentity, RuntimeConfig, VerbRegistry, VerbRegistryBuilder,
};
use khive_types::Pack;
use serde_json::{json, Value};

const OFFICE: &str = "declared-nested-office";
const ACTOR: &str = "declared-nested-clerk";
const APPROVER: &str = "declared-nested-approver";
const SECOND: &str = "declared-nested-second";
const GOAL: &str = "zoning permit";

#[derive(Debug, Default)]
struct Recording(Mutex<Vec<GateRequest>>);

impl Gate for Recording {
    fn check(&self, request: &GateRequest) -> Result<GateDecision, GateError> {
        self.0.lock().unwrap().push(request.clone());
        AllowAllGate.check(request)
    }
}

struct Store {
    _runtime: KhiveRuntime,
    registry: VerbRegistry,
    gate: Arc<Recording>,
}

impl Store {
    fn new() -> Self {
        let packs = vec![
            "kg".to_owned(),
            "forms".to_owned(),
            OperationPack::NAME.to_owned(),
        ];
        let runtime = KhiveRuntime::new(RuntimeConfig {
            db_path: None,
            packs: packs.clone(),
            ..RuntimeConfig::no_embeddings()
        })
        .unwrap();
        let gate = Arc::new(Recording::default());
        let mut builder = VerbRegistryBuilder::new();
        builder.with_gate(gate.clone());
        PackRegistry::register_packs(&packs, runtime.clone(), &mut builder).unwrap();
        let registry = builder.build().unwrap();
        registry
            .apply_schema_plans_with_map(&Default::default(), runtime.backend())
            .unwrap();
        runtime.install_edge_rules(registry.all_edge_rules());
        Self {
            _runtime: runtime,
            registry,
            gate,
        }
    }

    /// `verb` called by the clerk with `namespace` set to the office.
    async fn call(&self, verb: &str, params: Value) -> Value {
        self.call_as(ACTOR, verb, params).await
    }

    /// `verb` called by `actor` with `namespace` set to the office.
    async fn call_as(&self, actor: &str, verb: &str, mut params: Value) -> Value {
        params["namespace"] = json!(OFFICE);
        let identity = RequestIdentity {
            namespace: "local".to_owned(),
            actor_id: Some(actor.to_owned()),
            ..Default::default()
        };
        self.registry
            .dispatch_with_identity(verb, params, Some(identity))
            .await
            .unwrap_or_else(|error| panic!("{verb}: {error}"))
    }

    fn take(&self) -> Vec<GateRequest> {
        std::mem::take(&mut *self.gate.0.lock().unwrap())
    }
}

/// The office's form: an applicant who states the parcel.
fn office_form() -> Value {
    json!({"document": {
        "form_id":"OFFICE-FORM", "revision":"1", "title":"Office form",
        "source":{"url":"https://example.invalid/form.pdf","sha256":"1".repeat(64)},
        "terms":{"kinds":["person"],"roles":["applicant"]},
        "subjects":[{"id":"subject","kind":"person","role":"applicant"}],
        "fields":[{"name":"parcel","definition":"A field","value_type":"text"}],
        "items":[{"label":"Answer","page":1,"order":1,"item_kind":"text",
            "about":"subject","filled_by":"subject","field":"parcel","necessity":"required"}]
    }})
}

/// The `outer` call dispatched each `nested` verb naming no namespace, and every Forms read the
/// gate saw naming no namespace carries the scope of the `outer` call.
fn assert_dispatched_in_scope(calls: &[GateRequest], outer: &str, nested: &[&str]) {
    let outer_call = calls
        .iter()
        .find(|call| call.verb == outer)
        .unwrap_or_else(|| panic!("{outer}: {calls:?}"));
    assert_eq!(
        outer_call.write_namespace.as_ref().map(|ns| ns.as_str()),
        Some(OFFICE),
        "{outer_call:?}"
    );
    assert!(outer_call.context.declared_default_read, "{outer_call:?}");
    for verb in nested {
        assert!(
            calls
                .iter()
                .any(|call| call.verb == *verb && call.args.get("namespace").is_none()),
            "{outer} dispatched no {verb} naming no namespace: {calls:?}"
        );
    }
    let unnamed = calls.iter().filter(|call| {
        call.verb.as_str().starts_with("forms.") && call.args.get("namespace").is_none()
    });
    for call in unnamed {
        assert_eq!(call.namespace, outer_call.namespace, "{outer}: {call:?}");
        assert_eq!(
            call.write_namespace, outer_call.write_namespace,
            "{outer}: {call:?}"
        );
        assert_eq!(
            call.context.declared_default_read, outer_call.context.declared_default_read,
            "{outer}: {call:?}"
        );
        assert_eq!(call.read_set, outer_call.read_set, "{outer}: {call:?}");
    }
}

#[tokio::test]
async fn forms_reads_dispatched_by_record_and_resolve_carry_the_dispatching_scope() {
    let store = Store::new();
    store.call("forms.load", office_form()).await;
    let opened = store.call("operation.open", json!({})).await;
    let operation = opened["operation_id"].as_str().unwrap().to_owned();

    store.take();
    store
        .call(
            "operation.record",
            json!({"operation":operation,"items":[{"kind":"binding","key":"bind",
                "slot":"applicant","role":"applicant",
                "identity":{"kind":"person","key":"a"}}]}),
        )
        .await;
    assert_dispatched_in_scope(&store.take(), "operation.record", &["forms.terms"]);

    let resolved = store
        .call(
            "operation.resolve",
            json!({"operation":operation,"form":"OFFICE-FORM"}),
        )
        .await;
    assert_eq!(resolved["form"]["form_id"], "OFFICE-FORM", "{resolved}");
    assert_dispatched_in_scope(
        &store.take(),
        "operation.resolve",
        &["forms.subjects", "forms.terms"],
    );
}

#[tokio::test]
async fn forms_reads_dispatched_by_propose_and_approve_carry_the_dispatching_scope() {
    let store = Store::new();
    store.call("forms.load", office_form()).await;
    for document in [
        json!({"goal_list": {"version": 1, "goals": [{"term": GOAL}]}}),
        json!({"word_list": {"version": 1, "words": [{"word": "granted", "means": "reached"}]}}),
        json!({"approver_list": {"version": 1, "approvers": [
            {"actor": APPROVER, "roles": ["clerk"]}, {"actor": SECOND, "roles": ["clerk"]}]}}),
    ] {
        store
            .call("operation.define", json!({"document": document}))
            .await;
    }
    // An applicant bound, a submission stating the parcel, then the goal reached.
    let opened = store.call("operation.open", json!({"goals": [GOAL]})).await;
    let operation = opened["operation_id"].as_str().unwrap().to_owned();
    for items in [
        json!([{"kind":"binding","key":"b1","slot":"applicant","role":"applicant",
            "identity":{"kind":"person","key":"a1"},"observed_at":"2030-01-01T00:00:00Z"}]),
        json!([
            {"kind":"act","key":"a1","act_type":"submit","by":"applicant",
                "observed_at":"2030-01-02T00:00:00Z","change":"c1"},
            {"kind":"fact","key":"f1","field":"parcel","value":"17",
                "observed_at":"2030-01-02T00:00:00Z","change":"c1"},
        ]),
        json!([{"kind":"observation","key":"o1","word":"granted","producer":"registry",
            "observed_at":"2030-01-03T00:00:00Z"}]),
    ] {
        store
            .call(
                "operation.record",
                json!({"operation": operation, "items": items}),
            )
            .await;
    }
    let traces = store.call("operation.traces", json!({"goal": GOAL})).await;
    let trace = traces["groups"][0]["key"]
        .as_str()
        .unwrap_or_else(|| panic!("a group in {traces}"))
        .to_owned();

    // propose reads the field its step names and the role its slot names.
    store.take();
    let proposed = store
        .call(
            "operation.propose",
            json!({"goal": GOAL, "trace": trace, "type": "permit-filing",
                "approvers": {"slot:applicant": ["clerk"], "outcome": ["clerk"]}}),
        )
        .await;
    let proposal = proposed["proposal"]
        .as_str()
        .unwrap_or_else(|| panic!("proposal id in {proposed}"))
        .to_owned();
    assert_dispatched_in_scope(
        &store.take(),
        "operation.propose",
        &["forms.neighbourhood", "forms.terms"],
    );

    // approve reads the candidate's field and role; the approval that publishes also reads the
    // field to write the type's graph.
    let contract = store
        .call("operation.contract", json!({"proposal": proposal}))
        .await;
    let approving = |part: &str| {
        let digest = contract["parts"]
            .as_array()
            .and_then(|parts| parts.iter().find(|held| held["part"] == part))
            .unwrap_or_else(|| panic!("part {part} in {contract}"))["digest"]
            .clone();
        json!({"type": "permit-filing", "version": 1, "part": part, "part_digest": digest,
            "role": "clerk", "proposal": proposal})
    };
    store.take();
    let first = store
        .call_as(APPROVER, "operation.approve", approving("outcome"))
        .await;
    assert_eq!(first["published"], Value::Null, "{first}");
    let unpublished = store.take();
    assert_dispatched_in_scope(
        &unpublished,
        "operation.approve",
        &["forms.neighbourhood", "forms.terms"],
    );
    let second = store
        .call_as(SECOND, "operation.approve", approving("slot:applicant"))
        .await;
    assert!(!second["published"].is_null(), "{second}");
    let publishing = store.take();
    assert_dispatched_in_scope(
        &publishing,
        "operation.approve",
        &["forms.neighbourhood", "forms.terms"],
    );
    let neighbourhoods = |calls: &[GateRequest]| {
        calls
            .iter()
            .filter(|call| call.verb == "forms.neighbourhood")
            .count()
    };
    assert!(
        neighbourhoods(&publishing) > neighbourhoods(&unpublished),
        "{publishing:?}"
    );
}
