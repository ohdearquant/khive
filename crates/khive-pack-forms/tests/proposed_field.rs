//! A submitted field proposal is historical item evidence, independent of its later binding.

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
            actor_id: Some("proposal-author".to_owned()),
            ..RuntimeConfig::no_embeddings()
        })
        .expect("in-memory runtime");
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some("proposal-author".to_owned()));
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

    async fn call(&self, verb: &str, params: Value) -> Value {
        self.registry
            .dispatch(verb, params.clone())
            .await
            .unwrap_or_else(|error| panic!("{verb} {params}: {error}"))
    }

    async fn load(&self, fields: Value) {
        self.call(
            "forms.load",
            json!({"document": {
                "form_id": "PROPOSAL", "revision": "r1", "title": "Proposal fixture",
                "source": {"url": "https://forms.example/proposal.pdf", "sha256": "1".repeat(64)},
                "fields": fields, "items": []
            }}),
        )
        .await;
    }

    async fn add(&self, order: u64, field: Value) -> Value {
        self.call(
            "forms.add_item",
            json!({"form": "PROPOSAL", "item": item(order), "field": field}),
        )
        .await
    }

    async fn export(&self) -> Value {
        self.call("forms.export", json!({})).await
    }

    async fn detail(&self, id: &Value) -> Value {
        self.call("forms.neighbourhood", json!({"node": id})).await["node"].clone()
    }
}

fn item(order: u64) -> Value {
    json!({"label": format!("Proposed line {order}"), "page": 1, "order": order, "item_kind": "choice", "filled_by": "applicant"})
}

fn field(name: &str) -> Value {
    json!({"name": name, "definition": format!("The meaning of {name}."), "value_type": "choice"})
}

fn proposal(name: &str) -> Value {
    json!({"name": name, "definition": "The submitted meaning, distinct from any candidate.",
        "value_type": "choice", "aliases": ["Original contact", "Original wording"],
        "values": [{"name": "Later", "definition": "Handle later."}, {"name": "Now", "definition": "Handle now."}],
        "exclusive": true, "comparison": "key"})
}

fn node<'a>(document: &'a Value, kind: &str, name: &str) -> &'a Value {
    document["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|node| node["type"] == kind && node["name"] == name)
        .unwrap_or_else(|| panic!("missing {kind} {name}: {document}"))
}

fn stored_proposal(document: &Value, order: u64) -> &Value {
    &node(document, "form_item", &format!("Proposed line {order}"))["properties"]["proposed_field"]
}

fn bound_to(document: &Value, order: u64) -> Vec<String> {
    let source = &node(document, "form_item", &format!("Proposed line {order}"))["key"];
    document["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|edge| edge["source"] == *source && edge["relation"] == "variant_of")
        .map(|edge| edge["target"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn export_marks_typed_proposals_without_typed_fields() {
    for (value_type, expected_format) in [
        ("boolean", "khive.forms/3"),
        ("list", "khive.forms/3"),
        ("text", "khive.forms/1"),
    ] {
        let store = Store::new();
        store.load(json!([field("Existing")])).await;
        let added = store
            .add(
                1,
                json!({"name":"Existing", "definition":"The submitted meaning.",
                    "value_type":value_type}),
            )
            .await;
        assert_eq!(added["status"], "match");
        let exported = store.export().await;
        assert_eq!(exported["format"], expected_format);
        assert_eq!(stored_proposal(&exported, 1)["value_type"], value_type);
        assert!(exported["nodes"].as_array().unwrap().iter().all(|node| {
            node["type"] != "field"
                || !matches!(
                    node["properties"]["value_type"].as_str(),
                    Some("boolean" | "list")
                )
        }));
        let target = Store::new();
        target
            .call("forms.replay", json!({"document": exported}))
            .await;
        assert_eq!(target.export().await["format"], expected_format);
    }
}

#[tokio::test]
async fn match_no_match_and_creation_keep_the_complete_proposal_in_reply_store_and_views() {
    for (seed, name, status) in [
        (json!([]), "New choice", "new_field"),
        (json!([field("Existing")]), "Existing", "match"),
        (json!([field("Existing")]), "Different proposal", "no_match"),
    ] {
        let store = Store::new();
        store.load(seed).await;
        let expected = proposal(name);
        let added = store.add(1, expected.clone()).await;
        assert_eq!(added["status"], status, "{added}");
        assert_eq!(added["proposed_field"], expected);
        let exported = store.export().await;
        assert_eq!(stored_proposal(&exported, 1), &expected);
        assert_eq!(
            store.detail(&added["item"]["id"]).await["proposed_field"],
            expected
        );
        let form = store
            .call("forms.neighbourhood", json!({"node": "PROPOSAL"}))
            .await;
        assert_eq!(form["outline"][0]["proposed_field"], expected);
        assert_eq!(exported["format"], "khive.forms/1");
        if status != "new_field" {
            assert_eq!(added["proposed"], name, "existing reply member survives");
            assert!(bound_to(&exported, 1).is_empty());
            assert_eq!(
                exported["nodes"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|n| n["type"] == "field")
                    .count(),
                1
            );
            assert!(
                store
                    .registry
                    .dispatch("forms.neighbourhood", json!({"node": "Original contact"}))
                    .await
                    .is_err(),
                "an unbound proposal claims no alias"
            );
            let lint = store.call("forms.lint", json!({})).await;
            assert_eq!(lint["unbound_items"][0]["proposed_field"], expected);
        } else {
            assert_eq!(bound_to(&exported, 1).len(), 1);
        }
    }
}

#[tokio::test]
async fn canonical_capture_keeps_existing_request_coercions_defaults_and_order() {
    let store = Store::new();
    store.load(json!([])).await;
    let added = store.add(1, json!({
        "name": "  Fresh choice  ", "definition": 123, "value_type": "choice",
        "aliases": [" Zed ", " Alpha "],
        "values": [{"name": " B ", "definition": " Second "}, {"name": " A ", "definition": " First "}],
        "exclusive": "not-a-boolean"
    })).await;
    let expected = json!({"name": "Fresh choice", "definition": "123", "value_type": "choice",
        "aliases": ["Zed", "Alpha"], "values": [{"name": "B", "definition": "Second"}, {"name": "A", "definition": "First"}],
        "exclusive": false});
    assert_eq!(
        added["proposed_field"], expected,
        "F7 does not tighten existing request coercions"
    );
    assert_eq!(stored_proposal(&store.export().await, 1), &expected);
    let defaults = store.add(2, field("Default proposal")).await;
    assert_eq!(defaults["proposed_field"]["aliases"], json!([]));
    assert_eq!(defaults["proposed_field"]["values"], json!([]));
    assert_eq!(defaults["proposed_field"]["exclusive"], false);
    assert!(defaults["proposed_field"].get("comparison").is_none());
}

#[tokio::test]
async fn alias_filtering_changes_the_created_field_but_not_its_historical_proposal() {
    let store = Store::new();
    store.load(json!([{"name": "Occupied", "definition": "An identifier already owned.", "value_type": "identifier"}])).await;
    let mut submitted = proposal("Fresh choice");
    submitted["aliases"] = json!(["Free alias", "Occupied"]);
    let added = store.add(1, submitted.clone()).await;
    assert_eq!(added["status"], "new_field");
    assert_eq!(added["proposed_field"], submitted);
    let exported = store.export().await;
    assert_eq!(stored_proposal(&exported, 1), &submitted);
    let aliases = node(&exported, "field", "Fresh choice")["properties"]["aliases"]
        .as_array()
        .unwrap();
    assert!(aliases.contains(&json!("Free alias")));
    assert!(!aliases.contains(&json!("Occupied")));
    assert!(!added["warnings"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn explicit_existing_and_new_field_resolution_preserve_the_original_proposal() {
    let store = Store::new();
    store.load(json!([field("Existing"), field("Other")])).await;
    let original = proposal("Existing");
    let first = store.add(1, original.clone()).await;
    store
        .call(
            "forms.same",
            json!({"item": first["item"]["id"], "field": "Other"}),
        )
        .await;
    let different = proposal("Unheld name");
    let second = store.add(2, different.clone()).await;
    store
        .call(
            "forms.same",
            json!({"item": second["item"]["id"], "new_field": field("Resolved separately")}),
        )
        .await;
    let exported = store.export().await;
    assert_eq!(stored_proposal(&exported, 1), &original);
    assert_eq!(stored_proposal(&exported, 2), &different);
    assert_eq!(
        bound_to(&exported, 1),
        vec![node(&exported, "field", "Other")["key"].as_str().unwrap()]
    );
    assert_eq!(
        bound_to(&exported, 2),
        vec![node(&exported, "field", "Resolved separately")["key"]
            .as_str()
            .unwrap()]
    );
    assert_eq!(
        exported["log"].as_array().unwrap().len(),
        2,
        "the existing-field and the new-field resolution each write a decision note"
    );
    assert_eq!(
        store.detail(&first["item"]["id"]).await["proposed_field"],
        original
    );
}

#[tokio::test]
async fn splitting_a_matched_wording_preserves_the_submitted_meaning() {
    let store = Store::new();
    store.load(json!([field("Existing")])).await;
    let original = proposal("Existing");
    let added = store.add(1, original.clone()).await;
    store.call("forms.split", json!({"field": "Existing", "item": added["item"]["id"],
        "existing_name": "Old meaning", "new_name": "New meaning", "new_definition": "The chosen new meaning."})).await;
    let exported = store.export().await;
    assert_eq!(stored_proposal(&exported, 1), &original);
    assert_eq!(
        bound_to(&exported, 1),
        vec![node(&exported, "field", "New meaning")["key"]
            .as_str()
            .unwrap()]
    );
    assert_eq!(exported["log"].as_array().unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_resolutions_have_one_binding_and_keep_the_proposal() {
    let store = Store::new();
    store.load(json!([field("Existing"), field("Other")])).await;
    let original = proposal("Unbound choice");
    let added = store.add(1, original.clone()).await;
    let (first, second) = tokio::join!(
        store.registry.dispatch(
            "forms.same",
            json!({"item": added["item"]["id"], "field": "Existing"})
        ),
        store.registry.dispatch(
            "forms.same",
            json!({"item": added["item"]["id"], "field": "Other"})
        ),
    );
    let winner = match (first, second) {
        (Ok(reply), Err(_)) | (Err(_), Ok(reply)) => reply,
        other => panic!("one guarded winner: {other:?}"),
    };
    let exported = store.export().await;
    assert_eq!(stored_proposal(&exported, 1), &original);
    assert_eq!(
        bound_to(&exported, 1),
        vec![node(
            &exported,
            "field",
            winner["field"]["name"].as_str().unwrap()
        )["key"]
            .as_str()
            .unwrap()]
    );
    assert_eq!(exported["log"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn replay_preserves_proposals_without_remapping_and_legacy_items_still_omit_them() {
    let a = Store::new();
    a.load(json!([field("Existing")])).await;
    let expected = proposal("Existing");
    let added = a.add(1, expected.clone()).await;
    let same = a
        .call(
            "forms.add_item",
            json!({"form": "PROPOSAL", "item": item(2), "same_as": "Existing"}),
        )
        .await;
    assert!(same.get("proposed_field").is_none());
    assert!(a
        .detail(&same["item"]["id"])
        .await
        .get("proposed_field")
        .is_none());
    let exported = a.export().await;
    assert!(
        node(&exported, "form_item", "Proposed line 2")["properties"]
            .get("proposed_field")
            .is_none()
    );
    let b = Store::new();
    b.call("forms.replay", json!({"document": exported})).await;
    assert_eq!(b.export().await, exported);
    let outline = b
        .call("forms.neighbourhood", json!({"node": "PROPOSAL"}))
        .await;
    assert_ne!(outline["outline"][0]["id"], added["item"]["id"]);
    assert_eq!(outline["outline"][0]["proposed_field"], expected);
    assert!(outline["outline"][1].get("proposed_field").is_none());

    let mut legacy = exported.clone();
    for node in legacy["nodes"].as_array_mut().unwrap() {
        node["properties"]
            .as_object_mut()
            .unwrap()
            .remove("proposed_field");
    }
    let c = Store::new();
    c.call("forms.replay", json!({"document": legacy})).await;
    assert_eq!(
        c.export().await,
        legacy,
        "historical evidence is never reconstructed from a binding"
    );
}

#[tokio::test]
async fn malformed_replayed_proposals_refuse_without_partial_nodes_keys_or_edges() {
    let source = Store::new();
    source.load(json!([field("Existing")])).await;
    source.add(1, proposal("Existing")).await;
    let original = source.export().await;
    let valid = stored_proposal(&original, 1).clone();
    let mut bad = vec![Value::Null, json!("proposal")];
    for (key, value) in [
        ("aliases", json!(null)),
        ("exclusive", json!("false")),
        ("comparison", json!("fuzzy")),
        ("value_type", json!("text")),
        ("name", json!("  Existing  ")),
        ("name", json!(17)),
        ("known_as", json!([])),
        ("narrows", json!("Other")),
        ("roles", json!([])),
        ("values", json!([{"name": "Missing definition"}])),
        (
            "values",
            json!((0..49)
                .map(|n| json!({"name": n.to_string(), "definition": "choice"}))
                .collect::<Vec<_>>()),
        ),
    ] {
        let mut value_copy = valid.clone();
        value_copy[key] = value;
        bad.push(value_copy);
    }
    let mut missing_default = valid.clone();
    missing_default.as_object_mut().unwrap().remove("aliases");
    bad.push(missing_default);
    let target = Store::new();
    let before = target.export().await;
    for proposal in bad {
        let mut changed = original.clone();
        let item = changed["nodes"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|node| node["type"] == "form_item")
            .unwrap();
        item["properties"]["proposed_field"] = proposal;
        let error = target
            .registry
            .dispatch("forms.replay", json!({"document": changed}))
            .await
            .expect_err("invalid proposal");
        assert!(error.to_string().contains("proposed_field"), "{error}");
        assert_eq!(target.export().await, before);
    }
    let mut wrong_owner = original.clone();
    wrong_owner["nodes"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|node| node["type"] == "form")
        .unwrap()["properties"]["proposed_field"] = valid;
    assert!(target
        .registry
        .dispatch("forms.replay", json!({"document": wrong_owner}))
        .await
        .is_err());
    assert_eq!(target.export().await, before);
    target
        .call("forms.replay", json!({"document": original}))
        .await;
    assert_eq!(
        target.export().await,
        original,
        "a valid replay still succeeds after every refusal"
    );
}

#[tokio::test]
async fn invalid_add_proposals_keep_the_existing_validation_and_leave_no_item() {
    let store = Store::new();
    store.load(json!([])).await;
    let before = store.export().await;
    for (key, value) in [
        (
            "known_as",
            json!([{"vocabulary": "example", "name": "Other"}]),
        ),
        ("narrows", json!("Other")),
        ("roles", json!(["applicant"])),
        ("value_type", json!("text")),
        (
            "values",
            json!((0..49)
                .map(|n| json!({"name": n.to_string(), "definition": "choice"}))
                .collect::<Vec<_>>()),
        ),
    ] {
        let mut proposed = proposal("Bad proposal");
        proposed[key] = value;
        assert!(store
            .registry
            .dispatch(
                "forms.add_item",
                json!({"form": "PROPOSAL", "item": item(1), "field": proposed})
            )
            .await
            .is_err());
        assert_eq!(store.export().await, before);
    }
}
