//! `operation.conform` over a population (ADR-222 A38.5): an operation past the record limit is
//! counted under `not_measured` with its reason and never left out of the total.

use khive_pack_operation::OperationPack;
use khive_runtime::{
    KhiveRuntime, PackRegistry, RequestIdentity, RuntimeConfig, VerbRegistry, VerbRegistryBuilder,
};
use khive_types::Pack;
use serde_json::{json, Value};

use khive_pack_forms as _;
use khive_pack_kg as _;

const TYPES: &str = "conform-limit-types";
const LOCAL: &str = "local";
const D0: &str = "2001-01-01T00:00:00Z";
const D1: &str = "2001-01-02T00:00:00Z";

struct Store {
    registry: VerbRegistry,
    _runtime: KhiveRuntime,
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
        .expect("in-memory runtime without embedding services");
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some("reader".into()));
        PackRegistry::register_packs(&packs, runtime.clone(), &mut builder)
            .expect("the operation pack and the packs it requires are discovered");
        let registry = builder.build().expect("registry");
        registry
            .apply_schema_plans_with_map(&Default::default(), runtime.backend())
            .expect("pack schema installation");
        runtime.install_edge_rules(registry.all_edge_rules());
        let store = Self {
            registry,
            _runtime: runtime,
        };
        for namespace in [LOCAL, TYPES] {
            let mut document = json!({
                "form_id": "LIMIT-FIELDS", "revision": "r1", "title": "Limit vocabulary",
                "source": {"url": "https://forms.example/limit.pdf", "sha256": "4".repeat(64)},
                "terms": {"kinds": ["person", "vessel"], "roles": ["clerk", "applicant"]},
                "fields": [{"name": "approval", "definition": "The approval result.",
                    "value_type": "text"}],
                "items": [{"label": "Approval", "page": 1, "order": 1, "item_kind": "text",
                    "relation": "states", "field": "approval"}]
            });
            // A field loaded in both namespaces a call reads would be ambiguous to Forms.
            if namespace == TYPES {
                document["fields"] = json!([]);
                document["items"] = json!([]);
            }
            store
                .call(
                    namespace,
                    "forms.load",
                    json!({"namespace": namespace, "document": document}),
                )
                .await;
        }
        store
    }

    async fn call(&self, namespace: &str, verb: &str, params: Value) -> Value {
        let other = if namespace == TYPES { LOCAL } else { TYPES };
        let shown = params.to_string();
        self.registry
            .dispatch_with_identity(
                verb,
                params,
                Some(RequestIdentity {
                    namespace: namespace.to_owned(),
                    actor_id: Some("reader".to_owned()),
                    visible_namespaces: vec![other.to_owned()],
                    ..Default::default()
                }),
            )
            .await
            .unwrap_or_else(|error| panic!("{verb} {shown}: {error}"))
    }
}

#[tokio::test]
async fn an_operation_past_the_record_limit_is_counted_beside_one_measured() {
    let store = Store::new().await;
    store
        .call(
            TYPES,
            "operation.define",
            json!({"namespace": TYPES, "document": {"operation_types": [
                {"id": "review", "version": 1,
                    "slots": [{"name": "office", "kind": "person", "role": "clerk"}],
                    "steps": [{"name": "prepare", "by": "office"},
                        {"name": "issue", "by": "office", "after": ["prepare"],
                            "outcome": true}]}
            ]}}),
        )
        .await;
    let measured = store
        .call(
            LOCAL,
            "operation.open",
            json!({"type": "review", "type_namespace": TYPES, "observed_at": D0,
                "bindings": {"office": {"kind": "person", "key": "clerk-1"}}}),
        )
        .await["operation_id"]
        .as_str()
        .expect("operation id")
        .to_owned();
    let crowded = store
        .call(LOCAL, "operation.open", json!({"observed_at": D0}))
        .await["operation_id"]
        .as_str()
        .expect("operation id")
        .to_owned();
    // One binding and 4,097 facts: past the 4,096 applying records one conform read takes.
    let mut items = vec![
        json!({"kind": "binding", "key": "bind-ship", "slot": "ship",
        "identity": {"kind": "vessel", "key": "k1"}, "role": "applicant",
        "observed_at": D0}),
    ];
    items.extend((0..4097).map(|n| {
        json!({"kind": "fact", "key": format!("fact-{n}"), "field": "approval",
            "value": n.to_string(), "observed_at": D1})
    }));
    for batch in items.chunks(1000) {
        store
            .call(
                LOCAL,
                "operation.record",
                json!({"operation": crowded, "items": batch}),
            )
            .await;
    }
    let reply = store
        .call(
            LOCAL,
            "operation.conform",
            json!({"operations": [measured, crowded], "type": "review", "version": 1}),
        )
        .await;
    assert_eq!(reply["operations"], 2, "{reply}");
    assert_eq!(reply["measured"], 1, "{reply}");
    assert_eq!(
        reply["not_measured"],
        json!([{"reason": "record_limit", "count": 1}]),
        "{reply}"
    );
    assert_eq!(reply["record_limit"], 4096, "{reply}");
}
