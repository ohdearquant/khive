//! Explicit unstated necessity remains distinct from omission, defaults and optionality.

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
            actor_id: Some("necessity-reader".to_owned()),
            ..RuntimeConfig::no_embeddings()
        })
        .unwrap();
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some("necessity-reader".to_owned()));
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
            .unwrap_or_else(|e| panic!("{verb} {args}: {e}"))
    }
    async fn refused(&self, verb: &str, args: Value) -> String {
        self.registry
            .dispatch(verb, args)
            .await
            .unwrap_err()
            .to_string()
    }
    async fn export(&self) -> Value {
        self.call("forms.export", json!({})).await
    }
    async fn prepare(&self) {
        self.call("forms.load", json!({"document":{
            "form_id":"SUPPORT", "revision":"2026", "title":"Supporting form",
            "source":{"url":"https://example.invalid/support.pdf", "sha256":"1".repeat(64)},
            "document_type":{"id":"supporting", "name":"Supporting document", "origin":"applicant"},
            "terms":{"kinds":["party"], "roles":["applicant"]}
        }})).await;
    }
}

fn document(subjects: bool, necessity: Option<Value>) -> Value {
    let mut asking = json!({"label":"Question", "page":1, "order":1, "item_kind":"text",
        "filled_by":"applicant", "field":"Name"});
    let mut requiring = json!({"label":"Supporting copy", "page":1, "order":2,
        "item_kind":"attachment", "relation":"requires", "filled_by":"applicant",
        "document_type":"supporting"});
    if subjects {
        asking["about"] = json!("applicant");
        requiring["about"] = json!("applicant");
    }
    if let Some(value) = necessity {
        asking["necessity"] = value.clone();
        requiring["necessity"] = value;
    }
    let mut doc = json!({"form_id":"UNSTATED", "revision":"2026", "title":"Application",
        "source":{"url":"https://example.invalid/application.pdf", "sha256":"2".repeat(64)},
        "fields":[{"name":"Name", "definition":"The applicant's name", "value_type":"text"}],
        "items":[asking, requiring]});
    if subjects {
        doc["subjects"] = json!([{"id":"applicant", "kind":"party", "role":"applicant"}]);
    }
    doc
}

fn item<'a>(export: &'a Value, name: &str) -> &'a Value {
    export["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["type"] == "form_item" && n["name"] == name)
        .unwrap()
}

fn item_mut<'a>(export: &'a mut Value, name: &str) -> &'a mut Value {
    export["nodes"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|n| n["type"] == "form_item" && n["name"] == name)
        .unwrap()
}

#[tokio::test]
async fn explicit_unstated_survives_views_and_replay_without_necessity_findings() {
    for subjects in [false, true] {
        let source = Store::new();
        source.prepare().await;
        source
            .call(
                "forms.load",
                json!({"document":document(subjects, Some(json!("not_stated")))}),
            )
            .await;
        let export = source.export().await;
        assert_eq!(export["format"], "khive.forms/2");
        for label in ["Question", "Supporting copy"] {
            assert_eq!(
                item(&export, label)["properties"]["necessity"],
                "not_stated"
            );
        }
        let check = source
            .call("forms.check", json!({"forms":["UNSTATED"]}))
            .await;
        assert!(check["findings"].as_array().unwrap().is_empty(), "{check}");
        assert_eq!(check["requiring"][0]["necessity"], "not_stated");
        let answers = if subjects {
            json!([{"subject":"applicant", "field":"Name", "value":"Ada"}])
        } else {
            json!({"Name":"Ada"})
        };
        let answered = source
            .call(
                "forms.check",
                json!({"forms":["UNSTATED"],"answers":answers}),
            )
            .await;
        assert_eq!(answered["consistent"], true, "{answered}");
        let replay = Store::new();
        replay
            .call("forms.replay", json!({"document":export}))
            .await;
        assert_eq!(replay.export().await, export);
        let after = replay
            .call("forms.check", json!({"forms":["UNSTATED"]}))
            .await;
        assert!(after["findings"].as_array().unwrap().is_empty(), "{after}");
        assert_eq!(after["requiring"][0]["necessity"], "not_stated");
    }
}

#[tokio::test]
async fn omitted_and_null_defaults_and_optional_keep_legacy_semantics_and_format() {
    for subjects in [false, true] {
        for necessity in [None, Some(Value::Null), Some(json!("optional"))] {
            let source = Store::new();
            source.prepare().await;
            source
                .call(
                    "forms.load",
                    json!({"document":document(subjects, necessity.clone())}),
                )
                .await;
            let export = source.export().await;
            assert_eq!(export["format"], "khive.forms/1");
            let expected = if necessity == Some(json!("optional")) {
                json!("optional")
            } else if subjects {
                json!("required")
            } else {
                Value::Null
            };
            for label in ["Question", "Supporting copy"] {
                assert_eq!(item(&export, label)["properties"]["necessity"], expected);
            }
            let check = source
                .call("forms.check", json!({"forms":["UNSTATED"]}))
                .await;
            assert_eq!(
                check["findings"].as_array().unwrap().is_empty(),
                expected != "required",
                "{check}"
            );
            let replay = Store::new();
            replay
                .call("forms.replay", json!({"document":export}))
                .await;
            assert_eq!(replay.export().await, export);
        }
    }
}

#[tokio::test]
async fn add_item_keeps_explicit_unstated_on_asking_and_requiring_lines() {
    for subjects in [false, true] {
        let source = Store::new();
        source.prepare().await;
        let mut doc = document(subjects, None);
        doc["items"] = json!([]);
        source.call("forms.load", json!({"document":doc})).await;
        let doc = document(subjects, Some(json!("not_stated")));
        for mut line in doc["items"].as_array().unwrap().clone() {
            line.as_object_mut().unwrap().remove("field");
            let mut args = json!({"form":"UNSTATED", "item":line});
            if line["item_kind"] == "text" {
                args["same_as"] = json!("Name");
            }
            source.call("forms.add_item", args).await;
        }
        let export = source.export().await;
        assert_eq!(export["format"], "khive.forms/2");
        for label in ["Question", "Supporting copy"] {
            assert_eq!(
                item(&export, label)["properties"]["necessity"],
                "not_stated"
            );
        }
    }
}

#[tokio::test]
async fn states_and_groups_refuse_unstated_without_partial_load_or_add() {
    for state in [false, true] {
        let source = Store::new();
        source.prepare().await;
        let before = source.export().await;
        let mut doc = document(true, Some(json!("not_stated")));
        if state {
            doc["items"][0]["relation"] = json!("states");
            doc["items"][0].as_object_mut().unwrap().remove("filled_by");
        } else {
            doc["items"][0]["group"] = json!("one document");
        }
        source.refused("forms.load", json!({"document":doc})).await;
        assert_eq!(source.export().await, before);

        let mut empty = document(true, None);
        empty["items"] = json!([]);
        source.call("forms.load", json!({"document":empty})).await;
        let before = source.export().await;
        let mut line = doc["items"][0].clone();
        line.as_object_mut().unwrap().remove("field");
        source
            .refused(
                "forms.add_item",
                json!({"form":"UNSTATED", "item":line,"same_as":"Name"}),
            )
            .await;
        assert_eq!(source.export().await, before);
    }
}

#[tokio::test]
async fn replay_rejects_version_one_semantics_unknown_enum_and_relation_group_mismatches_atomically(
) {
    let source = Store::new();
    source.prepare().await;
    source
        .call(
            "forms.load",
            json!({"document":document(true,Some(json!("not_stated")))}),
        )
        .await;
    let export = source.export().await;
    for case in 0..7 {
        let mut bad = export.clone();
        match case {
            0 => bad["format"] = json!("khive.forms/1"),
            1 => item_mut(&mut bad, "Question")["properties"]["necessity"] = json!("unknown"),
            2 => item_mut(&mut bad, "Question")["properties"]["necessity"] = json!(7),
            3 => item_mut(&mut bad, "Question")["properties"]["relation"] = json!("states"),
            4 => item_mut(&mut bad, "Question")["properties"]["group"] = json!("a group"),
            5 => bad["format"] = json!("khive.forms/99"),
            6 => {
                bad["format"] = json!("khive.forms/1");
                for node in bad["nodes"].as_array_mut().unwrap() {
                    if node["type"] == "form_item" {
                        node["type"] = json!(" form_item ");
                    }
                }
            }
            _ => unreachable!(),
        }
        let replay = Store::new();
        let before = replay.export().await;
        replay
            .refused("forms.replay", json!({"document":bad}))
            .await;
        assert_eq!(replay.export().await, before, "case {case}");
    }
}

#[tokio::test]
async fn unstated_question_remains_answerable_only_when_its_printed_gate_asks_it() {
    let store = Store::new();
    store.prepare().await;
    let mut doc = document(false, Some(json!("not_stated")));
    doc["fields"].as_array_mut().unwrap().push(
        json!({"name":"Gate", "definition":"Whether this question applies",
        "value_type":"choice", "values":[{"name":"yes", "definition":"It applies"}]}),
    );
    doc["items"]
        .as_array_mut()
        .unwrap()
        .push(json!({"label":"Gate choice", "page":1, "order":3,
        "item_kind":"choice", "filled_by":"applicant", "field":"Gate", "necessity":"optional"}));
    doc["rules"] = json!([{"text":"When yes, answer the question", "page":1,
        "depends_on":[{"field":"Gate", "value":"yes"}], "enables":[{"item":"Question"}]}]);
    store.call("forms.load", json!({"document":doc})).await;
    let disabled = store
        .call(
            "forms.check",
            json!({"forms":["UNSTATED"], "answers":{"Name":"Ada"}}),
        )
        .await;
    assert!(
        !disabled["answers_not_asked"].as_array().unwrap().is_empty(),
        "{disabled}"
    );
    let enabled = store
        .call(
            "forms.check",
            json!({"forms":["UNSTATED"], "answers":{"Gate":"yes", "Name":"Ada"}}),
        )
        .await;
    assert_eq!(enabled["consistent"], true, "{enabled}");
}
