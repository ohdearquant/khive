//! A slot that declares a kind takes an identity of that kind alone. operation.open,
//! operation.bind and a binding item of operation.record refuse another kind as
//! slot_kind_mismatch, reading both kinds in the term lists of the namespace that publishes the
//! type. operation.import_records keeps a binding as written.

use khive_pack_operation::OperationPack;
use khive_runtime::{
    KhiveRuntime, PackRegistry, RequestIdentity, RuntimeConfig, RuntimeError, VerbRegistry,
    VerbRegistryBuilder,
};
use khive_types::Pack;
use serde_json::{json, Map, Value};

use khive_pack_forms as _;
use khive_pack_kg as _;

const TYPES: &str = "desk-types";
const OFFICE: &str = "local";

struct Store {
    registry: VerbRegistry,
    _runtime: KhiveRuntime,
}

impl Store {
    /// A store whose type namespace holds one form, for its terms, and the desk type: an office
    /// slot of kind party and a helper slot that declares no kind.
    async fn new() -> Self {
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
        .expect("in-memory runtime");
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some("clerk".to_owned()));
        PackRegistry::register_packs(&packs, runtime.clone(), &mut builder).expect("packs");
        let registry = builder.build().expect("registry");
        registry
            .apply_schema_plans_with_map(&Default::default(), runtime.backend())
            .expect("schema");
        runtime.install_edge_rules(registry.all_edge_rules());
        let store = Self {
            registry,
            _runtime: runtime,
        };
        store
            .as_actor(
                TYPES,
                "forms.load",
                json!({"namespace": TYPES, "document": {
                    "form_id": "DESK", "revision": "2026-01", "title": "Desk form",
                    "source": {"url": "https://forms.example/desk.pdf", "sha256": format!("{:064x}", 1)},
                    "terms": {"kinds": [{"name": "party", "aliases": ["counterparty"]}, "account"],
                        "roles": ["clerk"]},
                    "subjects": [{"id": "office", "kind": "party", "role": "clerk"}],
                    "fields": [{"name": "town", "definition": "The town.", "value_type": "text"}],
                    "items": [{"label": "Town", "page": 1, "order": 1, "item_kind": "text",
                        "relation": "states", "about": "office", "field": "town"}]
                }}),
            )
            .await
            .expect("forms.load");
        store
            .as_actor(
                TYPES,
                "operation.define",
                json!({"namespace": TYPES, "document": {"operation_types": [{
                    "id": "desk", "version": 1,
                    "slots": [{"name": "office", "kind": "party", "role": "clerk"}, {"name": "helper"}],
                    "steps": [{"name": "review", "by": "office", "act": "review", "outcome": true}]
                }]}}),
            )
            .await
            .expect("define");
        store
    }

    async fn as_actor(
        &self,
        namespace: &str,
        verb: &str,
        params: Value,
    ) -> Result<Value, RuntimeError> {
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

    async fn call(&self, verb: &str, params: Value) -> Result<Value, RuntimeError> {
        self.as_actor(OFFICE, verb, params).await
    }

    async fn open(&self, bindings: Value) -> String {
        let opened = self
            .call(
                "operation.open",
                json!({"type": "desk", "bindings": bindings}),
            )
            .await
            .unwrap_or_else(|e| panic!("open {bindings}: {e}"));
        opened["operation_id"]
            .as_str()
            .expect("operation id")
            .to_owned()
    }

    /// Every operation of the office namespace, as a records document.
    async fn held(&self) -> Value {
        self.call("operation.export_records", json!({}))
            .await
            .expect("export")
    }

    async fn import(&self, document: &Value) -> Result<Value, RuntimeError> {
        self.call("operation.import_records", json!({"document": document}))
            .await
    }
}

fn office(kind: &str, key: &str) -> Value {
    json!({"office": {"kind": kind, "key": key}})
}

fn binding(key: &str, slot: &str, kind: &str) -> Value {
    json!([{"kind": "binding", "key": key, "slot": slot, "identity": {"kind": kind, "key": key}}])
}

fn assert_mismatch(refused: &str, kind: &str) {
    assert!(refused.contains("slot_kind_mismatch"), "{refused}");
    assert!(
        refused.contains("slot office of desk is of kind party"),
        "{refused}"
    );
    assert!(refused.contains(&format!("is of kind {kind}")), "{refused}");
}

fn sorted(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut out = Map::new();
            for key in keys {
                out.insert(key.clone(), sorted(&map[key]));
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(sorted).collect()),
        other => other.clone(),
    }
}

/// The digest of a payload recorded with no stated time.
fn digest_of(payload: &Value) -> String {
    let envelope = json!({"payload": payload, "observed_at_us": Value::Null});
    let bytes = serde_json::to_string(&sorted(&envelope)).expect("envelope");
    format!("blake3:{}", blake3::hash(bytes.as_bytes()).to_hex())
}

#[tokio::test]
async fn open_bind_and_record_refuse_an_identity_of_another_kind_than_the_slot() {
    let store = Store::new().await;

    // Another term of the list, a kind no list holds, and one more: each refused by open,
    // which writes nothing.
    for kind in ["account", "system", "robot"] {
        let refused = store
            .call(
                "operation.open",
                json!({"type": "desk", "bindings": office(kind, "k")}),
            )
            .await
            .expect_err("another kind")
            .to_string();
        assert_mismatch(&refused, kind);
    }
    assert_eq!(store.held().await["operations"], json!([]));

    // The slot's kind, in another case or by an alias, is taken; a slot that declares no kind
    // takes any.
    store.open(office("party", "p")).await;
    store.open(office("Party", "q")).await;
    store.open(office("counterparty", "c")).await;
    store
        .open(json!({"helper": {"kind": "robot", "key": "r"}}))
        .await;

    // bind refuses another kind and takes the slot's.
    let bound = store.open(json!({})).await;
    for kind in ["account", "robot"] {
        let refused = store
            .call(
                "operation.bind",
                json!({"operation": bound, "slot": "office", "identity": {"kind": kind, "key": "b"}}),
            )
            .await
            .expect_err("another kind")
            .to_string();
        assert_mismatch(&refused, kind);
    }
    store
        .call(
            "operation.bind",
            json!({"operation": bound, "slot": "office", "identity": {"kind": "party", "key": "b"}}),
        )
        .await
        .expect("the slot's kind");

    // A binding item of record refuses another kind and takes the slot's.
    let recorded = store.open(json!({})).await;
    for kind in ["account", "robot"] {
        let refused = store
            .call(
                "operation.record",
                json!({"operation": recorded, "items": binding("r1", "office", kind)}),
            )
            .await
            .expect_err("another kind")
            .to_string();
        assert_mismatch(&refused, kind);
    }
    store
        .call(
            "operation.record",
            json!({"operation": recorded, "items": binding("r1", "office", "party")}),
        )
        .await
        .expect("the slot's kind");
    store
        .call(
            "operation.record",
            json!({"operation": recorded, "items": binding("r2", "helper", "robot")}),
        )
        .await
        .expect("a slot that declares no kind");
}

/// define takes a slot kind only when a term list of the namespace holds it, so a slot and an
/// identity can never meet on a word no list holds: an identity of such a kind is refused.
#[tokio::test]
async fn a_slot_kind_no_list_holds_is_refused_at_define() {
    let store = Store::new().await;
    let refused = store
        .as_actor(
            TYPES,
            "operation.define",
            json!({"namespace": TYPES, "document": {"operation_types": [{
                "id": "bench", "version": 1,
                "slots": [{"name": "tool", "kind": "robot", "role": "clerk"}],
                "steps": [{"name": "run", "by": "tool", "act": "run", "outcome": true}]
            }]}}),
        )
        .await
        .expect_err("a slot of a kind no list holds")
        .to_string();
    assert!(refused.contains("unknown_term"), "{refused}");
    assert!(
        refused.contains("slot tool names the kind \"robot\""),
        "{refused}"
    );
    let opened = store
        .call(
            "operation.open",
            json!({"type": "bench", "bindings": {"tool": {"kind": "robot", "key": "t"}}}),
        )
        .await;
    assert!(opened.is_err(), "no bench type was published: {opened:?}");
}

#[tokio::test]
async fn a_held_binding_of_another_kind_survives_export_and_import() {
    let a = Store::new().await;
    let operation = a.open(office("party", "clerk-1")).await;

    // The document a store holding a binding of another kind exports: the binding written before
    // open checked the kind.
    let mut document = a.held().await;
    let record = document["operations"][0]["records"]
        .as_array_mut()
        .expect("records")
        .iter_mut()
        .find(|record| record["payload"]["kind"] == "binding")
        .expect("the binding");
    record["payload"]["identity"]["kind"] = json!("account");
    record["payload_digest"] = json!(digest_of(&record["payload"]));

    let b = Store::new().await;
    b.import(&document)
        .await
        .expect("a held binding of another kind imports as written");
    assert_eq!(b.held().await, document);
    let c = Store::new().await;
    c.import(&b.held().await).await.expect("imports again");
    assert_eq!(c.held().await, document);

    // The operation records on beside it.
    b.call(
        "operation.record",
        json!({"operation": operation, "items": binding("h1", "helper", "robot")}),
    )
    .await
    .expect("a binding beside the held one");

    // A retry of the held binding replays: an item the operation holds is not checked against
    // its slot again.
    let key = document["operations"][0]["records"]
        .as_array()
        .expect("records")
        .iter()
        .find(|record| record["payload"]["kind"] == "binding")
        .expect("the binding")["caller_key"]
        .clone();
    let replayed = b
        .call(
            "operation.record",
            json!({"operation": operation, "items": [{"kind": "binding", "key": key,
                "slot": "office", "identity": {"kind": "account", "key": "clerk-1"}}]}),
        )
        .await
        .expect("a retry of the held binding");
    assert_eq!(replayed["recorded"][0]["replayed"], true, "{replayed}");
}
