use std::collections::HashMap;

use serde_json::{json, Value};

use crate::definition::{compile_document, Available, Document, OperationType, Refusal, StepType};
use crate::frontier::{evaluate, Applied, GroupBy, Identity, Payload, Places, Requiring};

fn source() -> Value {
    json!({"operation_types": [{
        "id": "permit", "version": 1,
        "slots": [{"name": "officer"}],
        "steps": [{"name": "issue", "by": "officer", "outcome": true,
            "requires": [{"field": "parcel", "value_type": "text"},
                         {"field": "address", "value_type": "text"}]}],
        "requirements": [{"name": "clear", "level": "soft", "resolved_by": "officer",
            "holds": [{"fact": {"field": "lien", "equals": true}}],
            "max_age": {"lien": "P1D"}}]
    }]})
}

fn compile(source: &Value) -> Result<Document, Refusal> {
    compile_document(source, &Available::new())
}

fn coded() -> Value {
    let mut source = source();
    let type_ = &mut source["operation_types"][0];
    type_["steps"][0]["gap_codes"] = json!([
        {"code": "INPUT", "field": "parcel", "party": "officer"},
        {"code": "INPUT", "field": "address", "party": "officer"}
    ]);
    type_["gap_codes"] = json!([
        {"code": "LIEN", "requirement": "clear", "state": "unknown", "party": "officer"},
        {"code": "LIEN", "requirement": "clear", "state": "stale", "party": "officer"},
        {"code": "UNMET", "requirement": "clear", "state": "unmet", "party": "officer"}
    ]);
    source
}

fn view(source: &Value, lien: Option<bool>) -> Value {
    let mut all = compile(source).unwrap();
    let compiled = all.operation_types.remove(0);
    let by_id: HashMap<String, StepType> = all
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
    let mut records = vec![Applied {
        sequence: 1,
        observed_us: 1,
        key: "officer".to_owned(),
        recorded_by: None,
        payload: Payload::Binding {
            role: None,
            qualifier: None,
            slot: "officer".to_owned(),
            identity: Identity {
                kind: "person".to_owned(),
                key: "clerk".to_owned(),
                label: None,
                entity_id: None,
            },
        },
    }];
    if let Some(value) = lien {
        records.push(Applied {
            sequence: 2,
            observed_us: 2,
            key: "lien".to_owned(),
            recorded_by: None,
            payload: Payload::Fact {
                field: "lien".to_owned(),
                value: json!(value),
                identity: None,
            },
        });
    }
    evaluate(
        &compiled.definition,
        &steps,
        &Places::default(),
        &Requiring::default(),
        &records,
        "clerk",
        GroupBy::Supplier,
        172_800_000_000,
    )
    .unwrap()
}

#[test]
fn gap_codes_cover_each_item_kind_and_repeat_across_selectors() {
    let source = coded();
    for (lien, kinds) in [
        (None, vec!["input_missing", "requirement_unknown"]),
        (
            Some(false),
            vec!["input_missing", "requirement_unmet", "fact_stale"],
        ),
    ] {
        let reply = view(&source, lien);
        assert_eq!(reply["uncoded"], 0);
        for kind in kinds {
            let items: Vec<_> = reply["items"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|item| item["kind"] == kind)
                .collect();
            assert!(!items.is_empty(), "{kind}: {reply}");
            for item in items {
                let code = match kind {
                    "input_missing" => "INPUT",
                    "requirement_unmet" => "UNMET",
                    _ => "LIEN",
                };
                assert_eq!(item["gap"], json!({"code": code, "party": "officer"}));
            }
        }
        for group in reply["groups"].as_array().unwrap() {
            for item in group["items"].as_array().unwrap() {
                assert!(reply["items"].as_array().unwrap().contains(item));
            }
        }
    }
}

#[test]
fn unmatched_items_are_counted_once_and_old_replies_do_not_gain_gap_fields() {
    let mut coded = coded();
    coded["operation_types"][0]["steps"][0]["gap_codes"] = json!([]);
    let reply = view(&coded, None);
    assert_eq!(reply["uncoded"], 2);
    for item in reply["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["kind"] == "input_missing")
    {
        assert_eq!(item.get("gap"), Some(&Value::Null));
    }
    let reply = view(&source(), None);
    assert!(reply.get("uncoded").is_none());
    for item in reply["items"].as_array().unwrap() {
        assert!(item.get("gap").is_none());
    }
}

#[test]
fn empty_gap_lists_preserve_published_definition_bytes_and_digests() {
    let old = compile(&source()).unwrap();
    let mut empty = source();
    empty["operation_types"][0]["gap_codes"] = json!([]);
    empty["operation_types"][0]["steps"][0]["gap_codes"] = json!([]);
    let new = compile(&empty).unwrap();
    let a = &old.operation_types[0];
    let b = &new.operation_types[0];
    assert_eq!(a.operation_type.bytes, b.operation_type.bytes);
    assert_eq!(a.operation_type.digest, b.operation_type.digest);
    assert_eq!(a.step_types[0].bytes, b.step_types[0].bytes);
    assert_eq!(a.step_types[0].digest, b.step_types[0].digest);
    let stored: OperationType = serde_json::from_slice(&a.operation_type.bytes).unwrap();
    assert!(stored.gap_codes.is_empty());
}

#[test]
fn field_canonicalization_reaches_gap_selectors_with_their_inputs() {
    let mut source = coded();
    source["operation_types"][0]["steps"][0]["gap_codes"][0]["field"] = json!("  PARCEL  ");
    assert!(crate::definition::named_fields(&source).contains("  PARCEL  "));
    crate::definition::write_canonical_field_names(
        &mut source,
        &std::collections::BTreeMap::from([("parcel".to_owned(), "parcel".to_owned())]),
    );
    assert_eq!(view(&source, None)["uncoded"], 0);
}

#[test]
fn required_by_copies_carry_codes_without_counting_the_gap_again() {
    let source = coded();
    let mut all = compile(&source).unwrap();
    let compiled = all.operation_types.remove(0);
    let mut items = vec![
        json!({"kind":"act_blocked", "required_by":{"items":[
            {"kind":"requirement_unknown", "requirement":"clear"},
            {"kind":"requirement_unknown", "requirement":"other"}
        ]}}),
        json!({"kind":"requirement_unknown", "requirement":"clear"}),
        json!({"kind":"requirement_unknown", "requirement":"other"}),
    ];
    assert_eq!(
        crate::frontier::gap_codes::annotate(&compiled.definition, &HashMap::new(), &mut items),
        Some(1)
    );
    assert!(items[0].get("gap").is_none());
    assert_eq!(items[0]["required_by"]["items"][0], items[1]);
    assert_eq!(items[0]["required_by"]["items"][1], items[2]);
}

#[test]
fn gap_selectors_refuse_unknown_inputs_requirements_states_names_and_collisions() {
    let base = coded();
    let cases = [
        (
            "/operation_types/0/steps/0/gap_codes/0/field",
            json!("absent"),
            "unknown_input",
        ),
        (
            "/operation_types/0/steps/0/gap_codes/0/slot",
            json!("officer"),
            "unknown_input",
        ),
        (
            "/operation_types/0/gap_codes/0/requirement",
            json!("absent"),
            "unknown_requirement",
        ),
        (
            "/operation_types/0/gap_codes/0/state",
            json!("conflict"),
            "unsupported_gap_state",
        ),
        (
            "/operation_types/0/gap_codes/0/party",
            json!("absent"),
            "unknown_slot",
        ),
        (
            "/operation_types/0/gap_codes/0/code",
            json!("bad/code"),
            "invalid_name",
        ),
        (
            "/operation_types/0/gap_codes/1/party",
            json!("absent"),
            "duplicate_gap_code",
        ),
    ];
    for (path, value, expected) in cases {
        let mut input = base.clone();
        // The absent slot is deliberately added to the first input selector.
        input["operation_types"][0]["steps"][0]["gap_codes"][0]["slot"] = Value::Null;
        *input.pointer_mut(path).unwrap() = value;
        assert_eq!(compile(&input).unwrap_err().code, expected, "{path}");
    }
    for (list, selector) in [
        (
            "gap_codes",
            json!({"code":"OTHER", "requirement":"clear", "state":"unknown", "party":"officer"}),
        ),
        (
            "steps/0/gap_codes",
            json!({"code":"OTHER", "field":"parcel", "party":"officer"}),
        ),
    ] {
        let mut input = base.clone();
        input
            .pointer_mut(&format!("/operation_types/0/{list}"))
            .unwrap()
            .as_array_mut()
            .unwrap()
            .push(selector);
        assert_eq!(compile(&input).unwrap_err().code, "duplicate_gap_code");
    }
}

#[test]
fn pinned_step_codes_keep_their_party_and_cannot_be_overridden() {
    let mut source = coded();
    let mut step = source["operation_types"][0]["steps"][0].clone();
    step.as_object_mut().unwrap().remove("outcome");
    step["id"] = json!("issue");
    step["version"] = json!(1);
    source["step_types"] = json!([step]);
    source["operation_types"][0]["steps"] =
        json!([{"name":"issue", "step_type":{"id":"issue", "version":1}, "outcome":true}]);
    assert_eq!(view(&source, None)["uncoded"], 0);
    let mut bad = source.clone();
    bad["operation_types"][0]["steps"][0]["gap_codes"] =
        json!([{"code":"X", "field":"parcel", "party":"officer"}]);
    assert_eq!(compile(&bad).unwrap_err().code, "pinned_step_shape");
    let mut missing_party = source.clone();
    missing_party["step_types"][0]["gap_codes"][0]["party"] = json!("clerk");
    missing_party["step_types"][0]["gap_codes"][1]["party"] = json!("clerk");
    assert_eq!(compile(&missing_party).unwrap_err().code, "unknown_slot");
    source["operation_types"][0]["slots"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name":"owner"}));
    source["operation_types"][0]["gap_codes"][0]["code"] = json!("INPUT");
    source["operation_types"][0]["gap_codes"][0]["party"] = json!("owner");
    assert_eq!(compile(&source).unwrap_err().code, "duplicate_gap_code");
}

#[test]
fn supplied_input_matches_its_declared_field_and_slot() {
    let mut source = coded();
    source["operation_types"][0]["steps"].as_array_mut().unwrap().insert(0, json!({
        "name":"lookup", "by":"officer", "produces":[{"field":"registry parcel", "class":"read"}]
    }));
    source["operation_types"][0]["steps"][1]["supplies"] =
        json!([{"field":"registry parcel", "as":"parcel", "from":"lookup"}]);
    // Exercise the annotation on the renamed item directly; an unfinished producer blocks
    // its consumer before that consumer's missing inputs are emitted by the full frontier.
    let mut document = compile(&source).unwrap();
    let compiled = document.operation_types.remove(0);
    let step: StepType = serde_json::from_slice(&compiled.step_types[1].bytes).unwrap();
    let steps = HashMap::from([("issue".to_owned(), step)]);
    let mut items = vec![
        json!({"kind":"input_missing", "step":"issue", "field":"registry parcel", "as":"parcel"}),
    ];
    assert_eq!(
        crate::frontier::gap_codes::annotate(&compiled.definition, &steps, &mut items),
        Some(0)
    );
    assert_eq!(items[0]["gap"]["code"], "INPUT");
}

#[test]
fn variant_selection_excludes_input_gaps_and_keeps_requirement_codes() {
    let mut source = coded();
    source["operation_types"][0]["steps"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name":"common","by":"officer"}));
    source["operation_types"][0]["variants"] = json!([
        {"name":"local","when":[{"fact":{"field":"lien","equals":true}}],"steps":["issue"]}
    ]);
    for lien in [None, Some(false), Some(true)] {
        let reply = view(&source, lien);
        let items = reply["items"].as_array().unwrap();
        assert_eq!(reply["uncoded"], 0);
        let inputs: Vec<_> = items
            .iter()
            .filter(|item| item["kind"] == "input_missing")
            .collect();
        assert_eq!(inputs.len(), if lien == Some(true) { 2 } else { 0 });
        for input in inputs {
            assert_eq!(input["gap"]["code"], "INPUT");
        }
        let requirement: Vec<_> = items
            .iter()
            .filter(|item| item["requirement"] == "clear")
            .collect();
        assert!(!requirement.is_empty());
        assert!(requirement.iter().all(|item| item["gap"].is_object()));
        for item in items.iter().filter(|item| {
            item["kind"]
                .as_str()
                .is_some_and(|kind| kind.starts_with("variant_"))
        }) {
            assert!(item.get("gap").is_none());
        }
        for group in reply["groups"].as_array().unwrap() {
            for grouped in group["items"].as_array().unwrap() {
                assert!(items.contains(grouped));
            }
        }
    }
}
