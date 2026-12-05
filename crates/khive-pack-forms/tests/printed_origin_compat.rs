//! Printed-rule storage compatibility. The byte oracle below is written by hand from the
//! export schema as it stood before learned rules existed; this test does not produce it.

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
            actor_id: Some("printed-reader".to_owned()),
            ..RuntimeConfig::no_embeddings()
        })
        .unwrap();
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some("printed-reader".to_owned()));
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

fn document() -> Value {
    json!({"form_id":"PRINTED","revision":"1","title":"Printed rule",
        "source":{"url":"https://example.invalid/printed.pdf","sha256":"a".repeat(64)},
        "fields":[{"name":"Trigger","definition":"Triggering fact","value_type":"text"}],
        "rules":[{"text":"File when triggered","page":2,
            "depends_on":[{"field":"Trigger"}],"enables":[{"form":"PRINTED"}]}]
    })
}

/// A complete legacy export, independent of the current loader, key builder and exporter.
/// Property keys follow storage's BTreeMap order; node and edge arrays follow export order.
fn pre_learned_rules_export() -> Value {
    json!({
        "format":"khive.forms/1",
        "nodes":[
            {"key":"document_type:PRINTED","type":"document_type","name":"Printed rule","description":null,
                "properties":{"document_type_id":"PRINTED","minted":true,"origin":"applicant"}},
            {"key":"field:trigger","type":"field","name":"Trigger","description":null,
                "properties":{"aliases":["Trigger"],"definition":"Triggering fact","value_type":"text"}},
            {"key":"form:PRINTED@1","type":"form","name":"Printed rule","description":null,
                "properties":{"form_id":"PRINTED","revision":"1","source_sha256":"a".repeat(64),
                    "source_url":"https://example.invalid/printed.pdf","title":"Printed rule"}},
            {"key":"form:PRINTED@1/rule:2:file when triggered","type":"form_rule","name":"File when triggered","description":null,
                "properties":{"form_key":"form:PRINTED@1","source_page":2,"text":"File when triggered"}}
        ],
        "edges":[
            {"source":"document_type:PRINTED","relation":"contains","target":"form:PRINTED@1"},
            {"source":"form:PRINTED@1/rule:2:file when triggered","relation":"depends_on","target":"field:trigger"},
            {"source":"form:PRINTED@1/rule:2:file when triggered","relation":"enables","target":"form:PRINTED@1"}
        ],
        "log":[],"warnings":[]
    })
}

fn rule(export: &Value) -> &Value {
    export["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|node| node["type"] == "form_rule")
        .unwrap()
}

#[tokio::test]
async fn printed_export_matches_pre_learned_rules_bytes_including_fresh_store_replay() {
    let expected = pre_learned_rules_export();
    let expected_bytes = serde_json::to_vec(&expected).unwrap();
    // This test uses only APIs that predate learned rules.
    for explicit in [false, true] {
        let store = Store::new();
        let mut doc = document();
        if explicit {
            doc["rules"][0]["origin"] = json!("printed");
        }
        store.call("forms.load", json!({"document":doc})).await;
        let exported = store.export().await;
        assert_eq!(serde_json::to_vec(&exported).unwrap(), expected_bytes);
        let replay = Store::new();
        replay
            .call("forms.replay", json!({"document":exported}))
            .await;
        assert_eq!(
            serde_json::to_vec(&replay.export().await).unwrap(),
            expected_bytes
        );
        for source in [&store, &replay] {
            let lint = source.call("forms.lint", json!({})).await;
            assert_eq!(lint["missing_required"], json!([]), "{lint}");
            assert_eq!(lint["missing_source"], json!([]), "{lint}");
        }
    }
}

#[tokio::test]
async fn implicit_printed_views_and_explicit_printed_replay_remain_compatible() {
    let store = Store::new();
    store
        .call("forms.load", json!({"document":document()}))
        .await;
    assert!(rule(&store.export().await)["properties"]
        .get("origin")
        .is_none());
    let view = store
        .call("forms.neighbourhood", json!({"node":"PRINTED"}))
        .await;
    assert_eq!(view["rules"][0]["origin"], "printed");

    // Already-exported rows keep their exact explicit property through replay.
    let mut explicit = pre_learned_rules_export();
    explicit["nodes"][3]["properties"]["origin"] = json!("printed");
    let replay = Store::new();
    replay
        .call("forms.replay", json!({"document":explicit}))
        .await;
    assert_eq!(replay.export().await, explicit);
    assert_eq!(
        store
            .call(
                "forms.check",
                json!({"forms":["PRINTED"],"answers":{"Trigger":"yes"}})
            )
            .await["consistent"],
        replay
            .call(
                "forms.check",
                json!({"forms":["PRINTED"],"answers":{"Trigger":"yes"}})
            )
            .await["consistent"]
    );
}

#[tokio::test]
async fn learned_origin_evidence_and_version_are_still_stored_and_replayed() {
    let store = Store::new();
    let mut doc = document();
    doc["rules"][0].as_object_mut().unwrap().remove("page");
    doc["rules"][0]["origin"] = json!("learned");
    doc["rules"][0]["evidence"] = json!(["operation-record:one", "opaque second locator"]);
    store.call("forms.load", json!({"document":doc})).await;
    let exported = store.export().await;
    assert_eq!(exported["format"], "khive.forms/2");
    assert_eq!(
        rule(&exported)["properties"],
        json!({
            "form_key":"form:PRINTED@1","text":"File when triggered","origin":"learned",
            "evidence":["operation-record:one","opaque second locator"]
        })
    );
    assert_eq!(
        rule(&exported)["key"],
        "form:PRINTED@1/learned-rule:file when triggered"
    );
    let replay = Store::new();
    replay
        .call("forms.replay", json!({"document":exported}))
        .await;
    assert_eq!(replay.export().await, exported);
}
