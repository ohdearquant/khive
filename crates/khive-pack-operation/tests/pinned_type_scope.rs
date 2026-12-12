//! Public callers refuse a visible operation whose pinned definition is hidden.
//! Control: removing the visibility guard in `load_target` makes these assertions fail.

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

const TYPES: &str = "scope-hidden-type-namespace";
const OFFICE: &str = "scope-office";
const OTHER: &str = "scope-other";
const ACTOR: &str = "scope-clerk";
const GATE_DENIAL: &str = "host read set refused";

type GateObservation = (String, bool, Vec<String>);

#[derive(Debug, Default)]
struct ScopeGate {
    seen: Mutex<Vec<GateObservation>>,
    deny: Mutex<bool>,
}

impl Gate for ScopeGate {
    fn check(&self, request: &GateRequest) -> Result<GateDecision, GateError> {
        let read = request
            .read_set
            .iter()
            .map(|ns| ns.as_str().to_owned())
            .collect::<Vec<_>>();
        self.seen.lock().unwrap().push((
            request.verb.to_string(),
            request.context.declared_default_read,
            read.clone(),
        ));
        if *self.deny.lock().unwrap() && read.iter().map(String::as_str).eq([OFFICE, OTHER]) {
            Ok(GateDecision::deny(GATE_DENIAL))
        } else {
            AllowAllGate.check(request)
        }
    }
}

#[tokio::test]
async fn newly_declared_verbs_honor_host_scope_and_gate_before_any_read() {
    let store = Store::new();
    let definition = json!({"operation_types":[{"id":"sign-off","version":1,
        "slots":[{"name":"clerk"}],"steps":[{"name":"sign","by":"clerk","outcome":true}]}]});
    store
        .call(
            TYPES,
            &[TYPES],
            "operation.define",
            json!({"document":definition}),
        )
        .await
        .unwrap();
    let opened = store
        .call(
            OFFICE,
            &[OFFICE, TYPES],
            "operation.open",
            json!({"type":"sign-off"}),
        )
        .await
        .unwrap();
    let operation = opened["operation_id"].as_str().unwrap();
    let trace = store
        .call(
            OFFICE,
            &[OFFICE, TYPES],
            "operation.trace",
            json!({"operation":operation}),
        )
        .await
        .unwrap();
    let trace_key = trace["key"].as_str().unwrap();
    let cases = vec![
        (
            "operation.frontier",
            json!({"namespace":OFFICE,"operation":operation}),
        ),
        (
            "operation.check",
            json!({"namespace":OFFICE,"operation":operation}),
        ),
        (
            "operation.trace",
            json!({"namespace":OFFICE,"operation":operation}),
        ),
        ("operation.traces", json!({"namespace":OFFICE})),
        (
            "operation.list",
            json!({"namespace":OFFICE,"trace":trace_key}),
        ),
        (
            "operation.resolve",
            json!({"namespace":OFFICE,"operation":operation,"form":"unused"}),
        ),
        (
            "operation.bind",
            json!({"namespace":OFFICE,"operation":operation,"slot":"clerk","identity":{"kind":"person","key":"a"}}),
        ),
    ];
    for (verb, params) in cases {
        store.gate.seen.lock().unwrap().clear();
        let before = store.counts().await;
        let error = store
            .call(OFFICE, &[OFFICE, OTHER], verb, params.clone())
            .await
            .expect_err(verb);
        assert!(
            error.contains("definition_missing") && error.contains(operation),
            "{verb}: {error}"
        );
        assert!(!error.contains(TYPES), "{verb}: {error}");
        assert_eq!(
            store.counts().await,
            before,
            "{verb} wrote with a hidden type"
        );
        let calls = std::mem::take(&mut *store.gate.seen.lock().unwrap());
        assert_eq!(
            calls[0],
            (
                verb.to_owned(),
                true,
                vec![OFFICE.to_owned(), OTHER.to_owned()]
            ),
            "{calls:?}"
        );

        // Same actor and call without a host scope reads the configured type. Resolve's
        // ordinary typed-operation response is a refusal, but it reaches that behavior.
        let configured = store.configured_call(verb, params.clone()).await;
        if verb == "operation.resolve" {
            let error = configured.expect_err("typed resolve refuses");
            assert!(error.contains("operation_typed"), "{error}");
        } else {
            configured.unwrap_or_else(|error| panic!("{verb}: {error}"));
        }

        *store.gate.deny.lock().unwrap() = true;
        store.gate.seen.lock().unwrap().clear();
        let counter = || {
            store
                .runtime
                .backend()
                .pool()
                .reader_acquisition_snapshot()
                .pooled_checkouts
        };
        let initial = counter();
        let before = store.counts().await;
        let before_dispatch = counter();
        assert!(before_dispatch > initial, "SQL counter was not exercised");
        let error = store
            .call(OFFICE, &[OFFICE, OTHER], verb, params)
            .await
            .expect_err("the gate refuses this host set");
        assert!(error.contains(GATE_DENIAL), "{verb}: {error}");
        assert_eq!(counter(), before_dispatch, "{verb} read before denial");
        let calls = std::mem::take(&mut *store.gate.seen.lock().unwrap());
        assert_eq!(
            calls,
            vec![(
                verb.to_owned(),
                true,
                vec![OFFICE.to_owned(), OTHER.to_owned()]
            )]
        );
        assert_eq!(store.counts().await, before, "{verb} wrote before denial");
        *store.gate.deny.lock().unwrap() = false;
    }

    // Naming another namespace must not select the office's operation, even though OFFICE
    // remains visible to the caller for resolving definitions.
    let visible = &[OTHER, OFFICE, TYPES];
    let cases = [
        (
            "operation.bind",
            json!({"namespace":OTHER,"operation":operation,"slot":"clerk","identity":{"kind":"person","key":"b"}}),
        ),
        (
            "operation.frontier",
            json!({"namespace":OTHER,"operation":operation}),
        ),
        (
            "operation.check",
            json!({"namespace":OTHER,"operation":operation}),
        ),
        (
            "operation.conform",
            json!({"namespace":OTHER,"operation":operation}),
        ),
        (
            "operation.trace",
            json!({"namespace":OTHER,"operation":operation}),
        ),
        (
            "operation.resolve",
            json!({"namespace":OTHER,"operation":operation,"form":"unused"}),
        ),
    ];
    for (verb, params) in cases {
        let before = store.counts().await;
        let error = store
            .call(OTHER, visible, verb, params)
            .await
            .expect_err(verb);
        assert!(error.contains("not found"), "{verb}: {error}");
        assert_eq!(store.counts().await, before);
    }
    let before = store.counts().await;
    let error = store
        .call(
            OTHER,
            visible,
            "operation.record",
            json!({"namespace":OTHER,"operation":operation,"items":[{"kind":"fact","key":"wrong-office","field":"note","value":"held"}]}),
        )
        .await
        .expect_err("record must refuse an operation outside the write namespace");
    assert!(
        error.contains("operation_not_in_write_namespace"),
        "{error}"
    );
    assert_eq!(store.counts().await, before);
    let listed = store
        .call(
            OTHER,
            visible,
            "operation.list",
            json!({"namespace":OTHER,"trace":trace_key}),
        )
        .await
        .unwrap();
    assert_eq!(listed["headers"], json!([]), "{listed}");
    let plain = store
        .call(OTHER, visible, "operation.list", json!({"namespace":OTHER}))
        .await
        .unwrap();
    assert_eq!(plain["headers"], json!([]), "{plain}");
    let traces = store
        .call(
            OTHER,
            visible,
            "operation.traces",
            json!({"namespace":OTHER}),
        )
        .await
        .unwrap();
    assert_eq!(traces["groups"], json!([]), "{traces}");
    let across = store
        .call(OTHER, visible, "operation.list", json!({}))
        .await
        .unwrap();
    assert!(
        across["headers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["operation_id"] == operation),
        "{across}"
    );
    let across_filtered = store
        .call(OTHER, visible, "operation.list", json!({"trace":trace_key}))
        .await
        .unwrap();
    assert!(
        across_filtered["headers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["operation_id"] == operation),
        "{across_filtered}"
    );
    let across_traces = store
        .call(OTHER, visible, "operation.traces", json!({}))
        .await
        .unwrap();
    assert!(
        across_traces["groups"]
            .as_array()
            .unwrap()
            .iter()
            .any(|group| group["key"] == trace_key),
        "{across_traces}"
    );
}

#[tokio::test]
async fn named_type_resolve_searches_the_callers_full_read_set() {
    let store = Store::new();
    let definition = json!({"operation_types":[{"id":"sign-off","version":1,
        "slots":[{"name":"clerk"}],"steps":[{"name":"sign","by":"clerk","outcome":true}]}]});
    store.call(OFFICE, &[OFFICE], "forms.load", json!({"document":{
        "form_id":"RESOLVE-FORM","revision":"1","title":"Resolve fixture",
        "source":{"url":"https://example.invalid/resolve.pdf","sha256":"2".repeat(64)},"items":[]
    }})).await.unwrap();
    store
        .call(
            TYPES,
            &[TYPES],
            "operation.define",
            json!({"document":definition.clone()}),
        )
        .await
        .unwrap();
    let params = json!({"namespace":OFFICE,"type":"sign-off","version":1,"form":"RESOLVE-FORM"});
    let before = store.counts().await;
    // With no type_namespace, a type only in hidden TYPES must not be found or named.
    let hidden = store
        .call(
            OFFICE,
            &[OFFICE, OTHER],
            "operation.resolve",
            params.clone(),
        )
        .await
        .expect_err("the type namespace is outside the host read set");
    assert!(hidden.contains("type_not_found"), "{hidden}");
    assert!(!hidden.contains(TYPES), "{hidden}");
    assert_eq!(store.counts().await, before);
    // The identical call without a host scope finds TYPES in the configured default set.
    let configured = store
        .configured_call("operation.resolve", params.clone())
        .await
        .unwrap();
    assert_eq!(configured["type"]["namespace"], TYPES, "{configured}");
    assert_eq!(store.counts().await, before);

    // The Gate can deny precisely the host read set before any handler SQL or write.
    *store.gate.deny.lock().unwrap() = true;
    store.gate.seen.lock().unwrap().clear();
    let counter = || {
        store
            .runtime
            .backend()
            .pool()
            .reader_acquisition_snapshot()
            .pooled_checkouts
    };
    let initial = counter();
    let before_gate = store.counts().await;
    let before_dispatch = counter();
    assert!(before_dispatch > initial, "SQL counter was not exercised");
    let denied = store
        .call(
            OFFICE,
            &[OFFICE, OTHER],
            "operation.resolve",
            params.clone(),
        )
        .await
        .expect_err("the gate refuses this host read set");
    assert!(denied.contains(GATE_DENIAL), "{denied}");
    assert_eq!(
        counter(),
        before_dispatch,
        "resolve read before gate denial"
    );
    let calls = std::mem::take(&mut *store.gate.seen.lock().unwrap());
    assert_eq!(
        calls,
        vec![(
            "operation.resolve".to_owned(),
            true,
            vec![OFFICE.to_owned(), OTHER.to_owned()]
        )]
    );
    assert_eq!(
        store.counts().await,
        before_gate,
        "resolve wrote before gate denial"
    );
    *store.gate.deny.lock().unwrap() = false;

    // Control: narrowing type lookup to OFFICE makes this visible TYPES-only type disappear.
    let reply = store
        .call(
            OFFICE,
            &[OFFICE, TYPES],
            "operation.resolve",
            params.clone(),
        )
        .await
        .unwrap();
    assert_eq!(reply["type"]["namespace"], TYPES, "{reply}");
    assert_eq!(reply["form"]["form_id"], "RESOLVE-FORM", "{reply}");
    assert_eq!(store.counts().await, before);

    store
        .call(
            OFFICE,
            &[OFFICE],
            "operation.define",
            json!({"document":definition}),
        )
        .await
        .unwrap();
    let before = store.counts().await;
    let error = store
        .call(
            OFFICE,
            &[OFFICE, TYPES],
            "operation.resolve",
            params.clone(),
        )
        .await
        .expect_err("both visible namespaces publish the type");
    assert!(
        error.contains("ambiguous_type") && error.contains(OFFICE) && error.contains(TYPES),
        "{error}"
    );
    assert_eq!(store.counts().await, before);
    for type_namespace in [OFFICE, TYPES] {
        let mut selected = params.clone();
        selected["type_namespace"] = json!(type_namespace);
        let reply = store
            .call(OFFICE, &[OFFICE, TYPES], "operation.resolve", selected)
            .await
            .unwrap();
        assert_eq!(reply["type"]["namespace"], type_namespace, "{reply}");
    }
    let mut hidden = params;
    hidden["type_namespace"] = json!(OTHER);
    let error = store
        .call(OFFICE, &[OFFICE, TYPES], "operation.resolve", hidden)
        .await
        .expect_err("the requested type namespace is outside the read set");
    assert!(error.contains("type_namespace_not_visible"), "{error}");
    assert_eq!(store.counts().await, before);
}

struct Store {
    runtime: KhiveRuntime,
    registry: VerbRegistry,
    gate: Arc<ScopeGate>,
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
        let mut builder = VerbRegistryBuilder::new();
        builder.with_visible_namespaces(vec![
            Namespace::parse(TYPES).unwrap(),
            Namespace::parse(OFFICE).unwrap(),
        ]);
        let gate = Arc::new(ScopeGate::default());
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

    async fn configured_call(&self, verb: &str, params: Value) -> Result<Value, String> {
        self.registry
            .dispatch_as(verb, params, VerifiedActor::new(ACTOR).unwrap())
            .await
            .map_err(|e| e.to_string())
    }

    async fn call(
        &self,
        write: &str,
        read: &[&str],
        verb: &str,
        params: Value,
    ) -> Result<Value, String> {
        self.call_as(ACTOR, write, read, verb, params).await
    }

    async fn call_as(
        &self,
        actor: &str,
        write: &str,
        read: &[&str],
        verb: &str,
        params: Value,
    ) -> Result<Value, String> {
        let scope = RequestScope::new(
            Namespace::parse(write).unwrap(),
            read.iter().map(|n| Namespace::parse(n).unwrap()).collect(),
            vec![],
        )
        .unwrap();
        self.registry
            .dispatch_as_with_scope(verb, params, VerifiedActor::new(actor).unwrap(), scope)
            .await
            .map_err(|e| e.to_string())
    }

    async fn counts(&self) -> Vec<i64> {
        let mut reader = self.runtime.sql().reader().await.unwrap();
        let mut counts = Vec::new();
        for table in [
            "operation_definitions",
            "operations",
            "operation_records",
            "operation_proposals",
            "operation_approvals",
            "proposals_open",
        ] {
            let row = reader
                .query_row(SqlStatement::new(
                    format!("SELECT COUNT(*) AS count FROM {table}"),
                    vec![],
                ))
                .await
                .unwrap()
                .unwrap();
            counts.push(row.i64("count").unwrap());
        }
        counts
    }
}

#[tokio::test]
async fn a_later_typing_record_also_requires_its_definition_to_be_visible() {
    let store = Store::new();
    let definition = json!({"operation_types":[{"id":"sign-off","version":1,
        "slots":[{"name":"clerk"}],"steps":[{"name":"sign","by":"clerk","outcome":true}],
        "approvers":{"slot:clerk":["auditor"],"outcome":["auditor"]}}]});
    store
        .call(
            TYPES,
            &[TYPES],
            "operation.define",
            json!({"document":definition}),
        )
        .await
        .unwrap();
    store.call(OFFICE, &[OFFICE], "operation.define", json!({"document":{"approver_list":{"version":1,"approvers":[{"actor":"scope-approver","roles":["auditor"]}]}}})).await.unwrap();
    let contract = store
        .call(
            OFFICE,
            &[OFFICE, TYPES],
            "operation.contract",
            json!({"type":"sign-off","version":1}),
        )
        .await
        .unwrap();
    for part in contract["parts"].as_array().unwrap() {
        store.call_as("scope-approver", OFFICE, &[OFFICE, TYPES], "operation.approve", json!({"type":"sign-off","version":1,"part":part["part"],"part_digest":part["digest"],"role":"auditor"})).await.unwrap();
    }
    let opened = store
        .call(OFFICE, &[OFFICE], "operation.open", json!({}))
        .await
        .unwrap();
    let operation = opened["operation_id"].as_str().unwrap();
    store.call(OFFICE, &[OFFICE, TYPES], "operation.record", json!({"operation":operation,"items":[{"kind":"typing","key":"typing","type":"sign-off","version":1}]})).await.unwrap();
    let before = store.counts().await;
    let error = store
        .call(
            OFFICE,
            &[OFFICE],
            "operation.frontier",
            json!({"operation":operation}),
        )
        .await
        .expect_err("the typing pin is hidden");
    assert!(
        error.contains("definition_missing") && error.contains(operation),
        "{error}"
    );
    assert!(!error.contains(TYPES), "{error}");
    assert_eq!(store.counts().await, before);
    store
        .call(
            OFFICE,
            &[OFFICE, TYPES],
            "operation.frontier",
            json!({"operation":operation}),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn pinned_definition_visibility_applies_to_each_public_caller() {
    let store = Store::new();
    let definition = json!({"operation_types":[{"id":"sign-off","version":1,
        "slots":[{"name":"clerk"}],"steps":[{"name":"sign","by":"clerk","outcome":true}]}]});
    store
        .call(
            TYPES,
            &[TYPES],
            "operation.define",
            json!({"document":definition.clone()}),
        )
        .await
        .unwrap();
    store
        .call(
            OFFICE,
            &[OFFICE],
            "operation.define",
            json!({"document":{"goal_list":{"version":1,"goals":[{"term":"finish"}]}}}),
        )
        .await
        .unwrap();
    let opened = store
        .call(
            OFFICE,
            &[OFFICE, TYPES],
            "operation.open",
            json!({"type":"sign-off","goals":["finish"]}),
        )
        .await
        .unwrap();
    let operation = opened["operation_id"].as_str().unwrap();
    let visible = store
        .call(
            OFFICE,
            &[OFFICE, TYPES],
            "operation.trace",
            json!({"operation":operation}),
        )
        .await
        .unwrap();
    let trace_key = visible["key"].as_str().unwrap();
    let cases = vec![
        (
            OFFICE,
            "operation.bind",
            json!({"operation":operation,"slot":"clerk","identity":{"kind":"person","key":"a"}}),
        ),
        (
            OFFICE,
            "operation.record",
            json!({"operation":operation,"items":[{"kind":"fact","key":"f","field":"note","value":"held"}]}),
        ),
        (OFFICE, "operation.frontier", json!({"operation":operation})),
        (OFFICE, "operation.check", json!({"operation":operation})),
        (OFFICE, "operation.conform", json!({"operation":operation})),
        (OFFICE, "operation.trace", json!({"operation":operation})),
        (OFFICE, "operation.traces", json!({})),
        (OFFICE, "operation.list", json!({"trace":trace_key})),
        (
            OFFICE,
            "operation.resolve",
            json!({"operation":operation,"form":"unused"}),
        ),
        (
            OTHER,
            "operation.propose",
            json!({"goal":"finish","trace":trace_key,"type":"new-type","approvers":{}}),
        ),
    ];
    for (write, verb, params) in cases {
        let before = store.counts().await;
        let read = if write == OFFICE {
            vec![OFFICE]
        } else {
            vec![OTHER, OFFICE]
        };
        let error = store
            .call(write, &read, verb, params)
            .await
            .expect_err(verb);
        assert!(error.contains("definition_missing"), "{verb}: {error}");
        assert!(error.contains(operation), "{verb}: {error}");
        assert!(!error.contains(TYPES), "{verb}: {error}");
        assert_eq!(store.counts().await, before, "{verb} wrote on refusal");
    }
    // The host explicitly granting the type namespace restores the ordinary read path.
    store
        .call(
            OFFICE,
            &[OFFICE, TYPES],
            "operation.frontier",
            json!({"operation":operation}),
        )
        .await
        .unwrap();

    // The pack's public Rust measure API reaches the same loader without a registered verb.
    let read_scope = store
        .runtime
        .authorize_with_visibility(Namespace::parse(OFFICE).unwrap(), vec![])
        .unwrap();
    let before = store.counts().await;
    let error = OperationPack::new(store.runtime.clone())
        .measure_conformance(
            operation,
            &definition,
            i64::MAX,
            &store.registry,
            &read_scope,
        )
        .await
        .expect_err("hidden pinned type")
        .to_string();
    assert!(error.contains("definition_missing"), "{error}");
    assert!(error.contains(operation), "{error}");
    assert!(!error.contains(TYPES), "{error}");
    assert_eq!(store.counts().await, before);
    let inclusive_scope = store
        .runtime
        .authorize_with_visibility(
            Namespace::parse(OFFICE).unwrap(),
            vec![Namespace::parse(TYPES).unwrap()],
        )
        .unwrap();
    OperationPack::new(store.runtime.clone())
        .measure_conformance(
            operation,
            &definition,
            i64::MAX,
            &store.registry,
            &inclusive_scope,
        )
        .await
        .expect("the Rust measure accepts the visible pinned definition");
    assert_eq!(store.counts().await, before);
}
