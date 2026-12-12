use super::*;
use serde_json::json;

fn one(document: Value) -> Result<Compiled, Refusal> {
    compile_document(&json!({"operation_types": [document]}), &Available::new())
        .map(|mut all| all.operation_types.remove(0))
}

fn base() -> Value {
    json!({
        "id": "filing",
        "version": 1,
        "slots": [{"name": "applicant", "repeats": true}, {"name": "office"}],
        "steps": [
            {"name": "sign", "by": "applicant"},
            {"name": "issue", "by": "office", "after": ["sign"], "outcome": true}
        ]
    })
}

#[test]
fn a_type_compiles_to_pinned_step_types() {
    let compiled = one(base()).expect("compiles");
    assert_eq!(compiled.step_types.len(), 2);
    assert_eq!(compiled.step_types[0].id, "filing/sign");
    assert_eq!(
        compiled.definition.steps[0].step_type.digest,
        compiled.step_types[0].digest
    );
    assert!(compiled.operation_type.digest.starts_with("blake3:"));
    let again = one(base()).expect("compiles");
    assert_eq!(again.operation_type.digest, compiled.operation_type.digest);
}

#[test]
fn an_observation_without_by_keeps_its_stored_bytes_and_digest() {
    let document = json!({
        "step_types": [{"id": "stamp", "version": 1, "by": "clerk"}],
        "operation_types": [{
            "id": "plain", "version": 1, "slots": [{"name": "clerk"}],
            "status_words": ["released"],
            "steps": [{"name": "stamp", "step_type": {"id": "stamp", "version": 1}, "outcome": true}],
            "rules": [{"step": "stamp", "action": "hold", "owner": "clerk",
                "when": [[{"observation": {"word": "released"}}]]}]
        }]
    });
    let compiled = compile_document(&document, &Available::new()).unwrap();
    // The step type's digest and the operation type's canonical form predate `by`.
    let expected = json!({
        "kind": "operation_type", "id": "plain", "version": 1,
        "slots": [{"name": "clerk", "repeats": false, "required": true}],
        "status_words": ["released"],
        "steps": [{"name": "stamp", "after": [], "outcome": true,
            "step_type": {"id": "stamp", "version": 1,
                "digest": "blake3:7beedbad2f617faf4621fc83ea37632e990c36408c24eb9380ee2668a575a590"}}],
        "rules": [{"step": "stamp", "action": "hold", "owner": "clerk", "status": "active",
            "when": [[{"observation": {"word": "released"}}]], "unless": []}]
    });
    let bytes = canonical_json(&expected).unwrap().into_bytes();
    let stored = &compiled.operation_types[0].operation_type;
    assert_eq!(stored.bytes, bytes);
    assert_eq!(stored.digest, digest(&bytes));
    assert_eq!(
        stored.digest,
        "blake3:d832fba7a23f66b5cb77bd6616a6a5286b557de4f43e08a84e2455a096db910e"
    );
    let old: OperationType = serde_json::from_slice(&bytes).unwrap();
    let roundtrip = canonical_json(&serde_json::to_value(old).unwrap()).unwrap();
    assert_eq!(digest(roundtrip.as_bytes()), digest(&bytes));
}

#[test]
fn an_observation_by_an_unknown_slot_is_refused_in_when_and_unless() {
    for position in ["when", "unless"] {
        let mut source = base();
        source["status_words"] = json!(["released"]);
        let mut rule = json!({"step": "issue", "action": "hold", "owner": "office",
            "when": [[{"fact": {"field": "paused", "present": true}}]]});
        rule[position] = json!([[{"observation": {"word": "released", "by": "missing"}}]]);
        source["rules"] = json!([rule]);
        let refused = one(source).unwrap_err();
        assert_eq!(refused.code, "unknown_slot", "{refused}");
        assert!(refused.message.contains("by"), "{refused}");
        assert!(refused.message.contains("missing"), "{refused}");
    }
}

#[test]
fn named_conditions_keep_rules_referential_and_empty_conditions_keep_old_bytes() {
    let before = one(base()).unwrap();
    let mut old = base();
    old["conditions"] = json!([]);
    let empty = one(old).unwrap();
    assert_eq!(empty.operation_type.bytes, before.operation_type.bytes);
    assert_eq!(empty.operation_type.digest, before.operation_type.digest);
    let historical: OperationType = serde_json::from_slice(&before.operation_type.bytes).unwrap();
    assert!(historical.conditions.is_empty());
    assert!(serde_json::to_value(&historical)
        .unwrap()
        .get("conditions")
        .is_none());

    let reference = json!({"condition": {"name": "registered"}});
    let mut source = base();
    source["steps"] = json!([
        {"name":"review","by":"office","activated_by":[[reference]]},
        {"name":"approve","by":"office","activated_by":[[reference]]},
        {"name":"issue","by":"office","activated_by":[[reference]],"outcome":true}
    ]);
    source["conditions"] = json!([
        {"name":"registered","note":"as stated by the office", "holds":[{"fact":{"field":"copies","equals":1}}]}
    ]);
    let v1 = one(source.clone()).unwrap();
    source["version"] = json!(2);
    source["conditions"][0]["holds"][0]["fact"]["equals"] = json!(2);
    let v2 = one(source).unwrap();
    let stored = |compiled: &Compiled| -> Value {
        serde_json::from_slice(&compiled.operation_type.bytes).unwrap()
    };
    let a = stored(&v1);
    let b = stored(&v2);
    assert_eq!(a["conditions"][0]["note"], "as stated by the office");
    assert_ne!(a["conditions"], b["conditions"]);
    assert_ne!(v1.operation_type.digest, v2.operation_type.digest);
    assert_eq!(
        canonical_json(&a["rules"]).unwrap(),
        canonical_json(&b["rules"]).unwrap()
    );
    assert_eq!(a["rules"].as_array().unwrap().len(), 3);
    for rule in a["rules"].as_array().unwrap() {
        assert_eq!(rule["when"], json!([[reference]]));
    }
}

#[test]
fn named_condition_definitions_report_unknown_duplicate_cycle_empty_alternatives_and_names() {
    let read = |name: &str| json!({"condition":{"name":name}});
    let fulfilled = json!({"fact":{"field":"x","present":true}});
    let cases = [
        (
            json!([{"name":"root","holds":[read("absent")]}]),
            "unknown_condition",
            "absent",
        ),
        (
            json!([{"name":"ready","holds":[fulfilled]}, {"name":"ready","holds":[fulfilled]}]),
            "duplicate_condition",
            "ready",
        ),
        (
            json!([{"name":"outer","holds":[read("a")]},{"name":"a","holds":[read("b")]},{"name":"b","holds":[read("a")]}]),
            "condition_cycle",
            "a -> b -> a",
        ),
        (
            json!([{"name":"solo","holds":[read("solo")]}]),
            "condition_cycle",
            "solo -> solo",
        ),
        (
            json!([{"name":"empty","holds":[]}]),
            "invalid_term",
            "empty",
        ),
        (
            json!([{"name":"either","holds":[[fulfilled],[fulfilled]]}]),
            "invalid_term",
            "either",
        ),
        (
            json!([{"name":"two/parts","holds":[fulfilled]}]),
            "invalid_name",
            "two/parts",
        ),
    ];
    for (conditions, code, subject) in cases {
        let mut source = base();
        source["conditions"] = conditions;
        let refused = one(source).unwrap_err();
        assert_eq!(refused.code, code, "{refused}");
        assert!(refused.message.contains(subject), "{refused}");
    }
    let mut source = base();
    source["steps"][1]["unless"] = json!([[read("absent")]]);
    assert_eq!(one(source).unwrap_err().code, "unknown_condition");
}

#[test]
fn nested_conditions_validate_the_repeating_slot_at_each_use_and_support_max_age() {
    let reference = json!({"condition":{"name":"nested"}});
    let mut source = base();
    source["conditions"] = json!([
        {"name":"nested","holds":[{"condition":{"name":"filed"}}]},
        {"name":"filed","holds":[{"fact":{"slot":"applicant","field":"filing date","present":true}}]},
        {"name":"unused","holds":[{"fact":{"slot":"office","field":"office state","present":true}}]}
    ]);
    source["rules"] = json!([{"action":"activate","step":"sign","when":[[reference]]}]);
    source["requirements"] = json!([{"name":"current","level":"hard","per":"applicant",
        "resolved_by":"office","holds":[reference],"max_age":{"filing date":"P1D"}}]);
    let definition = one(source.clone()).unwrap().definition;
    assert_eq!(
        definition
            .conditions
            .iter()
            .map(|c| c.name.as_str())
            .collect::<Vec<_>>(),
        ["nested", "filed", "unused"]
    );
    assert_eq!(
        definition.condition_repeating_slot(&definition.conditions[0]),
        Some("applicant")
    );
    assert_eq!(
        definition.condition_repeating_slot(&definition.conditions[2]),
        None
    );
    assert_eq!(definition.requirements[0].max_age["filing date"], "P1D");

    let mut other_step = source.clone();
    other_step["rules"][0]["step"] = json!("issue");
    let refused = one(other_step).unwrap_err();
    assert_eq!(refused.code, "fact_term_outside_expansion");
    assert!(
        refused.message.contains("nested") && refused.message.contains("issue"),
        "{refused}"
    );
    let mut once = source.clone();
    once["requirements"][0]
        .as_object_mut()
        .unwrap()
        .remove("per");
    let refused = one(once).unwrap_err();
    assert_eq!(refused.code, "fact_term_outside_expansion");
    assert!(
        refused.message.contains("nested") && refused.message.contains("current"),
        "{refused}"
    );

    source["slots"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name":"witness","repeats":true}));
    source["conditions"][0]["holds"]
        .as_array_mut()
        .unwrap()
        .push(json!({"observation":{"word":"seen","slot":"witness"}}));
    source["status_words"] = json!(["seen"]);
    let refused = one(source).unwrap_err();
    assert_eq!(refused.code, "fact_term_outside_expansion");
    assert!(
        ["nested", "applicant", "witness"]
            .iter()
            .all(|word| refused.message.contains(*word)),
        "{refused}"
    );
}

#[test]
fn unused_condition_facts_must_be_declared_and_condition_steps_enter_rule_cycles() {
    let mut source = base();
    source["facts"] = json!([{"field":"dated","json_type":"boolean"}]);
    source["conditions"] = json!([{"name":"unused","holds":[{"fact":{"field":"dated","slot":"applicant","present":true}}]}]);
    let refused = one(source.clone()).unwrap_err();
    assert_eq!(refused.code, "unknown_fact_field");
    assert!(
        refused.message.contains("unused") && refused.message.contains("dated"),
        "{refused}"
    );
    source["facts"][0]["slot"] = json!("applicant");
    assert!(one(source).is_ok());
    let mut source = base();
    source["conditions"] = json!([
        {"name":"gate","holds":[{"condition":{"name":"issued"}}]},
        {"name":"issued","holds":[{"step":{"name":"issue","done":true}}]}]);
    source["steps"][0]["activated_by"] = json!([[{"condition":{"name":"gate"}}]]);
    assert_eq!(one(source).unwrap_err().code, "rule_cycle");
}

#[test]
fn requirements_resolve_only_the_fields_they_read_through_named_conditions() {
    let mut document = json!({"operation_types": [{
        "conditions": [
            {"name":"outer","holds":[{"condition":{"name":"inner"}}]},
            {"name":"inner","holds":[{"fact":{"field":"Filing DATE","present":true}}]},
            {"name":"rule only","holds":[{"fact":{"field":"untyped","present":true}}]}],
        "requirements":[{"holds":[{"condition":{"name":"outer"}}]}]
    }]});
    assert_eq!(
        named_fields(&document),
        BTreeSet::from(["Filing DATE".to_owned()])
    );
    write_canonical_field_names(
        &mut document,
        &BTreeMap::from([("filing date".to_owned(), "Filing date".to_owned())]),
    );
    assert_eq!(
        document["operation_types"][0]["conditions"][1]["holds"][0]["fact"]["field"],
        "Filing date"
    );
    assert_eq!(
        document["operation_types"][0]["conditions"][2]["holds"][0]["fact"]["field"],
        "untyped"
    );
}

fn type_with_rule(rule: Value) -> Value {
    let mut source = base();
    source["requirements"] = json!([{
        "name":"lien clear", "level":"hard","resolved_by":"office",
        "holds":[{"fact":{"field":"lien","equals":"clear"}}]
    }]);
    source["rules"] = json!([rule]);
    source
}

#[test]
fn hold_and_require_store_owner_requirement_and_explicit_alternatives() {
    let when = json!([[{"fact":{"field":"objection","present":true}}]]);
    let unless = json!([[{"fact":{"field":"released","present":true}}]]);
    let mut source = type_with_rule(json!({
        "step":"issue","action":"hold","when":when,"unless":unless,"owner":"office/team A",
        "citation":"manual/4","status":"proposed"
    }));
    source["rules"].as_array_mut().unwrap().push(json!({
        "step":"issue","action":"require","requirement":"lien clear","when":when,"owner":"desk","unless":unless
    }));
    let compiled = one(source).unwrap();
    let stored: Value = serde_json::from_slice(&compiled.operation_type.bytes).unwrap();
    assert_eq!(
        stored["rules"][0],
        json!({
            "step":"issue","action":"hold","when":when,"unless":unless,"owner":"office/team A",
            "citation":"manual/4","status":"proposed"
        })
    );
    assert_eq!(
        stored["rules"][1],
        json!({
            "step":"issue","action":"require","requirement":"lien clear","when":when,"unless":unless,
            "owner":"desk","status":"active"
        })
    );
}

#[test]
fn only_require_with_an_omitted_when_compiles_to_an_empty_conjunction() {
    let guard = json!([[{"fact":{"field":"exempt","present":true}}]]);
    let source = type_with_rule(json!({
        "step":"issue","action":"require","requirement":"lien clear","unless":guard
    }));
    let compiled = one(source.clone()).unwrap();
    let stored: Value = serde_json::from_slice(&compiled.operation_type.bytes).unwrap();
    assert_eq!(
        stored["rules"][0],
        json!({
            "step":"issue","action":"require","requirement":"lien clear","when":[[]],
            "unless":guard,"status":"active"
        })
    );
    for (when, expected) in [
        (json!([]), "empty_premise"),
        (json!([[]]), "empty_premise"),
        (Value::Null, "invalid_document"),
    ] {
        let mut malformed = source.clone();
        malformed["rules"][0]["when"] = when;
        assert_eq!(one(malformed).unwrap_err().code, expected);
    }
    let mut malformed = source;
    malformed["rules"][0]["unless"] = json!([[]]);
    assert_eq!(one(malformed).unwrap_err().code, "empty_premise");
    for action in ["activate", "skip", "hold"] {
        let without_when = type_with_rule(json!({"step":"issue","action":action,"owner":"office"}));
        assert_eq!(
            one(without_when).unwrap_err().code,
            "empty_premise",
            "{action}"
        );
    }
}

#[test]
fn rule_actions_refuse_missing_owner_misplaced_requirement_and_unknown_requirement() {
    let when = json!([[{"fact":{"field":"ready","present":true}}]]);
    let cases = [
        (
            json!({"step":"issue","action":"hold","when":when}),
            "missing_owner",
        ),
        (
            json!({"step":"issue","action":"hold","owner":"  ","when":when}),
            "missing_owner",
        ),
        (
            json!({"step":"issue","action":"require"}),
            "misplaced_requirement",
        ),
        (
            json!({"step":"issue","action":"require","requirement":"Lien Clear"}),
            "unknown_requirement",
        ),
        (
            json!({"step":"issue","action":"activate","requirement":"lien clear","when":when}),
            "misplaced_requirement",
        ),
        (
            json!({"step":"issue","action":"skip","requirement":"lien clear","when":when}),
            "misplaced_requirement",
        ),
        (
            json!({"step":"issue","action":"hold","owner":"office","requirement":"lien clear","when":when}),
            "misplaced_requirement",
        ),
    ];
    for (rule, code) in cases {
        let refused = one(type_with_rule(rule)).unwrap_err();
        assert_eq!(refused.code, code, "{refused}");
        assert!(refused.message.contains("issue"), "{refused}");
    }
}

#[test]
fn published_activate_and_skip_rules_keep_their_pre_amendment_6_digest() {
    let source = json!({
        "id":"filing","version":1,"slots":[{"name":"office"}],
        "steps":[{"name":"issue","by":"office","outcome":true,"activated_by":[[{"fact":{"field":"ready","present":true}}]]}],
        "rules":[{"step":"issue","action":"skip","when":[[{"fact":{"field":"paused","equals":true}}]],"owner":"intake","citation":"guide/7"}]
    });
    let compiled = one(source).unwrap();
    assert_eq!(
        compiled.operation_type.digest,
        "blake3:a9ddcc1aed789bbc94dc59d81df812fbf2a93486ee85229aa6199427a3e5a817"
    );
    assert_eq!(
        compiled.step_types[0].digest,
        "blake3:297d45cffcc534b6546bd6f6e6e4a1ddb95446bf3db839de3da0a467f10403c3"
    );
    let old: Value = serde_json::from_slice(&compiled.operation_type.bytes).unwrap();
    assert!(old["rules"]
        .as_array()
        .unwrap()
        .iter()
        .all(|rule| rule.get("requirement").is_none()));
    let loaded: OperationType = serde_json::from_value(old).unwrap();
    assert!(loaded.rules.iter().all(|rule| rule.requirement.is_none()));
}

#[test]
fn the_checks_refuse_by_code() {
    let cases: Vec<(&str, Value)> = vec![
        (
            "unknown_slot",
            json!({"id": "t", "version": 1, "steps": [{"name": "a", "by": "x", "outcome": true}]}),
        ),
        (
            "no_steps",
            json!({"id": "t", "version": 1, "slots": [{"name": "x"}]}),
        ),
        (
            "invalid_name",
            json!({"id": "t/u", "version": 1, "slots": [{"name": "x"}], "steps": [{"name": "a", "by": "x", "outcome": true}]}),
        ),
        (
            "after_cycle",
            json!({"id": "t", "version": 1, "slots": [{"name": "x"}], "steps": [
                {"name": "a", "by": "x", "after": ["b"]}, {"name": "b", "by": "x", "after": ["a"], "outcome": true}]}),
        ),
        (
            "rule_cycle",
            json!({"id": "t", "version": 1, "slots": [{"name": "x"}], "steps": [
                {"name": "a", "by": "x", "unless": [[{"step": {"name": "b", "done": true}}]]},
                {"name": "b", "by": "x", "after": ["a"], "outcome": true}]}),
        ),
        (
            "fact_term_outside_expansion",
            json!({"id": "t", "version": 1, "slots": [{"name": "x", "repeats": true}, {"name": "y"}], "steps": [
                {"name": "a", "by": "y", "unless": [[{"fact": {"field": "f", "slot": "x", "present": true}}]], "outcome": true}]}),
        ),
        (
            "quantifier_without_repeat",
            json!({"id": "t", "version": 1, "slots": [{"name": "x"}], "steps": [
                {"name": "a", "by": "x", "quantifier": "all_of", "outcome": true}]}),
        ),
        (
            "multiple_outcomes",
            json!({"id": "t", "version": 1, "slots": [{"name": "x"}], "steps": [
                {"name": "a", "by": "x", "outcome": true}, {"name": "b", "by": "x", "outcome": true}]}),
        ),
        (
            "no_outcome",
            json!({"id": "t", "version": 1, "slots": [{"name": "x"}], "steps": [{"name": "a", "by": "x"}]}),
        ),
        (
            "empty_premise",
            json!({"id": "t", "version": 1, "slots": [{"name": "x"}], "steps": [{"name": "a", "by": "x", "outcome": true}],
                "rules": [{"step": "a", "action": "skip", "when": []}]}),
        ),
        (
            "invalid_term",
            json!({"id": "t", "version": 1, "slots": [{"name": "x"}], "steps": [
                {"name": "a", "by": "x", "unless": [[{"fact": {"field": "f", "present": true, "equals": 1}}]], "outcome": true}]}),
        ),
        (
            "duplicate_step",
            json!({"id": "t", "version": 1, "slots": [{"name": "x"}], "steps": [
                {"name": "a", "by": "x"}, {"name": "a", "by": "x", "outcome": true}]}),
        ),
        (
            "invalid_document",
            json!({"id": "t", "version": 1, "colour": "red", "slots": [{"name": "x"}], "steps": [{"name": "a", "by": "x", "outcome": true}]}),
        ),
    ];
    for (code, document) in cases {
        let refusal = one(document).expect_err(code);
        assert_eq!(refusal.code, code, "{refusal}");
    }
}

#[test]
fn a_step_term_on_an_earlier_step_is_not_a_cycle() {
    let mut document = base();
    document["steps"][1]["unless"] = json!([[{"step": {"name": "sign", "done": false}}]]);
    one(document).expect("a later step may test an earlier one");
}

fn sign_v1() -> Value {
    json!({"id": "sign", "version": 1, "by": "applicant", "quantifier": "all_of"})
}

/// A type over the base slots whose first step pins `pin` and whose second is the outcome.
fn pinning(id: &str, pin: Value) -> Value {
    json!({
        "id": id,
        "version": 1,
        "slots": [{"name": "applicant", "repeats": true}, {"name": "office"}],
        "steps": [
            {"name": "sign", "step_type": pin},
            {"name": "issue", "by": "office", "after": ["sign"], "outcome": true}
        ]
    })
}

fn document(step_types: Value, operation_types: Value) -> Result<Document, Refusal> {
    compile_document(
        &json!({"step_types": step_types, "operation_types": operation_types}),
        &Available::new(),
    )
}

#[test]
fn definition_versions_require_integer_number_forms() {
    let mut operation = base();
    operation["version"] = json!(1.0);
    let mut step = sign_v1();
    step["version"] = json!(1.0);
    let pinned = pinning("filing", json!({"id": "sign", "version": 1.0}));
    for (field, document) in [
        (
            "operation_types[].version",
            json!({"operation_types": [operation]}),
        ),
        ("step_types[].version", json!({"step_types": [step]})),
        (
            "operation_types[].steps[].step_type.version",
            json!({"operation_types": [pinned]}),
        ),
        (
            "source_order.version",
            json!({"source_order": {"version": 1.0, "places": ["office"]}}),
        ),
    ] {
        let refusal = compile_document(&document, &Available::new()).expect_err(field);
        assert_eq!(refusal.code, "invalid_document");
        assert_eq!(
            refusal.message,
            format!("{field} must be written as a JSON integer")
        );
    }

    let document = json!({
        "step_types": [sign_v1()],
        "operation_types": [pinning("filing", json!({"id": "sign", "version": 1}))],
        "source_order": {"version": 1, "places": ["office"]},
    });
    compile_document(&document, &Available::new()).expect("integer versions compile");
}

#[test]
fn rule_condition_numbers_keep_their_form_in_the_definition_digest() {
    let build = |value| {
        let mut operation = base();
        operation["steps"][1]["unless"] = json!([[{"fact": {"field": "copies", "equals": value}}]]);
        one(operation).expect("condition compiles").operation_type
    };
    let integer = build(json!(1));
    let decimal = build(json!(1.0));
    let bytes: Value = serde_json::from_slice(&decimal.bytes).expect("published definition");
    let value = &bytes["rules"][0]["when"][0][0]["fact"]["equals"];
    assert_eq!(value.to_string(), "1.0");
    assert_eq!(decimal.digest, digest(&decimal.bytes));
    assert_ne!(decimal.digest, integer.digest);
}

#[test]
fn a_step_type_given_alone_is_pinned_by_two_types_and_stored_once() {
    let pin = json!({"id": "sign", "version": 1});
    let compiled = document(
        json!([sign_v1()]),
        json!([pinning("filing", pin.clone()), pinning("renewal", pin)]),
    )
    .expect("compiles");
    assert_eq!(compiled.step_types.len(), 1);
    let shared = &compiled.step_types[0];
    assert_eq!((shared.id.as_str(), shared.version), ("sign", 1));
    for type_ in &compiled.operation_types {
        let sign = &type_.definition.steps[0];
        assert_eq!(sign.step_type.id, "sign");
        assert_eq!(sign.step_type.digest, shared.digest);
        // Only the inline outcome step is compiled into the type's own step types.
        let own: Vec<&str> = type_.step_types.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(own, vec![format!("{}/issue", type_.definition.id)]);
    }
    let alone = document(json!([sign_v1()]), json!([])).expect("a step type alone");
    assert_eq!(alone.step_types[0].digest, shared.digest);
    assert!(alone.operation_types.is_empty());
}

#[test]
fn a_published_step_type_is_pinned_without_being_given_again() {
    let (stored, step_type) = compile_step_type(&sign_v1(), "step_types[0]").expect("step type");
    let mut published = Available::new();
    published.insert(("sign".to_owned(), 1), (step_type, stored.digest.clone()));
    let pin = json!({"id": "sign", "version": 1});
    let compiled = compile_document(
        &json!({"operation_types": [pinning("filing", pin)]}),
        &published,
    )
    .expect("compiles against the published step type");
    assert!(compiled.step_types.is_empty());
    assert_eq!(
        compiled.operation_types[0].definition.steps[0]
            .step_type
            .digest,
        stored.digest
    );
    // The same definition given again is accepted; it is the store that writes nothing.
    compile_document(&json!({"step_types": [sign_v1()]}), &published)
        .expect("the same definition under the same version");
    let mut other = sign_v1();
    other["quantifier"] = json!("at_least_one");
    let refusal = compile_document(&json!({"step_types": [other]}), &published)
        .expect_err("a different definition under a held version");
    assert_eq!(refusal.code, "version_conflict", "{refusal}");
}

#[test]
fn the_step_type_checks_refuse_by_code() {
    let pin = json!({"id": "sign", "version": 1});
    let mut with_by = pinning("t", pin.clone());
    with_by["steps"][0]["by"] = json!("applicant");
    let mut with_requires = pinning("t", pin.clone());
    with_requires["steps"][0]["requires"] = json!([{"field": "f", "value_type": "text"}]);
    let witness = json!({"id": "witness", "version": 1, "by": "witness"});
    let about_nobody = json!({"id": "sign", "version": 1, "by": "applicant", "quantifier": "all_of",
            "requires": [{"field": "f", "slot": "nobody", "value_type": "text"}]});
    let cases: Vec<(&str, Value, Value)> = vec![
        (
            "unknown_step_type",
            json!([]),
            json!([pinning("t", json!({"id": "sign", "version": 2}))]),
        ),
        ("pinned_step_shape", json!([sign_v1()]), json!([with_by])),
        (
            "pinned_step_shape",
            json!([sign_v1()]),
            json!([with_requires]),
        ),
        (
            "quantifier_missing",
            json!([{"id": "sign", "version": 1, "by": "applicant"}]),
            json!([pinning("t", pin.clone())]),
        ),
        ("duplicate_type", json!([sign_v1(), sign_v1()]), json!([])),
        (
            "unknown_slot",
            json!([witness]),
            json!([pinning("t", json!({"id": "witness", "version": 1}))]),
        ),
        (
            "unknown_slot",
            json!([about_nobody]),
            json!([pinning("t", pin)]),
        ),
        (
            "invalid_version",
            json!([{"id": "sign", "version": 0, "by": "applicant"}]),
            json!([]),
        ),
        (
            "invalid_document",
            json!([{"id": "sign", "version": 1, "by": "applicant", "after": []}]),
            json!([]),
        ),
    ];
    for (code, step_types, operation_types) in cases {
        let refusal = document(step_types, operation_types).expect_err(code);
        assert_eq!(refusal.code, code, "{refusal}");
    }
    let refusal = compile_document(&json!({}), &Available::new()).expect_err("empty");
    assert_eq!(refusal.code, "invalid_document", "{refusal}");
}

/// Steps a and b over one slot, b the outcome, with the given fields merged into each.
fn flowing(a: Value, b: Value) -> Value {
    let mut steps = json!([{"name": "a", "by": "x"}, {"name": "b", "by": "x", "outcome": true}]);
    for (step, extra) in [(0, a), (1, b)] {
        if let Value::Object(extra) = extra {
            steps[step].as_object_mut().expect("step").extend(extra);
        }
    }
    json!({"id": "t", "version": 1, "slots": [{"name": "x", "repeats": true}, {"name": "y"}], "steps": steps})
}

#[test]
fn the_derived_order_checks_refuse_by_code() {
    let needs = |field: &str| json!([{"field": field, "value_type": "text"}]);
    let makes = |field: &str| json!([{"field": field, "class": "stated"}]);
    let cases: Vec<(&str, Value, &[&str])> = vec![
        (
            "derived_cycle",
            flowing(
                json!({"requires": needs("p"), "produces": makes("q")}),
                json!({"requires": needs("q"), "produces": makes("p")}),
            ),
            &["a -> b", "b -> a"],
        ),
        (
            "derived_cycle",
            flowing(
                json!({"requires": needs("p"), "supplies": [{"from": "a", "field": "p", "as": "p"}], "produces": makes("p")}),
                json!({}),
            ),
            &["a -> a"],
        ),
        (
            "unknown_step",
            flowing(
                json!({}),
                json!({"requires": needs("p"), "supplies": [{"from": "ghost", "field": "p", "as": "p"}]}),
            ),
            &["ghost"],
        ),
        (
            "unknown_supply",
            flowing(
                json!({"produces": makes("p")}),
                json!({"requires": needs("p"), "supplies": [{"from": "a", "field": "p", "as": "other"}]}),
            ),
            &["does not require"],
        ),
        (
            "unknown_supply",
            flowing(
                json!({"produces": makes("p")}),
                json!({"requires": needs("r"), "supplies": [{"from": "a", "field": "q", "as": "r"}]}),
            ),
            &["does not produce"],
        ),
        (
            "supply_slot_mismatch",
            flowing(
                json!({"produces": [{"field": "p", "slot": "y", "class": "read"}]}),
                json!({"requires": [{"field": "r", "slot": "x", "value_type": "text"}],
                        "supplies": [{"from": "a", "field": "p", "as": "r"}]}),
            ),
            &["about x"],
        ),
        (
            "after_cycle",
            flowing(
                json!({"after": ["b"], "requires": needs("p"), "produces": makes("q")}),
                json!({"after": ["a"], "requires": needs("q"), "produces": makes("p")}),
            ),
            &[],
        ),
        (
            "rule_cycle",
            flowing(
                json!({"unless": [[{"step": {"name": "b", "done": true}}]], "requires": needs("p")}),
                json!({"after": ["a"], "produces": makes("p")}),
            ),
            &[],
        ),
    ];
    for (code, document, named) in cases {
        let refusal = one(document).expect_err(code);
        assert_eq!(refusal.code, code, "{refusal}");
        for part in named {
            assert!(refusal.message.contains(part), "{part} in {refusal}");
        }
    }
}

#[test]
fn a_step_comes_after_what_it_needs_and_the_order_is_in_the_bytes() {
    let produces = json!([{"field": "p", "class": "computed"}]);
    let requires = json!([{"field": "p", "value_type": "text"}]);
    let derived = one(flowing(
        json!({"produces": produces.clone()}),
        json!({"requires": requires.clone()}),
    ))
    .expect("compiles");
    assert_eq!(derived.definition.steps[1].derived_after, vec!["a"]);
    assert!(derived.definition.steps[0].derived_after.is_empty());
    let stored: Value =
        serde_json::from_slice(&derived.operation_type.bytes).expect("stored bytes");
    assert_eq!(stored["steps"][1]["derived_after"], json!(["a"]));

    let supplied = one(flowing(
        json!({"produces": produces.clone()}),
        json!({"requires": json!([{"field": "r", "value_type": "text"}]),
                "supplies": [{"from": "a", "field": "p", "as": "r"}]}),
    ))
    .expect("compiles");
    assert_eq!(supplied.definition.steps[1].derived_after, vec!["a"]);

    // An `after` already naming the producer leaves nothing to derive.
    let ordered = one(flowing(
        json!({"produces": produces}),
        json!({"after": ["a"], "requires": requires}),
    ))
    .expect("compiles");
    assert!(ordered.definition.steps[1].derived_after.is_empty());
    let stored: Value =
        serde_json::from_slice(&ordered.operation_type.bytes).expect("stored bytes");
    assert!(stored["steps"][1].get("derived_after").is_none());

    // A step that requires one field about two slots is supplied the requirement whose
    // slot the producer makes the field about.
    let two_slots = json!([{"field": "r", "slot": "x", "value_type": "text"},
            {"field": "r", "slot": "y", "value_type": "text"}]);
    let supplied = one(flowing(
            json!({"produces": [{"field": "p", "slot": "y", "class": "read"}]}),
            json!({"requires": two_slots.clone(), "supplies": [{"from": "a", "field": "p", "as": "r"}]}),
        ))
        .expect("compiles");
    assert_eq!(supplied.definition.steps[1].derived_after, vec!["a"]);
    let refusal = one(flowing(
        json!({"produces": [{"field": "p", "class": "read"}]}),
        json!({"requires": two_slots, "supplies": [{"from": "a", "field": "p", "as": "r"}]}),
    ))
    .expect_err("no requirement about the operation");
    assert_eq!(refusal.code, "supply_slot_mismatch", "{refusal}");
    assert!(refusal.message.contains("about x or y"), "{refusal}");
}

#[test]
fn field_names_are_written_canonically_before_the_type_is_stored() {
    let mut document = json!({"operation_types": [flowing(
        json!({"produces": [{"field": "Case  Number", "class": "stated"}]}),
        json!({"requires": [{"field": "CASE number", "value_type": "text"}]}),
    )]});
    assert_eq!(
        named_fields(&document),
        BTreeSet::from(["CASE number".to_owned(), "Case  Number".to_owned()])
    );
    let compiled = |document: &Value| {
        compile_document(document, &Available::new())
            .expect("compiles")
            .operation_types
            .into_iter()
            .next()
            .expect("one type")
    };
    // As written, the two names compare unequal and nothing is derived.
    assert!(compiled(&document).definition.steps[1]
        .derived_after
        .is_empty());

    let canonical = BTreeMap::from([("case number".to_owned(), "case number".to_owned())]);
    write_canonical_field_names(&mut document, &canonical);
    let type_ = compiled(&document);
    assert_eq!(type_.definition.steps[1].derived_after, vec!["a"]);
    let stored: Value = serde_json::from_slice(&type_.operation_type.bytes).expect("bytes");
    assert_eq!(stored["steps"][1]["derived_after"], json!(["a"]));
    let steps: Vec<Value> = type_
        .step_types
        .iter()
        .map(|step| serde_json::from_slice(&step.bytes).expect("step bytes"))
        .collect();
    assert_eq!(steps[0]["produces"][0]["field"], "case number");
    assert_eq!(steps[1]["requires"][0]["field"], "case number");
    assert!(
        !type_.operation_type.source.contains("CASE"),
        "{}",
        type_.operation_type.source
    );
}

fn ordering(order: Value) -> Result<Document, Refusal> {
    compile_document(&json!({"source_order": order}), &Available::new())
}

#[test]
fn a_source_order_given_alone_is_stored_in_its_order() {
    let compiled =
        ordering(json!({"version": 2, "places": ["W-2", "1099-INT"]})).expect("compiles");
    assert!(compiled.step_types.is_empty() && compiled.operation_types.is_empty());
    let (stored, order) = compiled.source_order.expect("a source order");
    assert_eq!((stored.kind, stored.version), ("source_order", 2));
    assert_eq!(order.places, vec!["W-2", "1099-INT"]);
    let bytes: Value = serde_json::from_slice(&stored.bytes).expect("stored bytes");
    assert_eq!(bytes, json!({"version": 2, "places": ["W-2", "1099-INT"]}));
    // The order is the deployment's: the same places in another order are another digest.
    let (swapped, _) = ordering(json!({"version": 2, "places": ["1099-INT", "W-2"]}))
        .expect("compiles")
        .source_order
        .expect("a source order");
    assert_ne!(swapped.digest, stored.digest);
}

#[test]
fn the_source_order_checks_refuse_by_code() {
    let cases = [
        ("invalid_version", json!({"version": 0, "places": ["W-2"]})),
        ("invalid_document", json!({"version": 1, "places": []})),
        ("invalid_document", json!({"version": 1})),
        (
            "invalid_document",
            json!({"version": 1, "places": ["W-2"], "id": "x"}),
        ),
        ("invalid_name", json!({"version": 1, "places": [" W-2"]})),
        (
            "duplicate_place",
            json!({"version": 1, "places": ["W-2", "1099", "W-2"]}),
        ),
        (
            "duplicate_place",
            json!({"version": 1, "places": ["W-2", "w-2"]}),
        ),
    ];
    for (code, order) in cases {
        let refusal = ordering(order.clone()).expect_err(code);
        assert_eq!(refusal.code, code, "{order}: {refusal}");
    }
    let refusal = compile_document(&json!({}), &Available::new()).expect_err("empty");
    assert_eq!(refusal.code, "invalid_document");
}
