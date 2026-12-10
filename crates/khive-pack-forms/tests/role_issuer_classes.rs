//! Role issuer declarations belong to readable, current form revisions.

use khive_pack_forms::FormsPack;
use khive_pack_kg as _;
use khive_runtime::{KhiveRuntime, PackRegistry, RuntimeConfig, VerbRegistry, VerbRegistryBuilder};
use khive_types::Pack;
use serde_json::{json, Value};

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
            ..RuntimeConfig::no_embeddings()
        })
        .expect("in-memory runtime");
        let mut builder = VerbRegistryBuilder::new();
        PackRegistry::register_packs(&packs, runtime.clone(), &mut builder).expect("packs");
        let registry = builder.build().expect("registry");
        registry
            .apply_schema_plans_with_map(&Default::default(), runtime.backend())
            .expect("schema");
        runtime.install_edge_rules(registry.all_edge_rules());
        Self {
            registry,
            _runtime: runtime,
        }
    }

    async fn call(&self, verb: &str, args: Value) -> Value {
        self.registry
            .dispatch(verb, args)
            .await
            .unwrap_or_else(|error| panic!("{verb}: {error}"))
    }
}

fn form(id: &str, revision: &str, roles: Value) -> Value {
    json!({"form_id": id, "revision": revision, "title": "Application",
        "source": {"url": "https://example.invalid/form.pdf", "sha256": "2".repeat(64)},
        "terms": {"roles": roles}})
}

fn role(terms: &Value, name: &str) -> Value {
    terms["terms"]["roles"]
        .as_array()
        .expect("roles")
        .iter()
        .find(|term| term["name"] == name)
        .unwrap_or_else(|| panic!("missing role {name}: {terms}"))
        .clone()
}

#[tokio::test]
async fn current_forms_contribute_union_and_replay_preserves_declarations() {
    let store = Store::new();
    let a = form(
        "A",
        "1",
        json!([
            {"name": "office", "aliases": ["desk"], "issuer_classes": ["agency", "court"]},
            {"name": "reviewer", "issuer_classes": ["agency"]},
            "plain", {"name": "object_without_classes"}
        ]),
    );
    store.call("forms.load", json!({"document": a})).await;
    let b = form(
        "B",
        "1",
        json!([
            {"name": "desk", "issuer_classes": ["agency", "registry"]}
        ]),
    );
    store.call("forms.load", json!({"document": b})).await;
    let terms = store.call("forms.terms", json!({})).await;
    assert_eq!(
        role(&terms, "office")["issuer_classes"],
        json!(["agency", "court", "registry"])
    );
    assert_eq!(
        role(&terms, "reviewer")["issuer_classes"],
        json!(["agency"])
    );
    assert_eq!(role(&terms, "plain")["issuer_classes"], json!([]));
    assert_eq!(
        role(&terms, "object_without_classes")["issuer_classes"],
        json!([])
    );

    store
        .call(
            "forms.load",
            json!({"document": form("A", "2", json!(["office"]))}),
        )
        .await;
    let terms = store.call("forms.terms", json!({})).await;
    assert_eq!(
        role(&terms, "office")["issuer_classes"],
        json!(["agency", "registry"])
    );
    assert_eq!(role(&terms, "reviewer")["issuer_classes"], json!([]));

    let export = store.call("forms.export", json!({})).await;
    assert_eq!(export["format"], "khive.forms/4");
    let forms = export["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|node| node["type"] == "form")
        .collect::<Vec<_>>();
    let first = forms
        .iter()
        .find(|node| node["properties"]["form_id"] == "A" && node["properties"]["revision"] == "1")
        .unwrap();
    let second = forms
        .iter()
        .find(|node| node["properties"]["form_id"] == "A" && node["properties"]["revision"] == "2")
        .unwrap();
    assert!(first["properties"]["role_issuer_classes"].is_array());
    assert!(second["properties"].get("role_issuer_classes").is_none());
    let target = Store::new();
    target
        .call("forms.replay", json!({"document": export.clone()}))
        .await;
    assert_eq!(target.call("forms.export", json!({})).await, export);
    let replayed = target.call("forms.terms", json!({})).await;
    assert_eq!(
        role(&replayed, "office")["issuer_classes"],
        json!(["agency", "registry"])
    );
}

#[tokio::test]
async fn issuer_declarations_require_format_four_even_when_empty() {
    for classes in [json!([]), json!(["agency"])] {
        let source = Store::new();
        let doc = form(
            "A",
            "1",
            json!([{ "name": "office", "issuer_classes": classes }]),
        );
        source.call("forms.load", json!({"document": doc})).await;
        let export = source.call("forms.export", json!({})).await;
        assert_eq!(export["format"], "khive.forms/4");
        let target = Store::new();
        let before = target.call("forms.export", json!({})).await;
        for marker in ["khive.forms/1", "khive.forms/2", "khive.forms/3"] {
            let mut downgraded = export.clone();
            downgraded["format"] = json!(marker);
            let error = target
                .registry
                .dispatch("forms.replay", json!({"document": downgraded}))
                .await
                .expect_err("older marker must refuse issuer declarations");
            assert!(
                error
                    .to_string()
                    .contains("require document format khive.forms/4"),
                "{error}"
            );
            assert_eq!(target.call("forms.export", json!({})).await, before);
        }
        target
            .call("forms.replay", json!({"document": export.clone()}))
            .await;
        assert_eq!(target.call("forms.export", json!({})).await, export);
    }

    let legacy = Store::new();
    legacy
        .call(
            "forms.load",
            json!({"document": form("A", "1", json!(["office"]))}),
        )
        .await;
    assert_eq!(
        legacy.call("forms.export", json!({})).await["format"],
        "khive.forms/1"
    );
}

#[tokio::test]
async fn format_four_round_trips_earlier_semantics_with_issuer_classes() {
    let source = Store::new();
    let doc = json!({
        "form_id": "MIXED", "revision": "1", "title": "Mixed features",
        "source": {"url": "https://forms.example/values.pdf", "sha256": "a".repeat(64)},
        "terms": {"roles": [{"name": "office", "issuer_classes": ["agency"]}]},
        "fields": [
            {"name": "Confirmed", "definition": "Whether details are confirmed.", "value_type": "boolean"},
            {"name": "Entries", "definition": "The entries provided.", "value_type": "list"}
        ],
        "items": [
            {"label": "Confirmed", "page": 1, "order": 1, "item_kind": "text", "filled_by": "customer", "field": "Confirmed", "necessity": "not_stated"},
            {"label": "Entries", "page": 1, "order": 2, "item_kind": "text", "filled_by": "customer", "field": "Entries", "necessity": "required"}
        ]
    });
    source.call("forms.load", json!({"document": doc})).await;
    let export = source.call("forms.export", json!({})).await;
    assert_eq!(export["format"], "khive.forms/4");
    let nodes = export["nodes"].as_array().unwrap();
    for (name, value_type) in [("Confirmed", "boolean"), ("Entries", "list")] {
        let field = nodes
            .iter()
            .find(|n| n["type"] == "field" && n["name"] == name)
            .unwrap();
        assert_eq!(field["properties"]["value_type"], value_type);
    }
    let item = nodes
        .iter()
        .find(|n| n["type"] == "form_item" && n["name"] == "Confirmed")
        .unwrap();
    assert_eq!(item["properties"]["necessity"], "not_stated");
    let target = Store::new();
    target
        .call("forms.replay", json!({"document": export.clone()}))
        .await;
    assert_eq!(target.call("forms.export", json!({})).await, export);
    let terms = target.call("forms.terms", json!({})).await;
    assert_eq!(role(&terms, "office")["issuer_classes"], json!(["agency"]));
}

#[tokio::test]
async fn malformed_declarations_refuse_without_writes() {
    let store = Store::new();
    let before = store.call("forms.export", json!({})).await;
    for classes in [json!(null), json!("agency"), json!([1]), json!([""])] {
        let invalid = form(
            "BAD",
            "1",
            json!([{"name": "office", "issuer_classes": classes}]),
        );
        store
            .registry
            .dispatch("forms.load", json!({"document": invalid}))
            .await
            .expect_err("malformed issuer classes must be refused");
        assert_eq!(store.call("forms.export", json!({})).await, before);
    }
    let valid = form(
        "GOOD",
        "1",
        json!([{"name": "office", "issuer_classes": ["agency"]}]),
    );
    store.call("forms.load", json!({"document": valid})).await;
    let mut export = store.call("forms.export", json!({})).await;
    let node = export["nodes"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|node| node["type"] == "form")
        .unwrap();
    node["properties"]["role_issuer_classes"][0]["issuer_classes"] = json!([1]);
    let target = Store::new();
    let empty = target.call("forms.export", json!({})).await;
    target
        .registry
        .dispatch("forms.replay", json!({"document": export}))
        .await
        .expect_err("malformed stored declarations must be refused");
    assert_eq!(target.call("forms.export", json!({})).await, empty);

    let mut orphan = store.call("forms.export", json!({})).await;
    let node = orphan["nodes"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|node| node["type"] == "form")
        .unwrap();
    node["properties"]["role_issuer_classes"][0]["role"] = json!("not-a-role");
    let error = target
        .registry
        .dispatch("forms.replay", json!({"document": orphan}))
        .await
        .expect_err("a declaration naming no role term of the document must be refused");
    assert!(
        error.to_string().contains("no role term of the document"),
        "{error}"
    );
    assert_eq!(target.call("forms.export", json!({})).await, empty);

    // A stored declaration naming no role term, written around replay, still fails the read
    // closed.
    let loaded = store
        .call(
            "forms.load",
            json!({"document": form("STORED", "1", json!([{"name": "clerk", "issuer_classes": ["agency"]}]))}),
        )
        .await;
    let id = loaded["form"]["id"].clone();
    store.call("forms.terms", json!({})).await;
    let mut properties = store.call("get", json!({"id": id})).await["properties"].clone();
    properties["role_issuer_classes"][0]["role"] = json!("not-a-role");
    store
        .call("update", json!({"id": id, "properties": properties}))
        .await;
    let error = store
        .registry
        .dispatch("forms.terms", json!({}))
        .await
        .expect_err("orphan issuer declarations must fail closed");
    assert!(
        error.to_string().contains("no readable role term"),
        "{error}"
    );
}
