//! The printed identifiers of a form revision survive its views and export.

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

fn document() -> Value {
    json!({
        "form_id": "APPLICATION", "revision": "1", "title": "Application",
        "source": {"url": "https://example.invalid/application.pdf", "sha256": "2".repeat(64)}
    })
}

async fn form_views(store: &Store) -> (Value, Value) {
    let neighbourhood = store
        .call("forms.neighbourhood", json!({"node": "APPLICATION"}))
        .await;
    let subjects = store
        .call("forms.subjects", json!({"form": "APPLICATION"}))
        .await;
    (neighbourhood["node"].clone(), subjects["form"].clone())
}

#[tokio::test]
async fn printed_identifiers_survive_views_export_and_replay() {
    let source = Store::new();
    let mut form = document();
    form["printed_number"] = json!("  007-A / 2  ");
    form["printed_edition"] = json!(" Edition 04/24 ");
    source
        .call("forms.load", json!({"document": form.clone()}))
        .await;
    let (node, citation) = form_views(&source).await;
    for view in [&node, &citation] {
        assert_eq!(view["printed_number"], "  007-A / 2  ");
        assert_eq!(view["printed_edition"], " Edition 04/24 ");
    }
    assert_eq!(citation["form_id"], "APPLICATION");
    assert_eq!(citation["revision"], "1");

    let export = source.call("forms.export", json!({})).await;
    let properties = &export["nodes"]
        .as_array()
        .expect("nodes")
        .iter()
        .find(|node| node["type"] == "form")
        .expect("form")["properties"];
    assert_eq!(properties["printed_number"], "  007-A / 2  ");
    assert_eq!(properties["printed_edition"], " Edition 04/24 ");

    let target = Store::new();
    target
        .call("forms.replay", json!({"document": export.clone()}))
        .await;
    assert_eq!(target.call("forms.export", json!({})).await, export);
    let (replayed, replayed_citation) = form_views(&target).await;
    assert_eq!(replayed["printed_number"], node["printed_number"]);
    assert_eq!(replayed["printed_edition"], node["printed_edition"]);
    assert_eq!(
        replayed_citation["printed_number"],
        citation["printed_number"]
    );
    assert_eq!(
        replayed_citation["printed_edition"],
        citation["printed_edition"]
    );

    form["printed_number"] = json!("a different number");
    form["printed_edition"] = json!("a different edition");
    let loaded_again = source.call("forms.load", json!({"document": form})).await;
    assert_eq!(loaded_again["loaded"], false);
    assert_eq!(
        form_views(&source).await.0["printed_number"],
        "  007-A / 2  "
    );
    assert_eq!(
        form_views(&source).await.0["printed_edition"],
        " Edition 04/24 "
    );
}

#[tokio::test]
async fn absent_identifiers_leave_legacy_views_and_exports_unchanged() {
    let store = Store::new();
    let mut form = document();
    form["printed_number"] = Value::Null;
    store.call("forms.load", json!({"document": form})).await;
    let (node, citation) = form_views(&store).await;
    for view in [&node, &citation] {
        assert!(view.get("printed_number").is_none());
        assert!(view.get("printed_edition").is_none());
    }
    let export = store.call("forms.export", json!({})).await;
    let properties = &export["nodes"]
        .as_array()
        .expect("nodes")
        .iter()
        .find(|node| node["type"] == "form")
        .expect("form")["properties"];
    assert!(properties.get("printed_number").is_none());
    assert!(properties.get("printed_edition").is_none());
    let target = Store::new();
    target
        .call("forms.replay", json!({"document": export.clone()}))
        .await;
    assert_eq!(target.call("forms.export", json!({})).await, export);
    let (node, citation) = form_views(&target).await;
    for view in [&node, &citation] {
        assert!(view.get("printed_number").is_none());
        assert!(view.get("printed_edition").is_none());
    }
}

#[tokio::test]
async fn an_empty_printed_identifier_is_kept() {
    let store = Store::new();
    let mut form = document();
    form["printed_number"] = json!("");
    store.call("forms.load", json!({"document": form})).await;
    let (node, citation) = form_views(&store).await;
    assert_eq!(node["printed_number"], "");
    assert_eq!(citation["printed_number"], "");
}

#[tokio::test]
async fn non_string_identifiers_are_refused_without_writes() {
    let source = Store::new();
    let mut invalid = document();
    invalid["printed_number"] = json!(123);
    let before = source.call("forms.export", json!({})).await;
    let error = source
        .registry
        .dispatch("forms.load", json!({"document": invalid}))
        .await
        .expect_err("number must be text");
    assert!(
        error
            .to_string()
            .contains("printed_number must be a string"),
        "{error}"
    );
    assert_eq!(source.call("forms.export", json!({})).await, before);

    source
        .call("forms.load", json!({"document": document()}))
        .await;
    let before = source.call("forms.export", json!({})).await;
    let mut invalid = document();
    invalid["printed_edition"] = json!(false);
    let error = source
        .registry
        .dispatch("forms.load", json!({"document": invalid}))
        .await
        .expect_err("edition must be text even on an already-loaded revision");
    assert!(
        error
            .to_string()
            .contains("printed_edition must be a string"),
        "{error}"
    );
    assert_eq!(source.call("forms.export", json!({})).await, before);

    let mut export = source.call("forms.export", json!({})).await;
    let node = export["nodes"]
        .as_array_mut()
        .expect("nodes")
        .iter_mut()
        .find(|node| node["type"] == "form")
        .expect("form");
    node["properties"]["printed_edition"] = json!(123);
    let target = Store::new();
    let before = target.call("forms.export", json!({})).await;
    let error = target
        .registry
        .dispatch("forms.replay", json!({"document": export}))
        .await
        .expect_err("replayed edition must be text");
    assert!(
        error
            .to_string()
            .contains("printed_edition must be a string"),
        "{error}"
    );
    assert_eq!(target.call("forms.export", json!({})).await, before);
}

#[tokio::test]
async fn load_and_replay_apply_the_same_printed_identifier_rules() {
    for key in ["printed_number", "printed_edition"] {
        for value in [
            None,
            Some(Value::Null),
            Some(json!("")),
            Some(json!("  Édition 1  ")),
        ] {
            let source = Store::new();
            let mut form = document();
            if let Some(value) = &value {
                form[key] = value.clone();
            }
            source.call("forms.load", json!({"document": form})).await;
            let mut export = source.call("forms.export", json!({})).await;
            // Load omits null, so explicitly exercise null in the replay document too.
            let node = export["nodes"]
                .as_array_mut()
                .expect("nodes")
                .iter_mut()
                .find(|node| node["type"] == "form")
                .expect("form");
            if let Some(value) = &value {
                node["properties"][key] = value.clone();
            }
            let target = Store::new();
            target
                .call("forms.replay", json!({"document": export}))
                .await;
            if let Some(Value::String(text)) = &value {
                assert_eq!(form_views(&source).await.0[key], text.as_str());
                assert_eq!(form_views(&target).await.0[key], text.as_str());
            }
        }

        let source = Store::new();
        let before_load = source.call("forms.export", json!({})).await;
        let template = Store::new();
        template
            .call("forms.load", json!({"document": document()}))
            .await;
        let template = template.call("forms.export", json!({})).await;
        let target = Store::new();
        let before_replay = target.call("forms.export", json!({})).await;
        for value in [json!(123), json!(false), json!([]), json!({})] {
            let mut form = document();
            form[key] = value.clone();
            let load_error = source
                .registry
                .dispatch("forms.load", json!({"document": form}))
                .await
                .expect_err("non-string identifier must be refused")
                .to_string();
            let mut export = template.clone();
            let node = export["nodes"]
                .as_array_mut()
                .expect("nodes")
                .iter_mut()
                .find(|node| node["type"] == "form")
                .expect("form");
            node["properties"][key] = value;
            let replay_error = target
                .registry
                .dispatch("forms.replay", json!({"document": export}))
                .await
                .expect_err("non-string identifier must be refused")
                .to_string();
            assert!(
                load_error.contains(&format!("{key} must be a string")),
                "{load_error}"
            );
            assert_eq!(replay_error, load_error);
            assert_eq!(source.call("forms.export", json!({})).await, before_load);
            assert_eq!(target.call("forms.export", json!({})).await, before_replay);
        }
    }
}
