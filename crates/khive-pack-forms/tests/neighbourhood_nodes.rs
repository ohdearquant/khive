//! forms.neighbourhood with `nodes` (ADR-222 A22.1): a list of names answered against one
//! load of the forms graph, each entry the reply or the refusal a call with that name as
//! `node` gives. Run against an in-memory store with the kg and forms packs installed.
//!
//! One test function holds every case: the forms graph load counter is one per process, and
//! a second test running beside it in this binary would add its loads to the count.

use khive_pack_forms::{graph_loads, FormsPack};
use khive_runtime::{
    KhiveRuntime, PackRegistry, RuntimeConfig, RuntimeError, VerbRegistry, VerbRegistryBuilder,
};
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

    async fn read(&self, params: Value) -> Result<Value, RuntimeError> {
        self.registry.dispatch("forms.neighbourhood", params).await
    }

    async fn invalid(&self, params: Value) -> String {
        match self.read(params.clone()).await {
            Err(RuntimeError::InvalidInput(message)) => message,
            other => panic!("{params} was not refused as invalid input: {other:?}"),
        }
    }
}

fn form() -> Value {
    json!({
        "form_id": "NB-1", "revision": "2026-01", "title": "Neighbourhood form",
        "source": {"url": "https://forms.example/nb-1.pdf", "sha256": format!("{:064x}", 1)},
        "terms": {"kinds": ["party"], "roles": ["clerk"]},
        "subjects": [{"id": "office", "kind": "party", "role": "clerk"}],
        "fields": [
            {"name": "office name", "definition": "The office's name.", "value_type": "text"},
            {"name": "office number", "definition": "The office's number.", "value_type": "text"}
        ],
        "items": [
            {"label": "Name", "page": 1, "order": 1, "item_kind": "text", "relation": "states", "about": "office", "field": "office name"},
            {"label": "Number", "page": 1, "order": 2, "item_kind": "text", "relation": "states", "about": "office", "field": "office number"}
        ]
    })
}

#[tokio::test]
async fn nodes_answers_each_name_as_node_does_against_one_load() {
    let store = Store::new();
    let loaded = store
        .registry
        .dispatch("forms.load", json!({"document": form()}))
        .await
        .expect("the form loads");
    assert_eq!(loaded["loaded"], true, "{loaded}");

    // A field, a form, a term, a name nothing has, a repeat and a malformed id.
    let names = [
        "office name",
        "NB-1",
        "role:clerk",
        "no such field",
        "office name",
        "document_type:nothing",
    ];
    let before = graph_loads();
    let listed = store
        .read(json!({"nodes": names, "depth": 2}))
        .await
        .expect("a list of names is answered");
    assert_eq!(
        graph_loads() - before,
        1,
        "the list is read against one load of the forms graph"
    );
    assert_eq!(listed["depth"], 2, "{listed}");
    let replies = listed["replies"].as_array().expect("replies");
    assert_eq!(replies.len(), names.len(), "one entry per name: {listed}");
    for (name, entry) in names.iter().zip(replies) {
        assert_eq!(entry["node"], json!(name), "entries keep the order given");
        match store.read(json!({"node": name, "depth": 2})).await {
            Ok(reply) => {
                assert_eq!(entry["reply"], reply, "{name}: the reply node gives");
                assert!(entry.get("refused").is_none(), "{entry}");
            }
            Err(RuntimeError::InvalidInput(message)) => {
                assert_eq!(
                    entry["refused"],
                    json!(message),
                    "{name}: the refusal node gives"
                );
                assert!(entry.get("reply").is_none(), "{entry}");
            }
            Err(error) => panic!("{name}: {error}"),
        }
    }
    assert!(replies[3]["refused"].is_string(), "{}", replies[3]);
    assert!(replies[5]["refused"].is_string(), "{}", replies[5]);
    assert_eq!(
        replies[0], replies[4],
        "a repeated name is answered at each place"
    );

    // The one-name form is unchanged.
    let one = store
        .read(json!({"node": "office name"}))
        .await
        .expect("one name");
    assert_eq!(one["node"]["type"], "field", "{one}");
    assert!(one.get("replies").is_none(), "{one}");

    // Refused as a whole.
    assert_eq!(
        store
            .invalid(json!({"node": "office name", "nodes": ["office name"]}))
            .await,
        "give node or nodes, not both"
    );
    assert_eq!(store.invalid(json!({})).await, "node is required");
    assert_eq!(
        store.invalid(json!({"nodes": []})).await,
        "nodes must list 1 to 1000 node names; got 0"
    );
    let too_many: Vec<String> = (0..1_001).map(|n| format!("name {n}")).collect();
    assert_eq!(
        store.invalid(json!({"nodes": too_many})).await,
        "nodes must list 1 to 1000 node names; got 1001"
    );
    let most: Vec<String> = (0..1_000).map(|n| format!("name {n}")).collect();
    let read = store
        .read(json!({"nodes": most}))
        .await
        .expect("1,000 names are answered");
    assert_eq!(read["replies"].as_array().map(Vec::len), Some(1_000));
    assert_eq!(
        store.invalid(json!({"nodes": "office name"})).await,
        "nodes must be a list of node names"
    );
    assert_eq!(
        store.invalid(json!({"nodes": ["office name", " "]})).await,
        "each entry of nodes must be a non-empty string"
    );
    assert_eq!(
        store
            .invalid(json!({"nodes": ["office name"], "depth": 4}))
            .await,
        "depth must be 1, 2 or 3"
    );
}
