use super::*;
use crate::definition::JsonType;

fn fixture() -> (OperationType, BTreeMap<String, StepType>) {
    let definition = serde_json::from_value(json!({
        "kind": "operation_type", "id": "permit", "version": 1,
        "slots": [
            {"name": "office", "repeats": false, "required": true},
            {"name": "observer", "repeats": false, "required": false}
        ],
        "steps": [{
            "name": "issue",
            "step_type": {"id": "issue", "version": 1, "digest": "first-pin"},
            "after": [], "outcome": true
        }],
        "rules": [],
        "requirements": [
            {"name": "review", "level": "hard", "resolved_by": "office",
             "holds": [{"condition": {"name": "has-parcel"}}]},
            {"name": "copy", "level": "hard", "resolved_by": "office",
             "holds": [{"condition": {"name": "has-parcel"}}]}
        ],
        "conditions": [
            {"name": "has-parcel", "holds": [{"fact": {"field": "parcel", "present": true}}]},
            {"name": "can-issue", "holds": [{"fact": {"field": "ready", "present": true}}]}
        ],
        "facts": [
            {"field": "parcel", "json_type": "string"},
            {"field": "parcel", "slot": "observer", "json_type": "string"},
            {"field": "ready", "json_type": "boolean"}
        ],
        "variants": [
            {"name": "other", "when": [{"fact": {"field": "ready", "present": false}}], "steps": []},
            {"name": "selected", "when": [{"condition": {"name": "can-issue"}}], "steps": ["issue"]}
        ]
    }))
    .unwrap();
    let issue = serde_json::from_value(json!({
        "kind": "step_type", "id": "issue", "version": 1,
        "name": "issue", "act": "issue-permit", "by": "office"
    }))
    .unwrap();
    (definition, BTreeMap::from([("issue".into(), issue)]))
}

fn parts(
    definition: &OperationType,
    step_types: &BTreeMap<String, StepType>,
) -> BTreeMap<String, Value> {
    project(definition, step_types)
        .unwrap()
        .into_iter()
        .map(|part| (part["part"].as_str().unwrap().to_owned(), part))
        .collect()
}

fn changed_parts(before: &BTreeMap<String, Value>, after: &BTreeMap<String, Value>) -> Vec<String> {
    before
        .iter()
        .filter(|(name, row)| row["digest"] != after[*name]["digest"])
        .map(|(name, _)| name.clone())
        .collect()
}

#[test]
fn name_is_part_of_the_digest_and_only_referenced_fact_declarations_enter_requirements() {
    let (mut definition, step_types) = fixture();
    let before = parts(&definition, &step_types);
    assert_eq!(
        before.keys().map(String::as_str).collect::<Vec<_>>(),
        [
            "outcome",
            "requirement:copy",
            "requirement:review",
            "slot:office"
        ]
    );
    assert_eq!(
        before["requirement:review"]["content"],
        before["requirement:copy"]["content"]
    );
    assert_ne!(
        before["requirement:review"]["digest"],
        before["requirement:copy"]["digest"]
    );
    let facts = definition.facts.as_mut().unwrap();
    facts[1].json_type = JsonType::Number;
    assert!(changed_parts(&before, &parts(&definition, &step_types)).is_empty());
    definition.facts.as_mut().unwrap()[0].json_type = JsonType::Number;
    assert_eq!(
        changed_parts(&before, &parts(&definition, &step_types)),
        ["requirement:copy", "requirement:review"]
    );
}

#[test]
fn version_pins_and_approving_roles_leave_digests_stable() {
    let (mut definition, mut step_types) = fixture();
    let before = parts(&definition, &step_types);
    assert!(before.values().all(|part| part["approvers"] == json!([])));
    definition.version += 1;
    definition.steps[0].step_type.id = "moved".into();
    definition.steps[0].step_type.version += 1;
    definition.steps[0].step_type.digest = "new-pin".into();
    let issue = step_types.get_mut("issue").unwrap();
    issue.id = "moved".into();
    issue.version += 1;
    definition.approvers = Some(
        before
            .keys()
            .map(|name| (name.clone(), vec!["reviewer".into()]))
            .collect(),
    );
    let after = parts(&definition, &step_types);
    assert!(changed_parts(&before, &after).is_empty());
    assert!(after
        .values()
        .all(|part| part["approvers"] == json!(["reviewer"])));
}

#[test]
fn named_variant_condition_or_position_changes_only_its_slot_part() {
    let (mut definition, step_types) = fixture();
    let before = parts(&definition, &step_types);
    definition.variants.swap(0, 1);
    assert_eq!(
        changed_parts(&before, &parts(&definition, &step_types)),
        ["slot:office"]
    );
    definition.variants.swap(0, 1);
    definition.conditions[1].holds =
        serde_json::from_value(json!([{"fact":{"field":"ready","present":false}}])).unwrap();
    assert_eq!(
        changed_parts(&before, &parts(&definition, &step_types)),
        ["slot:office"]
    );
}

#[test]
fn approver_shape_refuses_unknown_parts_before_missing_and_names_empty_parts() {
    let (mut definition, step_types) = fixture();
    definition.approvers = Some(BTreeMap::from([(
        "requirements".into(),
        vec!["reviewer".into()],
    )]));
    let unknown = project(&definition, &step_types).unwrap_err();
    assert_eq!(unknown.code, "approver_part_unknown");
    assert!(unknown.message.contains("requirements"));

    definition.approvers = Some(BTreeMap::from([
        ("outcome".into(), vec!["reviewer".into()]),
        ("requirement:copy".into(), vec!["reviewer".into()]),
        ("requirement:review".into(), vec![]),
        ("slot:office".into(), vec!["reviewer".into()]),
    ]));
    let missing = project(&definition, &step_types).unwrap_err();
    assert_eq!(missing.code, "approver_part_missing");
    assert!(missing.message.contains("requirement:review"));
}
