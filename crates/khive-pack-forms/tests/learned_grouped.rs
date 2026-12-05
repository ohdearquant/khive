//! Learned grouped/scoped predicates retain provenance without acquiring printed authority.

use khive_pack_forms::FormsPack;
use khive_pack_kg as _;
use khive_runtime::{KhiveRuntime, PackRegistry, RuntimeConfig, VerbRegistry, VerbRegistryBuilder};
use khive_types::Pack;
use serde_json::{json, Value};

const LEARNED: &str = "Common supporting advice";
const PRINTED: &str = "Give the printed detail";
const EVIDENCE: [&str; 2] = ["operation-record:case-17", "opaque second observation"];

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
            actor_id: Some("learned-group-reader".to_owned()),
            ..RuntimeConfig::no_embeddings()
        })
        .unwrap();
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some("learned-group-reader".to_owned()));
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
    async fn check(&self, answers: Value) -> Value {
        self.call(
            "forms.check",
            json!({"forms":["COMBINED"],"answers":answers}),
        )
        .await
    }
    async fn prepare(&self, learned: bool) -> Value {
        self.call("forms.load",json!({"document":{
            "form_id":"OLD","revision":"1","title":"A different meaning",
            "source":{"url":"https://example.invalid/old.pdf","sha256":"a".repeat(64)},
            "fields":[{"name":"Pending","definition":"The unrelated original meaning","value_type":"text"}]
        }})).await;
        self.call("forms.load", json!({"document":document(learned)}))
            .await
    }
    async fn rules(&self) -> Value {
        self.call("forms.neighbourhood", json!({"node":"COMBINED"}))
            .await["rules"]
            .clone()
    }
}

fn item(label: &str, order: u64, field: &str, subject: &str, necessity: &str) -> Value {
    json!({"label":label,"page":1,"order":order,"item_kind":if field=="Trigger" {"choice"} else {"text"},
        "field":field,"about":subject,"filled_by":"applicant","necessity":necessity})
}
fn document(learned: bool) -> Value {
    let mut rules = vec![json!({"text":PRINTED,"page":1,
        "when":{"any":[{"all":[{"field":"Trigger","value":"yes","subject":"applicant"}]}]},
        "enables":[{"item":"Printed detail"}]})];
    if learned {
        rules.push(
            json!({"text":LEARNED,"origin":"learned","evidence":EVIDENCE,
            "when":{"any":[
                {"all":[{"field":"Trigger","value":"yes","subject":"applicant"}]},
                {"all":[{"field":"Pending","subject":"applicant"},
                    {"field":"Trigger","value":"yes","subject":"sponsor"}]}
            ]},"enables":[{"item":"Support"}]}),
        );
    }
    json!({"form_id":"COMBINED","revision":"1","title":"Combined rule authority",
        "source":{"url":"https://example.invalid/combined.pdf","sha256":"b".repeat(64)},
        "terms":{"kinds":["party"],"roles":["applicant","sponsor"]},
        "subjects":[{"id":"applicant","kind":"party","role":"applicant"},
            {"id":"sponsor","kind":"party","role":"sponsor"}],
        "fields":[
            {"name":"Trigger","definition":"The declared choice","value_type":"choice","values":[
                {"name":"yes","definition":"Affirmed"},{"name":"no","definition":"Denied"}]},
            {"name":"Pending","definition":"The intended new meaning","value_type":"text"},
            {"name":"Support","definition":"Ordinarily required support","value_type":"text"},
            {"name":"Printed detail","definition":"A printed conditional detail","value_type":"text"}
        ],"items":[
            item("Applicant trigger",1,"Trigger","applicant","optional"),
            item("Sponsor trigger",2,"Trigger","sponsor","optional"),
            item("Pending wording",3,"Pending","applicant","optional"),
            item("Support",4,"Support","applicant","required"),
            item("Printed detail",5,"Printed detail","applicant","optional")
        ],"rules":rules})
}
fn answer(subject: &str, field: &str, value: &str) -> Value {
    json!({"subject":subject,"field":field,"value":value})
}
fn rule_view<'a>(rules: &'a Value, text: &str) -> &'a Value {
    rules
        .as_array()
        .unwrap()
        .iter()
        .find(|rule| rule["text"] == text)
        .unwrap()
}
fn exported_rule<'a>(export: &'a Value, text: &str) -> &'a Value {
    export["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|node| node["type"] == "form_rule" && node["properties"]["text"] == text)
        .unwrap()
}
fn kinds(check: &Value) -> Vec<&str> {
    let mut kinds: Vec<_> = check["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["kind"].as_str().unwrap())
        .collect();
    kinds.sort_unstable();
    kinds
}
fn assert_advisory(check: &Value) {
    assert_eq!(check["rules_unchecked"], json!([]), "{check}");
    assert_eq!(
        check["learned_rules"].as_array().unwrap().len(),
        1,
        "{check}"
    );
    let learned = &check["learned_rules"][0];
    assert_eq!(learned["text"], LEARNED);
    assert_eq!(learned["origin"], "learned");
    assert_eq!(learned["evidence"], json!(EVIDENCE));
    assert_eq!(learned["checked"], false);
    assert!(
        !check["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["rule"] == LEARNED),
        "{check}"
    );
}

#[tokio::test]
async fn learned_scoped_alternatives_with_pending_vocabulary_never_gate_or_change_consistency() {
    let learned = Store::new();
    let loaded = learned.prepare(true).await;
    let control = Store::new();
    control.prepare(false).await;
    assert!(
        loaded["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|warning| warning
                .as_str()
                .is_some_and(|warning| warning.contains(LEARNED)
                    && warning.contains("remains advisory")
                    && !warning.contains("not checked until"))),
        "{loaded}"
    );
    let scenarios = [
        (json!([]), false, vec!["missing"]),
        (
            json!([answer("applicant", "Support", "attached")]),
            true,
            vec![],
        ),
        (
            json!([
                answer("applicant", "Support", "attached"),
                answer("sponsor", "Trigger", "yes")
            ]),
            true,
            vec![],
        ),
        (
            json!([
                answer("applicant", "Support", "attached"),
                answer("applicant", "Trigger", "yes")
            ]),
            false,
            vec!["rule_unmet"],
        ),
        (
            json!([
                answer("applicant", "Support", "attached"),
                answer("applicant", "Trigger", "yes"),
                answer("applicant", "Printed detail", "provided")
            ]),
            true,
            vec![],
        ),
    ];
    for (answers, consistent, expected) in scenarios {
        let actual = learned.check(answers.clone()).await;
        let baseline = control.check(answers).await;
        assert_advisory(&actual);
        assert_eq!(actual["consistent"], consistent, "{actual}");
        assert_eq!(actual["consistent"], baseline["consistent"]);
        assert_eq!(kinds(&actual), expected, "{actual}");
        assert_eq!(kinds(&actual), kinds(&baseline));
        assert_eq!(actual["answers_not_asked"], json!([]), "{actual}");
        assert_eq!(actual["unplaced_answers"], json!([]), "{actual}");
        for finding in actual["findings"].as_array().unwrap() {
            if finding["kind"] == "rule_unmet" {
                assert_eq!(finding["rule"], PRINTED);
            }
        }
    }
    let rules = learned.rules().await;
    let view = rule_view(&rules, LEARNED);
    assert_eq!(view["when"], document(true)["rules"][1]["when"]);
    assert_eq!(view["premises_pending"], json!([{"field":"Pending"}]));
    assert!(view.get("page").is_none());
}

#[tokio::test]
async fn learned_grouped_replay_preserves_keys_scopes_and_authority_and_refuses_downgrade() {
    let source = Store::new();
    source.prepare(true).await;
    let export = source.export().await;
    assert_eq!(export["format"], "khive.forms/2");
    let learned = exported_rule(&export, LEARNED);
    assert_eq!(
        learned["key"],
        "form:COMBINED@1/learned-rule:common supporting advice"
    );
    assert_eq!(learned["properties"]["origin"], "learned");
    assert_eq!(learned["properties"]["evidence"], json!(EVIDENCE));
    assert!(learned["properties"].get("source_page").is_none());
    assert_eq!(
        learned["properties"]["premise_groups"],
        json!([
            [{"target":"field:trigger/value:yes","subject":"applicant"}],
            [{"pending":{"field":"Pending"},"subject":"applicant"},
                {"target":"field:trigger/value:yes","subject":"sponsor"}]
        ])
    );
    let source_rules = source.rules().await;
    let replay = Store::new();
    replay
        .call("forms.replay", json!({"document":export}))
        .await;
    assert_eq!(replay.export().await, export);
    let replayed_rules = replay.rules().await;
    let original = rule_view(&source_rules, LEARNED);
    let restored = rule_view(&replayed_rules, LEARNED);
    assert_ne!(original["id"], restored["id"]);
    for key in ["when", "origin", "evidence", "premises_pending"] {
        assert_eq!(original[key], restored[key], "{key}");
    }
    let source_before = source.export().await;
    for subject in ["applicant", "sponsor"] {
        let answers = json!([
            answer("applicant", "Support", "attached"),
            answer(subject, "Trigger", "yes")
        ]);
        let actual = replay.check(answers.clone()).await;
        let before = source.check(answers).await;
        assert_advisory(&actual);
        assert_eq!(actual["consistent"], before["consistent"]);
        assert_eq!(kinds(&actual), kinds(&before));
        assert_eq!(actual["consistent"], subject == "sponsor", "{actual}");
        if subject == "applicant" {
            assert_eq!(actual["findings"][0]["rule"], PRINTED);
        }
    }
    assert_eq!(source.export().await, source_before);
    assert_eq!(replay.export().await, export);
    let target = Store::new();
    let empty = target.export().await;
    let mut downgraded = export;
    downgraded["format"] = json!("khive.forms/1");
    let error = target
        .refused("forms.replay", json!({"document":downgraded}))
        .await;
    assert!(error.contains("khive.forms/2"), "{error}");
    assert_eq!(target.export().await, empty);
}
