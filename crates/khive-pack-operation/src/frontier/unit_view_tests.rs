//! Recorded unit evidence through the full frontier evaluator, before the inference unit.

use super::*;
use crate::definition::{compile_document, Available};

fn source() -> Value {
    json!({"operation_types":[{
        "id":"filing","version":1,
        "slots":[{"name":"applicant","repeats":true},{"name":"office"}],
        "steps":[
            {"name":"sign","by":"applicant","via":"office"},
            {"name":"issue","by":"office","after":["sign"],"outcome":true}
        ],
        "status_words":["rejected"], "reopens":{"rejected":["sign"]}
    }]})
}

fn person(key: &str) -> Value {
    json!({"kind":"person","key":key})
}

fn office() -> Value {
    json!({"kind":"office","key":"registry"})
}

fn carrier() -> Value {
    json!({"slot":"office","identity":office()})
}

fn binding(slot: &str, identity: Value) -> Value {
    json!({"kind":"binding","slot":slot,"identity":identity})
}

fn act(step: &str, identity: Option<Value>) -> Value {
    json!({"kind":"act","step":step,"identity":identity})
}

type Record = (i64, i64, Value);

fn bound() -> Vec<Record> {
    vec![
        (1, 1, binding("applicant", person("a1"))),
        (2, 2, binding("applicant", person("a2"))),
        (3, 3, binding("office", office())),
    ]
}

fn view(source: &Value, records: &[Record]) -> Value {
    let mut document = compile_document(source, &Available::new()).unwrap();
    let compiled = document.operation_types.remove(0);
    let by_id: HashMap<String, StepType> = document
        .step_types
        .iter()
        .chain(&compiled.step_types)
        .map(|stored| {
            (
                stored.id.clone(),
                serde_json::from_slice(&stored.bytes).unwrap(),
            )
        })
        .collect();
    let steps = compiled
        .definition
        .steps
        .iter()
        .map(|step| (step.name.clone(), by_id[&step.step_type.id].clone()))
        .collect();
    let records: Vec<Applied> = records
        .iter()
        .map(|(sequence, observed_us, payload)| Applied {
            sequence: *sequence,
            observed_us: *observed_us,
            key: format!("r{sequence}"),
            recorded_by: None,
            payload: serde_json::from_value(payload.clone()).unwrap(),
        })
        .collect();
    evaluate(
        &compiled.definition,
        &steps,
        &Places::default(),
        &Requiring::default(),
        &records,
        "preparer",
        GroupBy::Via,
        1_000,
    )
    .unwrap()
}

fn step<'a>(view: &'a Value, name: &str) -> &'a Value {
    view["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|step| step["step"] == name)
        .unwrap()
}

#[test]
fn recorded_units_show_own_sequence_and_counts_count_units_not_duplicate_records() {
    let mut records = bound();
    records.push((4, 4, act("sign", Some(person("a1")))));
    records.push((5, 5, act("sign", Some(person("a1")))));
    let partial = view(&source(), &records);
    assert_eq!(
        step(&partial, "sign")["units"],
        json!([
            {"identity":person("a1"),"asked":true,"basis":"recorded","sequence":4,"via":carrier()},
            {"identity":person("a2"),"asked":true,"via":carrier()}
        ])
    );
    assert_eq!(partial["acts"], json!({"recorded":1,"inferred":0}));
    assert_eq!(partial["complete"], false);

    records.push((6, 6, act("sign", Some(person("a2")))));
    records.push((7, 7, act("issue", None)));
    let complete = view(&source(), &records);
    assert_eq!(complete["acts"], json!({"recorded":3,"inferred":0}));
    assert_eq!(complete["complete"], true);
    assert_eq!(
        step(&complete, "issue")["units"],
        json!([{"identity":office(),"asked":true,"basis":"recorded","sequence":7}])
    );
    assert_eq!(step(&complete, "sign")["units"][0]["sequence"], 4);
    assert_eq!(step(&complete, "sign")["units"][1]["sequence"], 6);
}

#[test]
fn first_distinct_bindings_and_earliest_own_acts_follow_supplied_applied_order() {
    let records = vec![
        (10, 1, binding("applicant", person("a2"))),
        (2, 2, binding("applicant", person("a1"))),
        (50, 3, binding("applicant", person("a2"))),
        (3, 4, binding("office", office())),
        (80, 5, act("sign", Some(person("a2")))),
        (20, 6, act("sign", Some(person("a2")))),
        (30, 7, act("sign", Some(person("a1")))),
    ];
    let observed = view(&source(), &records);
    assert_eq!(
        step(&observed, "sign")["units"],
        json!([
            {"identity":person("a2"),"asked":true,"basis":"recorded","sequence":80,"via":carrier()},
            {"identity":person("a1"),"asked":true,"basis":"recorded","sequence":30,"via":carrier()}
        ])
    );
    assert_eq!(observed["acts"], json!({"recorded":2,"inferred":0}));

    // The caller supplies the section-9 order; the evaluator must not re-sort it by time.
    let mut recorded_order = records.clone();
    recorded_order.sort_by_key(|(sequence, _, _)| *sequence);
    let recorded = view(&source(), &recorded_order);
    assert_eq!(
        step(&recorded, "sign")["units"],
        json!([
            {"identity":person("a1"),"asked":true,"basis":"recorded","sequence":30,"via":carrier()},
            {"identity":person("a2"),"asked":true,"basis":"recorded","sequence":20,"via":carrier()}
        ])
    );
}

#[test]
fn skipped_or_unactivated_units_hide_recorded_evidence_and_do_not_count_it() {
    for action in ["skip", "activate"] {
        let mut source = source();
        source["operation_types"][0]["rules"] = json!([{
            "step":"sign","action":action,
            "when":[[{"fact":{"field":"gate","equals":true}}]]
        }]);
        let mut records = bound();
        records.push((4, 4, act("sign", Some(person("a1")))));
        if action == "skip" {
            records.push((5, 5, json!({"kind":"fact","field":"gate","value":true})));
        }
        let reply = view(&source, &records);
        assert_eq!(
            step(&reply, "sign")["units"],
            json!([
                {"identity":person("a1"),"asked":false,"via":carrier()},
                {"identity":person("a2"),"asked":false,"via":carrier()}
            ]),
            "{action}: {reply}"
        );
        assert_eq!(reply["acts"], json!({"recorded":0,"inferred":0}));
        assert!(step(&reply, "sign").get("void").is_none());
    }
}

#[test]
fn an_unbound_nonrepeating_unit_omits_identity_and_can_hold_an_anonymous_act() {
    let mut source = source();
    source["operation_types"][0]["slots"][0]["repeats"] = json!(false);
    let empty = view(&source, &[]);
    assert_eq!(
        step(&empty, "sign")["units"],
        json!([{"asked":true,"via":{"slot":"office"}}])
    );
    assert_eq!(empty["acts"], json!({"recorded":0,"inferred":0}));
    let completed = view(&source, &[(11, 11, act("sign", None))]);
    assert_eq!(
        step(&completed, "sign")["units"],
        json!([{"asked":true,"basis":"recorded","sequence":11,"via":{"slot":"office"}}])
    );
    assert_eq!(completed["acts"], json!({"recorded":1,"inferred":0}));
    let reopened = view(
        &source,
        &[
            (11, 11, act("sign", None)),
            (
                12,
                12,
                json!({"kind":"observation","word":"rejected","producer":"reviewer"}),
            ),
        ],
    );
    assert_eq!(
        step(&reopened, "sign")["units"],
        step(&empty, "sign")["units"]
    );
    assert_eq!(
        step(&reopened, "sign")["void"],
        json!([{"sequence":11,"voided_by":12,"via":{"slot":"office"}}])
    );
    assert_eq!(reopened["acts"], json!({"recorded":0,"inferred":0}));
}

#[test]
fn an_unbound_carrier_does_not_borrow_the_act_units_identity() {
    let mut records = bound();
    records.pop();
    records.push((4, 4, act("sign", Some(person("a1")))));
    let reply = view(&source(), &records);
    assert_eq!(
        step(&reply, "sign")["units"],
        json!([
            {"identity":person("a1"),"asked":true,"basis":"recorded","sequence":4,"via":{"slot":"office"}},
            {"identity":person("a2"),"asked":true,"via":{"slot":"office"}}
        ])
    );
    assert_eq!(reply["acts"], json!({"recorded":1,"inferred":0}));
    let empty_repeating = view(&source(), &[]);
    assert_eq!(step(&empty_repeating, "sign")["units"], json!([]));
}

#[test]
fn real_void_history_keeps_its_carrier_while_only_replacement_acts_count() {
    let mut records = bound();
    records.push((4, 4, act("sign", Some(person("a1")))));
    records.push((5, 5, act("sign", Some(person("a2")))));
    records.push((
        6,
        6,
        json!({"kind":"observation","word":"rejected",
        "producer":"reviewer","identity":person("a1")}),
    ));
    let reopened = view(&source(), &records);
    assert_eq!(
        step(&reopened, "sign")["units"],
        json!([
            {"identity":person("a1"),"asked":true,"via":carrier()},
            {"identity":person("a2"),"asked":true,"basis":"recorded","sequence":5,"via":carrier()}
        ])
    );
    let expected_void =
        json!([{"identity":person("a1"),"sequence":4,"voided_by":6,"via":carrier()}]);
    assert_eq!(step(&reopened, "sign")["void"], expected_void);
    assert_eq!(reopened["acts"], json!({"recorded":1,"inferred":0}));
    records.push((7, 7, act("sign", Some(person("a1")))));
    records.push((8, 8, act("sign", Some(person("a1")))));
    let repeated = view(&source(), &records);
    assert_eq!(step(&repeated, "sign")["void"], expected_void);
    assert_eq!(step(&repeated, "sign")["units"][0]["sequence"], 7);
    assert_eq!(repeated["acts"], json!({"recorded":2,"inferred":0}));
}
