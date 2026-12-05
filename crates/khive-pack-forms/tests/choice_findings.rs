//! Internal choice diagnostics share public check evaluation and preserve input attribution.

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
            actor_id: Some("choice-reader".to_owned()),
            ..RuntimeConfig::no_embeddings()
        })
        .unwrap();
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some("choice-reader".to_owned()));
        PackRegistry::register_packs(&packs, runtime.clone(), &mut builder).unwrap();
        let registry = builder.build().unwrap();
        registry
            .apply_schema_plans_with_map(&Default::default(), runtime.backend())
            .unwrap();
        runtime.install_edge_rules(registry.all_edge_rules());
        assert!(!registry
            .all_verbs()
            .iter()
            .any(|handler| handler.name == "forms.choice_findings"));
        assert!(registry.is_subhandler_verb("forms.choice_findings"));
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

    async fn refused(&self, verb: &str, args: Value) -> String {
        self.registry
            .dispatch(verb, args)
            .await
            .unwrap_err()
            .to_string()
    }

    async fn load(&self, document: Value) {
        let reply = self.call("forms.load", json!({"document":document})).await;
        assert_eq!(reply["loaded"], true, "{reply}");
    }
}

fn item(label: &str, order: u64, field: &str, kind: &str) -> Value {
    json!({"label":label,"page":1,"order":order,"item_kind":kind,
        "filled_by":"applicant","field":field,"necessity":"optional"})
}

fn document() -> Value {
    let mut stated = item("Stated choice", 4, "Mode", "choice");
    stated.as_object_mut().unwrap().remove("filled_by");
    stated.as_object_mut().unwrap().remove("necessity");
    stated["relation"] = json!("states");
    json!({"form_id":"CHOICE","revision":"1","title":"Choice check",
        "source":{"url":"https://example.invalid/choice.pdf","sha256":"1".repeat(64)},
        "fields":[
            {"name":"Mode","definition":"The selected mode","value_type":"choice","aliases":["Mode alias"],
                "values":[{"name":"Alpha","definition":"The first mode"},{"name":"2","definition":"The second mode"}]},
            {"name":"Trigger","definition":"Whether the extra line is asked","value_type":"choice",
                "values":[{"name":"yes","definition":"Asked"},{"name":"no","definition":"Not asked"}]},
            {"name":"Memo","definition":"Free text","value_type":"text"},
            {"name":"Unprinted","definition":"Not printed here","value_type":"choice",
                "values":[{"name":"one","definition":"One"}]}
        ],
        "items":[item("Always choice",1,"Mode","choice"),item("Conditional choice",2,"Mode","choice"),
            item("Trigger",3,"Trigger","choice"),stated,item("Memo",5,"Memo","text")],
        "rules":[{"text":"When triggered, give the conditional choice","page":1,
            "depends_on":[{"field":"Trigger","value":"yes"}],"enables":[{"item":"Conditional choice"}]}]
    })
}

fn line_flags(finding: &Value) -> Value {
    let mut flags = serde_json::Map::new();
    for line in finding["lines"].as_array().unwrap() {
        assert_eq!(line["form"], "CHOICE");
        assert_eq!(line["revision"], "1");
        assert!(line["line"].as_str().is_some_and(|id| !id.is_empty()));
        flags.insert(
            line["item"].as_str().unwrap().to_owned(),
            line["asked"].clone(),
        );
    }
    assert_eq!(flags.len(), finding["lines"].as_array().unwrap().len());
    Value::Object(flags)
}

#[tokio::test]
async fn rejected_members_keep_raw_values_positions_and_final_printing_line_flags() {
    let store = Store::new();
    store.load(document()).await;
    let args = json!({"forms":["CHOICE","CHOICE@1"],"answers":[
        {"field":"Memo","value":"anything"},
        {"field":" MODE ALIAS ","value":[" alpha ",null,{},"bad",2,"bad",false,9]},
        {"field":"Unprinted","value":"bad"},
        {"field":"Unknown","value":"bad"}
    ]});
    let public_before = store.call("forms.check", args.clone()).await;
    let export_before = store.call("forms.export", json!({})).await;
    let reply = store.call("forms.choice_findings", args.clone()).await;
    let findings = reply["findings"].as_array().unwrap();
    assert_eq!(findings.len(), 3, "{reply}");
    for (finding, (position, value)) in
        findings
            .iter()
            .zip([(3, json!("bad")), (5, json!("bad")), (7, json!(9))])
    {
        assert_eq!(finding["answer"], 1);
        assert_eq!(finding["field"], "Mode");
        assert_eq!(finding["position"], position);
        assert_eq!(finding["value"], value);
        assert_eq!(finding["allowed"], json!(["Alpha", "2"]));
        assert_eq!(
            line_flags(finding),
            json!({"Always choice":true,"Conditional choice":false,"Stated choice":false})
        );
    }
    assert_eq!(store.call("forms.check", args).await, public_before);
    assert_eq!(store.call("forms.export", json!({})).await, export_before);

    let enabled = store
        .call(
            "forms.choice_findings",
            json!({"forms":["CHOICE"],"answers":[
                {"field":"Mode","value":"bad"},{"field":"Trigger","value":" YES "}
            ]}),
        )
        .await;
    assert_eq!(enabled["findings"].as_array().unwrap().len(), 1);
    assert_eq!(enabled["findings"][0]["position"], Value::Null);
    assert_eq!(
        line_flags(&enabled["findings"][0]),
        json!({"Always choice":true,"Conditional choice":true,"Stated choice":false})
    );
}

#[tokio::test]
async fn disabling_every_asking_line_keeps_diagnostics_but_unprinted_fields_give_none() {
    let store = Store::new();
    let mut doc = document();
    doc["rules"][0]["enables"] = json!([{"item":"Always choice"},{"item":"Conditional choice"}]);
    store.load(doc).await;
    let reply = store
        .call(
            "forms.choice_findings",
            json!({"forms":["CHOICE"],"answers":[{"field":"Mode","value":"bad"}]}),
        )
        .await;
    assert_eq!(reply["findings"].as_array().unwrap().len(), 1);
    assert_eq!(
        line_flags(&reply["findings"][0]),
        json!({"Always choice":false,"Conditional choice":false,"Stated choice":false})
    );

    let mut other = document();
    other["form_id"] = json!("OTHER");
    other["items"] = json!([item("Memo", 1, "Memo", "text")]);
    other["rules"] = json!([]);
    store.load(other).await;
    assert_eq!(
        store
            .call(
                "forms.choice_findings",
                json!({"forms":["OTHER"],"answers":[{"field":"Mode","value":"bad"}]})
            )
            .await,
        json!({"findings":[]})
    );
    assert_eq!(
        store
            .call(
                "forms.choice_findings",
                json!({"forms":["CHOICE"],"answers":[{"field":"Mode","value":["ALPHA",2]}]})
            )
            .await,
        json!({"findings":[]})
    );
}

#[tokio::test]
async fn stating_only_diagnostics_preserve_subject_row_and_state_placement() {
    let store = Store::new();
    let mut doc = document();
    doc["terms"] = json!({"kinds":["party"],"roles":["applicant","sponsor"]});
    doc["subjects"] = json!([
        {"id":"applicant","kind":"party","role":"applicant"},
        {"id":"sponsor","kind":"party","role":"sponsor"}
    ]);
    let mut stated = doc["items"][3].clone();
    stated["about"] = json!("applicant");
    stated["state"] = json!("current");
    stated["repeats"] = json!(2);
    doc["items"] = json!([stated]);
    doc["rules"] = json!([]);
    store.load(doc).await;
    let answer = json!({"form":"CHOICE@1","subject":"applicant","field":"Mode","row":2,"state":"current","value":"bad"});
    let args = json!({"forms":["CHOICE"],"answers":[answer.clone()]});
    let public = store.call("forms.check", args.clone()).await;
    assert_eq!(public["unplaced_answers"].as_array().unwrap().len(), 1);
    assert_eq!(public["findings"], json!([]));
    let reply = store.call("forms.choice_findings", args).await;
    assert_eq!(reply["findings"].as_array().unwrap().len(), 1);
    assert_eq!(
        line_flags(&reply["findings"][0]),
        json!({"Stated choice":false})
    );
    for (key, value) in [
        ("subject", json!("sponsor")),
        ("state", json!("former")),
        ("row", json!(3)),
        ("subject", Value::Null),
    ] {
        let mut misplaced = answer.clone();
        misplaced[key] = value;
        let reply = store
            .call(
                "forms.choice_findings",
                json!({"forms":["CHOICE"],"answers":[misplaced]}),
            )
            .await;
        assert_eq!(reply, json!({"findings":[]}), "{key}");
    }
}

#[tokio::test]
async fn private_reader_keeps_public_validation_and_grouped_rule_failures() {
    let store = Store::new();
    let mut doc = document();
    doc["rules"][0]
        .as_object_mut()
        .unwrap()
        .remove("depends_on");
    doc["rules"][0]["when"] = json!({"any":[{"all":[{"field":"Trigger","value":"yes"}]}]});
    store.load(doc).await;
    for args in [
        json!({"forms":[]}),
        json!({"forms":["missing"]}),
        json!({"forms":["CHOICE"],"answers":[{"field":"Mode","row":0,"value":"bad"}]}),
    ] {
        assert_eq!(
            store.refused("forms.choice_findings", args.clone()).await,
            store.refused("forms.check", args).await
        );
    }
    let view = store
        .call("forms.neighbourhood", json!({"node":"CHOICE"}))
        .await;
    let rule = view["rules"][0]["id"].clone();
    assert!(rule.is_string());
    let node = store.call("get", json!({"id":rule})).await;
    let mut properties = node["properties"].clone();
    properties["premise_groups"] = json!([]);
    store
        .call("update", json!({"id":rule,"properties":properties}))
        .await;
    let args = json!({"forms":["CHOICE"],"answers":[{"field":"Mode","value":"bad"}]});
    let private = store.refused("forms.choice_findings", args.clone()).await;
    assert!(private.contains("premise_groups needs"), "{private}");
    assert_eq!(private, store.refused("forms.check", args).await);
}
