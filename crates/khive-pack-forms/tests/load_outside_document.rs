//! What `forms.load` decides from nodes its document does not name: a second field that
//! answers to a wording the document uses, and a form waiting on a relation to the form the
//! document loads. Run against an in-memory store with the kg and forms packs installed.

use khive_pack_forms::FormsPack;
use khive_runtime::{KhiveRuntime, PackRegistry, RuntimeConfig, VerbRegistry, VerbRegistryBuilder};
use khive_storage::Entity;
use khive_types::{Namespace, Pack};
use serde_json::{json, Value};
use uuid::Uuid;

use khive_pack_kg as _;

struct Store {
    registry: VerbRegistry,
    runtime: KhiveRuntime,
}

impl Store {
    fn new() -> Self {
        let packs = vec!["kg".to_owned(), FormsPack::NAME.to_owned()];
        let runtime = KhiveRuntime::new(RuntimeConfig {
            db_path: None,
            packs: packs.clone(),
            ..RuntimeConfig::no_embeddings()
        })
        .expect("in-memory runtime");
        let mut builder = VerbRegistryBuilder::new();
        PackRegistry::register_packs(&packs, runtime.clone(), &mut builder)
            .expect("kg and forms are discovered through their factories");
        let registry = builder.build().expect("registry");
        registry
            .apply_schema_plans_with_map(&Default::default(), runtime.backend())
            .expect("pack schema installation");
        runtime.install_edge_rules(registry.all_edge_rules());
        Self { registry, runtime }
    }

    async fn load(&self, document: Value) -> Value {
        let reply = self
            .registry
            .dispatch("forms.load", json!({"document": document}))
            .await
            .unwrap_or_else(|e| panic!("forms.load: {e}"));
        assert_eq!(reply["loaded"], true, "{reply}");
        reply
    }

    async fn refused_load(&self, document: Value) -> String {
        match self
            .registry
            .dispatch("forms.load", json!({"document": document}))
            .await
        {
            Ok(reply) => panic!("forms.load was accepted: {reply}"),
            Err(error) => error.to_string(),
        }
    }

    /// The edges of `relation` in the export, each as (source key, target key).
    async fn edges(&self, relation: &str) -> Vec<(String, String)> {
        let export = self
            .registry
            .dispatch("forms.export", json!({}))
            .await
            .expect("forms.export");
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

    /// A field written straight to the store, as no forms verb writes one: it answers to
    /// `alias` and holds no claim on any wording.
    async fn unclaimed_field(&self, name: &str, alias: &str) {
        let token = self
            .runtime
            .authorize(Namespace::local())
            .expect("namespace");
        let mut field = Entity::minimal(
            Uuid::new_v4(),
            token.namespace().as_str(),
            "concept",
            name.to_owned(),
            1,
            1,
        );
        field.entity_type = Some("field".to_owned());
        field.properties = Some(json!({
            "definition": "Name of the person who sends the payment.",
            "value_type": "text",
            "aliases": [alias],
        }));
        self.runtime
            .entities(&token)
            .expect("entity store")
            .upsert_entities(vec![field])
            .await
            .expect("the field is written");
    }
}

fn document(form_id: &str, n: u8, fields: Value, items: Value, relations: Value) -> Value {
    json!({
        "form_id": form_id,
        "revision": "1",
        "title": format!("Form {form_id}"),
        "source": {"url": format!("https://forms.example/outside-{n}.pdf"), "sha256": n.to_string().repeat(64)},
        "fields": fields,
        "items": items,
        "relations": relations,
    })
}

fn payer_name() -> Value {
    json!({"name": "payer name", "definition": "Name of the person who pays.", "value_type": "text"})
}

fn asking(field: &str) -> Value {
    json!([{"label": "Payer", "page": 1, "order": 1, "item_kind": "text", "filled_by": "customer", "field": field}])
}

/// A field the document never names by its own name still answers to the document's
/// wording, and holds no claim a keyed read could find it by: the load counts it as an owner.
#[tokio::test(flavor = "multi_thread")]
async fn a_second_owner_of_a_wording_the_document_does_not_name_still_counts() {
    let store = Store::new();
    store
        .load(document(
            "PAY-1",
            1,
            json!([payer_name()]),
            asking("payer name"),
            json!([]),
        ))
        .await;
    // Control: with one owner, an item naming the wording binds it.
    let control = store
        .load(document(
            "PAY-2",
            2,
            json!([]),
            asking("payer name"),
            json!([]),
        ))
        .await;
    assert_eq!(control["items"][0]["field"], "payer name", "{control}");

    store.unclaimed_field("remitter name", "payer name").await;

    let refused = store
        .refused_load(document(
            "PAY-3",
            3,
            json!([]),
            asking("payer name"),
            json!([]),
        ))
        .await;
    assert!(
        refused.contains(
            "\"payer name\" may mean more than one field (\"payer name\", \"remitter name\")"
        ),
        "{refused}"
    );

    let listed = store
        .load(document(
            "PAY-4",
            4,
            json!([payer_name()]),
            asking("payer name"),
            json!([]),
        ))
        .await;
    assert_eq!(listed["counts"]["fields_reused"], 0, "{listed}");
    assert!(
        listed["warnings"].to_string().contains(
            "field \\\"payer name\\\" is already named by \\\"payer name\\\", \\\"remitter name\\\" with another meaning"
        ),
        "{listed}"
    );
}

/// A form waiting on a relation to the form loaded gets its relation written though the
/// loaded document shares no text with it.
#[tokio::test(flavor = "multi_thread")]
async fn a_form_waiting_on_the_loaded_form_is_completed_though_the_document_never_names_it() {
    let store = Store::new();
    let waiting = store
        .load(document(
            "WAIT-1",
            5,
            json!([{"name": "alpha", "definition": "The first thing.", "value_type": "text"}]),
            json!([{"label": "Alpha", "page": 1, "order": 1, "item_kind": "text", "filled_by": "customer", "field": "alpha"}]),
            json!([{"relation": "depends_on", "form": "LATER-1", "revision": "1"}]),
        ))
        .await;
    assert_eq!(waiting["counts"]["relations_pending"], 1, "{waiting}");
    assert!(store.edges("depends_on").await.is_empty());

    let later = store
        .load(document(
            "LATER-1",
            6,
            json!([{"name": "omega", "definition": "The last thing.", "value_type": "text"}]),
            json!([{"label": "Omega", "page": 1, "order": 1, "item_kind": "text", "filled_by": "customer", "field": "omega"}]),
            json!([]),
        ))
        .await;
    assert_eq!(
        later["relations_completed"],
        json!([{"form": "form:WAIT-1@1", "relation": "depends_on"}]),
        "{later}"
    );
    assert_eq!(
        store.edges("depends_on").await,
        vec![("form:WAIT-1@1".to_owned(), "form:LATER-1@1".to_owned())]
    );
}
