//! Run this unchanged on main before F7 and on F7: only existing load/export/replay verbs
//! construct and carry a version-1 document containing passive proposal metadata.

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
            actor_id: Some("passive-proposal-reader".to_owned()),
            ..RuntimeConfig::no_embeddings()
        })
        .unwrap();
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some("passive-proposal-reader".to_owned()));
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

    async fn export(&self) -> Value {
        self.call("forms.export", json!({})).await
    }
}

fn item_mut(document: &mut Value) -> &mut Value {
    document["nodes"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|node| node["type"] == "form_item")
        .unwrap()
}

#[tokio::test]
async fn a_v1_reader_preserves_the_whole_passive_proposal_without_binding_or_claiming_it() {
    let seed = Store::new();
    seed.call(
        "forms.load",
        json!({"document":{
            "form_id":"PASSIVE", "revision":"1", "title":"Passive compatibility",
            "source":{"url":"https://example.invalid/passive.pdf", "sha256":"1".repeat(64)},
            "fields":[{"name":"Current choice", "definition":"The actual bound choice.",
                "value_type":"choice", "values":[
                    {"name":"Keep", "definition":"Keep the existing choice."},
                    {"name":"Change", "definition":"Change the existing choice."}]}],
            "items":[{"label":"Choice", "page":1, "order":1, "item_kind":"choice",
                "filled_by":"applicant", "field":"Current choice"}]
        }}),
    )
    .await;
    let legacy = seed.export().await;
    assert_eq!(legacy["format"], "khive.forms/1");

    // This fixture has F7's complete canonical property shape, but creating it calls no
    // F7 API or response member. An older build can execute every statement in this test.
    let proposal = json!({
        "name":"Historical choice", "definition":"The original proposed meaning.",
        "value_type":"choice", "aliases":["Older label", "Original wording"],
        "values":[{"name":"Later", "definition":"Handle later."},
            {"name":"Now", "definition":"Handle now."}],
        "exclusive":true, "comparison":"key"
    });
    let mut carried = legacy.clone();
    let item = item_mut(&mut carried);
    assert!(item["properties"].get("proposed_field").is_none());
    let item_key = item["key"].clone();
    item["properties"]["proposed_field"] = proposal.clone();

    for hop in 0..2 {
        let reader = Store::new();
        reader
            .call("forms.replay", json!({"document":carried}))
            .await;
        let exported = reader.export().await;
        assert_eq!(exported["format"], "khive.forms/1", "hop {hop}");
        assert_eq!(
            exported, carried,
            "hop {hop} preserves the complete v1 document"
        );
        let mut without_proposal = exported.clone();
        let stored = item_mut(&mut without_proposal)["properties"]
            .as_object_mut()
            .unwrap()
            .remove("proposed_field")
            .unwrap();
        assert_eq!(
            stored, proposal,
            "hop {hop} preserves every proposal member and order"
        );
        assert_eq!(
            without_proposal, legacy,
            "passive evidence changes no other graph data"
        );
        let bindings: Vec<_> = exported["edges"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|edge| edge["source"] == item_key && edge["relation"] == "variant_of")
            .map(|edge| edge["target"].as_str().unwrap())
            .collect();
        assert_eq!(bindings, ["field:current choice"]);

        // Names held only inside the passive proposal remain available to a later explicit
        // load. This catches a reader that silently claims its proposed name or aliases.
        let names = ["Historical choice", "Older label", "Original wording"];
        reader.call("forms.load", json!({"document":{
            "form_id":"EXPLICIT", "revision":"1", "title":"Explicit later meanings",
            "source":{"url":"https://example.invalid/explicit.pdf", "sha256":"2".repeat(64)},
            "fields":names.iter().map(|name| json!({"name":name,
                "definition":format!("The explicitly supplied meaning of {name}."),
                "value_type":"text"})).collect::<Vec<_>>()
        }})).await;
        let after_claims = reader.export().await;
        for name in names {
            assert!(after_claims["nodes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|node| node["type"] == "field" && node["name"] == name));
        }
        // The next reader receives the untouched export from before those explicit writes.
        carried = exported;
    }
}
