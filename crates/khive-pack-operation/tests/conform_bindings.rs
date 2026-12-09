//! Binding and act placement when an operation is read against another version.

use khive_pack_operation::OperationPack;
use khive_runtime::{
    KhiveRuntime, PackRegistry, RequestIdentity, RuntimeConfig, VerbRegistry, VerbRegistryBuilder,
};
use khive_types::Pack;
use serde_json::{json, Value};

use khive_pack_forms as _;
use khive_pack_kg as _;

const LOCAL: &str = "local";
const TYPES: &str = "conform-binding-types";
const D0: &str = "2001-01-01T00:00:00Z";
const D1: &str = "2001-01-02T00:00:00Z";
const D2: &str = "2001-01-03T00:00:00Z";

struct Store {
    _runtime: KhiveRuntime,
    registry: VerbRegistry,
}

impl Store {
    async fn new() -> Self {
        let packs = vec![
            "kg".to_owned(),
            "forms".to_owned(),
            OperationPack::NAME.to_owned(),
        ];
        let runtime = KhiveRuntime::new(RuntimeConfig {
            db_path: None,
            packs: packs.clone(),
            actor_id: Some("reader".into()),
            ..RuntimeConfig::no_embeddings()
        })
        .expect("in-memory runtime");
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some("reader".into()));
        PackRegistry::register_packs(&packs, runtime.clone(), &mut builder).expect("packs");
        let registry = builder.build().expect("registry");
        registry
            .apply_schema_plans_with_map(&Default::default(), runtime.backend())
            .expect("schema");
        runtime.install_edge_rules(registry.all_edge_rules());
        let store = Self {
            _runtime: runtime,
            registry,
        };
        for namespace in [LOCAL, TYPES] {
            store.call(namespace, "forms.load", json!({"namespace": namespace, "document": {
                "form_id": "BINDING-TERMS", "revision": "r1", "title": "Binding terms",
                "source": {"url": "https://forms.example/terms.pdf", "sha256": "2".repeat(64)},
                "terms": {"kinds": ["person", "organisation"], "roles": ["clerk", "applicant"]},
                "fields": [], "items": []
            }})).await;
        }
        store
    }

    async fn call(&self, namespace: &str, verb: &str, params: Value) -> Value {
        let other = if namespace == LOCAL { TYPES } else { LOCAL };
        let shown = params.to_string();
        self.registry
            .dispatch_with_identity(
                verb,
                params,
                Some(RequestIdentity {
                    namespace: namespace.into(),
                    actor_id: Some("reader".into()),
                    visible_namespaces: vec![other.into()],
                    ..Default::default()
                }),
            )
            .await
            .unwrap_or_else(|error| panic!("{verb} {shown}: {error}"))
    }

    async fn define(&self, definition: Value) {
        self.call(
            TYPES,
            "operation.define",
            json!({"namespace": TYPES,
            "document": {"operation_types": [definition]}}),
        )
        .await;
    }

    async fn open(&self) -> String {
        self.call(LOCAL, "operation.open", json!({"observed_at": D0}))
            .await["operation_id"]
            .as_str()
            .expect("operation id")
            .to_owned()
    }

    async fn record(&self, operation: &str, items: Value) {
        self.call(
            LOCAL,
            "operation.record",
            json!({"operation": operation, "items": items}),
        )
        .await;
    }

    async fn conform(&self, operation: &str, type_id: &str) -> Value {
        self.call(
            LOCAL,
            "operation.conform",
            json!({"operation": operation,
            "type": type_id, "version": 1}),
        )
        .await
    }
}

fn departures<'a>(read: &'a Value, kind: &str) -> Vec<&'a Value> {
    read["departures"]
        .as_array()
        .expect("departures")
        .iter()
        .filter(|item| item["kind"] == kind)
        .collect()
}

#[tokio::test]
async fn a_binding_does_not_cross_to_a_same_named_slot_with_a_different_role() {
    let store = Store::new().await;
    for (id, role) in [("clerk-case", "clerk"), ("applicant-case", "applicant")] {
        store
            .define(json!({"id": id, "version": 1,
            "slots": [{"name": "office", "kind": "person", "role": role,
                "required": true, "repeats": true}],
            "steps": [{"name": "sign", "by": "office", "outcome": true}]}))
            .await;
    }
    store
        .define(json!({"id": "qualified-case", "version": 1,
        "slots": [{"name": "office", "kind": "person", "role": "applicant",
            "qualifier": "lead", "required": true, "repeats": true}],
        "steps": [{"name": "sign", "by": "office", "outcome": true}]}))
        .await;
    let operation = store
        .call(
            LOCAL,
            "operation.open",
            json!({"type": "applicant-case",
        "type_namespace": TYPES, "observed_at": D0,
        "bindings": {"office": [{"kind": "person", "key": "p"}]}}),
        )
        .await["operation_id"]
        .as_str()
        .expect("operation id")
        .to_owned();
    let mismatched = store.conform(&operation, "clerk-case").await;
    let missing = departures(&mismatched, "required_step_missing");
    assert_eq!(missing.len(), 1, "{mismatched}");
    assert!(missing[0].get("identity").is_none(), "{mismatched}");
    let qualified = store.conform(&operation, "qualified-case").await;
    let missing = departures(&qualified, "required_step_missing");
    assert_eq!(missing.len(), 1, "{qualified}");
    assert!(missing[0].get("identity").is_none(), "{qualified}");
    let matched = store.conform(&operation, "applicant-case").await;
    let missing = departures(&matched, "required_step_missing");
    assert_eq!(missing.len(), 1, "{matched}");
    assert_eq!(missing[0]["identity"]["key"], "p", "{matched}");
}

#[tokio::test]
async fn mixed_kinds_in_one_slot_bind_and_act_on_their_own_slots() {
    let store = Store::new().await;
    store
        .define(json!({"id": "signing", "version": 1,
        "slots": [{"name": "person", "kind": "person", "role": "applicant", "repeats": true},
            {"name": "organisation", "kind": "organisation", "role": "applicant", "repeats": true}],
        "steps": [{"name": "sign", "by": "person", "act": "sign"},
            {"name": "seal", "by": "organisation", "act": "sign", "outcome": true}]}))
        .await;
    let operation = store.open().await;
    store
        .record(
            &operation,
            json!([
                {"kind": "binding", "key": "bp", "slot": "applicants", "role": "applicant",
                    "identity": {"kind": "person", "key": "p"}, "observed_at": D0},
                {"kind": "binding", "key": "bo", "slot": "applicants", "role": "applicant",
                    "identity": {"kind": "organisation", "key": "o"}, "observed_at": D0}
            ]),
        )
        .await;
    let before = store.conform(&operation, "signing").await;
    let missing = departures(&before, "required_step_missing");
    assert!(
        missing
            .iter()
            .any(|d| d["step"] == "sign" && d["identity"]["key"] == "p"),
        "{before}"
    );
    assert!(
        missing
            .iter()
            .any(|d| d["step"] == "seal" && d["identity"]["key"] == "o"),
        "{before}"
    );
    store
        .record(
            &operation,
            json!([
                {"kind": "act", "key": "ap", "act_type": "sign", "by": "applicants",
                    "identity": {"kind": "person", "key": "p"}, "observed_at": D1},
                {"kind": "act", "key": "ao", "act_type": "sign", "by": "applicants",
                    "identity": {"kind": "organisation", "key": "o"}, "observed_at": D1}
            ]),
        )
        .await;
    let after = store.conform(&operation, "signing").await;
    assert!(departures(&after, "unplaced_act").is_empty(), "{after}");
    assert!(
        departures(&after, "required_step_missing").is_empty(),
        "{after}"
    );

    let ambiguous = store.open().await;
    store.record(&ambiguous, json!([
        {"kind": "binding", "key": "bp", "slot": "applicants", "role": "applicant",
            "identity": {"kind": "person", "key": "p"}, "observed_at": D0},
        {"kind": "binding", "key": "bo", "slot": "applicants", "role": "applicant",
            "identity": {"kind": "organisation", "key": "o"}, "observed_at": D0},
        {"kind": "act", "key": "a", "act_type": "sign", "by": "applicants", "observed_at": D1}
    ])).await;
    let read = store.conform(&ambiguous, "signing").await;
    assert_eq!(departures(&read, "unplaced_act").len(), 1, "{read}");
}

#[tokio::test]
async fn a_colon_in_the_kind_cannot_hide_a_missing_conformance_precondition() {
    let store = Store::new().await;
    store
        .define(json!({"id": "identity-preconditions", "version": 1,
            "slots": [{"name": "office", "kind": "person", "role": "clerk", "repeats": true}],
            "steps": [{"name": "prepare", "by": "office"},
                {"name": "issue", "by": "office", "after": ["prepare"], "outcome": true}]}))
        .await;
    let operation = store
        .call(
            LOCAL,
            "operation.open",
            json!({"type": "identity-preconditions", "type_namespace": TYPES, "observed_at": D0,
            "bindings": {"office": [
                {"kind": "person", "key": "dept:boss"},
                {"kind": "person", "key": "dept:other"}
            ]}}),
        )
        .await["operation_id"]
        .as_str()
        .expect("operation id")
        .to_owned();
    store
        .record(
            &operation,
            json!([
                {"kind": "act", "key": "other-prepare", "step": "prepare",
                    "identity": {"kind": "person", "key": "dept:other"}, "observed_at": D1},
                {"kind": "act", "key": "boss-issue", "step": "issue",
                    "identity": {"kind": "person", "key": "dept:boss"}, "observed_at": D2}
            ]),
        )
        .await;
    let before = store.conform(&operation, "identity-preconditions").await;
    let early = departures(&before, "before_precondition");
    assert_eq!(early.len(), 1, "{before}");
    assert_eq!(early[0]["step"], "issue", "{before}");
    assert_eq!(early[0]["after"], json!(["prepare"]), "{before}");
    assert_eq!(early[0]["identity"]["key"], "dept:boss", "{before}");

    let export = || json!({"ids": [operation]});
    let original = store
        .call(LOCAL, "operation.export_records", export())
        .await;
    let records = original["operations"][0]["records"]
        .as_array()
        .expect("exported records");
    assert_eq!(records.len(), 4, "{original}");
    // Without the kind guard, the colliding act is admitted against the held binding.
    let collision = store
        .registry
        .dispatch_with_identity(
            "operation.record",
            json!({"operation": operation, "items": [{"kind": "act", "key": "collision",
                "step": "prepare", "identity": {"kind": "person:dept", "key": "boss"},
                "observed_at": D1}]}),
            Some(RequestIdentity {
                namespace: LOCAL.into(),
                actor_id: Some("reader".into()),
                visible_namespaces: vec![TYPES.into()],
                ..Default::default()
            }),
        )
        .await
        .expect_err("a colon in the identity kind must be refused");
    assert!(
        collision
            .to_string()
            .contains("identity kind must not contain ':'"),
        "{collision}"
    );
    let after = store
        .call(LOCAL, "operation.export_records", export())
        .await;
    assert_eq!(after, original, "a refused act must write no record");
    let read = store.conform(&operation, "identity-preconditions").await;
    assert_eq!(departures(&read, "before_precondition"), early, "{read}");
}
