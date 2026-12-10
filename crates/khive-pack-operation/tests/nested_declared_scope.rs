//! A Forms read that `operation.record` or `operation.resolve` dispatches with no namespace of its
//! own, inside a call that names one, is checked by the gate with the dispatching call's scope: the
//! namespace it writes, the declared flag and the read set (ADR-007, declared verbs).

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
    async fn call(&self, verb: &str, mut params: Value) -> Value {
        params["namespace"] = json!(OFFICE);
        let identity = RequestIdentity {
            namespace: "local".to_owned(),
            actor_id: Some(ACTOR.to_owned()),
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

/// Each `nested` call the gate saw names no namespace and carries the scope of the `outer` call.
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
        let found: Vec<_> = calls.iter().filter(|call| call.verb == *verb).collect();
        assert!(
            !found.is_empty(),
            "{outer} did not dispatch {verb}: {calls:?}"
        );
        for call in found {
            assert!(call.args.get("namespace").is_none(), "{outer}: {call:?}");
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
}

#[tokio::test]
async fn forms_reads_dispatched_by_record_and_resolve_carry_the_dispatching_scope() {
    let store = Store::new();
    store
        .call(
            "forms.load",
            json!({"document": {
                "form_id":"OFFICE-FORM", "revision":"1", "title":"Office form",
                "source":{"url":"https://example.invalid/form.pdf","sha256":"1".repeat(64)},
                "terms":{"kinds":["person"],"roles":["applicant"]},
                "subjects":[{"id":"subject","kind":"person","role":"applicant"}],
                "fields":[{"name":"parcel","definition":"A field","value_type":"text"}],
                "items":[{"label":"Answer","page":1,"order":1,"item_kind":"text",
                    "about":"subject","filled_by":"subject","field":"parcel","necessity":"required"}]
            }}),
        )
        .await;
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
