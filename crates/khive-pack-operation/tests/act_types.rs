//! Recording an act by act type on a typed operation (ADR-222 A3.6): the steps it is placed
//! on, the variant it reads, the steps it leaves to their activate rules, and its retry.
use khive_pack_operation::OperationPack;
use khive_runtime::{
    KhiveRuntime, PackRegistry, RequestIdentity, RuntimeConfig, RuntimeError, VerbRegistry,
    VerbRegistryBuilder,
};
use khive_types::Pack;
use serde_json::{json, Value};

use khive_pack_forms as _;
use khive_pack_kg as _;

const TYPES: &str = "act-types";
const D1: &str = "2030-01-01T09:00:00.000000Z";
const D2: &str = "2030-01-02T09:00:00.000000Z";
const D3: &str = "2030-01-03T09:00:00.000000Z";

struct Store {
    registry: VerbRegistry,
    _runtime: KhiveRuntime,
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
            actor_id: Some("clerk".to_owned()),
            ..RuntimeConfig::no_embeddings()
        })
        .unwrap();
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some("clerk".to_owned()));
        PackRegistry::register_packs(&packs, runtime.clone(), &mut builder).unwrap();
        let registry = builder.build().unwrap();
        registry
            .apply_schema_plans_with_map(&Default::default(), runtime.backend())
            .unwrap();
        runtime.install_edge_rules(registry.all_edge_rules());
        Self {
            registry,
            _runtime: runtime,
        }
    }

    async fn call(&self, verb: &str, mut params: Value) -> Result<Value, RuntimeError> {
        let namespace = if matches!(verb, "operation.define" | "forms.load") {
            TYPES
        } else {
            "local"
        };
        if namespace == TYPES {
            params["namespace"] = json!(namespace);
        }
        let identity = RequestIdentity {
            namespace: namespace.to_owned(),
            actor_id: Some("clerk".to_owned()),
            visible_namespaces: vec![TYPES.to_owned()],
            ..Default::default()
        };
        self.registry
            .dispatch_with_identity(verb, params, Some(identity))
            .await
    }

    /// A permit whose office reviews it locally in the town variant and regionally in the
    /// county variant, stamps and seals it (two steps of one act type), and whose registry
    /// audits it only when an activate rule fires; the office issues it.
    async fn opened(&self) -> String {
        self.call("forms.load", json!({"document": {
            "form_id": "ACT-1", "revision": "2030-01", "title": "Permit town",
            "source": {"url": "https://forms.example/ACT-1.pdf", "sha256": "1".repeat(64)},
            "terms": {"kinds": ["party"], "roles": ["clerk", "registrar"]},
            "subjects": [{"id": "office", "kind": "party", "role": "clerk"}],
            "fields": [{"name": "town", "definition": "The municipality for this permit.", "value_type": "text"}],
            "items": [{"label": "Town", "page": 1, "order": 1, "item_kind": "text", "relation": "states", "about": "office", "field": "town"}]
        }}))
        .await
        .unwrap();
        self.call("operation.define", json!({"document": {"operation_types": [{
            "id": "permit", "version": 1,
            "slots": [
                {"name": "office", "kind": "party", "role": "clerk"},
                {"name": "registry", "kind": "party", "role": "registrar"}
            ],
            "steps": [
                {"name": "local", "by": "office", "act": "review"},
                {"name": "regional", "by": "office", "act": "review"},
                {"name": "stamp", "by": "office", "act": "stamp"},
                {"name": "seal", "by": "office", "act": "stamp"},
                {"name": "audit", "by": "registry", "act": "audit"},
                {"name": "issue", "by": "office", "act": "issue",
                    "after": ["local", "regional", "stamp", "seal"], "outcome": true}
            ],
            "variants": [
                {"name": "town", "when": [{"fact": {"field": "town", "equals": "A"}}], "steps": ["local"]},
                {"name": "county", "when": [], "steps": ["regional"]}
            ],
            "rules": [
                {"step": "audit", "action": "activate", "when": [[{"fact": {"field": "town", "present": true}}]]}
            ]
        }]}}))
        .await
        .unwrap();
        let opened = self
            .call(
                "operation.open",
                json!({"type": "permit", "bindings": {
                    "office": {"kind": "party", "key": "clerk"},
                    "registry": {"kind": "party", "key": "registrar"}
                }}),
            )
            .await
            .unwrap();
        opened["operation_id"].as_str().unwrap().to_owned()
    }

    async fn frontier(&self, operation: &str, time: &str) -> Value {
        self.call(
            "operation.frontier",
            json!({"operation": operation, "as_of": time}),
        )
        .await
        .unwrap()
    }

    async fn record(&self, operation: &str, items: Value) -> Result<Value, RuntimeError> {
        self.call(
            "operation.record",
            json!({"operation": operation, "items": items}),
        )
        .await
    }
}

fn by_type(key: &str, act_type: &str, done_by: Value) -> Value {
    let mut item = json!({"kind": "act", "key": key, "act_type": act_type, "observed_at": D1});
    for (name, value) in done_by.as_object().expect("by or role") {
        item[name] = value.clone();
    }
    item
}

fn status(view: &Value, step: &str) -> Value {
    view["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["step"] == step)
        .map_or(Value::Null, |row| row["status"].clone())
}

/// A3.6: the act goes on every fitting step no activate rule conditions, and the frontier reads
/// the one row as an act of each. A retry of the same item replays the first placement; the
/// same key with another item is refused.
#[tokio::test]
async fn an_act_by_act_type_is_placed_on_every_fitting_step_and_replays_its_placement() {
    let store = Store::new();
    let operation = store.opened().await;
    let stamp = by_type("s1", "stamp", json!({"by": "office"}));
    let recorded = store
        .record(&operation, json!([stamp.clone()]))
        .await
        .unwrap();
    assert_eq!(recorded["recorded"][0]["replayed"], false, "{recorded}");
    assert_eq!(
        recorded["recorded"][0]["steps"],
        json!(["stamp", "seal"]),
        "{recorded}"
    );
    let frontier = store.frontier(&operation, D2).await;
    assert_eq!(status(&frontier, "stamp"), "done", "{frontier}");
    assert_eq!(status(&frontier, "seal"), "done", "{frontier}");

    let replay = store
        .record(&operation, json!([stamp.clone()]))
        .await
        .unwrap();
    assert_eq!(replay["recorded"][0]["replayed"], true, "{replay}");
    assert_eq!(
        replay["recorded"][0]["steps"],
        json!(["stamp", "seal"]),
        "{replay}"
    );
    let error = store
        .record(
            &operation,
            json!([by_type("s1", "stamp", json!({"role": "clerk"}))]),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("caller_key_conflict"), "{error}");
}

/// A3.6 on a type with variants: placement reads the records the operation already holds, so a
/// call carrying an act by act type beside another new record is refused by name with nothing
/// written, in either order; an item the operation already holds rides along, and placement
/// reads it.
#[tokio::test]
async fn an_act_by_act_type_rides_with_no_other_new_record_on_a_type_with_variants() {
    let store = Store::new();
    let operation = store.opened().await;
    let before = store.frontier(&operation, D3).await["records_applied"]
        .as_u64()
        .expect("records_applied");
    let town =
        json!({"kind": "fact", "key": "town", "field": "town", "value": "A", "observed_at": D1});
    let pin = json!({"kind": "variant", "key": "pin", "variant": "county", "observed_at": D1});
    let review = by_type("r1", "review", json!({"by": "office"}));
    for (other, key) in [
        (town.clone(), "town"),
        (pin, "pin"),
        (by_type("s1", "stamp", json!({"by": "office"})), "s1"),
    ] {
        for items in [
            json!([other.clone(), review.clone()]),
            json!([review.clone(), other.clone()]),
        ] {
            let error = store.record(&operation, items.clone()).await.unwrap_err();
            let message = error.to_string();
            assert!(
                message.contains("act_placement_mixed")
                    && message.contains(key)
                    && message.contains("r1"),
                "{items}: {error}"
            );
        }
    }
    assert_eq!(
        store.frontier(&operation, D3).await["records_applied"],
        json!(before)
    );

    store
        .record(&operation, json!([town.clone()]))
        .await
        .unwrap();
    let recorded = store
        .record(&operation, json!([town, review]))
        .await
        .unwrap();
    assert_eq!(recorded["recorded"][0]["replayed"], true, "{recorded}");
    assert_eq!(
        recorded["recorded"][1]["steps"],
        json!(["local"]),
        "{recorded}"
    );
}

#[tokio::test]
async fn an_act_naming_its_step_can_share_a_call_with_a_fact_on_a_type_with_variants() {
    let store = Store::new();
    let operation = store.opened().await;
    let before = store.frontier(&operation, D3).await["records_applied"]
        .as_u64()
        .expect("records_applied");
    let recorded = store
        .record(
            &operation,
            json!([
                {"kind": "fact", "key": "town", "field": "town", "value": "A", "observed_at": D1},
                {"kind": "act", "key": "review", "step": "local", "observed_at": D1}
            ]),
        )
        .await
        .unwrap();
    assert_eq!(
        recorded["recorded"].as_array().unwrap().len(),
        2,
        "{recorded}"
    );
    assert_eq!(recorded["recorded"][0]["replayed"], false, "{recorded}");
    assert_eq!(recorded["recorded"][1]["replayed"], false, "{recorded}");
    let frontier = store.frontier(&operation, D3).await;
    assert_eq!(frontier["records_applied"], json!(before + 2), "{frontier}");
    assert_eq!(frontier["variant"]["name"], "town", "{frontier}");
    assert_eq!(status(&frontier, "local"), "done", "{frontier}");
}

/// A3.6: the steps considered are the type's and its resolved variant's, or those common to
/// every variant while it is undecided; a step an activate rule conditions is never chosen; an
/// act that fits nothing, or names a slot the type lacks, is refused with nothing written. A
/// replay after the variant changed keeps the first placement.
#[tokio::test]
async fn an_act_by_act_type_reads_the_variant_and_refuses_what_it_cannot_place() {
    let store = Store::new();
    let operation = store.opened().await;
    let before = store.frontier(&operation, D3).await["records_applied"]
        .as_u64()
        .expect("records_applied");
    for (item, expected) in [
        (
            by_type("r", "review", json!({"by": "office"})),
            "act_unplaced",
        ),
        (
            by_type("r", "audit", json!({"by": "registry"})),
            "act_ambiguous",
        ),
        (
            by_type("r", "issue", json!({"by": "registry"})),
            "act_unplaced",
        ),
        (
            by_type("r", "stamp", json!({"by": "nowhere"})),
            "unknown_slot",
        ),
        (
            by_type("r", "stamp", json!({"by": "office", "document_type": "x"})),
            "only on an operation opened with no type",
        ),
        (
            by_type("r", "stamp", json!({"by": "office", "step": "stamp"})),
            "step or act_type, not both",
        ),
    ] {
        let error = store
            .record(&operation, json!([item.clone()]))
            .await
            .unwrap_err();
        assert!(error.to_string().contains(expected), "{item}: {error}");
    }
    let error = store
        .record(
            &operation,
            json!([by_type("r", "audit", json!({"by": "registry"}))]),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("audit"), "{error}");
    assert_eq!(
        store.frontier(&operation, D3).await["records_applied"],
        json!(before)
    );

    store
        .record(
            &operation,
            json!([{"kind": "fact", "key": "town", "field": "town", "value": "A", "observed_at": D1}]),
        )
        .await
        .unwrap();
    let review = by_type("r1", "review", json!({"role": "clerk"}));
    let recorded = store
        .record(&operation, json!([review.clone()]))
        .await
        .unwrap();
    assert_eq!(
        recorded["recorded"][0]["steps"],
        json!(["local"]),
        "{recorded}"
    );
    assert_eq!(
        status(&store.frontier(&operation, D1).await, "local"),
        "done"
    );

    store
        .record(
            &operation,
            json!([{"kind": "variant", "key": "pin", "variant": "county", "observed_at": D2}]),
        )
        .await
        .unwrap();
    let replay = store.record(&operation, json!([review])).await.unwrap();
    assert_eq!(replay["recorded"][0]["replayed"], true, "{replay}");
    assert_eq!(replay["recorded"][0]["steps"], json!(["local"]), "{replay}");
    let placed_again = store
        .record(
            &operation,
            json!([by_type("r2", "review", json!({"by": "office"}))]),
        )
        .await
        .unwrap();
    assert_eq!(
        placed_again["recorded"][0]["steps"],
        json!(["regional"]),
        "{placed_again}"
    );
}
