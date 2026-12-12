//! Scoped premises and bounded positive alternatives through the public Forms verbs.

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
            actor_id: Some("premise-reader".to_owned()),
            ..RuntimeConfig::no_embeddings()
        })
        .unwrap();
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some("premise-reader".to_owned()));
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
    async fn load(&self, doc: Value) -> Value {
        self.call("forms.load", json!({"document":doc})).await
    }
    async fn export(&self) -> Value {
        self.call("forms.export", json!({})).await
    }
    async fn check(&self, forms: Value, answers: Value) -> Value {
        self.call("forms.check", json!({"forms":forms,"answers":answers}))
            .await
    }
}

fn item(label: &str, order: u64, field: &str, about: Option<&str>) -> Value {
    let mut item = json!({"label":label,"page":1,"order":order,"item_kind":if field == "A" {"choice"} else {"text"},
        "filled_by":"applicant","field":field,"necessity":"optional"});
    if let Some(about) = about {
        item["about"] = json!(about);
    }
    item
}
fn document(scoped: bool) -> Value {
    let about = scoped.then_some("applicant");
    let mut doc = json!({"form_id":"F","revision":"1","title":"Conditions",
        "source":{"url":"https://example.invalid/conditions.pdf","sha256":"1".repeat(64)},
        "terms":{"kinds":["party"],"roles":["applicant","sponsor"]},
        "fields":[
            {"name":"A","definition":"The declared choice","value_type":"choice","values":[
                {"name":"yes","definition":"Affirmed"},{"name":"no","definition":"Denied"}]},
            {"name":"B","definition":"A second answer","value_type":"text"},
            {"name":"C","definition":"A third answer","value_type":"text"},
            {"name":"Detail","definition":"A supporting detail","value_type":"text"}
        ],
        "items":[item("A applicant",1,"A",about),item("B",2,"B",about),
            item("C",3,"C",about),item("Detail",4,"Detail",about)],
        "rules":[]});
    if scoped {
        doc["subjects"] = json!([{"id":"applicant","kind":"party","role":"applicant"},
            {"id":"sponsor","kind":"party","role":"sponsor"}]);
        doc["items"]
            .as_array_mut()
            .unwrap()
            .push(item("A sponsor", 5, "A", Some("sponsor")));
    }
    doc
}
fn rule(when: Value) -> Value {
    json!({"text":"Give the detail","page":1,"when":when,"enables":[{"item":"Detail"}]})
}
fn leaf(field: &str, subject: Option<&str>) -> Value {
    let mut leaf = json!({"field":field});
    if let Some(subject) = subject {
        leaf["subject"] = json!(subject);
    }
    leaf
}
fn any(groups: Vec<Vec<Value>>) -> Value {
    json!({"any":groups.into_iter().map(|all| json!({"all":all})).collect::<Vec<_>>()})
}
fn answer(subject: &str, field: &str, value: &str) -> Value {
    json!({"subject":subject,"field":field,"value":value})
}
fn applies(check: &Value) -> bool {
    check["findings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|f| f["kind"] == "rule_unmet")
}
fn rule_node(doc: &Value) -> &Value {
    doc["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["type"] == "form_rule")
        .unwrap()
}
fn rule_node_mut(doc: &mut Value) -> &mut Value {
    doc["nodes"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|n| n["type"] == "form_rule")
        .unwrap()
}

async fn independently_checked_forms() -> (Store, Value, Value) {
    let store = Store::new();
    let mut first = document(false);
    first["rules"] = json!([rule(any(vec![vec![leaf("B", None)]]))]);
    store.load(first).await;
    let mut second = document(false);
    second["form_id"] = json!("G");
    second["rules"] = json!([rule(any(vec![vec![json!({"field":"A","value":"yes"})]]))]);
    store.load(second).await;
    let view = store.call("forms.neighbourhood", json!({"node":"G"})).await;
    let id = view["rules"][0]["id"].clone();
    assert!(id.is_string(), "{view}");
    let stored = store.call("get", json!({"id":id})).await;
    (store, id, stored["properties"].clone())
}

#[tokio::test]
async fn an_unselected_forms_malformed_group_does_not_refuse_the_requested_check() {
    let (store, id, mut properties) = independently_checked_forms().await;
    let answers = json!([{"field":"B","value":"provided"}]);
    let before = store.check(json!(["F"]), answers.clone()).await;
    assert!(applies(&before), "{before}");
    properties["premise_groups"] = json!([]);
    store
        .call("update", json!({"id":id,"properties":properties}))
        .await;

    assert_eq!(store.check(json!(["F"]), answers).await, before);
    for forms in [json!(["G"]), json!(["F", "G"])] {
        let error = store.refused("forms.check", json!({"forms":forms})).await;
        assert!(error.contains("premise_groups needs"), "{error}");
    }
}

#[tokio::test]
async fn an_unselected_forms_deleted_premise_target_does_not_refuse_the_requested_check() {
    let (store, _, properties) = independently_checked_forms().await;
    let answers = json!([{"field":"B","value":"provided"}]);
    let before = store.check(json!(["F"]), answers.clone()).await;
    assert!(applies(&before), "{before}");
    let target = &properties["premise_groups"][0][0]["target"];
    assert!(target.is_string(), "{properties}");
    store.call("delete", json!({"id":target})).await;

    assert_eq!(store.check(json!(["F"]), answers).await, before);
    for forms in [json!(["G"]), json!(["F", "G"])] {
        let error = store.refused("forms.check", json!({"forms":forms})).await;
        assert!(
            error.contains("a grouped premise target is missing"),
            "{error}"
        );
    }
}

#[tokio::test]
async fn a_scoped_premise_reads_only_its_own_subject_and_omission_keeps_global_behavior() {
    for subject in [Some(json!(" Applicant ")), None, Some(Value::Null)] {
        let store = Store::new();
        let mut doc = document(true);
        let mut premise = json!({"field":"A","value":"yes"});
        if let Some(subject) = &subject {
            premise["subject"] = subject.clone();
        }
        doc["rules"] = json!([{"text":"Give the detail","page":1,"depends_on":[premise],"enables":[{"item":"Detail"}]}]);
        store.load(doc).await;
        let check = store
            .check(
                json!(["F"]),
                json!([
                    answer("applicant", "A", "no"),
                    answer("sponsor", "A", "yes")
                ]),
            )
            .await;
        assert_eq!(
            applies(&check),
            subject.as_ref().is_none_or(Value::is_null),
            "{check}"
        );
        let own = store
            .check(
                json!(["F"]),
                json!([
                    answer("applicant", "A", "yes"),
                    answer("sponsor", "A", "no")
                ]),
            )
            .await;
        assert!(applies(&own), "{own}");
        let export = store.export().await;
        let grouped = subject.as_ref().is_some_and(|v| !v.is_null());
        assert_eq!(
            export["format"],
            if grouped {
                "khive.forms/2"
            } else {
                "khive.forms/1"
            }
        );
        assert_eq!(
            rule_node(&export)["properties"]
                .get("premise_groups")
                .is_some(),
            grouped
        );
        if grouped {
            assert_eq!(
                rule_node(&export)["properties"]["premise_groups"][0][0]["subject"],
                "applicant"
            );
        }
    }
}

#[tokio::test]
async fn the_same_subject_name_on_another_revision_never_satisfies_a_scoped_leaf() {
    let store = Store::new();
    let mut doc = document(true);
    doc["rules"] = json!([rule(any(vec![vec![
        json!({"field":"A","value":"yes","subject":"applicant"})
    ]]))]);
    store.load(doc.clone()).await;
    doc["revision"] = json!("2");
    doc["rules"] = json!([]);
    store.load(doc).await;
    let mut other = answer("applicant", "A", "yes");
    other["form"] = json!("F@2");
    let check = store
        .check(json!(["F@1", "F@2"]), json!([other.clone()]))
        .await;
    assert!(!applies(&check), "{check}");
    other["form"] = json!("F@1");
    assert!(applies(
        &store.check(json!(["F@1", "F@2"]), json!([other])).await
    ));
    let ambiguous = store
        .check(
            json!(["F@1", "F@2"]),
            json!([answer("applicant", "A", "yes")]),
        )
        .await;
    assert!(!applies(&ambiguous));
    assert_eq!(
        ambiguous["unplaced_answers"].as_array().unwrap().len(),
        1,
        "{ambiguous}"
    );
}

#[tokio::test]
async fn a_scoped_leaf_accepts_any_accepted_row_state_but_no_unplaced_or_rule_only_answer() {
    let store = Store::new();
    let mut doc = document(true);
    doc["subjects"][0]["repeats"] = json!(2);
    doc["items"][0]["state"] = json!("current");
    let mut former = item("Former A", 6, "A", Some("applicant"));
    former["state"] = json!("former");
    doc["items"].as_array_mut().unwrap().push(former);
    doc["rules"] = json!([rule(any(vec![vec![
        json!({"field":"A","value":"yes","subject":"applicant"})
    ]]))]);
    store.load(doc).await;
    let mut given = answer("applicant", "A", "yes");
    given["row"] = json!(2);
    given["state"] = json!("former");
    assert!(applies(
        &store.check(json!(["F"]), json!([given.clone()])).await
    ));
    given["state"] = json!("not printed");
    let unplaced = store.check(json!(["F"]), json!([given])).await;
    assert!(!applies(&unplaced));
    assert_eq!(unplaced["unplaced_answers"].as_array().unwrap().len(), 1);

    for stating in [false, true] {
        let store = Store::new();
        let mut doc = document(true);
        if stating {
            doc["items"][0]["relation"] = json!("states");
            doc["items"][0].as_object_mut().unwrap().remove("necessity");
            doc["items"][0].as_object_mut().unwrap().remove("filled_by");
        } else {
            doc["items"].as_array_mut().unwrap().remove(0);
        }
        doc["rules"] = json!([rule(any(vec![vec![leaf("A", Some("applicant"))]]))]);
        store.load(doc).await;
        let check = store
            .check(json!(["F"]), json!([answer("applicant", "A", "yes")]))
            .await;
        assert!(!applies(&check), "{check}");
        assert_eq!(
            check["unplaced_answers"].as_array().unwrap().len(),
            1,
            "{check}"
        );
    }
}

#[tokio::test]
async fn positive_alternatives_follow_the_or_and_grouping_truth_tables() {
    for grouped in [false, true] {
        let store = Store::new();
        let mut doc = document(false);
        let when = if grouped {
            any(vec![
                vec![leaf("A", None), leaf("B", None)],
                vec![leaf("C", None)],
            ])
        } else {
            any(vec![vec![leaf("A", None)], vec![leaf("B", None)]])
        };
        doc["rules"] = json!([rule(when)]);
        store.load(doc).await;
        for bits in 0..8 {
            let mut answers = json!({});
            for (bit, field, value) in [(1, "A", "yes"), (2, "B", "b"), (4, "C", "c")] {
                if bits & bit != 0 {
                    answers[field] = json!(value);
                }
            }
            let check = store.check(json!(["F"]), answers).await;
            let expected = if grouped {
                bits & 3 == 3 || bits & 4 != 0
            } else {
                bits & 3 != 0
            };
            assert_eq!(
                applies(&check),
                expected,
                "grouped={grouped}, bits={bits}: {check}"
            );
        }
    }
}

#[tokio::test]
async fn alternatives_keep_distinct_subjects_and_the_fixed_point_removes_disabled_evidence() {
    let store = Store::new();
    let mut doc = document(true);
    doc["rules"] = json!([rule(any(vec![vec![
        json!({"field":"A","value":"yes","subject":"applicant"}),
        json!({"field":"A","value":"yes","subject":"sponsor"})
    ]]))]);
    store.load(doc).await;
    assert!(!applies(
        &store
            .check(json!(["F"]), json!([answer("applicant", "A", "yes")]))
            .await
    ));
    assert!(applies(
        &store
            .check(
                json!(["F"]),
                json!([
                    answer("applicant", "A", "yes"),
                    answer("sponsor", "A", "yes")
                ])
            )
            .await
    ));

    let store = Store::new();
    let mut doc = document(true);
    doc["rules"] = json!([
        {"text":"Ask A when B is given","page":1,"depends_on":[{"field":"B"}],"enables":[{"item":"A applicant"}]},
        rule(any(vec![vec![leaf("A",Some("applicant"))],vec![leaf("C",Some("applicant"))]]))
    ]);
    store.load(doc).await;
    let check = store
        .check(json!(["F"]), json!([answer("applicant", "A", "yes")]))
        .await;
    assert!(!applies(&check), "{check}");
    assert_eq!(
        check["answers_not_asked"].as_array().unwrap().len(),
        1,
        "{check}"
    );
    let enabled = store
        .check(
            json!(["F"]),
            json!([
                answer("applicant", "A", "yes"),
                answer("applicant", "B", "b")
            ]),
        )
        .await;
    assert!(applies(&enabled), "{enabled}");
}

#[tokio::test]
async fn grouped_grammar_refusals_are_atomic_and_occurrences_count_before_deduplication() {
    let base = rule(any(vec![vec![leaf("A", Some("applicant"))]]));
    let mut cases = Vec::new();
    for when in [
        Value::Null,
        json!({}),
        json!({"any":[]}),
        json!({"any":[{"all":[]}]}),
        json!({"any":[{"all":[{"any":[{"field":"A"}]}]}]}),
        json!({"any":[{"all":[{"field":"A","state":"former"}]}]}),
        json!({"any":[{"all":[{"field":"A","subject":"unknown"}]}]}),
        json!({"any":[{"all":[{"field":"A","subject":3}]}]}),
        json!({"any":[{"all":[{"field":"A","value":"outside"}]}]}),
        json!({"any":[{"all":[{"field":"A"}],"extra":true}]}),
        json!({"any":[{"all":[{"field":"A"}]}],"not":true}),
        any(vec![vec![leaf("A", None)]; 17]),
        any(vec![vec![leaf("A", None); 129]]),
    ] {
        let mut rule = base.clone();
        rule["when"] = when;
        cases.push(rule);
    }
    let mut both = base.clone();
    both["depends_on"] = Value::Null;
    cases.push(both);
    let mut scoped = base.clone();
    scoped.as_object_mut().unwrap().remove("when");
    scoped["depends_on"] = json!(vec![leaf("A", Some("applicant")); 129]);
    cases.push(scoped);
    for (index, bad_rule) in cases.into_iter().enumerate() {
        let store = Store::new();
        let before = store.export().await;
        let mut doc = document(true);
        doc["rules"] = json!([bad_rule]);
        let error = store.refused("forms.load", json!({"document":doc})).await;
        assert!(!error.is_empty(), "case{index}");
        assert_eq!(store.export().await, before, "case{index}: {error}");
    }
    let store = Store::new();
    let mut doc = document(true);
    doc["rules"] = json!([rule(any(vec![vec![leaf("A", Some("applicant")); 8]; 16]))]);
    store.load(doc).await;
    let export = store.export().await;
    let node = rule_node(&export);
    let groups = &node["properties"]["premise_groups"];
    assert_eq!(groups.as_array().unwrap().len(), 16);
    assert_eq!(groups[0].as_array().unwrap().len(), 8);
    assert_eq!(
        export["edges"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["source"] == node["key"] && e["relation"] == "depends_on")
            .count(),
        1
    );
    let legacy = Store::new();
    let mut doc = document(false);
    doc["rules"] = json!([{"text":"Give the detail","page":1,"depends_on":vec![leaf("A",None);129],"enables":[{"item":"Detail"}]}]);
    legacy.load(doc).await;
    assert_eq!(legacy.export().await["format"], "khive.forms/1");
}

#[tokio::test]
async fn unresolved_anywhere_keeps_the_whole_rule_unchecked_and_same_preserves_its_groups() {
    let store = Store::new();
    let mut old = document(true);
    old["form_id"] = json!("OLD");
    old["fields"][0]["definition"] = json!("Another meaning of this choice");
    store.load(old).await;
    let mut doc = document(true);
    doc["rules"] = json!([rule(any(vec![
        vec![leaf("B", Some("applicant"))],
        vec![
            json!({"field":"A","value":"yes","subject":"applicant"}),
            json!({"field":"A","value":"yes","subject":"sponsor"})
        ]
    ]))]);
    let loaded = store.load(doc).await;
    let args = json!([answer("applicant", "B", "b")]);
    let unchecked = store.check(json!(["F"]), args.clone()).await;
    assert!(!applies(&unchecked));
    assert_eq!(unchecked["rules_unchecked"].as_array().unwrap().len(), 1);
    assert_eq!(
        unchecked["rules_unchecked"][0]["pending_groups"],
        json!([
        {"group":2,"field":"A","value":"yes","subject":"applicant"},
        {"group":2,"field":"A","value":"yes","subject":"sponsor"}])
    );
    let export = store.export().await;
    let restored = Store::new();
    restored
        .call("forms.replay", json!({"document":export}))
        .await;
    let pending = restored.check(json!(["F"]), args.clone()).await;
    assert_eq!(
        pending["rules_unchecked"][0]["pending_groups"],
        unchecked["rules_unchecked"][0]["pending_groups"]
    );
    let item = loaded["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["label"] == "A applicant")
        .unwrap();
    let settled = store
        .call(
            "forms.same",
            json!({"item":item["id"],"new_field":{
        "name":"Decided A","definition":"The declared choice","value_type":"choice","values":[
            {"name":"yes","definition":"Affirmed"},{"name":"no","definition":"Denied"}]}}),
        )
        .await;
    assert_eq!(settled["rules_settled"], json!(["Give the detail"]));
    let check = store.check(json!(["F"]), args).await;
    assert!(applies(&check));
    assert_eq!(check["rules_unchecked"], json!([]));
    let export = store.export().await;
    let groups = &rule_node(&export)["properties"]["premise_groups"];
    assert_eq!(groups[1][0]["subject"], "applicant");
    assert_eq!(groups[1][1]["subject"], "sponsor");
    assert_eq!(groups[1][0]["target"], groups[1][1]["target"]);
    assert!(groups[1][0].get("pending").is_none());
}

#[tokio::test]
async fn grouped_export_replay_preserves_scopes_and_refuses_corruption_without_writes() {
    let store = Store::new();
    let mut doc = document(true);
    doc["rules"] = json!([rule(any(vec![
        vec![json!({"field":"A","value":"yes","subject":"applicant"})],
        vec![leaf("B", Some("sponsor"))]
    ]))]);
    store.load(doc).await;
    let export = store.export().await;
    assert_eq!(export["format"], "khive.forms/2");
    let before = store.call("forms.neighbourhood", json!({"node":"F"})).await;
    let restored = Store::new();
    restored
        .call("forms.replay", json!({"document":export}))
        .await;
    assert_eq!(restored.export().await, export);
    let after = restored
        .call("forms.neighbourhood", json!({"node":"F"}))
        .await;
    assert_ne!(before["rules"][0]["id"], after["rules"][0]["id"]);
    assert_eq!(before["rules"][0]["when"], after["rules"][0]["when"]);
    let direct = restored
        .call(
            "forms.neighbourhood",
            json!({"node":after["rules"][0]["id"]}),
        )
        .await;
    assert_eq!(direct["when"], after["rules"][0]["when"]);
    assert!(applies(
        &restored
            .check(json!(["F"]), json!([answer("applicant", "A", "yes")]))
            .await
    ));
    assert!(!applies(
        &restored
            .check(json!(["F"]), json!([answer("sponsor", "A", "yes")]))
            .await
    ));
    for case in 0..9 {
        let mut bad = export.clone();
        match case {
            0 => bad["format"] = json!("khive.forms/1"),
            1 => {
                rule_node_mut(&mut bad)["properties"]["premise_groups"][0][0]["target"] =
                    json!("field:missing")
            }
            2 => {
                rule_node_mut(&mut bad)["properties"]["premise_groups"][0][0]["subject"] =
                    json!("unknown")
            }
            3 => {
                let key = rule_node(&bad)["key"].clone();
                bad["edges"]
                    .as_array_mut()
                    .unwrap()
                    .retain(|e| !(e["source"] == key && e["relation"] == "depends_on"));
            }
            4 => {
                rule_node_mut(&mut bad)["properties"]["premise_groups"][0][0]["pending"] =
                    json!({"field":"A"})
            }
            5 => rule_node_mut(&mut bad)["properties"]["premise_groups"] = json!([]),
            6 => {
                rule_node_mut(&mut bad)["properties"]["premise_groups"][0][0]["subject"] =
                    Value::Null
            }
            7 => {
                rule_node_mut(&mut bad)["properties"]["premises_pending"] =
                    json!([{"field":"false summary"}])
            }
            _ => rule_node_mut(&mut bad)["properties"]["form_key"] = json!("form:missing@1"),
        }
        let target = Store::new();
        let empty = target.export().await;
        let error = target
            .refused("forms.replay", json!({"document":bad}))
            .await;
        assert!(!error.is_empty());
        assert_eq!(target.export().await, empty, "case{case}: {error}");
    }
}

#[tokio::test]
async fn v1_replay_refuses_a_rule_when_even_without_premise_groups() {
    let source = Store::new();
    let mut doc = document(false);
    doc["rules"] = json!([{"text":"Give the detail","page":1,
        "depends_on":[{"field":"A"}],"enables":[{"item":"Detail"}]}]);
    source.load(doc).await;
    let legacy = source.export().await;
    assert_eq!(legacy["format"], "khive.forms/1");
    assert!(rule_node(&legacy)["properties"]
        .get("premise_groups")
        .is_none());
    for when in [
        any(vec![vec![leaf("A", None)]]),
        any(vec![vec![leaf("A", Some("applicant"))]]),
        json!({}),
        json!([]),
        json!(false),
        Value::Null,
    ] {
        let mut bad = legacy.clone();
        let rule = rule_node_mut(&mut bad);
        rule["type"] = json!(" form_rule ");
        rule["properties"]["when"] = when;
        let target = Store::new();
        let mut kept = document(false);
        kept["form_id"] = json!("KEPT");
        kept["fields"] = json!([]);
        kept["items"] = json!([]);
        target.load(kept).await;
        let before = target.export().await;
        let error = target
            .refused("forms.replay", json!({"document":bad}))
            .await;
        assert!(
            error.contains("rule when requires document format khive.forms/2"),
            "{error}"
        );
        assert_eq!(target.export().await, before, "{error}");
    }
}

#[tokio::test]
async fn split_preserves_scopes_and_leaves_an_unavailable_value_pending() {
    for with_value in [false, true] {
        let field = if with_value { "A" } else { "B" };
        let field_index = if with_value { 0 } else { 1 };
        let store = Store::new();
        let mut old = document(true);
        old["form_id"] = json!("OLD");
        old["fields"][field_index]["definition"] = json!("An unrelated original meaning");
        store.load(old).await;
        let mut doc = document(true);
        let mut first = leaf(field, Some("applicant"));
        let mut second = leaf(field, Some("sponsor"));
        if with_value {
            first["value"] = json!("yes");
            second["value"] = json!("yes");
        }
        doc["rules"] = json!([rule(any(vec![
            vec![first, second],
            vec![leaf("C", Some("applicant"))]
        ]))]);
        let loaded = store.load(doc).await;
        let label = if with_value { "A applicant" } else { "B" };
        let item = loaded["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["label"] == label)
            .unwrap();
        let split = store
            .call(
                "forms.split",
                json!({"field":field,"item":item["id"],
            "existing_name":format!("Original {field}"),"new_name":format!("Decided {field}"),
            "new_definition":"The distinct intended meaning"}),
            )
            .await;
        let check = store
            .check(json!(["F"]), json!([answer("applicant", "C", "c")]))
            .await;
        let export = store.export().await;
        let groups = &rule_node(&export)["properties"]["premise_groups"];
        assert_eq!(groups[0][0]["subject"], "applicant");
        assert_eq!(groups[0][1]["subject"], "sponsor");
        if with_value {
            assert_eq!(split["rules_settled"], json!([]));
            assert_eq!(groups[0][0]["pending"], json!({"field":"A","value":"yes"}));
            assert_eq!(check["rules_unchecked"].as_array().unwrap().len(), 1);
            assert!(!applies(&check));
        } else {
            assert_eq!(split["rules_settled"], json!(["Give the detail"]));
            assert_eq!(groups[0][0]["target"], groups[0][1]["target"]);
            assert!(groups[0][0].get("pending").is_none());
            assert!(applies(&check));
        }
    }
}

#[tokio::test]
async fn legacy_conjunction_and_empty_premise_forms_keep_their_existing_behavior() {
    for premise in [
        None,
        Some(json!([])),
        Some(json!([{"field":"A"},{"field":"B"}])),
    ] {
        let store = Store::new();
        let mut doc = document(false);
        let mut rule = json!({"text":"Give the detail","page":1,"enables":[{"item":"Detail"}]});
        if let Some(premise) = &premise {
            rule["depends_on"] = premise.clone();
        }
        doc["rules"] = json!([rule]);
        store.load(doc).await;
        let export = store.export().await;
        assert_eq!(export["format"], "khive.forms/1");
        assert!(rule_node(&export)["properties"]
            .get("premise_groups")
            .is_none());
        assert!(!applies(
            &store.check(json!(["F"]), json!({"A":"yes"})).await
        ));
        let both = store.check(json!(["F"]), json!({"A":"yes","B":"b"})).await;
        assert_eq!(
            applies(&both),
            premise
                .as_ref()
                .is_some_and(|p| !p.as_array().unwrap().is_empty()),
            "{both}"
        );
        let restored = Store::new();
        restored
            .call("forms.replay", json!({"document":export}))
            .await;
        assert_eq!(restored.export().await, export);
        assert!(!applies(
            &restored.check(json!(["F"]), json!({"A":"yes"})).await
        ));
        let replayed = restored
            .check(json!(["F"]), json!({"A":"yes","B":"b"}))
            .await;
        assert_eq!(applies(&replayed), applies(&both));
        assert_eq!(replayed["consistent"], both["consistent"]);
    }
}

#[tokio::test]
async fn a_rule_can_require_a_line_only_when_its_premise_holds() {
    let source = Store::new();
    let mut doc = document(false);
    doc["rules"] = json!([{"text":"Give the detail when yes","page":1,
        "depends_on":[{"field":"A","value":"yes"}],
        "enables":[{"item":"Detail"}],"necessity":"required"}]);
    source.load(doc).await;

    let missing_detail = |check: &Value| {
        check["findings"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|finding| finding["kind"] == "missing" && finding["field"] == "Detail")
            .count()
    };
    assert_eq!(
        missing_detail(&source.check(json!(["F"]), json!({"A":"no"})).await),
        0
    );
    let open = source.check(json!(["F"]), json!({"A":"yes"})).await;
    assert_eq!(missing_detail(&open), 1, "{open}");
    let filled = source
        .check(json!(["F"]), json!({"A":"yes","Detail":"given"}))
        .await;
    assert_eq!(missing_detail(&filled), 0, "{filled}");

    let export = source.export().await;
    assert_eq!(rule_node(&export)["properties"]["necessity"], "required");
    let restored = Store::new();
    restored
        .call("forms.replay", json!({"document":export}))
        .await;
    assert_eq!(restored.export().await, export);
    assert_eq!(
        missing_detail(&restored.check(json!(["F"]), json!({"A":"no"})).await),
        0
    );
    assert_eq!(
        missing_detail(&restored.check(json!(["F"]), json!({"A":"yes"})).await),
        1
    );
}

#[tokio::test]
async fn missing_findings_report_effective_necessity() {
    for (stored, effective, count) in [
        ("optional", "required", 2),
        ("required", "at_least_one_row", 1),
        ("one_of", "one_of", 1),
    ] {
        let store = Store::new();
        let mut doc = document(false);
        doc["items"][3]["necessity"] = json!(stored);
        doc["items"][3]["repeats"] = json!(2);
        if stored == "one_of" {
            doc["items"][3]["group"] = json!("detail");
        }
        doc["rules"] = json!([{"text":"Give the detail when yes","page":1,
            "depends_on":[{"field":"A","value":"yes"}],
            "enables":[{"item":"Detail"}],"necessity":effective}]);
        store.load(doc).await;
        let check = store.check(json!(["F"]), json!({"A":"yes"})).await;
        let missing: Vec<&Value> = check["findings"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|finding| finding["kind"] == "missing")
            .collect();
        assert_eq!(missing.len(), count, "{check}");
        for finding in missing {
            assert_eq!(finding["necessity"], effective, "{check}");
        }
    }
}

#[tokio::test]
async fn rule_necessity_overrides_the_line_and_active_rules_choose_the_strongest() {
    for reverse in [false, true] {
        let store = Store::new();
        let mut doc = document(false);
        doc["items"][3]["necessity"] = json!("required");
        let optional = json!({"text":"Detail may be given when yes","page":1,
            "depends_on":[{"field":"A","value":"yes"}],
            "enables":[{"item":"Detail"}],"necessity":"optional"});
        let required = json!({"text":"Detail must be given when B is supplied","page":1,
            "depends_on":[{"field":"B"}],
            "enables":[{"item":"Detail"}],"necessity":"required"});
        let unstated = json!({"text":"Give the detail when C is supplied","page":1,
            "depends_on":[{"field":"C"}],"enables":[{"item":"Detail"}]});
        doc["rules"] = if reverse {
            json!([required, optional, unstated])
        } else {
            json!([optional, required, unstated])
        };
        store.load(doc).await;
        for (answers, expected) in [
            (json!({}), 0),
            (json!({"A":"yes"}), 0),
            (json!({"B":"given"}), 1),
            (json!({"A":"yes","B":"given"}), 1),
            (json!({"C":"given"}), 1),
            (json!({"A":"yes","C":"given"}), 0),
        ] {
            let check = store.check(json!(["F"]), answers.clone()).await;
            let missing = check["findings"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|finding| finding["kind"] == "missing" && finding["field"] == "Detail")
                .count();
            assert_eq!(missing, expected, "{answers}: {check}");
            if answers == json!({"A":"yes"}) {
                assert!(
                    check["findings"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .all(|finding| finding["kind"] != "rule_unmet"),
                    "{check}"
                );
            }
        }
    }
}

#[tokio::test]
async fn a_line_without_rule_necessity_keeps_its_own_necessity() {
    let store = Store::new();
    let mut doc = document(false);
    doc["items"][1]["necessity"] = json!("required");
    doc["items"][3]["necessity"] = json!("required");
    doc["rules"] = json!([{"text":"Give the detail when yes","page":1,
        "depends_on":[{"field":"A","value":"yes"}],"enables":[{"item":"Detail"}]}]);
    store.load(doc).await;
    for (answers, expected) in [
        (json!({"A":"no"}), vec!["B"]),
        (json!({"A":"yes"}), vec!["B", "Detail"]),
    ] {
        let check = store.check(json!(["F"]), answers).await;
        let mut missing: Vec<&str> = check["findings"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|finding| finding["kind"] == "missing")
            .filter_map(|finding| finding["field"].as_str())
            .collect();
        missing.sort_unstable();
        assert_eq!(missing, expected, "{check}");
    }
}

#[tokio::test]
async fn invalid_rule_necessity_is_refused_on_load_and_replay_without_writes() {
    let source = Store::new();
    let mut doc = document(false);
    let valid = json!({"text":"Give the detail","page":1,"depends_on":[{"field":"A"}],
        "enables":[{"item":"Detail"}],"necessity":"required"});
    for invalid in [json!("unknown"), json!(7), json!([])] {
        let mut bad = doc.clone();
        let mut rule = valid.clone();
        rule["necessity"] = invalid;
        bad["rules"] = json!([rule]);
        let before = source.export().await;
        source.refused("forms.load", json!({"document":bad})).await;
        assert_eq!(source.export().await, before);
    }
    doc["rules"] = json!([valid]);
    source.load(doc).await;
    let export = source.export().await;
    for invalid in [json!("unknown"), json!(7), json!([])] {
        let mut bad = export.clone();
        rule_node_mut(&mut bad)["properties"]["necessity"] = invalid;
        let target = Store::new();
        let before = target.export().await;
        target
            .refused("forms.replay", json!({"document":bad}))
            .await;
        assert_eq!(target.export().await, before);
    }
}

#[tokio::test]
async fn rule_necessities_survive_export_and_replay_and_require_version_two() {
    for necessity in [
        "required",
        "at_least_one_row",
        "one_of",
        "not_stated",
        "optional",
    ] {
        let source = Store::new();
        let mut doc = document(false);
        if necessity == "one_of" {
            doc["items"][3]["necessity"] = json!("one_of");
            doc["items"][3]["group"] = json!("evidence");
        }
        if necessity == "at_least_one_row" {
            doc["items"][3]["repeats"] = json!(2);
        }
        doc["rules"] = json!([{"text":"Give the detail when yes","page":1,
            "depends_on":[{"field":"A","value":"yes"}],
            "enables":[{"item":"Detail"}],"necessity":necessity}]);
        source.load(doc).await;
        let export = source.export().await;
        assert_eq!(export["format"], "khive.forms/2", "{necessity}");
        assert_eq!(rule_node(&export)["properties"]["necessity"], necessity);
        let restored = Store::new();
        restored
            .call("forms.replay", json!({"document":export}))
            .await;
        assert_eq!(restored.export().await, export, "{necessity}");
        let mut old = export.clone();
        old["format"] = json!("khive.forms/1");
        let target = Store::new();
        let before = target.export().await;
        target
            .refused("forms.replay", json!({"document":old}))
            .await;
        assert_eq!(target.export().await, before, "{necessity}");
    }
}

#[tokio::test]
async fn null_rule_necessity_falls_back_to_the_line() {
    let store = Store::new();
    let mut doc = document(false);
    doc["items"][3]["necessity"] = json!("required");
    doc["rules"] = json!([{"text":"Give the detail when yes","page":1,
        "depends_on":[{"field":"A","value":"yes"}],
        "enables":[{"item":"Detail"}],"necessity":null}]);
    store.load(doc).await;
    let export = store.export().await;
    assert_eq!(export["format"], "khive.forms/1");
    assert!(rule_node(&export)["properties"].get("necessity").is_none());
    for (value, expected) in [("no", 0), ("yes", 1)] {
        let check = store.check(json!(["F"]), json!({"A":value})).await;
        let missing = check["findings"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|finding| finding["kind"] == "missing" && finding["field"] == "Detail")
            .count();
        assert_eq!(missing, expected, "{check}");
    }
}
