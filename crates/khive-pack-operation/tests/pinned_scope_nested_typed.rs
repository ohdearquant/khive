//! Typed Operation reads keep each explicitly named Forms read in its named namespace.

use khive_pack_forms as _;
use khive_pack_kg as _;
use khive_pack_operation::OperationPack;
use khive_runtime::{
    AllowAllGate, Gate, GateDecision, GateError, GateRequest, KhiveRuntime, Namespace,
    PackRegistry, RequestScope, RuntimeConfig, VerbRegistry, VerbRegistryBuilder, VerifiedActor,
};
use khive_storage::SqlStatement;
use khive_types::Pack;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

const OFFICE: &str = "nested-office";
const TYPES: &str = "nested-types";
const OTHER: &str = "nested-other";
const ACTOR: &str = "nested-clerk";

#[derive(Debug, Default)]
struct RecordingGate(Mutex<Vec<GateRequest>>);

impl Gate for RecordingGate {
    fn check(&self, request: &GateRequest) -> Result<GateDecision, GateError> {
        self.0.lock().unwrap().push(request.clone());
        AllowAllGate.check(request)
    }
}

struct Store {
    runtime: KhiveRuntime,
    registry: VerbRegistry,
    gate: Arc<RecordingGate>,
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
        let gate = Arc::new(RecordingGate::default());
        let mut builder = VerbRegistryBuilder::new();
        builder.with_gate(gate.clone());
        PackRegistry::register_packs(&packs, runtime.clone(), &mut builder).unwrap();
        let registry = builder.build().unwrap();
        registry
            .apply_schema_plans_with_map(&Default::default(), runtime.backend())
            .unwrap();
        runtime.install_edge_rules(registry.all_edge_rules());
        Self {
            runtime,
            registry,
            gate,
        }
    }

    async fn call(&self, write: &str, read: &[&str], verb: &str, params: Value) -> Value {
        let scope = RequestScope::new(
            Namespace::parse(write).unwrap(),
            read.iter()
                .map(|name| Namespace::parse(name).unwrap())
                .collect(),
            vec![],
        )
        .unwrap();
        self.registry
            .dispatch_as_with_scope(verb, params, VerifiedActor::new(ACTOR).unwrap(), scope)
            .await
            .unwrap_or_else(|error| panic!("{verb}: {error}"))
    }

    async fn snapshot(&self) -> Vec<Vec<String>> {
        let mut reader = self.runtime.sql().reader().await.unwrap();
        let mut snapshot = Vec::new();
        for table in [
            "entities",
            "notes",
            "graph_edges",
            "operations",
            "operation_records",
            "operation_definitions",
        ] {
            let rows = reader
                .query_all(SqlStatement::new(format!("SELECT * FROM {table}"), vec![]))
                .await
                .unwrap();
            let mut rows: Vec<String> = rows
                .iter()
                .map(|row| serde_json::to_string(row).unwrap())
                .collect();
            rows.sort();
            snapshot.push(rows);
        }
        snapshot
    }
}

#[tokio::test]
async fn typed_reads_dispatch_forms_with_the_same_scope_as_direct_named_reads() {
    let store = Store::new();
    store
        .call(
            TYPES,
            &[TYPES],
            "forms.load",
            json!({"document": {
                "form_id":"NESTED", "revision":"r1", "title":"Nested fixture",
                "source":{"url":"https://forms.example/nested.pdf","sha256":"5".repeat(64)},
                "document_type":{"id":"permit","name":"Permit","origin":"applicant"},
                "terms":{"kinds":["person"],"roles":["clerk"]},
                "subjects":[{"id":"clerk","kind":"person","role":"clerk"}],
                "fields":[{"name":"parcel","definition":"Parcel number.","value_type":"text"}],
                "items":[{"label":"Parcel","page":1,"order":1,"item_kind":"text",
                    "filled_by":"clerk","about":"clerk","field":"parcel"}]
            }}),
        )
        .await;
    store
        .call(
            OTHER,
            &[OTHER],
            "forms.load",
            json!({"document": {
                "form_id":"SENTINEL", "revision":"r1", "title":"Other office sentinel",
                "source":{"url":"https://forms.example/sentinel.pdf","sha256":"6".repeat(64)},
                "document_type":{"id":"permit","name":"Permit","origin":"applicant"},
                "terms":{"kinds":["person"],"roles":["clerk"]},
                "subjects":[{"id":"clerk","kind":"person","role":"clerk"}],
                "fields":[{"name":"other-only-marker","definition":"Other office field.","value_type":"text"}],
                "items":[{"label":"Other only","page":1,"order":1,"item_kind":"text",
                    "filled_by":"clerk","about":"clerk","field":"other-only-marker"}]
            }}),
        )
        .await;
    let sentinel = store
        .call(
            OTHER,
            &[OTHER],
            "forms.neighbourhood",
            json!({"namespace":OTHER,"node":"SENTINEL"}),
        )
        .await;
    assert!(
        sentinel.to_string().contains("other-only-marker"),
        "{sentinel}"
    );
    store
        .call(
            TYPES,
            &[TYPES],
            "operation.define",
            json!({"document":{"operation_types":[{
                "id":"sign-off","version":1,"slots":[{"name":"clerk"}],
                "steps":[{"name":"sign","by":"clerk","document_type":"permit","outcome":true}]
            }]}}),
        )
        .await;
    let opened = store
        .call(
            OFFICE,
            &[OFFICE, TYPES, OTHER],
            "operation.open",
            json!({
                "type":"sign-off","bindings":{"clerk":{"kind":"person","key":"a"}}
            }),
        )
        .await;
    let frontier_operation = opened["operation_id"].as_str().unwrap();
    let completed = store
        .call(
            OFFICE,
            &[OFFICE, TYPES, OTHER],
            "operation.open",
            json!({"type":"sign-off","bindings":{"clerk":{"kind":"person","key":"a"}}}),
        )
        .await;
    let operation = completed["operation_id"].as_str().unwrap();
    store
        .call(
            OFFICE,
            &[OFFICE, TYPES, OTHER],
            "operation.record",
            json!({
                "operation":operation,"items":[{"kind":"act","key":"signed","step":"sign",
                    "observed_at":"2030-01-01T00:00:00Z"}]
            }),
        )
        .await;
    let trace = store
        .call(
            OFFICE,
            &[OFFICE, TYPES, OTHER],
            "operation.trace",
            json!({"operation":operation}),
        )
        .await;
    let key = trace["key"].as_str().unwrap();
    let cases = [
        (
            "operation.frontier",
            json!({"namespace":OFFICE,"operation":frontier_operation}),
            vec![
                "forms.terms",
                "forms.subjects",
                "forms.neighbourhood",
                "forms.check",
            ],
        ),
        (
            "operation.trace",
            json!({"namespace":OFFICE,"operation":operation}),
            vec!["forms.subjects", "forms.neighbourhood"],
        ),
        (
            "operation.traces",
            json!({"namespace":OFFICE}),
            vec!["forms.subjects", "forms.neighbourhood"],
        ),
        (
            "operation.list",
            json!({"namespace":OFFICE,"trace":key}),
            vec!["forms.subjects", "forms.neighbourhood"],
        ),
    ];
    let visible = &[OFFICE, TYPES, OTHER];
    for (verb, params, expected) in cases {
        let before = store.snapshot().await;
        let narrow = store
            .call(OFFICE, &[OFFICE, TYPES], verb, params.clone())
            .await;
        store.gate.0.lock().unwrap().clear();
        let wide = store.call(OFFICE, visible, verb, params).await;
        assert_eq!(wide, narrow, "{verb} changed when OTHER was visible");
        assert!(
            !wide.to_string().contains("other-only-marker"),
            "{verb}: {wide}"
        );
        assert_eq!(store.snapshot().await, before, "{verb} changed stored rows");
        let calls = std::mem::take(&mut *store.gate.0.lock().unwrap());
        let nested: Vec<_> = calls
            .into_iter()
            .filter(|call| call.verb.starts_with("forms."))
            .collect();
        for required in expected {
            assert!(
                nested.iter().any(|call| call.verb == required),
                "{verb} did not dispatch {required}: {nested:?}"
            );
        }
        for call in nested {
            assert_eq!(call.args["namespace"], TYPES, "{verb}: {call:?}");
            assert!(!call.context.declared_default_read, "{verb}: {call:?}");
            assert_eq!(
                call.read_set
                    .iter()
                    .map(|ns| ns.as_str())
                    .collect::<Vec<_>>(),
                visible.to_vec(),
                "{verb}: {call:?}"
            );
            store.gate.0.lock().unwrap().clear();
            let direct_wide = store
                .call(OFFICE, visible, &call.verb, call.args.clone())
                .await;
            let direct = std::mem::take(&mut *store.gate.0.lock().unwrap());
            let direct = direct
                .iter()
                .find(|request| request.verb == call.verb)
                .unwrap();
            assert_eq!(direct.namespace, call.namespace, "{verb}");
            assert_eq!(direct.write_namespace, call.write_namespace, "{verb}");
            assert_eq!(direct.read_set, call.read_set, "{verb}");
            assert_eq!(
                direct.context.declared_default_read, call.context.declared_default_read,
                "{verb}"
            );
            let direct_narrow = store
                .call(OFFICE, &[OFFICE, TYPES], &call.verb, call.args.clone())
                .await;
            assert_eq!(
                direct_wide, direct_narrow,
                "direct {} changed when OTHER was visible",
                call.verb
            );
            assert!(
                !direct_wide.to_string().contains("other-only-marker"),
                "{}: {direct_wide}",
                call.verb
            );
            assert_eq!(
                store.snapshot().await,
                before,
                "direct {} changed stored rows",
                call.verb
            );
        }
    }
}
