use super::*;
use crate::definition::{compile_document, Available};
use crate::frontier::{
    check_operation, evaluate, evaluate_steps, Asked, GroupBy, Places, Requiring, Status,
};
use serde_json::{json, Value};

fn compile(source: Value) -> (OperationType, HashMap<String, StepType>) {
    let mut document =
        compile_document(&json!({"operation_types": [source]}), &Available::new()).unwrap();
    let compiled = document.operation_types.remove(0);
    let steps = compiled
        .step_types
        .iter()
        .map(|stored| {
            let step: StepType = serde_json::from_slice(&stored.bytes).unwrap();
            (step.name.clone(), step)
        })
        .collect();
    (compiled.definition, steps)
}

fn source() -> Value {
    json!({"id": "filing", "version": 1,
    "slots": [{"name": "applicant", "repeats": true}, {"name": "office"}],
    "steps": [
        {"name": "request", "by": "office"},
        {"name": "sign", "by": "applicant", "after": ["request"]},
        {"name": "submit", "by": "office", "after": ["sign"]},
        {"name": "issue", "by": "office", "after": ["submit"], "outcome": true}
    ]})
}

fn record(sequence: i64, payload: Value) -> Applied {
    Applied {
        sequence,
        observed_us: sequence * 1_000_000,
        key: sequence.to_string(),
        recorded_by: Some("clerk".to_owned()),
        payload: serde_json::from_value(payload).unwrap(),
    }
}

fn bound() -> Vec<Applied> {
    vec![
        record(
            1,
            json!({"kind": "binding", "slot": "office", "identity": {"kind": "person", "key": "clerk"}}),
        ),
        record(
            2,
            json!({"kind": "binding", "slot": "applicant", "identity": {"kind": "person", "key": "a"}}),
        ),
        record(
            3,
            json!({"kind": "binding", "slot": "applicant", "identity": {"kind": "person", "key": "b"}}),
        ),
    ]
}

fn act(sequence: i64, step: &str, who: Option<&str>) -> Applied {
    let mut payload = json!({"kind": "act", "step": step});
    if let Some(key) = who {
        payload["identity"] = json!({"kind": "person", "key": key});
    }
    record(sequence, payload)
}

fn frontier(
    definition: &OperationType,
    steps: &HashMap<String, StepType>,
    records: &[Applied],
) -> Value {
    evaluate(
        definition,
        steps,
        &Places::new(),
        &Requiring::default(),
        records,
        "clerk",
        GroupBy::Supplier,
        100_000_000,
    )
    .unwrap()
}

#[test]
fn a_singleton_later_act_infers_all_earlier_units_but_own_acts_win() {
    let (definition, steps) = compile(source());
    let mut records = bound();
    records.extend([act(4, "sign", Some("a")), act(5, "issue", None)]);
    let evaluated = evaluate_steps(&definition, &steps, &records).unwrap();
    assert_eq!(evaluated.evals["request"].units[0].act, Some(4));
    assert_eq!(
        evaluated.evals["sign"]
            .units
            .iter()
            .map(|unit| unit.act)
            .collect::<Vec<_>>(),
        [Some(4), Some(5)]
    );
    assert_eq!(evaluated.evals["submit"].units[0].act, Some(5));
    assert_eq!(evaluated.evals["sign"].status, Status::Done);
    let index = Index::new(
        &definition,
        &steps,
        &evaluated.state,
        &records,
        &evaluated.selection,
    )
    .unwrap();
    let identity = IdentityKey("person".into(), "b".into());
    let evidence = index
        .for_unit("sign", "applicant", Some(&identity), true)
        .unwrap();
    assert_eq!(
        evidence,
        Evidence {
            step: "issue".to_owned(),
            identity: None,
            sequence: 5
        }
    );
    let view = frontier(&definition, &steps, &records);
    assert_eq!(view["complete"], true);
    assert_eq!(view["items"], json!([]));
}

#[test]
fn an_own_live_act_wins_even_when_inference_has_earlier_evidence() {
    let (definition, steps) = compile(source());
    let mut records = bound();
    records.extend([act(4, "issue", None), act(5, "sign", Some("a"))]);
    let evaluated = evaluate_steps(&definition, &steps, &records).unwrap();
    assert_eq!(
        evaluated.evals["sign"]
            .units
            .iter()
            .map(|unit| unit.act)
            .collect::<Vec<_>>(),
        [Some(5), Some(4)]
    );
    assert_eq!(evaluated.evals["request"].units[0].act, Some(4));
}

#[test]
fn a_repeating_root_reaches_its_identity_and_singletons_but_not_another_repeating_slot() {
    let mut source = source();
    source["slots"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name": "witness", "repeats": true}));
    source["steps"] = json!([
        {"name": "request", "by": "office"},
        {"name": "sign", "by": "applicant", "after": ["request"]},
        {"name": "witness", "by": "witness"},
        {"name": "confirm", "by": "applicant", "after": ["sign", "witness"], "outcome": true}
    ]);
    let (definition, steps) = compile(source);
    let mut records = bound();
    records.push(record(
        4,
        json!({"kind": "binding", "slot": "witness", "identity": {"kind": "person", "key": "a"}}),
    ));
    records.push(act(5, "confirm", Some("a")));
    let evaluated = evaluate_steps(&definition, &steps, &records).unwrap();
    assert_eq!(evaluated.evals["request"].units[0].act, Some(5));
    assert_eq!(
        evaluated.evals["sign"]
            .units
            .iter()
            .map(|unit| unit.act)
            .collect::<Vec<_>>(),
        [Some(5), None]
    );
    assert_eq!(
        evaluated.evals["witness"].units[0].act, None,
        "same identity in a different repeating slot is not a correspondence"
    );
    assert_ne!(evaluated.evals["confirm"].status, Status::Done);
}

#[test]
fn skipped_and_nonactivated_intermediates_are_traversed_but_never_inferred() {
    for (property, supplied) in [("unless", true), ("activated_by", false)] {
        let mut source = source();
        source["steps"] = json!([
            {"name": "a", "by": "office"},
            {"name": "b", "by": "office", "after": ["a"]},
            {"name": "c", "by": "office", "after": ["b"], "outcome": true}
        ]);
        source["steps"][1][property] = json!([[{"fact": {"field": "flag", "equals": true}}]]);
        let (definition, steps) = compile(source);
        let mut records = bound();
        if supplied {
            records.push(record(
                4,
                json!({"kind": "fact", "field": "flag", "value": true}),
            ));
        }
        records.push(act(5, "c", None));
        let evaluated = evaluate_steps(&definition, &steps, &records).unwrap();
        assert_eq!(evaluated.evals["a"].units[0].act, Some(5), "{property}");
        assert_eq!(evaluated.evals["b"].status, Status::Bypassed, "{property}");
        assert!(evaluated.evals["b"]
            .units
            .iter()
            .all(|unit| unit.asked != Asked::Yes && unit.act.is_none()));
    }
}

#[test]
fn derived_after_is_an_inference_edge() {
    let mut source = source();
    source["steps"] = json!([
        {"name": "prepare", "by": "office", "produces": [{"field": "ticket", "class": "stated"}]},
        {"name": "issue", "by": "office", "requires": [{"field": "ticket", "value_type": "text"}],
            "supplies": [{"from": "prepare", "field": "ticket", "as": "ticket"}], "outcome": true}
    ]);
    let (definition, steps) = compile(source);
    assert!(definition.steps[1].after.is_empty());
    assert_eq!(definition.steps[1].derived_after, ["prepare"]);
    let mut records = bound();
    records.push(act(4, "issue", None));
    assert_eq!(
        evaluate_steps(&definition, &steps, &records).unwrap().evals["prepare"].units[0].act,
        Some(4)
    );
}

#[test]
fn earliest_evidence_uses_the_read_basis_order_and_skips_void_roots() {
    let mut source = source();
    source["steps"] = json!([
        {"name": "a", "by": "office"},
        {"name": "b", "by": "office", "after": ["a"]},
        {"name": "c", "by": "office", "after": ["a"], "outcome": true}
    ]);
    source["status_words"] = json!(["rejected"]);
    source["reopens"] = json!({"rejected": ["b"]});
    let (definition, steps) = compile(source);
    let mut records = bound();
    let mut first = act(60, "b", None);
    first.observed_us = 4_000_000;
    let mut second = act(20, "c", None);
    second.observed_us = 5_000_000;
    records.extend([first, second]);
    assert_eq!(
        evaluate_steps(&definition, &steps, &records).unwrap().evals["a"].units[0].act,
        Some(60)
    );
    records.push(record(
        70,
        json!({"kind": "observation", "word": "rejected", "producer": "clerk"}),
    ));
    assert_eq!(
        evaluate_steps(&definition, &steps, &records).unwrap().evals["a"].units[0].act,
        Some(20)
    );
}

#[test]
fn a_reopened_predecessor_needs_evidence_after_that_observation() {
    let mut source = source();
    source["status_words"] = json!(["rejected"]);
    source["reopens"] = json!({"rejected": ["submit"]});
    let (definition, steps) = compile(source);
    let mut records = bound();
    records.push(act(4, "issue", None));
    assert_eq!(
        evaluate_steps(&definition, &steps, &records).unwrap().evals["submit"].units[0].act,
        Some(4)
    );
    records.push(record(
        5,
        json!({"kind": "observation", "word": "rejected", "producer": "clerk"}),
    ));
    assert_eq!(
        evaluate_steps(&definition, &steps, &records).unwrap().evals["submit"].units[0].act,
        None
    );
    records.push(act(6, "issue", None));
    assert_eq!(
        evaluate_steps(&definition, &steps, &records).unwrap().evals["submit"].units[0].act,
        Some(6)
    );
}

#[test]
fn a_void_source_stops_inferring_and_a_later_live_source_restores_completion() {
    let mut source = source();
    source["status_words"] = json!(["rejected"]);
    source["reopens"] = json!({"rejected": ["issue"]});
    let (definition, steps) = compile(source);
    let mut records = bound();
    records.push(act(4, "issue", None));
    records.push(record(
        5,
        json!({"kind": "observation", "word": "rejected", "producer": "clerk"}),
    ));
    let evaluated = evaluate_steps(&definition, &steps, &records).unwrap();
    for name in ["request", "sign", "submit", "issue"] {
        assert!(
            evaluated.evals[name]
                .units
                .iter()
                .all(|unit| unit.act.is_none()),
            "{name}"
        );
    }
    records.push(act(6, "issue", None));
    assert_eq!(frontier(&definition, &steps, &records)["complete"], true);
}

#[test]
fn an_identity_reopen_does_not_reopen_the_other_applicant() {
    let mut source = source();
    source["status_words"] = json!(["rejected"]);
    source["reopens"] = json!({"rejected": ["sign"]});
    let (definition, steps) = compile(source);
    let mut records = bound();
    records.push(act(4, "issue", None));
    records.push(record(
        5,
        json!({"kind": "observation", "word": "rejected", "producer": "clerk",
        "identity": {"kind": "person", "key": "a"}}),
    ));
    let evaluated = evaluate_steps(&definition, &steps, &records).unwrap();
    assert_eq!(
        evaluated.evals["sign"]
            .units
            .iter()
            .map(|unit| unit.act)
            .collect::<Vec<_>>(),
        [None, Some(4)]
    );
    records.push(act(6, "issue", None));
    assert_eq!(
        evaluate_steps(&definition, &steps, &records).unwrap().evals["sign"]
            .units
            .iter()
            .map(|unit| unit.act)
            .collect::<Vec<_>>(),
        [Some(6), Some(4)]
    );
}

#[test]
fn an_excluded_variant_act_cannot_infer_common_predecessors() {
    let mut source = source();
    source["steps"] = json!([
        {"name": "common", "by": "office"},
        {"name": "town", "by": "office", "after": ["common"]},
        {"name": "county", "by": "office", "after": ["common"]},
        {"name": "issue", "by": "office", "after": ["town", "county"], "outcome": true}
    ]);
    source["variants"] = json!([
        {"name": "town", "when": [], "steps": ["town"]},
        {"name": "county", "when": [], "steps": ["county"]}
    ]);
    let (definition, steps) = compile(source);
    let mut records = bound();
    records.push(record(4, json!({"kind": "variant", "variant": "town"})));
    records.push(act(5, "county", None));
    assert_eq!(
        evaluate_steps(&definition, &steps, &records).unwrap().evals["common"].units[0].act,
        None
    );
    records.push(act(6, "town", None));
    assert_eq!(
        evaluate_steps(&definition, &steps, &records).unwrap().evals["common"].units[0].act,
        Some(6)
    );
}

#[test]
fn operation_check_compares_a_fact_through_the_inferred_source_record() {
    let mut source = source();
    source["facts"] = json!([{"field": "receipt", "json_type": "string", "after": ["submit"]}]);
    let (definition, steps) = compile(source);
    let mut records = bound();
    records.push(act(4, "issue", None));
    records.push(record(
        5,
        json!({"kind": "fact", "field": "receipt", "value": "R1"}),
    ));
    assert_eq!(
        check_operation(&definition, &steps, &records, "observed").unwrap(),
        Vec::<Value>::new()
    );
    records.swap(3, 4);
    let findings = check_operation(&definition, &steps, &records, "observed").unwrap();
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0]["step"], "submit");
    assert_eq!(findings[0]["act"]["sequence"], 4);
}

#[test]
fn inferred_completion_does_not_clear_an_unknown_requirement() {
    let mut source = source();
    source["status_words"] = json!(["valid", "invalid"]);
    source["checks"] = json!([{"name": "identity", "results": ["valid", "invalid"]}]);
    source["requirements"] = json!([{
        "name": "R1", "level": "hard", "resolved_by": "applicant", "per": "applicant",
        "holds": [{"check": {"name": "identity", "slot": "applicant", "result": "valid"}}]
    }]);
    let (definition, steps) = compile(source);
    let mut records = bound();
    records.extend([
        act(4, "sign", Some("a")),
        act(5, "issue", None),
        record(
            6,
            json!({"kind": "observation", "word": "valid", "check": "identity",
            "producer": "clerk", "identity": {"kind": "person", "key": "a"}}),
        ),
    ]);
    let view = frontier(&definition, &steps, &records);
    let items = view["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{view}");
    assert_eq!(items[0]["kind"], "requirement_unknown");
    assert_eq!(items[0]["requirement"], "R1");
    assert_eq!(items[0]["identity"], json!({"kind": "person", "key": "b"}));
    records.push(record(
        7,
        json!({"kind": "observation", "word": "valid", "check": "identity",
        "producer": "clerk", "identity": {"kind": "person", "key": "b"}}),
    ));
    let complete = frontier(&definition, &steps, &records);
    assert_eq!(complete["complete"], true);
    assert_eq!(complete["items"], json!([]));
}

#[test]
fn a_common_later_act_can_infer_the_common_step_a_selector_reads() {
    let mut source = source();
    source["steps"] = json!([
        {"name": "common", "by": "office"},
        {"name": "receipt", "by": "office", "after": ["common"]},
        {"name": "town", "by": "office", "after": ["receipt"], "outcome": true}
    ]);
    source["variants"] = json!([
        {"name": "town", "when": [{"step": {"name": "common", "done": true}}], "steps": ["town"]}
    ]);
    let (definition, steps) = compile(source);
    let mut records = bound();
    assert_eq!(
        evaluate_steps(&definition, &steps, &records)
            .unwrap()
            .selection
            .name,
        None
    );
    records.push(act(4, "receipt", None));
    let evaluated = evaluate_steps(&definition, &steps, &records).unwrap();
    assert_eq!(evaluated.selection.name.as_deref(), Some("town"));
    assert_eq!(evaluated.evals["common"].units[0].act, Some(4));
    assert_eq!(evaluated.selection.view()["records"], json!([4]));
}

#[test]
fn an_observation_needs_its_producer_identity_bound_to_by() {
    let source = json!({"id": "review", "version": 1,
        "slots": [{"name": "office"}, {"name": "owner", "required": false}],
        "steps": [{"name": "issue", "by": "office", "outcome": true}],
        "status_words": ["released"],
        "rules": [{"step": "issue", "action": "hold", "owner": "owner",
            "when": [[{"fact": {"field": "paused", "present": true}}]],
            "unless": [[{"observation": {"word": "released", "by": "owner"}}]]}]
    });
    let (definition, steps) = compile(source);
    let mut records = vec![
        record(
            1,
            json!({"kind": "binding", "slot": "office", "identity": {"kind": "person", "key": "clerk"}}),
        ),
        record(2, json!({"kind": "fact", "field": "paused", "value": true})),
    ];
    records.push(record(
        3,
        json!({"kind": "observation", "word": "released", "producer": "person:b",
            "by": {"kind": "person", "key": "b"}}),
    ));
    let view = frontier(&definition, &steps, &records);
    assert_eq!(view["steps"][0]["status"], "blocked", "{view}");
    assert_eq!(view["items"][0]["kind"], "act_blocked", "{view}");
    assert_eq!(view["items"][0]["held_by"]["owner"], "owner", "{view}");

    // A later binding is considered when the frontier is read.
    records.push(record(
        4,
        json!({"kind": "binding", "slot": "owner", "identity": {"kind": "person", "key": "b"}}),
    ));
    let view = frontier(&definition, &steps, &records);
    assert_eq!(view["steps"][0]["status"], "owed", "{view}");
    assert_eq!(view["items"][0]["kind"], "act_owed", "{view}");

    // Neither the audit actor nor free-text producer substitutes for the identity.
    records[2] = record(
        3,
        json!({"kind": "observation", "word": "released", "producer": "person:b"}),
    );
    records[2].recorded_by = Some("person:b".to_owned());
    let view = frontier(&definition, &steps, &records);
    assert_eq!(view["steps"][0]["status"], "blocked", "{view}");
    assert_eq!(view["items"][0]["kind"], "act_blocked", "{view}");
    assert_eq!(view["items"][0]["held_by"]["owner"], "owner", "{view}");
}

#[test]
fn a_condition_uses_the_asked_identity_for_a_repeating_by_slot() {
    let source = json!({"id": "review", "version": 1,
        "slots": [{"name": "owner", "repeats": true}],
        "steps": [{"name": "issue", "by": "owner", "outcome": true}],
        "status_words": ["released"],
        "conditions": [{"name": "released-by-owner", "holds": [
            {"observation": {"word": "released", "by": "owner"}}
        ]}],
        "rules": [{"step": "issue", "action": "hold", "owner": "owner",
            "when": [[{"fact": {"field": "paused", "present": true}}]],
            "unless": [[{"condition": {"name": "released-by-owner"}}]]}]
    });
    let (definition, steps) = compile(source);
    let observation = record(
        4,
        json!({"kind": "observation", "word": "released", "producer": "owner",
            "by": {"kind": "person", "key": "b"}}),
    );
    let records = vec![
        record(
            1,
            json!({"kind": "binding", "slot": "owner", "identity": {"kind": "person", "key": "a"}}),
        ),
        record(
            2,
            json!({"kind": "binding", "slot": "owner", "identity": {"kind": "person", "key": "b"}}),
        ),
        record(3, json!({"kind": "fact", "field": "paused", "value": true})),
        observation,
    ];
    let view = frontier(&definition, &steps, &records);
    let items = view["items"].as_array().unwrap();
    assert!(
        items
            .iter()
            .any(|item| item["kind"] == "act_blocked" && item["identity"]["key"] == "a"),
        "{view}"
    );
    assert!(
        items
            .iter()
            .any(|item| item["kind"] == "act_owed" && item["identity"]["key"] == "b"),
        "{view}"
    );
}
