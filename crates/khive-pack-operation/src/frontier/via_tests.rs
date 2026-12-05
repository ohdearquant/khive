use super::*;
use crate::definition::{compile_document, Available};

fn document() -> Value {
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

fn bindings(office: bool) -> Vec<Value> {
    let mut records = vec![
        json!({"kind":"binding","slot":"applicant","identity":{"kind":"person","key":"a1"}}),
        json!({"kind":"binding","slot":"applicant","identity":{"kind":"person","key":"a2"}}),
    ];
    if office {
        records.push(
            json!({"kind":"binding","slot":"office","identity":{"kind":"office","key":"registry"}}),
        );
    }
    records
}

fn view(source: &Value, records: &[Value], grouping: GroupBy) -> Value {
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
        .enumerate()
        .map(|(i, payload)| Applied {
            sequence: i as i64 + 1,
            observed_us: i as i64 + 1,
            key: format!("r{i}"),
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
        grouping,
        100,
    )
    .unwrap()
}

fn carrier() -> Value {
    json!({"slot":"office","identity":{"kind":"office","key":"registry"}})
}

#[test]
fn via_groups_each_owed_blocked_and_missing_input_under_its_carrier() {
    for kind in ["act_owed", "act_blocked", "input_missing"] {
        let mut source = document();
        let mut records = bindings(true);
        if kind == "input_missing" {
            source["operation_types"][0]["steps"][0]["requires"] =
                json!([{"field":"signature date","value_type":"date"}]);
        }
        if kind == "act_blocked" {
            source["operation_types"][0]["rules"] = json!([{
                "step":"sign", "action":"hold", "owner":"reviewer", "when":[[{"fact":{"field":"paused","equals":true}}]]
            }]);
            records.push(json!({"kind":"fact","field":"paused","value":true}));
        }
        let supplier = view(&source, &records, GroupBy::Supplier);
        let via = view(&source, &records, GroupBy::Via);
        assert_eq!(via["items"], supplier["items"]);
        let sign: Vec<_> = via["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|item| item["step"] == "sign")
            .collect();
        assert_eq!(sign.len(), 2);
        for item in &sign {
            assert_eq!(item["via"], carrier());
            assert_eq!(item["supplier"]["slot"], "applicant");
            assert_eq!(item["kind"], kind);
        }
        let groups = via["groups"].as_array().unwrap();
        let carried = groups
            .iter()
            .find(|group| group["supplier"] == carrier())
            .unwrap();
        assert_eq!(carried["items"].as_array().unwrap().len(), sign.len());
        for group in groups.iter().filter(|group| group["supplier"] != carrier()) {
            assert!(group["items"]
                .as_array()
                .unwrap()
                .iter()
                .all(|item| item["step"] != "sign"));
        }
        for group in supplier["groups"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|group| {
                group["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|item| item["step"] == "sign")
            })
        {
            if kind == "act_blocked" {
                assert_eq!(group["supplier"], json!({"owner":"reviewer"}));
            } else {
                assert_eq!(group["supplier"]["slot"], "applicant");
            }
        }
        let by = view(&source, &records, GroupBy::By);
        assert_eq!(
            by["groups"].as_array().unwrap().len(),
            if kind == "act_blocked" { 2 } else { 1 }
        );
        assert!(by["groups"]
            .as_array()
            .unwrap()
            .iter()
            .any(|group| group["supplier"] == json!({"slot":"applicant"})));
    }
}

#[test]
fn an_unbound_carrier_has_a_slot_without_an_identity() {
    let reply = view(&document(), &bindings(false), GroupBy::Via);
    let carrier = json!({"slot":"office"});
    for item in reply["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["step"] == "sign")
    {
        assert_eq!(item["via"], carrier);
    }
    let groups = reply["groups"].as_array().unwrap();
    assert!(groups.iter().any(|group| group["supplier"] == carrier));
    assert!(groups
        .iter()
        .any(|group| group["supplier"] == json!({"opener":"preparer"})));
}

#[test]
fn steps_without_via_keep_the_existing_supplier_grouping() {
    let mut source = document();
    source["operation_types"][0]["steps"][0]
        .as_object_mut()
        .unwrap()
        .remove("via");
    let supplier = view(&source, &bindings(true), GroupBy::Supplier);
    assert_eq!(view(&source, &bindings(true), GroupBy::Via), supplier);
    assert!(supplier["items"]
        .as_array()
        .unwrap()
        .iter()
        .all(|item| item.get("via").is_none()));
}
