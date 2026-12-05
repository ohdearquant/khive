//! Learned evidence survives replay without acquiring the authority of a printed rule.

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
            actor_id: Some("rule-reader".to_owned()),
            ..RuntimeConfig::no_embeddings()
        })
        .unwrap();
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some("rule-reader".to_owned()));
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

    async fn load(&self, doc: Value) {
        self.call("forms.load", json!({"document":doc})).await;
    }

    async fn export(&self) -> Value {
        self.call("forms.export", json!({})).await
    }

    async fn check(&self, answers: Value) -> Value {
        self.call(
            "forms.check",
            json!({"forms":["ADVICE"], "answers":answers}),
        )
        .await
    }

    async fn rule_view(&self) -> Value {
        self.call("forms.neighbourhood", json!({"node":"ADVICE"}))
            .await["rules"][0]
            .clone()
    }
}

fn document(learned: bool) -> Value {
    let mut rule = json!({"text":"Supporting evidence is needed", "page":1,
        "depends_on":[{"field":"Trigger"}], "enables":[{"item":"Supporting evidence"}]});
    if learned {
        rule.as_object_mut().unwrap().remove("page");
        rule["origin"] = json!("learned");
        rule["evidence"] = json!(["operation-record:example", "opaque second locator"]);
    }
    json!({"form_id":"ADVICE", "revision":"2026", "title":"Evidence request",
        "source":{"url":"https://example.invalid/advice.pdf", "sha256":"a".repeat(64)},
        "fields":[
            {"name":"Trigger", "definition":"The triggering fact", "value_type":"text"},
            {"name":"Support", "definition":"The supporting evidence", "value_type":"text"}],
        "items":[
            {"label":"Trigger", "page":1, "order":1, "item_kind":"text", "field":"Trigger", "filled_by":"applicant", "necessity":"optional"},
            {"label":"Supporting evidence", "page":1, "order":2, "item_kind":"text", "field":"Support", "filled_by":"applicant", "necessity":"optional"}],
        "rules":[rule]})
}

fn rule_mut(export: &mut Value) -> &mut Value {
    export["nodes"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|n| n["type"] == "form_rule")
        .unwrap()
}

#[tokio::test]
async fn learned_rules_never_gate_lines_or_report_unmet_conclusions() {
    let learned = Store::new();
    learned.load(document(true)).await;
    let true_premise = learned.check(json!({"Trigger":"yes"})).await;
    assert_eq!(true_premise["consistent"], true, "{true_premise}");
    assert_eq!(true_premise["findings"], json!([]));
    assert_eq!(true_premise["rules_unchecked"], json!([]));
    assert_eq!(true_premise["learned_rules"][0]["origin"], "learned");
    assert_eq!(true_premise["learned_rules"][0]["checked"], false);
    assert_eq!(
        true_premise["learned_rules"][0]["form"]["form_id"],
        "ADVICE"
    );
    // A false learned premise must not make its conclusion unanswerable either.
    let false_premise = learned.check(json!({"Support":"attached"})).await;
    assert_eq!(false_premise["consistent"], true, "{false_premise}");
    assert_eq!(false_premise["answers_not_asked"], json!([]));

    let printed = Store::new();
    printed.load(document(false)).await;
    let true_control = printed.check(json!({"Trigger":"yes"})).await;
    assert_eq!(true_control["consistent"], false);
    assert!(true_control["findings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|f| f["kind"] == "rule_unmet"));
    assert_eq!(true_control["learned_rules"], json!([]));
    let false_control = printed.check(json!({"Support":"attached"})).await;
    assert!(!false_control["answers_not_asked"]
        .as_array()
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn learned_evidence_and_identity_survive_views_and_fresh_uuid_replay() {
    let source = Store::new();
    let doc = document(true);
    let expected_evidence = doc["rules"][0]["evidence"].clone();
    source.load(doc).await;
    let view = source.rule_view().await;
    assert_eq!(view["origin"], "learned");
    assert_eq!(view["evidence"], expected_evidence);
    assert!(view.get("page").is_none(), "{view}");
    let node = source
        .call("forms.neighbourhood", json!({"node":view["id"]}))
        .await;
    assert!(node["node"]["source"].get("page").is_none());
    assert_eq!(node["node"]["source"]["evidence"], expected_evidence);
    assert_eq!(
        node["node"]["key"],
        "form:ADVICE@2026/learned-rule:supporting evidence is needed"
    );

    let export = source.export().await;
    assert_eq!(export["format"], "khive.forms/2");
    let replay = Store::new();
    replay
        .call("forms.replay", json!({"document":export}))
        .await;
    assert_eq!(replay.export().await, export);
    let replayed_view = replay.rule_view().await;
    assert_ne!(replayed_view["id"], view["id"]);
    assert_eq!(replayed_view["evidence"], expected_evidence);
    assert_eq!(
        replay.check(json!({"Trigger":"yes"})).await["consistent"],
        true
    );
    let lint = replay.call("forms.lint", json!({})).await;
    assert_eq!(lint["missing_required"], json!([]), "{lint}");
    assert_eq!(lint["missing_source"], json!([]), "{lint}");
}

#[tokio::test]
async fn legacy_printed_rule_without_origin_keeps_its_key_and_authority() {
    let source = Store::new();
    source.load(document(false)).await;
    let mut export = source.export().await;
    assert_eq!(export["format"], "khive.forms/1");
    let rule = rule_mut(&mut export);
    let key = rule["key"].clone();
    assert_eq!(key, "form:ADVICE@2026/rule:1:supporting evidence is needed");
    rule["properties"].as_object_mut().unwrap().remove("origin");
    let replay = Store::new();
    replay
        .call("forms.replay", json!({"document":export}))
        .await;
    assert_eq!(replay.export().await, export);
    assert_eq!(replay.rule_view().await["origin"], "printed");
    let check = replay.check(json!({"Trigger":"yes"})).await;
    assert_eq!(check["consistent"], false);
    assert_eq!(check["learned_rules"], json!([]));
    assert!(check["findings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|f| f["kind"] == "rule_unmet"));
}

#[tokio::test]
async fn malformed_provenance_and_duplicate_learned_identity_refuse_atomically() {
    let source = Store::new();
    let before = source.export().await;
    for case in 0..12 {
        let mut doc = document(true);
        let rule = &mut doc["rules"][0];
        match case {
            0 => rule["origin"] = json!("inferred"),
            1 => rule["origin"] = Value::Null,
            2 => rule["page"] = json!(1),
            3 => rule["page"] = Value::Null,
            4 => {
                rule.as_object_mut().unwrap().remove("evidence");
            }
            5 => rule["evidence"] = json!([]),
            6 => rule["evidence"] = json!(["same", "same"]),
            7 => rule["evidence"] = json!([" "]),
            8 => rule["evidence"] = json!(["x".repeat(2049)]),
            9 => {
                rule["evidence"] = json!((0..17).map(|n| format!("record:{n}")).collect::<Vec<_>>())
            }
            10 => {
                rule["origin"] = json!("printed");
                rule["page"] = json!(1);
            }
            11 => {
                let mut duplicate = rule.clone();
                duplicate["text"] = json!("  SUPPORTING EVIDENCE IS NEEDED  ");
                duplicate["evidence"] = json!(["another reference"]);
                doc["rules"].as_array_mut().unwrap().push(duplicate);
            }
            _ => unreachable!(),
        }
        source.refused("forms.load", json!({"document":doc})).await;
        assert_eq!(source.export().await, before, "case {case}");
    }
    let mut max = document(true);
    max["rules"][0]["evidence"] = json!((0..16)
        .map(|n| format!("{n:02}{}", "x".repeat(2046)))
        .collect::<Vec<_>>());
    source.load(max.clone()).await;
    assert_eq!(
        source.rule_view().await["evidence"],
        max["rules"][0]["evidence"]
    );
}

#[tokio::test]
async fn replay_refuses_semantic_downgrade_and_malformed_learned_source_before_writes() {
    let source = Store::new();
    source.load(document(true)).await;
    let export = source.export().await;
    for case in 0..7 {
        let mut bad = export.clone();
        match case {
            0 => bad["format"] = json!("khive.forms/1"),
            1 => {
                bad["format"] = json!("khive.forms/1");
                rule_mut(&mut bad)["type"] = json!(" form_rule ");
            }
            2 => rule_mut(&mut bad)["properties"]["source_page"] = json!(2),
            3 => rule_mut(&mut bad)["properties"]["evidence"] = json!([]),
            4 => rule_mut(&mut bad)["properties"]["origin"] = json!("other"),
            5 => rule_mut(&mut bad)["properties"]["form_key"] = json!("MISSING@2026"),
            6 => {
                rule_mut(&mut bad)["properties"]
                    .as_object_mut()
                    .unwrap()
                    .remove("origin");
            }
            _ => unreachable!(),
        }
        let target = Store::new();
        let before = target.export().await;
        target
            .refused("forms.replay", json!({"document":bad}))
            .await;
        assert_eq!(target.export().await, before, "case {case}");
    }
}

#[tokio::test]
async fn version_one_replay_refuses_evidence_even_without_learned_origin() {
    let source = Store::new();
    source.load(document(false)).await;
    let legacy = source.export().await;
    assert_eq!(legacy["format"], "khive.forms/1");
    for explicit_printed in [false, true] {
        for evidence in [Value::Null, json!([]), json!(["record:example"])] {
            let mut bad = legacy.clone();
            let properties = rule_mut(&mut bad)["properties"].as_object_mut().unwrap();
            if !explicit_printed {
                properties.remove("origin");
            }
            properties.insert("evidence".to_owned(), evidence);
            let target = Store::new();
            let before = target.export().await;
            target
                .refused("forms.replay", json!({"document":bad}))
                .await;
            assert_eq!(target.export().await, before);
        }
    }
    let valid = Store::new();
    valid.call("forms.replay", json!({"document":legacy})).await;
    assert_eq!(valid.export().await, legacy);
}

#[tokio::test]
async fn unresolved_learned_predicates_remain_advisory_and_do_not_make_check_inconsistent() {
    let source = Store::new();
    source
        .load(json!({
            "form_id":"HELD-WORDING", "revision":"2026", "title":"Existing wording",
            "source":{"url":"https://example.invalid/held.pdf", "sha256":"b".repeat(64)},
            "fields":[{"name":"Undecided wording", "definition":"The existing meaning",
                "value_type":"text"}],
            "items":[]
        }))
        .await;
    let mut doc = document(true);
    doc["fields"].as_array_mut().unwrap().push(json!({
        "name":"Undecided wording", "definition":"A different proposed meaning",
        "value_type":"text"
    }));
    doc["rules"][0]["depends_on"] =
        json!([{"field":"Undecided wording", "value":"Unresolved value"}]);
    let loaded = source.call("forms.load", json!({"document":doc})).await;
    assert!(
        loaded["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|warning| {
                warning.as_str().is_some_and(|text| {
                    text.contains("Undecided wording")
                        && text.contains("remains advisory")
                        && !text.contains("not checked until")
                })
            }),
        "{loaded}"
    );
    let pending = json!([{"field":"Undecided wording", "value":"Unresolved value"}]);
    assert_eq!(source.rule_view().await["premises_pending"], pending);
    let before = source.export().await;
    let check = source.check(json!({})).await;
    assert_eq!(check["consistent"], true, "{check}");
    assert_eq!(check["rules_unchecked"], json!([]));
    assert_eq!(check["learned_rules"][0]["checked"], false);
    assert_eq!(source.export().await, before);
    let replay = Store::new();
    replay
        .call("forms.replay", json!({"document":before}))
        .await;
    assert_eq!(replay.rule_view().await["premises_pending"], pending);
    assert_eq!(replay.check(json!({})).await["consistent"], true);
}

#[tokio::test]
async fn lint_names_missing_learned_evidence_and_ownership_without_validating_references() {
    let source = Store::new();
    source.load(document(true)).await;
    let id = source.rule_view().await["id"].clone();
    source
        .call(
            "update",
            json!({"id":id, "properties":{"evidence":[], "form_key":"missing@revision"}}),
        )
        .await;
    let lint = source.call("forms.lint", json!({})).await;
    assert!(
        lint["missing_required"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["id"] == id
                && row["missing"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("evidence"))),
        "{lint}"
    );
    assert!(
        lint["missing_source"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["id"] == id),
        "{lint}"
    );
}
