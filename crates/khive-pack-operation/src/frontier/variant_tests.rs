use super::*;
use crate::definition::{compile_document, Available};

fn source() -> Value {
    json!({"id":"permit", "version":1,
    "slots":[{"name":"office"},{"name":"municipality"}],
    "steps":[
        {"name":"common","by":"office"},
        {"name":"local","by":"office"},
        {"name":"regional","by":"office"},
        {"name":"issue","by":"office","after":["local","regional"],"outcome":true}
    ],
    "variants":[
        {"name":"town","when":[{"fact":{"field":"town","slot":"municipality","equals":"A"}}],"steps":["local"]},
        {"name":"county","when":[{"fact":{"field":"town","slot":"municipality","equals":"B"}}],"steps":["regional"]}
    ]})
}

fn compiled(source: Value) -> (OperationType, HashMap<String, StepType>) {
    let mut compiled =
        compile_document(&json!({"operation_types":[source]}), &Available::new()).unwrap();
    let compiled = compiled.operation_types.remove(0);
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

fn record(sequence: i64, payload: Value) -> Applied {
    Applied {
        sequence,
        observed_us: sequence * 1_000_000,
        key: sequence.to_string(),
        recorded_by: None,
        payload: serde_json::from_value(payload).unwrap(),
    }
}

fn bound() -> Vec<Applied> {
    vec![record(
        1,
        json!({"kind":"binding","slot":"office","identity":{"kind":"party","key":"clerk"}}),
    )]
}

fn municipality(records: &mut Vec<Applied>, value: &str) {
    records.push(record(
        2,
        json!({"kind":"binding","slot":"municipality","identity":{"kind":"party","key":"city"}}),
    ));
    records.push(record(3,json!({"kind":"fact","field":"town","value":value,"identity":{"kind":"party","key":"city"}})));
}

fn frontier(source: Value, records: &[Applied], places: &Places) -> Value {
    let (definition, steps) = compiled(source);
    evaluate(
        &definition,
        &steps,
        places,
        &Requiring::default(),
        records,
        "opener",
        GroupBy::Supplier,
        100_000_000,
    )
    .unwrap()
}

fn step<'a>(view: &'a Value, name: &str) -> Option<&'a Value> {
    view["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|step| step["step"] == name)
}

fn item<'a>(view: &'a Value, kind: &str) -> &'a Value {
    view["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["kind"] == kind)
        .unwrap()
}

#[test]
fn an_unbound_selector_names_its_field_places_and_the_common_step_wait() {
    let places = Places::from([(
        ("town".to_owned(), Some("municipality".to_owned())),
        Found {
            places: vec![json!({"source":"first"}), json!({"source":"second"})],
            stated_in_part: vec![json!({"source":"part"})],
        },
    )]);
    let view = frontier(source(), &bound(), &places);
    assert_eq!(
        view["variant"],
        json!({"name":null,"by":null,"since":null,"records":[]})
    );
    let gap = item(&view, "variant_undecided");
    assert_eq!(gap["variant"], "town");
    assert_eq!(gap["missing"][0]["field"], "town");
    assert_eq!(gap["missing"][0]["slot"], "municipality");
    assert_eq!(
        gap["missing"][0]["places"],
        json!([{"source":"first"},{"source":"second"}])
    );
    assert_eq!(step(&view, "common").unwrap()["status"], "owed");
    assert_eq!(step(&view, "issue").unwrap()["status"], "blocked");
    assert!(step(&view, "local").is_none());
    assert!(step(&view, "regional").is_none());
    assert_eq!(
        item(&view, "act_blocked")["waits_on"],
        json!([{"kind":"variant_undecided","variant":"town","suppliers":[{"opener":"opener"}]}])
    );
    assert_eq!(
        missing_sought(&view),
        BTreeSet::from([("town".to_owned(), Some("municipality".to_owned()))])
    );
}

#[test]
fn first_holding_selector_cites_named_condition_records_and_latest_observed_time() {
    let mut source = source();
    source["conditions"] = json!([{"name":"in_town","holds":source["variants"][0]["when"]}]);
    source["variants"][0]["when"] =
        json!([{"condition":{"name":"in_town"}},{"fact":{"field":"ready","equals":true}}]);
    source["variants"][1]["when"] = json!([]);
    let mut records = bound();
    municipality(&mut records, "A");
    records.push(record(
        4,
        json!({"kind":"fact","field":"ready","value":true}),
    ));
    let view = frontier(source, &records, &Places::new());
    assert_eq!(
        view["variant"],
        json!({"name":"town","by":"selector","since":crate::pack::format_time(4_000_000),"records":[3,4]})
    );
    assert!(step(&view, "local").is_some());
    assert!(step(&view, "regional").is_none());
}

#[test]
fn failing_takes_precedence_over_missing_and_none_preserves_requirements() {
    let mut source = source();
    source["variants"][0]["when"]
        .as_array_mut()
        .unwrap()
        .insert(0, json!({"fact":{"field":"absent","equals":true}}));
    source["requirements"] = json!([{"name":"license","holds":[{"fact":{"field":"license","equals":true}}],"resolved_by":"office","level":"hard"}]);
    let mut records = bound();
    municipality(&mut records, "C");
    let view = frontier(source, &records, &Places::new());
    let gap = item(&view, "variant_none");
    assert_eq!(gap["variants"][0]["name"], "town");
    assert_eq!(gap["variants"][0]["term"]["fact"]["field"], "town");
    assert_eq!(gap["variants"].as_array().unwrap().len(), 2);
    assert_eq!(item(&view, "requirement_unknown")["requirement"], "license");
    assert_eq!(
        item(&view, "act_blocked")["waits_on"][0]["kind"],
        "variant_none"
    );
}

#[test]
fn a_recorded_variant_step_cannot_select_itself_but_a_pin_makes_its_act_count() {
    // define now refuses this selector (ADR-222 A16); a type stored before keeps it, and its
    // variant is selected by record alone.
    let mut source = source();
    source["variants"] = json!([{"name":"town","when":[],"steps":["local"]}]);
    let (mut definition, steps) = compiled(source);
    definition.variants[0].when =
        serde_json::from_value(json!([{"step":{"name":"local","done":true}}])).unwrap();
    let frontier = |records: &[Applied]| {
        evaluate(
            &definition,
            &steps,
            &Places::new(),
            &Requiring::default(),
            records,
            "opener",
            GroupBy::Supplier,
            100_000_000,
        )
        .unwrap()
    };
    let mut records = bound();
    records.push(record(2, json!({"kind":"act","step":"local"})));
    let view = frontier(&records);
    assert_eq!(
        item(&view, "variant_none")["variants"][0]["term"],
        json!({"step":{"name":"local","done":true}})
    );
    assert!(step(&view, "local").is_none());
    records.push(record(3, json!({"kind":"variant","variant":"town"})));
    let view = frontier(&records);
    assert_eq!(
        view["variant"],
        json!({"name":"town","by":"record","since":crate::pack::format_time(3_000_000),"records":[3]})
    );
    assert_eq!(step(&view, "local").unwrap()["status"], "done");
}

#[test]
fn later_pins_change_selection_and_outside_acts_count_only_when_selected() {
    let mut records = bound();
    municipality(&mut records, "A");
    records.push(record(4, json!({"kind":"act","step":"regional"})));
    records.push(record(5, json!({"kind":"variant","variant":"county"})));
    records.push(record(6, json!({"kind":"variant","variant":"town"})));
    let before = frontier(source(), &records[..4], &Places::new());
    assert_eq!(before["variant"]["by"], "selector");
    assert!(step(&before, "regional").is_none());
    let pinned = frontier(source(), &records[..5], &Places::new());
    assert_eq!(pinned["variant"]["name"], "county");
    assert_eq!(step(&pinned, "regional").unwrap()["status"], "done");
    assert_eq!(step(&pinned, "issue").unwrap()["status"], "owed");
    let later = frontier(source(), &records, &Places::new());
    assert_eq!(later["variant"]["name"], "town");
    assert!(step(&later, "regional").is_none());
    // Equal observed times retain section 9's supplied order; recorded-basis reads do too.
    records[4].observed_us = 99_000_000;
    let recorded = frontier(source(), &records, &Places::new());
    assert_eq!(recorded["variant"]["records"], json!([6]));
}

#[test]
fn a_common_step_selector_uses_its_normal_activation_and_completion() {
    let mut source = source();
    source["steps"][0]["activated_by"] = json!([[{"fact":{"field":"ready","equals":true}}]]);
    source["variants"] =
        json!([{"name":"town","when":[{"step":{"name":"common","done":true}}],"steps":["local"]}]);
    let mut records = bound();
    records.push(record(2, json!({"kind":"act","step":"common"})));
    let view = frontier(source.clone(), &records, &Places::new());
    assert!(view["variant"]["name"].is_null());
    records.push(record(
        3,
        json!({"kind":"fact","field":"ready","value":true}),
    ));
    let view = frontier(source, &records, &Places::new());
    assert_eq!(view["variant"]["name"], "town");
    assert_eq!(view["variant"]["records"], json!([2]));
}

#[test]
fn selector_missing_checks_and_unbound_absence_tests_are_reported_together() {
    let mut source = source();
    source["status_words"] = json!(["clear"]);
    source["checks"] = json!([{"name":"register","results":["clear"]}]);
    source["variants"][0]["when"] = json!([
        {"fact":{"field":"town","slot":"municipality","present":false}},
        {"check":{"name":"register","slot":"municipality","result":"clear"}}
    ]);
    let view = frontier(source, &bound(), &Places::new());
    let missing = &item(&view, "variant_undecided")["missing"];
    assert_eq!(missing.as_array().unwrap().len(), 2);
    assert_eq!(
        missing[1],
        json!({"check":"register","slot":"municipality"})
    );
}

/// Two variants told apart by one never-missing term: the first holds by absence before the
/// record exists, the second once it does (A37.4, A37.9).
fn absence_and_presence(absent: Value, present: Value) -> Value {
    let mut source = source();
    source["slots"] = json!([{"name":"office"},{"name":"municipality","required":false},
        {"name":"applicant","repeats":true,"required":false}]);
    source["variants"] = json!([
        {"name":"without","when":[absent],"steps":["local"]},
        {"name":"with","when":[present],"steps":["regional"]}
    ]);
    source
}

#[test]
fn a_bound_false_variant_holds_with_no_record_and_the_bound_one_cites_the_first_binding() {
    for slot in ["municipality", "applicant"] {
        let source = absence_and_presence(
            json!({"slot":{"name":slot,"bound":false}}),
            json!({"slot":{"name":slot,"bound":true}}),
        );
        let mut records = bound();
        let view = frontier(source.clone(), &records, &Places::new());
        assert_eq!(
            view["variant"],
            json!({"name":"without","by":"selector","since":null,"records":[]}),
            "{slot}"
        );
        assert!(view["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["kind"] != "variant_undecided"));
        for (sequence, key) in [(2, "first"), (3, "second")] {
            records.push(record(
                sequence,
                json!({"kind":"binding","slot":slot,"identity":{"kind":"party","key":key}}),
            ));
        }
        let view = frontier(source, &records, &Places::new());
        assert_eq!(view["variant"]["name"], "with", "{slot}");
        assert_eq!(view["variant"]["records"], json!([2]), "{slot}");
        assert_eq!(
            view["variant"]["since"],
            json!(crate::pack::format_time(2_000_000)),
            "{slot}"
        );
    }
}

#[test]
fn a_present_false_variant_holds_with_no_record_until_the_fact_is_recorded() {
    let source = absence_and_presence(
        json!({"fact":{"field":"rush","present":false}}),
        json!({"fact":{"field":"rush","present":true}}),
    );
    let mut records = bound();
    let view = frontier(source.clone(), &records, &Places::new());
    assert_eq!(
        view["variant"],
        json!({"name":"without","by":"selector","since":null,"records":[]})
    );
    records.push(record(
        2,
        json!({"kind":"fact","field":"rush","value":true}),
    ));
    let view = frontier(source, &records, &Places::new());
    assert_eq!(view["variant"]["name"], "with");
    assert_eq!(view["variant"]["records"], json!([2]));
}

#[test]
fn excluded_steps_are_not_evaluated_and_empty_variants_do_not_change_the_reply() {
    let mut records = bound();
    municipality(&mut records, "A");
    let (definition, mut steps) = compiled(source());
    steps.remove("regional");
    let view = evaluate(
        &definition,
        &steps,
        &Places::new(),
        &Requiring::default(),
        &records,
        "opener",
        GroupBy::Supplier,
        100_000_000,
    )
    .unwrap();
    assert!(step(&view, "regional").is_none());
    let mut plain = source();
    plain.as_object_mut().unwrap().remove("variants");
    let old = frontier(plain.clone(), &records, &Places::new());
    plain["variants"] = json!([]);
    assert_eq!(old, frontier(plain, &records, &Places::new()));
    assert!(old.get("variant").is_none());
}
