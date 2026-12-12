use super::*;
use crate::definition::{compile_document, Available};
use serde_json::json;

fn definition() -> OperationType {
    compile_document(
        &json!({"operation_types":[{
            "id":"budget","version":1,"slots":[{"name":"actor"}],
            "steps":[{"name":"done","by":"actor","outcome":true}]
        }]}),
        &Available::new(),
    )
    .unwrap()
    .operation_types
    .remove(0)
    .definition
}

fn acts(count: usize) -> Vec<Applied> {
    (0..count)
        .map(|index| Applied {
            sequence: index as i64 + 1,
            observed_us: index as i64,
            key: index.to_string(),
            recorded_by: None,
            payload: Payload::Act {
                step: Some("done".into()),
                steps: Vec::new(),
                identity: None,
                placed: None,
                document: None,
                document_type: None,
            },
        })
        .collect()
}

#[test]
fn exact_work_bound_and_arithmetic_overflow_refuse_without_partial_measure() {
    assert!(bounded(Some(MAX_WORK)).is_ok());
    assert!(bounded(Some(MAX_WORK + 1))
        .unwrap_err()
        .contains("work limit exceeded"));
    assert!(bounded(usize::MAX.checked_mul(2)).is_err());
}

#[test]
fn real_prefixes_cross_the_bound_and_definition_complexity_counts() {
    let mut definition = definition();
    // Weight 2: two complete reads plus each act's strict prefix.
    assert!(check_work(&definition, &acts(998), false).is_ok());
    assert!(check_work(&definition, &acts(999), false).is_err());
    // Adding a step raises the actual replay work even with the same history.
    let mut other = definition.steps[0].clone();
    other.name = "another".into();
    definition.steps.push(other);
    assert!(check_work(&definition, &acts(998), false).is_err());
}

#[test]
fn variant_selection_charges_its_additional_common_history_prefix_pass() {
    let mut definition = compile_document(
        &json!({"operation_types":[{
            "id":"variant-budget","version":1,"slots":[{"name":"actor"}],
            "steps":[
                {"name":"done","by":"actor","outcome":true},
                {"name":"town","by":"actor"},
                {"name":"county","by":"actor"}
            ],
            "variants":[
                {"name":"town","when":[],"steps":["town"]},
                {"name":"county","when":[],"steps":["county"]}
            ]
        }]}),
        &Available::new(),
    )
    .unwrap()
    .operation_types
    .remove(0)
    .definition;
    // Weight 4: (2*n + 2*(0 + ... + n-1))*4 is 998000 at n=499,
    // and 1002000 at n=500. Neither path evaluates or truncates a partial history.
    assert!(check_work(&definition, &acts(499), false).is_ok());
    assert!(check_work(&definition, &acts(500), false)
        .unwrap_err()
        .contains("work limit exceeded"));
    // Recorded placement adds a third prefix pass for each act.
    assert!(check_work(&definition, &acts(408), true).is_ok());
    assert!(check_work(&definition, &acts(409), true)
        .unwrap_err()
        .contains("work limit exceeded"));
    definition.variants.clear();
    assert!(check_work(&definition, &acts(500), false).is_ok());
    assert!(check_work(&definition, &acts(500), true).is_ok());
}
