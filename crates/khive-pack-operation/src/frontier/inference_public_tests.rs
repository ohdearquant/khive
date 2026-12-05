//! Public recorded/inferred evidence follows the applying record order without inventing acts.

use super::*;
use crate::definition::{compile_document, Available};

fn source() -> Value {
    json!({"id":"filing","version":1,
    "slots":[{"name":"applicant","repeats":true},{"name":"office"}],
    "steps":[
        {"name":"request","by":"office"},
        {"name":"sign","by":"applicant","via":"office","after":["request"]},
        {"name":"submit","by":"office","after":["sign"]},
        {"name":"issue","by":"office","after":["submit"],"outcome":true}
    ]})
}

fn identity(key: &str) -> Value {
    json!({"kind":"person","key":key})
}

fn carrier() -> Value {
    json!({"slot":"office","identity":identity("clerk")})
}

type Record = (i64, i64, Value);

fn bound() -> Vec<Record> {
    [
        (1, "office", "clerk"),
        (2, "applicant", "a"),
        (3, "applicant", "b"),
    ]
    .into_iter()
    .map(|(sequence, slot, key)| {
        (
            sequence,
            sequence,
            json!({"kind":"binding","slot":slot,"identity":identity(key)}),
        )
    })
    .collect()
}

fn act(sequence: i64, observed: i64, step: &str, who: Option<&str>) -> Record {
    (
        sequence,
        observed,
        json!({"kind":"act","step":step,"identity":who.map(identity)}),
    )
}

fn rejected(sequence: i64) -> Record {
    (
        sequence,
        sequence,
        json!({"kind":"observation","word":"rejected","producer":"reviewer"}),
    )
}

fn view(source: Value, records: &[Record]) -> Value {
    let mut document =
        compile_document(&json!({"operation_types":[source]}), &Available::new()).unwrap();
    let compiled = document.operation_types.remove(0);
    let steps = compiled
        .step_types
        .iter()
        .map(|stored| {
            let step: StepType = serde_json::from_slice(&stored.bytes).unwrap();
            (step.name.clone(), step)
        })
        .collect();
    let records: Vec<Applied> = records
        .iter()
        .map(|(sequence, observed, payload)| Applied {
            sequence: *sequence,
            observed_us: *observed,
            key: format!("r{sequence}"),
            recorded_by: None,
            payload: serde_json::from_value(payload.clone()).unwrap(),
        })
        .collect();
    evaluate(
        &compiled.definition,
        &steps,
        &Places::new(),
        &Requiring::default(),
        &records,
        "clerk",
        GroupBy::Via,
        1_000,
    )
    .unwrap()
}

fn step<'a>(reply: &'a Value, name: &str) -> &'a Value {
    reply["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|step| step["step"] == name)
        .unwrap()
}

#[test]
fn public_units_keep_own_later_acts_and_distinguish_inferred_source_sequences() {
    let mut records = bound();
    records.extend([act(4, 4, "issue", None), act(5, 5, "sign", Some("a"))]);
    let reply = view(source(), &records);
    assert_eq!(
        step(&reply, "sign")["units"],
        json!([
            {"identity":identity("a"),"asked":true,"basis":"recorded","sequence":5,"via":carrier()},
            {"identity":identity("b"),"asked":true,"basis":"inferred",
                "inferred_from":{"step":"issue","sequence":4},"via":carrier()}
        ])
    );
    for name in ["request", "submit"] {
        assert_eq!(
            step(&reply, name)["units"],
            json!([
                {"identity":identity("clerk"),"asked":true,"basis":"inferred",
                    "inferred_from":{"step":"issue","sequence":4}}
            ])
        );
        assert!(step(&reply, name).get("void").is_none());
    }
    assert_eq!(reply["acts"], json!({"recorded":2,"inferred":3}));
    assert_eq!(reply["complete"], true);
    assert_eq!(reply["items"], json!([]));
}

#[test]
fn earliest_public_inference_follows_the_supplied_basis_and_ignores_void_roots() {
    let mut source = source();
    source["steps"] = json!([
        {"name":"a","by":"office"},
        {"name":"b","by":"office","after":["a"]},
        {"name":"c","by":"office","after":["a"],"outcome":true}
    ]);
    source["status_words"] = json!(["rejected"]);
    source["reopens"] = json!({"rejected":["b"]});
    let mut records = bound();
    records.extend([act(60, 4, "b", None), act(20, 5, "c", None)]);
    let observed = view(source.clone(), &records);
    assert_eq!(
        step(&observed, "a")["units"][0]["inferred_from"],
        json!({"step":"b","sequence":60})
    );
    let mut recorded_order = records.clone();
    recorded_order.sort_by_key(|(sequence, _, _)| *sequence);
    let recorded = view(source.clone(), &recorded_order);
    assert_eq!(
        step(&recorded, "a")["units"][0]["inferred_from"],
        json!({"step":"c","sequence":20})
    );
    assert_eq!(recorded["acts"], json!({"recorded":2,"inferred":1}));
    records.push(rejected(70));
    let reopened = view(source, &records);
    assert_eq!(
        step(&reopened, "a")["units"][0]["inferred_from"],
        json!({"step":"c","sequence":20})
    );
    assert_eq!(
        step(&reopened, "b")["void"],
        json!([{"sequence":60,"voided_by":70}])
    );
    assert!(step(&reopened, "a").get("void").is_none());
    assert_eq!(reopened["acts"], json!({"recorded":1,"inferred":1}));
}

#[test]
fn reopening_an_inferred_target_creates_no_void_history_and_needs_later_evidence() {
    let mut source = source();
    source["steps"] = json!([
        {"name":"a","by":"office","via":"office"},
        {"name":"b","by":"office","after":["a"],"outcome":true}
    ]);
    source["status_words"] = json!(["rejected"]);
    source["reopens"] = json!({"rejected":["a"]});
    let mut records = bound();
    records.push(act(4, 4, "b", None));
    let before = view(source.clone(), &records);
    assert_eq!(step(&before, "a")["units"][0]["basis"], "inferred");
    records.push(rejected(5));
    let reopened = view(source.clone(), &records);
    assert_eq!(
        step(&reopened, "a")["units"],
        json!([
            {"identity":identity("clerk"),"asked":true,"via":carrier()}
        ])
    );
    assert!(step(&reopened, "a").get("void").is_none());
    assert_eq!(reopened["acts"], json!({"recorded":1,"inferred":0}));
    records.push(act(6, 6, "b", None));
    let restored = view(source, &records);
    assert_eq!(
        step(&restored, "a")["units"],
        json!([
            {"identity":identity("clerk"),"asked":true,"via":carrier(),"basis":"inferred",
                "inferred_from":{"step":"b","sequence":6}}
        ])
    );
    assert_eq!(step(&restored, "b")["units"][0]["sequence"], 4);
    assert!(step(&restored, "a").get("void").is_none());
    assert_eq!(restored["acts"], json!({"recorded":1,"inferred":1}));
}

#[test]
fn voiding_the_only_root_clears_inference_without_synthetic_void_rows() {
    let mut source = source();
    source["status_words"] = json!(["rejected"]);
    source["reopens"] = json!({"rejected":["issue"]});
    let mut records = bound();
    records.push(act(4, 4, "issue", None));
    assert_eq!(
        view(source.clone(), &records)["acts"],
        json!({"recorded":1,"inferred":4})
    );
    records.push(rejected(5));
    let reopened = view(source.clone(), &records);
    for name in ["request", "sign", "submit"] {
        assert!(step(&reopened, name).get("void").is_none());
        for unit in step(&reopened, name)["units"].as_array().unwrap() {
            assert_eq!(unit["asked"], true);
            assert!(unit.get("basis").is_none());
            assert!(unit.get("sequence").is_none());
            assert!(unit.get("inferred_from").is_none());
        }
    }
    assert_eq!(
        step(&reopened, "issue")["void"],
        json!([{"sequence":4,"voided_by":5}])
    );
    assert_eq!(reopened["acts"], json!({"recorded":0,"inferred":0}));
    records.push(act(6, 6, "issue", None));
    let restored = view(source, &records);
    assert_eq!(restored["acts"], json!({"recorded":1,"inferred":4}));
    assert_eq!(
        step(&restored, "sign")["units"][0]["inferred_from"],
        json!({"step":"issue","sequence":6})
    );
}

#[test]
fn skipped_or_unactivated_middle_units_are_traversed_without_public_evidence() {
    for (property, supplied) in [("unless", true), ("activated_by", false)] {
        let mut source = source();
        source["steps"] = json!([
            {"name":"a","by":"office"},
            {"name":"b","by":"office","via":"office","after":["a"]},
            {"name":"c","by":"office","after":["b"],"outcome":true}
        ]);
        source["steps"][1][property] = json!([[{"fact":{"field":"flag","equals":true}}]]);
        let mut records = bound();
        if supplied {
            records.push((4, 4, json!({"kind":"fact","field":"flag","value":true})));
        }
        records.push(act(5, 5, "c", None));
        let reply = view(source, &records);
        assert_eq!(
            step(&reply, "b")["units"],
            json!([
                {"identity":identity("clerk"),"asked":false,"via":carrier()}
            ])
        );
        assert_eq!(
            step(&reply, "a")["units"][0]["inferred_from"],
            json!({"step":"c","sequence":5})
        );
        assert_eq!(reply["acts"], json!({"recorded":1,"inferred":1}));
    }
}

#[test]
fn repeating_root_evidence_names_its_identity_and_does_not_cross_repeating_slots() {
    let mut source = source();
    source["slots"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name":"witness","repeats":true}));
    source["steps"] = json!([
        {"name":"request","by":"office"},
        {"name":"sign","by":"applicant","via":"office","after":["request"]},
        {"name":"witness","by":"witness"},
        {"name":"confirm","by":"applicant","after":["sign","witness"],"outcome":true}
    ]);
    let mut records = bound();
    records.push((
        4,
        4,
        json!({"kind":"binding","slot":"witness","identity":identity("a")}),
    ));
    records.push(act(5, 5, "confirm", Some("a")));
    let reply = view(source, &records);
    assert_eq!(
        step(&reply, "sign")["units"],
        json!([
            {"identity":identity("a"),"asked":true,"via":carrier(),"basis":"inferred",
                "inferred_from":{"step":"confirm","identity":identity("a"),"sequence":5}},
            {"identity":identity("b"),"asked":true,"via":carrier()}
        ])
    );
    assert_eq!(
        step(&reply, "request")["units"][0]["inferred_from"],
        json!({
            "step":"confirm","identity":identity("a"),"sequence":5
        })
    );
    assert_eq!(
        step(&reply, "witness")["units"],
        json!([{"identity":identity("a"),"asked":true}])
    );
    assert_eq!(reply["acts"], json!({"recorded":1,"inferred":2}));
    assert_eq!(reply["complete"], false);
}

#[test]
fn a_void_own_act_falls_back_to_inference_then_the_next_own_act_without_losing_history() {
    let mut source = source();
    source["steps"] = json!([
        {"name":"a","by":"office","via":"office"},
        {"name":"b","by":"office","after":["a"],"outcome":true}
    ]);
    source["status_words"] = json!(["rejected"]);
    source["reopens"] = json!({"rejected":["a"]});
    let mut records = bound();
    records.extend([act(4, 4, "a", None), act(5, 5, "b", None)]);
    let before = view(source.clone(), &records);
    assert_eq!(
        step(&before, "a")["units"],
        json!([
            {"identity":identity("clerk"),"asked":true,"via":carrier(),
                "basis":"recorded","sequence":4}
        ])
    );
    assert!(step(&before, "a").get("void").is_none());

    // The old downstream act remains live, but cannot close a later reopening.
    records.push(rejected(6));
    let reopened = view(source.clone(), &records);
    let own_void = json!([{"sequence":4,"voided_by":6,"via":carrier()}]);
    assert_eq!(
        step(&reopened, "a")["units"],
        json!([{"identity":identity("clerk"),"asked":true,"via":carrier()}])
    );
    assert_eq!(step(&reopened, "a")["status"], "owed");
    assert_eq!(step(&reopened, "a")["void"], own_void);
    assert_eq!(step(&reopened, "b")["units"][0]["sequence"], 5);
    assert_eq!(reopened["acts"], json!({"recorded":1,"inferred":0}));

    records.push(act(7, 7, "b", None));
    let inferred = view(source.clone(), &records);
    assert_eq!(
        step(&inferred, "a")["units"],
        json!([
            {"identity":identity("clerk"),"asked":true,"via":carrier(),"basis":"inferred",
                "inferred_from":{"step":"b","sequence":7}}
        ])
    );
    assert_eq!(step(&inferred, "a")["status"], "done");
    assert_eq!(step(&inferred, "a")["void"], own_void);
    assert_eq!(step(&inferred, "b")["units"][0]["sequence"], 5);
    assert!(step(&inferred, "b").get("void").is_none());
    assert_eq!(inferred["acts"], json!({"recorded":1,"inferred":1}));

    // Own evidence wins even though the eligible inference has an earlier sequence.
    records.extend([act(8, 8, "a", None), act(9, 9, "a", None)]);
    let recorded = view(source, &records);
    assert_eq!(
        step(&recorded, "a")["units"],
        json!([
            {"identity":identity("clerk"),"asked":true,"via":carrier(),
                "basis":"recorded","sequence":8}
        ])
    );
    assert_eq!(step(&recorded, "a")["status"], "done");
    assert_eq!(step(&recorded, "a")["void"], own_void);
    assert_eq!(recorded["acts"], json!({"recorded":2,"inferred":0}));
}
