//! A relation to a form that is not loaded yet waits on the form that names it and is
//! written when the named form loads. Run against an in-memory store with the kg and forms
//! packs installed.

use khive_pack_forms::FormsPack;
use khive_runtime::{KhiveRuntime, PackRegistry, RuntimeConfig, VerbRegistry, VerbRegistryBuilder};
use khive_types::Pack;
use serde_json::{json, Value};

use khive_pack_kg as _;

struct Store {
    registry: VerbRegistry,
    _runtime: KhiveRuntime,
}

impl Store {
    fn new() -> Self {
        let packs = vec!["kg".to_owned(), FormsPack::NAME.to_owned()];
        let runtime = KhiveRuntime::new(RuntimeConfig {
            db_path: None,
            packs: packs.clone(),
            actor_id: Some("forms-reader".to_owned()),
            ..RuntimeConfig::no_embeddings()
        })
        .expect("in-memory runtime");
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some("forms-reader".to_owned()));
        PackRegistry::register_packs(&packs, runtime.clone(), &mut builder)
            .expect("kg and forms are discovered through their factories");
        let registry = builder.build().expect("registry");
        registry
            .apply_schema_plans_with_map(&Default::default(), runtime.backend())
            .expect("pack schema installation");
        runtime.install_edge_rules(registry.all_edge_rules());
        Self {
            registry,
            _runtime: runtime,
        }
    }

    async fn call(&self, verb: &str, params: Value) -> Value {
        self.registry
            .dispatch(verb, params.clone())
            .await
            .unwrap_or_else(|e| panic!("{verb} {params}: {e}"))
    }

    async fn refused(&self, verb: &str, params: Value) -> String {
        match self.registry.dispatch(verb, params.clone()).await {
            Ok(reply) => panic!("{verb} {params} was accepted: {reply}"),
            Err(error) => error.to_string(),
        }
    }

    async fn load(&self, document: Value) -> Value {
        let reply = self.call("forms.load", json!({"document": document})).await;
        assert_eq!(reply["loaded"], true, "{reply}");
        reply
    }

    async fn form(&self, loaded: &Value) -> Value {
        self.call(
            "forms.neighbourhood",
            json!({"node": loaded["form"]["id"].as_str().expect("form id")}),
        )
        .await
    }

    /// The edges of `relation` in the export, each as (source key, target key).
    async fn edges(&self, relation: &str) -> Vec<(String, String)> {
        let export = self.call("forms.export", json!({})).await;
        export["edges"]
            .as_array()
            .expect("export edges")
            .iter()
            .filter(|edge| edge["relation"] == relation)
            .map(|edge| {
                (
                    edge["source"].as_str().expect("source").to_owned(),
                    edge["target"].as_str().expect("target").to_owned(),
                )
            })
            .collect()
    }
}

fn document(form_id: &str, revision: &str, n: u8, relations: Value) -> Value {
    json!({
        "form_id": form_id,
        "revision": revision,
        "title": format!("Form {form_id}"),
        "source": {"url": format!("https://forms.example/pending-{n}.pdf"), "sha256": n.to_string().repeat(64)},
        "fields": [{"name": "amount", "definition": "Sum of money to send.", "value_type": "amount"}],
        "items": [{"label": "Amount", "page": 1, "order": 1, "item_kind": "text", "filled_by": "customer", "field": "amount"}],
        "relations": relations,
    })
}

fn warnings(reply: &Value) -> String {
    reply["warnings"].to_string()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_relation_to_a_form_not_loaded_waits_and_is_written_when_that_form_loads() {
    let store = Store::new();
    let first = store
        .load(document(
            "A-1",
            "2026-01",
            1,
            json!([{"relation": "depends_on", "form": "B-1", "revision": "2026-02"}]),
        ))
        .await;
    assert_eq!(first["counts"]["relations"], 0, "{first}");
    assert_eq!(first["counts"]["relations_pending"], 1, "{first}");
    assert_eq!(first["relations_completed"], json!([]), "{first}");
    assert!(
        warnings(&first)
            .contains("the depends_on relation to B-1@2026-02 waits until B-1@2026-02 is loaded"),
        "{first}"
    );
    let waiting = store.form(&first).await;
    assert_eq!(
        waiting["relations_pending"],
        json!([{"relation": "depends_on", "form": "B-1@2026-02"}]),
        "{waiting}"
    );
    assert!(store.edges("depends_on").await.is_empty());

    let second = store.load(document("B-1", "2026-02", 2, json!([]))).await;
    assert_eq!(second["counts"]["relations_completed"], 1, "{second}");
    assert_eq!(
        second["relations_completed"],
        json!([{"form": "form:A-1@2026-01", "relation": "depends_on"}]),
        "{second}"
    );
    assert_eq!(
        store.edges("depends_on").await,
        vec![("form:A-1@2026-01".to_owned(), "form:B-1@2026-02".to_owned())]
    );
    let settled = store.form(&first).await;
    assert_eq!(settled["relations_pending"], json!([]), "{settled}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pending_relation_without_a_revision_is_written_by_the_first_revision_loaded() {
    let store = Store::new();
    let first = store
        .load(document(
            "A-1",
            "2026-01",
            1,
            json!([{"relation": "precedes", "form": "B-1"}]),
        ))
        .await;
    assert_eq!(first["counts"]["relations_pending"], 1, "{first}");
    let other = store.load(document("C-1", "2026-01", 3, json!([]))).await;
    assert_eq!(other["counts"]["relations_completed"], 0, "{other}");
    let second = store.load(document("B-1", "2026-05", 2, json!([]))).await;
    assert_eq!(second["counts"]["relations_completed"], 1, "{second}");
    assert_eq!(
        store.edges("precedes").await,
        vec![("form:A-1@2026-01".to_owned(), "form:B-1@2026-05".to_owned())]
    );
    let third = store.load(document("B-1", "2026-06", 4, json!([]))).await;
    assert_eq!(third["counts"]["relations_completed"], 0, "{third}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_symmetric_relation_both_documents_state_is_written_once() {
    let store = Store::new();
    let first = store
        .load(document(
            "A-1",
            "2026-01",
            1,
            json!([{"relation": "competes_with", "form": "B-1", "revision": "2026-02"}]),
        ))
        .await;
    assert_eq!(first["counts"]["relations_pending"], 1, "{first}");
    let second = store
        .load(document(
            "B-1",
            "2026-02",
            2,
            json!([{"relation": "competes_with", "form": "A-1", "revision": "2026-01"}]),
        ))
        .await;
    assert_eq!(second["counts"]["relations"], 1, "{second}");
    assert_eq!(second["counts"]["relations_completed"], 1, "{second}");
    assert_eq!(store.edges("competes_with").await.len(), 1);
    assert_eq!(store.form(&first).await["relations_pending"], json!([]));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_relation_to_the_form_itself_or_to_an_unclear_revision_is_not_kept() {
    let store = Store::new();
    store.load(document("B-1", "2026-01", 2, json!([]))).await;
    store.load(document("B-1", "2026-02", 3, json!([]))).await;
    let reply = store
        .load(document(
            "A-1",
            "2026-01",
            1,
            json!([
                {"relation": "precedes", "form": "A-1", "revision": "2026-01"},
                {"relation": "precedes", "form": "B-1"}
            ]),
        ))
        .await;
    assert_eq!(reply["counts"]["relations_pending"], 0, "{reply}");
    assert_eq!(reply["counts"]["relations"], 0, "{reply}");
    assert!(
        warnings(&reply).contains("the precedes relation to A-1@2026-01 was not recorded"),
        "{reply}"
    );
    assert!(
        warnings(&reply).contains("the precedes relation to B-1 was not recorded"),
        "{reply}"
    );
    assert_eq!(store.form(&reply).await["relations_pending"], json!([]));
}

#[tokio::test(flavor = "multi_thread")]
async fn pending_relations_survive_replay_and_partial_settlement() {
    fn pending(export: &Value) -> Option<&Value> {
        let holder = export["nodes"]
            .as_array()
            .expect("export nodes")
            .iter()
            .find(|node| node["key"] == "form:A-1@2026-01")
            .expect("export includes the relation holder");
        holder["properties"].get("relations_pending")
    }

    let original = Store::new();
    let first = original
        .load(document(
            "A-1",
            "2026-01",
            1,
            json!([
                {"relation": "depends_on", "form": "B-1", "revision": "2026-02"},
                {"relation": "depends_on", "form": "C-1", "revision": "2026-03"}
            ]),
        ))
        .await;
    assert_eq!(first["counts"]["relations_pending"], 2, "{first}");
    let snapshot = original.call("forms.export", json!({})).await;

    let restored = Store::new();
    let replayed = restored
        .call("forms.replay", json!({"document": snapshot}))
        .await;
    assert_eq!(replayed["replayed"], true, "{replayed}");
    let first_target = restored
        .load(document("B-1", "2026-02", 2, json!([])))
        .await;
    let completed = json!([{"form": "form:A-1@2026-01", "relation": "depends_on"}]);
    assert_eq!(
        first_target["relations_completed"], completed,
        "{first_target}"
    );
    assert_eq!(
        restored.edges("depends_on").await,
        vec![("form:A-1@2026-01".to_owned(), "form:B-1@2026-02".to_owned())]
    );
    let partial = restored.call("forms.export", json!({})).await;
    assert_eq!(
        pending(&partial),
        Some(&json!([{"relation": "depends_on", "form": "C-1@2026-03"}]))
    );

    let settled = Store::new();
    let replayed = settled
        .call("forms.replay", json!({"document": partial}))
        .await;
    assert_eq!(replayed["replayed"], true, "{replayed}");
    let last_target = settled.load(document("C-1", "2026-03", 3, json!([]))).await;
    assert_eq!(
        last_target["relations_completed"], completed,
        "{last_target}"
    );
    assert_eq!(
        settled.edges("depends_on").await,
        vec![
            ("form:A-1@2026-01".to_owned(), "form:B-1@2026-02".to_owned()),
            ("form:A-1@2026-01".to_owned(), "form:C-1@2026-03".to_owned())
        ]
    );
    assert!(pending(&settled.call("forms.export", json!({})).await).is_none());
}

fn holder_mut(export: &mut Value) -> &mut Value {
    export["nodes"]
        .as_array_mut()
        .expect("export nodes")
        .iter_mut()
        .find(|node| node["key"] == "form:A-1@2026-01")
        .expect("export includes the relation holder")
}

#[tokio::test(flavor = "multi_thread")]
async fn replay_refuses_a_pending_relation_a_load_would_not_keep() {
    let original = Store::new();
    original
        .load(document(
            "A-1",
            "2026-01",
            1,
            json!([{"relation": "depends_on", "form": "B-1", "revision": "2026-02"}]),
        ))
        .await;
    let snapshot = original.call("forms.export", json!({})).await;

    for bad in [
        json!([{"relation": "not_a_relation", "form": "B-1@2026-02"}]),
        json!([{"relation": "contains", "form": "B-1@2026-02"}]),
        json!([{"relation": "depends_on"}]),
        json!([{"relation": "depends_on", "form": " "}]),
        json!({"relation": "depends_on", "form": "B-1@2026-02"}),
    ] {
        let mut changed = snapshot.clone();
        holder_mut(&mut changed)["properties"]["relations_pending"] = bad.clone();
        let target = Store::new();
        let before = target.call("forms.export", json!({})).await;
        let refused = target
            .refused("forms.replay", json!({"document": changed}))
            .await;
        assert!(
            refused.contains("node form:A-1@2026-01 has") && refused.contains("pending"),
            "{bad}: {refused}"
        );
        assert_eq!(
            target.call("forms.export", json!({})).await,
            before,
            "{bad}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stored_pending_relation_a_load_cannot_write_stays_pending_with_a_warning() {
    let store = Store::new();
    let first = store
        .load(document(
            "A-1",
            "2026-01",
            1,
            json!([{"relation": "depends_on", "form": "B-1", "revision": "2026-02"}]),
        ))
        .await;
    let mut export = store.call("forms.export", json!({})).await;
    let mut properties = holder_mut(&mut export)["properties"].clone();
    let unknown = json!({"relation": "not_a_relation", "form": "B-1@2026-02"});
    properties["relations_pending"] =
        json!([unknown.clone(), {"relation": "depends_on", "form": "B-1@2026-02"}]);
    store
        .call(
            "update",
            json!({"id": first["form"]["id"], "properties": properties}),
        )
        .await;

    let second = store.load(document("B-1", "2026-02", 2, json!([]))).await;
    assert_eq!(
        second["relations_completed"],
        json!([{"form": "form:A-1@2026-01", "relation": "depends_on"}]),
        "{second}"
    );
    assert!(
        warnings(&second).contains(
            "the not_a_relation relation form:A-1@2026-01 holds for this form is not a relation between forms, and stays pending"
        ),
        "{second}"
    );
    assert_eq!(
        store.edges("depends_on").await,
        vec![("form:A-1@2026-01".to_owned(), "form:B-1@2026-02".to_owned())]
    );
    assert_eq!(
        store.form(&first).await["relations_pending"],
        json!([unknown])
    );
}
