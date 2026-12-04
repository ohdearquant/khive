//! Variant selection and record admission through the operation pack (ADR-222 A5.2).
use khive_pack_operation::OperationPack;
use khive_runtime::{
    KhiveRuntime, PackRegistry, RequestIdentity, RuntimeConfig, RuntimeError, VerbRegistry,
    VerbRegistryBuilder,
};
use khive_types::Pack;
use serde_json::{json, Value};

use khive_pack_forms as _;
use khive_pack_kg as _;

const TYPES: &str = "variant-types";
const D1: &str = "2030-01-01T09:00:00.000000Z";
const D2: &str = "2030-01-02T09:00:00.000000Z";
const D3: &str = "2030-01-03T09:00:00.000000Z";
const PAST: &str = "2020-01-01T09:00:00.000000Z";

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
        // A call that names a namespace reads that namespace alone, so only the publishing
        // verbs name one; the operation verbs read the caller's visible namespaces.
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

    async fn opened(&self) -> String {
        self.call("forms.load",json!({"document":{
            "form_id":"VARIANT-1","revision":"2030-01","title":"Permit town",
            "source":{"url":"https://forms.example/VARIANT-1.pdf","sha256":"1".repeat(64)},
            "terms":{"kinds":["party"],"roles":["clerk"]},
            "subjects":[{"id":"office","kind":"party","role":"clerk"}],
            "fields":[{"name":"town","definition":"The municipality for this permit.","value_type":"text"}],
            "items":[{"label":"Town","page":1,"order":1,"item_kind":"text","relation":"states","about":"office","field":"town"}]
        }})).await.unwrap();
        self.call("operation.define",json!({"document":{"operation_types":[{
            "id":"permit","version":1,"slots":[{"name":"office"}],
            "steps":[{"name":"local","by":"office"},{"name":"regional","by":"office"},{"name":"issue","by":"office","after":["local","regional"],"outcome":true}],
            "variants":[{"name":"town","when":[{"fact":{"field":"town","equals":"A"}}],"steps":["local"]},{"name":"county","when":[],"steps":["regional"]}]
        }]}})).await.unwrap();
        let opened = self
            .call(
                "operation.open",
                json!({"type":"permit","bindings":{"office":{"kind":"party","key":"clerk"}}}),
            )
            .await
            .unwrap();
        opened["operation_id"].as_str().unwrap().to_owned()
    }

    async fn frontier(&self, operation: &str, time: &str) -> Value {
        self.call(
            "operation.frontier",
            json!({"operation":operation,"as_of":time}),
        )
        .await
        .unwrap()
    }

    /// The frontier with no as-of time, which reads the history as of now.
    async fn frontier_now(&self, operation: &str) -> Value {
        self.call("operation.frontier", json!({"operation":operation}))
            .await
            .unwrap()
    }

    async fn record(&self, operation: &str, items: Value) -> Result<Value, RuntimeError> {
        self.call(
            "operation.record",
            json!({"operation":operation,"items":items}),
        )
        .await
    }
}

fn pin(key: &str, variant: &str, time: &str) -> Value {
    json!({"kind":"variant","key":key,"variant":variant,"observed_at":time})
}

fn has_step(view: &Value, step: &str) -> bool {
    view["steps"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["step"] == step)
}

#[tokio::test]
async fn variant_records_select_from_observed_time_and_preserve_outside_acts() {
    let store = Store::new();
    let operation = store.opened().await;
    let recorded = store
        .record(
            &operation,
            json!([
                {"kind":"fact","key":"town-fact","field":"town","value":"A","observed_at":D1},
                {"kind":"act","key":"regional-act","step":"regional","observed_at":D1},
                pin("county-pin","county",D2), pin("town-pin","town",D3)
            ]),
        )
        .await
        .unwrap();
    let before = store.frontier(&operation, D1).await;
    assert_eq!(before["variant"]["name"], "town");
    assert_eq!(before["variant"]["by"], "selector");
    assert_eq!(before["variant"]["since"], D1);
    assert!(!has_step(&before, "regional"));
    let pinned = store.frontier(&operation, D2).await;
    assert_eq!(pinned["variant"]["name"], "county");
    assert_eq!(pinned["variant"]["since"], D2);
    assert_eq!(
        pinned["variant"]["records"],
        json!([recorded["recorded"][2]["sequence"]])
    );
    assert!(pinned["steps"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["step"] == "regional" && row["status"] == "done"));
    let later = store.frontier(&operation, D3).await;
    assert_eq!(later["variant"]["name"], "town");
    assert!(!has_step(&later, "regional"));
    let replay = store
        .record(&operation, json!([pin("county-pin", "county", D2)]))
        .await
        .unwrap();
    assert_eq!(replay["recorded"][0]["replayed"], true);
    assert_eq!(
        store.frontier(&operation, D3).await["variant"],
        later["variant"]
    );
}

#[tokio::test]
async fn unknown_variant_refuses_the_whole_call_and_variant_keys_remain_idempotent() {
    let store = Store::new();
    let operation = store.opened().await;
    let error = store
        .record(
            &operation,
            json!([pin("valid", "town", D1), pin("bad", "missing", D1)]),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("unknown_variant"), "{error}");
    let first = store
        .record(&operation, json!([pin("valid", "town", D1)]))
        .await
        .unwrap();
    assert_eq!(first["recorded"][0]["replayed"], false);
    let same = store
        .record(&operation, json!([pin("valid", "town", D1)]))
        .await
        .unwrap();
    assert_eq!(same["recorded"][0]["replayed"], true);
    let error = store
        .record(&operation, json!([pin("valid", "county", D1)]))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("caller_key_conflict"), "{error}");
    let mut invalid = pin("extra", "town", D1);
    invalid["step"] = json!("local");
    assert!(store
        .record(&operation, json!([invalid]))
        .await
        .unwrap_err()
        .to_string()
        .contains("takes no field"));
}

#[tokio::test]
async fn a_pin_observed_after_the_as_of_time_is_not_selected_until_that_time() {
    let store = Store::new();
    let later = store.opened().await;
    // Town B fails the town selector, so without a pin the selector picks county.
    store
        .record(
            &later,
            json!([
                {"kind":"fact","key":"town-fact","field":"town","value":"B","observed_at":PAST},
                pin("town-pin", "town", D2)
            ]),
        )
        .await
        .unwrap();
    assert_eq!(
        store.frontier(&later, D1).await["variant"]["name"],
        "county"
    );
    assert_eq!(store.frontier(&later, D2).await["variant"]["name"], "town");
    assert_eq!(store.frontier(&later, D3).await["variant"]["name"], "town");
    // No as-of time reads as of now, and now is before D2.
    let now = store.frontier_now(&later).await;
    assert_eq!(now["variant"]["name"], "county");
    assert_eq!(now["variant"]["by"], "selector");
    // A pin observed before now is applied by the same read.
    let earlier = store.opened().await;
    store
        .record(&earlier, json!([pin("town-pin", "town", PAST)]))
        .await
        .unwrap();
    assert_eq!(
        store.frontier_now(&earlier).await["variant"]["name"],
        "town"
    );
}

#[tokio::test]
async fn of_two_pins_observed_at_the_same_time_the_later_sequence_wins() {
    let store = Store::new();
    for (first, second) in [("county", "town"), ("town", "county")] {
        let operation = store.opened().await;
        let one = store
            .record(&operation, json!([pin("first", first, D1)]))
            .await
            .unwrap();
        let two = store
            .record(&operation, json!([pin("second", second, D1)]))
            .await
            .unwrap();
        assert!(
            two["recorded"][0]["sequence"].as_i64().unwrap()
                > one["recorded"][0]["sequence"].as_i64().unwrap()
        );
        for time in [D1, D2] {
            let view = store.frontier(&operation, time).await;
            assert_eq!(
                view["variant"]["name"], second,
                "{first} then {second} at {time}"
            );
        }
    }
}
