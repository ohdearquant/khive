//! Rule conclusions select the existing order-plus-label identity in their own revision.

use khive_pack_forms::FormsPack;
use khive_pack_kg as _;
use khive_runtime::{
    KhiveRuntime, PackRegistry, RuntimeConfig, RuntimeError, VerbRegistry, VerbRegistryBuilder,
};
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
            actor_id: Some("selector-reader".to_owned()),
            ..RuntimeConfig::no_embeddings()
        })
        .unwrap();
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some("selector-reader".to_owned()));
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

    async fn call(&self, verb: &str, args: Value) -> Value {
        self.registry
            .dispatch(verb, args.clone())
            .await
            .unwrap_or_else(|error| panic!("{verb} {args}: {error}"))
    }

    async fn load(&self, document: Value) -> Value {
        self.call("forms.load", json!({"document": document})).await
    }

    async fn export(&self) -> Value {
        self.call("forms.export", json!({})).await
    }

    async fn refuses_atomically(&self, document: Value) -> String {
        let before = self.export().await;
        let error = self
            .registry
            .dispatch("forms.load", json!({"document": document}))
            .await
            .unwrap_err();
        assert!(matches!(error, RuntimeError::InvalidInput(_)), "{error}");
        assert_eq!(
            self.export().await,
            before,
            "a refused selector leaves no partial form, field or edge"
        );
        error.to_string()
    }
}

fn document(revision: &str, selector: Value) -> Value {
    json!({
        "form_id": "REPEATED", "revision": revision, "title": "Repeated questions",
        "source": {"url": "https://example.invalid/repeated.pdf", "sha256": "1".repeat(64)},
        "fields": [
            {"name": "First name", "definition": "The first name.", "value_type": "text"},
            {"name": "Last name", "definition": "The last name.", "value_type": "text"},
            {"name": "Gate", "definition": "Whether the first question applies.", "value_type": "choice",
                "values": [{"name": "yes", "definition": "The question applies."}]}
        ],
        "items": [
            {"label": "Name", "page": 1, "order": 7, "item_kind": "text", "filled_by": "applicant",
                "field": "First name", "necessity": "required"},
            {"label": "NAME", "page": 1, "order": 8, "item_kind": "text", "filled_by": "applicant",
                "field": "Last name", "necessity": "required"},
            {"label": "Gate", "page": 1, "order": 0, "item_kind": "choice", "filled_by": "applicant",
                "field": "Gate", "necessity": "optional"}
        ],
        "rules": [{"text": "When yes, answer the selected Name", "page": 1,
            "depends_on": [{"field": "Gate", "value": "yes"}], "enables": [{"item": selector}]}]
    })
}

fn targets(export: &Value) -> Vec<&str> {
    let mut targets: Vec<_> = export["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|edge| edge["relation"] == "enables")
        .map(|edge| edge["target"].as_str().unwrap())
        .collect();
    targets.sort_unstable();
    targets
}

fn missing_fields(check: &Value) -> Vec<&str> {
    let mut fields: Vec<_> = check["findings"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|finding| finding["kind"] == "missing")
        .map(|finding| finding["field"].as_str().unwrap())
        .collect();
    fields.sort_unstable();
    fields
}

#[tokio::test]
async fn order_and_folded_label_select_one_question_and_only_that_question_is_gated() {
    let store = Store::new();
    let loaded = store
        .load(document("r1", json!({"label": "  nAmE!  ", "order": 7})))
        .await;
    let selected = &loaded["items"][0]["id"];
    let view = store
        .call("forms.neighbourhood", json!({"node": loaded["form"]["id"]}))
        .await;
    let rule = &view["rules"][0]["id"];
    let rule_view = store
        .call("forms.neighbourhood", json!({"node": rule}))
        .await;
    let enabled: Vec<_> = rule_view["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|edge| edge["source"] == *rule && edge["relation"] == "enables")
        .collect();
    assert_eq!(enabled.len(), 1);
    assert_eq!(&enabled[0]["target"], selected);
    let shown = view["outline"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == *selected)
        .unwrap();
    assert_eq!(shown["label"], "Name");
    assert_eq!(shown["order"], 7);

    let without_gate = store
        .call("forms.check", json!({"forms": ["REPEATED@r1"]}))
        .await;
    assert_eq!(missing_fields(&without_gate), ["Last name"]);
    assert_eq!(without_gate["lines_not_asked"], 1);
    let with_gate = store
        .call(
            "forms.check",
            json!({"forms": ["REPEATED@r1"], "answers": {"Gate": "yes"}}),
        )
        .await;
    assert_eq!(missing_fields(&with_gate), ["First name", "Last name"]);
    let answered = store
        .call(
            "forms.check",
            json!({"forms": ["REPEATED@r1"],
        "answers": {"Gate": "yes", "First name": "Ada", "Last name": "Lovelace"}}),
        )
        .await;
    assert_eq!(answered["consistent"], true, "{answered}");
    let export = store.export().await;
    assert_eq!(export["format"], "khive.forms/1");
    assert_eq!(targets(&export), ["form:REPEATED@r1/item:7:name"]);
}

#[tokio::test]
async fn ambiguous_legacy_labels_and_malformed_object_selectors_refuse_atomically() {
    let store = Store::new();
    let mut existing = document("held", json!({"label": "Name", "order": 7}));
    existing["rules"] = json!([]);
    store.load(existing).await;
    let ambiguous = store
        .refuses_atomically(document("new", json!("name")))
        .await;
    assert!(ambiguous.contains("more than one item"), "{ambiguous}");
    for selector in [
        json!({"label": "Name"}),
        json!({"order": 7}),
        json!({}),
        json!({"label": "Name", "order": null}),
        json!({"label": null, "order": 7}),
        json!({"label": "Name", "order": 7, "revision": "held"}),
        json!({"label": "Name", "order": 7, "extra": null}),
        json!({"label": [], "order": 7}),
        json!({"label": "Name", "order": false}),
        json!({"label": "Name", "order": "7.0"}),
        json!({"label": "Name", "order": "9223372036854775808"}),
        json!({"label": " ", "order": 7}),
        json!({"label": "Missing", "order": 7}),
        json!({"label": "Name", "order": 99}),
        json!(null),
        json!([]),
    ] {
        store.refuses_atomically(document("new", selector)).await;
    }
}

#[tokio::test]
async fn integral_selector_orders_preserve_the_existing_parser_and_exact_content_key() {
    for (printed, selected, key_order) in [
        (json!(7), json!(" +007 "), "7"),
        (json!(0), json!(0), "0"),
        (json!(-7), json!("-7"), "-7"),
        (json!(7.0), json!(7.0), "7.0"),
    ] {
        let store = Store::new();
        let mut form = document("r1", json!({"label": "Name", "order": selected}));
        form["items"][0]["order"] = printed;
        store.load(form).await;
        assert_eq!(
            targets(&store.export().await),
            [format!("form:REPEATED@r1/item:{key_order}:name")]
        );
    }
    let store = Store::new();
    let no_approximation = store
        .refuses_atomically(document("r1", json!({"label": "Name", "order": 7.0})))
        .await;
    assert!(
        no_approximation.contains("at order 7.0"),
        "{no_approximation}"
    );
}

#[tokio::test]
async fn fractional_item_orders_load_but_fractional_object_selectors_refuse_atomically() {
    for order in [json!(7.5), json!(-7.5), json!(0.5)] {
        let store = Store::new();
        let mut printed = document("printed", json!({"label": "Name", "order": 7}));
        printed["items"][0]["order"] = order.clone();
        printed["rules"] = json!([]);
        let loaded = store.load(printed).await;
        let view = store
            .call("forms.neighbourhood", json!({"node": loaded["form"]["id"]}))
            .await;
        let item = view["outline"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["id"] == loaded["items"][0]["id"])
            .unwrap();
        assert_eq!(
            item["order"], order,
            "item loading retains fractional orders"
        );
        let exported = store.export().await;
        let expected_key = format!("form:REPEATED@printed/item:{order}:name");
        assert!(exported["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|node| node["key"] == expected_key));

        let mut selected = document("selected", json!({"label": "Name", "order": order}));
        selected["items"][0]["order"] = order.clone();
        let error = store.refuses_atomically(selected).await;
        assert!(error.contains("no fractional part"), "{error}");
    }
}

#[tokio::test]
async fn matching_label_and_order_in_another_revision_cannot_supply_the_target() {
    let store = Store::new();
    let first = store
        .load(document("r1", json!({"label": "Name", "order": 7})))
        .await;
    let second = store
        .load(document("r2", json!({"label": "Name", "order": 7})))
        .await;
    assert_ne!(first["items"][0]["id"], second["items"][0]["id"]);
    let view = store
        .call("forms.neighbourhood", json!({"node": second["form"]["id"]}))
        .await;
    let rule = &view["rules"][0]["id"];
    let rule_view = store
        .call("forms.neighbourhood", json!({"node": rule}))
        .await;
    let target = rule_view["edges"]
        .as_array()
        .unwrap()
        .iter()
        .find(|edge| edge["source"] == *rule && edge["relation"] == "enables")
        .unwrap();
    assert_eq!(target["target"], second["items"][0]["id"]);
    assert_ne!(target["target"], first["items"][0]["id"]);
    assert_eq!(
        targets(&store.export().await),
        [
            "form:REPEATED@r1/item:7:name",
            "form:REPEATED@r2/item:7:name"
        ]
    );
    let mut absent = document("r3", json!({"label": "Name", "order": 7}));
    absent["items"][0]["order"] = json!(9);
    let refusal = store.refuses_atomically(absent).await;
    assert!(
        refusal.contains("form:REPEATED@r3") && refusal.contains("at order 7"),
        "{refusal}"
    );
}

#[tokio::test]
async fn duplicate_item_identity_still_refuses_and_links_to_keeps_its_string_grammar() {
    let store = Store::new();
    let mut duplicate = document("r1", json!({"label": "Name", "order": 7}));
    duplicate["items"][1]["order"] = json!(7);
    assert!(store.refuses_atomically(duplicate).await.contains("twice"));
    let mut unrelated = document("r1", json!({"label": "Name", "order": 7}));
    unrelated["items"][2]["links_to"] = json!({"label": "Name", "order": 7});
    assert!(store
        .refuses_atomically(unrelated)
        .await
        .contains("links_to"));
}

#[tokio::test]
async fn unambiguous_strings_and_objects_keep_identical_edges_across_fresh_uuid_replay() {
    let string_store = Store::new();
    let object_store = Store::new();
    let form = |selector| {
        let mut form = document("r1", selector);
        form["items"][1]["label"] = json!("Other name");
        form
    };
    string_store.load(form(json!("nAmE"))).await;
    let loaded = object_store
        .load(form(json!({"label": "Name", "order": 7})))
        .await;
    let export = object_store.export().await;
    assert_eq!(export, string_store.export().await);
    assert_eq!(targets(&export), ["form:REPEATED@r1/item:7:name"]);
    let replay = Store::new();
    replay
        .call("forms.replay", json!({"document": export}))
        .await;
    assert_eq!(replay.export().await, export);
    let view = replay
        .call("forms.neighbourhood", json!({"node": "REPEATED@r1"}))
        .await;
    let item = view["outline"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["order"] == 7)
        .unwrap();
    assert_ne!(item["id"], loaded["items"][0]["id"]);
    let rule = &view["rules"][0]["id"];
    let rule_view = replay
        .call("forms.neighbourhood", json!({"node": rule}))
        .await;
    let edge = rule_view["edges"]
        .as_array()
        .unwrap()
        .iter()
        .find(|edge| edge["source"] == *rule && edge["relation"] == "enables")
        .unwrap();
    assert_eq!(edge["target"], item["id"]);
}
