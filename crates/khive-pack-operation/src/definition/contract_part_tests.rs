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

#[test]
fn unordered_fact_step_and_predecessor_declarations_keep_every_part_digest() {
    let (mut definition, mut step_types) = fixture();
    definition.conditions[0].holds = serde_json::from_value(json!([
        {"fact":{"field":"ready","present":true}},
        {"fact":{"field":"parcel","slot":"observer","present":true}},
        {"fact":{"field":"parcel","present":true}}
    ]))
    .unwrap();
    definition.facts.as_mut().unwrap().reverse();
    for name in ["stage", "review", "print", "gather"] {
        let mut step = definition.steps[0].clone();
        step.name = name.into();
        step.step_type.id = name.into();
        step.outcome = false;
        definition.steps.push(step);
        let mut body = step_types["issue"].clone();
        body.id = name.into();
        body.name = name.into();
        step_types.insert(name.into(), body);
    }
    definition.steps[0].after = vec!["review".into(), "gather".into()];
    definition.steps[0].derived_after = vec!["stage".into(), "print".into()];
    let before = parts(&definition, &step_types);
    for name in ["requirement:copy", "requirement:review"] {
        assert_eq!(
            before[name]["content"]["facts"],
            json!([
                {"field":"parcel","json_type":"string"},
                {"field":"parcel","slot":"observer","json_type":"string"},
                {"field":"ready","json_type":"boolean"}
            ])
        );
    }
    let steps = before["slot:office"]["content"]["steps"]
        .as_array()
        .unwrap();
    assert_eq!(
        steps
            .iter()
            .map(|step| step["name"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["gather", "issue", "print", "review", "stage"]
    );
    assert_eq!(steps[1]["after"], json!(["gather", "review"]));
    assert_eq!(steps[1]["derived_after"], json!(["print", "stage"]));

    for change in ["facts", "steps", "after", "derived_after"] {
        let mut reordered = definition.clone();
        match change {
            "facts" => reordered.facts.as_mut().unwrap().reverse(),
            "steps" => reordered.steps.reverse(),
            "after" => reordered.steps[0].after.reverse(),
            "derived_after" => reordered.steps[0].derived_after.reverse(),
            _ => unreachable!(),
        }
        // Compare the complete part projection, including every digest and
        // preimage, so sorting cannot discard a declaration or its contents.
        assert_eq!(parts(&reordered, &step_types), before, "{change}");
    }
}

#[test]
fn rule_alternative_and_conjunction_order_remain_part_content() {
    let (mut definition, step_types) = fixture();
    definition.rules = serde_json::from_value(json!([
        {"step":"issue","action":"activate","status":"active",
         "when":[
            [{"fact":{"field":"ready","present":true}},
             {"fact":{"field":"parcel","present":true}}],
            [{"condition":{"name":"has-parcel"}}]
         ],
         "unless":[
            [{"fact":{"field":"ready","present":false}},
             {"fact":{"field":"parcel","present":false}}],
            [{"fact":{"field":"parcel","slot":"observer","present":false}}]
         ]},
        {"step":"issue","action":"skip","status":"active",
         "when":[[{"fact":{"field":"ready","present":false}}]],"unless":[]}
    ]))
    .unwrap();
    let before = parts(&definition, &step_types);
    for change in ["rules", "when", "when_terms", "unless", "unless_terms"] {
        let mut reordered = definition.clone();
        match change {
            "rules" => reordered.rules.swap(0, 1),
            "when" => reordered.rules[0].when.reverse(),
            "when_terms" => reordered.rules[0].when[0].reverse(),
            "unless" => reordered.rules[0].unless.reverse(),
            "unless_terms" => reordered.rules[0].unless[0].reverse(),
            _ => unreachable!(),
        }
        assert_eq!(
            changed_parts(&before, &parts(&reordered, &step_types)),
            ["slot:office"],
            "{change} must keep its semantic order"
        );
    }
}

fn dependency_fixture() -> (OperationType, BTreeMap<String, StepType>) {
    let (mut definition, mut step_types) = fixture();
    for (name, slot) in [
        ("V", "maker"),
        ("W", "clerk"),
        ("C", "carrier"),
        ("D", "other"),
    ] {
        definition.slots.push(
            serde_json::from_value(json!({
                "name":slot,"repeats":false,"required":true
            }))
            .unwrap(),
        );
        let mut step = definition.steps[0].clone();
        step.name = name.into();
        step.step_type.id = name.into();
        step.outcome = false;
        definition.steps.push(step);
        let mut body = step_types["issue"].clone();
        body.id = name.into();
        body.name = name.into();
        body.by = slot.into();
        step_types.insert(name.into(), body);
    }
    for step in &mut definition.steps {
        if matches!(step.name.as_str(), "W" | "C") {
            step.after = vec!["V".into()];
        }
    }
    definition.variants = serde_json::from_value(json!([
        {"name":"B","when":[{"fact":{"field":"ready","present":false}}],"steps":["W"]},
        {"name":"A","when":[{"condition":{"name":"can-issue"}}],"steps":["V"]},
        {"name":"Later","when":[{"fact":{"field":"parcel","present":true}}],"steps":["D"]}
    ]))
    .unwrap();
    (definition, step_types)
}

fn projected_step<'a>(parts: &'a BTreeMap<String, Value>, slot: &str, name: &str) -> &'a Value {
    parts[&format!("slot:{slot}")]["content"]["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|step| step["name"] == name)
        .unwrap()
}

#[test]
fn required_defined_by_and_supply_content_change_only_the_performing_slot() {
    let (definition, step_types) = dependency_fixture();
    let before = parts(&definition, &step_types);
    assert_eq!(before["slot:clerk"]["content"]["slot"]["required"], true);
    assert_eq!(
        before["slot:clerk"]["content"]["slot"]["defined_by"],
        Value::Null
    );
    for member in ["required", "defined_by"] {
        let mut changed = definition.clone();
        let slot = changed
            .slots
            .iter_mut()
            .find(|slot| slot.name == "clerk")
            .unwrap();
        if member == "required" {
            slot.required = false;
        } else {
            slot.defined_by =
                Some(serde_json::from_value(json!({"relation":"owns","slot":"observer"})).unwrap());
        }
        assert_eq!(
            changed_parts(&before, &parts(&changed, &step_types)),
            ["slot:clerk"],
            "{member}"
        );
    }
    let mut supplied = definition;
    supplied
        .steps
        .iter_mut()
        .find(|step| step.name == "W")
        .unwrap()
        .supplies =
        serde_json::from_value(json!([{"from":"V","field":"parcel","as":"detail"}])).unwrap();
    let with_supply = parts(&supplied, &step_types);
    assert_eq!(changed_parts(&before, &with_supply), ["slot:clerk"]);
    for member in ["from", "field", "as"] {
        let mut changed = supplied.clone();
        let supply = &mut changed
            .steps
            .iter_mut()
            .find(|step| step.name == "W")
            .unwrap()
            .supplies[0];
        match member {
            "from" => supply.from = "D".into(),
            "field" => supply.field = "ready".into(),
            "as" => supply.as_field = "alternative".into(),
            _ => unreachable!(),
        }
        assert_eq!(
            changed_parts(&with_supply, &parts(&changed, &step_types)),
            ["slot:clerk"],
            "{member}"
        );
    }
}

#[test]
fn variant_prefix_and_common_predecessor_dependencies_cover_selection() {
    let (definition, step_types) = dependency_fixture();
    let before = parts(&definition, &step_types);
    assert_eq!(
        projected_step(&before, "maker", "V")["variants"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        projected_step(&before, "carrier", "C")["variants"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    assert_eq!(
        projected_step(&before, "office", "issue")["variants"],
        json!([])
    );
    let mut earlier = definition.clone();
    earlier.variants[0].when =
        serde_json::from_value(json!([{"fact":{"field":"ready","present":true}}])).unwrap();
    let after = parts(&earlier, &step_types);
    assert_ne!(
        before["slot:maker"]["digest"],
        after["slot:maker"]["digest"]
    );
    assert_ne!(
        before["slot:carrier"]["digest"],
        after["slot:carrier"]["digest"]
    );
    assert_eq!(before["slot:office"], after["slot:office"]);

    let mut later = definition.clone();
    later.variants[2].when =
        serde_json::from_value(json!([{"fact":{"field":"parcel","present":false}}])).unwrap();
    let after = parts(&later, &step_types);
    assert_eq!(before["slot:maker"], after["slot:maker"]);
    assert_eq!(before["slot:clerk"], after["slot:clerk"]);
    assert_ne!(
        before["slot:carrier"]["digest"],
        after["slot:carrier"]["digest"]
    );

    // A last owner later in the list extends the prefix, even when V was named earlier.
    later.variants[2].steps.push("V".into());
    assert_eq!(
        projected_step(&parts(&later, &step_types), "maker", "V")["variants"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    // The prefix carries earlier variants' step names as well as their conditions.
    let mut membership = definition;
    membership.variants[0].steps.push("D".into());
    assert_ne!(
        before["slot:maker"]["digest"],
        parts(&membership, &step_types)["slot:maker"]["digest"]
    );
}

#[test]
fn a_later_variants_predecessor_membership_covers_both_directions_and_derived_edges() {
    for derived in [false, true] {
        let (mut definition, step_types) = dependency_fixture();
        if derived {
            let w = definition
                .steps
                .iter_mut()
                .find(|step| step.name == "W")
                .unwrap();
            w.derived_after = std::mem::take(&mut w.after);
        }
        let before = parts(&definition, &step_types);
        let w = projected_step(&before, "clerk", "W");
        assert_eq!(w["variants"].as_array().unwrap().len(), 1);
        assert_eq!(
            w["variant_predecessors"],
            json!([{"step":"V","variants":["A"]}])
        );
        definition.variants[1].steps.clear();
        let common = parts(&definition, &step_types);
        assert_eq!(
            w["variants"],
            projected_step(&common, "clerk", "W")["variants"]
        );
        assert_eq!(
            projected_step(&common, "clerk", "W")["variant_predecessors"],
            json!([])
        );
        assert_ne!(
            before["slot:clerk"]["digest"],
            common["slot:clerk"]["digest"]
        );
        definition.variants[1].steps.push("V".into());
        let named_again = parts(&definition, &step_types);
        assert_ne!(
            common["slot:clerk"]["digest"],
            named_again["slot:clerk"]["digest"]
        );
        assert_eq!(before, named_again);
    }
}

#[test]
fn rules_and_carried_variants_include_the_field_declarations_their_conditions_read() {
    let (mut definition, step_types) = fixture();
    definition.rules = serde_json::from_value(json!([
        {"step":"issue","action":"activate","status":"active",
         "when":[[{"fact":{"field":"parcel","slot":"observer","present":true}}]],"unless":[]}
    ]))
    .unwrap();
    let before = parts(&definition, &step_types);
    assert_eq!(
        projected_step(&before, "office", "issue")["facts"],
        json!([
            {"field":"parcel","slot":"observer","json_type":"string"},
            {"field":"ready","json_type":"boolean"}
        ])
    );
    for index in [1, 2] {
        let mut changed = definition.clone();
        changed.facts.as_mut().unwrap()[index].json_type = JsonType::Number;
        assert_eq!(
            changed_parts(&before, &parts(&changed, &step_types)),
            ["slot:office"]
        );
    }
    // The global parcel declaration is a different subject, read only by the requirements.
    definition.facts.as_mut().unwrap()[0].json_type = JsonType::Number;
    assert_eq!(
        changed_parts(&before, &parts(&definition, &step_types)),
        ["requirement:copy", "requirement:review"]
    );
}

#[test]
fn a_nonperforming_resolvers_own_fields_are_covered_only_by_its_requirement() {
    let (mut definition, step_types) = fixture();
    definition.requirements[0].resolved_by = "observer".into();
    let before = parts(&definition, &step_types);
    assert!(!before.contains_key("slot:observer"));
    assert_eq!(
        before["requirement:review"]["content"]["slots"],
        json!([{
            "name":"observer", "definition":{
                "role":null,"qualifier":null,"kind":null,"repeats":false,"required":false,
                "defined_by":null,"issuer_classes":null
            }
        }])
    );
    assert_eq!(before["requirement:copy"]["content"]["slots"], json!([]));
    for member in [
        "role",
        "qualifier",
        "kind",
        "repeats",
        "required",
        "defined_by",
        "issuer_classes",
    ] {
        let mut changed = definition.clone();
        let slot = changed
            .slots
            .iter_mut()
            .find(|slot| slot.name == "observer")
            .unwrap();
        match member {
            "role" => slot.role = Some("reviewer".into()),
            "qualifier" => slot.qualifier = Some("independent".into()),
            "kind" => slot.kind = Some("party".into()),
            "repeats" => slot.repeats = true,
            "required" => slot.required = true,
            "defined_by" => {
                slot.defined_by = Some(
                    serde_json::from_value(json!({"relation":"owns","slot":"office"})).unwrap(),
                )
            }
            "issuer_classes" => slot.issuer_classes = Some(vec!["public".into()]),
            _ => unreachable!(),
        }
        assert_eq!(
            changed_parts(&before, &parts(&changed, &step_types)),
            ["requirement:review"],
            "{member}"
        );
    }
    // A performing slot has its own part and is never embedded into the requirement.
    definition.slots[0].required = false;
    assert_eq!(
        changed_parts(&before, &parts(&definition, &step_types)),
        ["slot:office"]
    );
}

#[test]
fn requirement_slots_include_per_and_nested_fact_observation_check_subjects_once_by_name() {
    let (mut definition, step_types) = fixture();
    definition.status_words = vec!["received".into(), "yes".into()];
    definition.checks =
        serde_json::from_value(json!([{"name":"valid","results":["yes"]}])).unwrap();
    for name in ["z-per", "b-observed", "a-checked"] {
        definition.slots.push(
            serde_json::from_value(json!({
                "name":name,"required":false,"repeats":name == "z-per"
            }))
            .unwrap(),
        );
    }
    definition.requirements[0].per = Some("z-per".into());
    definition.requirements[0].holds = serde_json::from_value(json!([
        {"condition":{"name":"subjects"}}
    ]))
    .unwrap();
    definition.conditions.push(
        serde_json::from_value(json!({
            "name":"subjects","holds":[
                {"condition":{"name":"nested-subjects"}},
                {"observation":{"word":"received","slot":"b-observed"}},
                {"check":{"name":"valid","slot":"a-checked","result":"yes"}}
            ]
        }))
        .unwrap(),
    );
    definition.conditions.push(
        serde_json::from_value(json!({
            "name":"nested-subjects","holds":[
                {"fact":{"field":"parcel","slot":"observer","present":true}},
                {"fact":{"field":"parcel","slot":"observer","present":false}}
            ]
        }))
        .unwrap(),
    );
    let before = parts(&definition, &step_types);
    let slots = before["requirement:review"]["content"]["slots"]
        .as_array()
        .unwrap();
    assert_eq!(
        slots
            .iter()
            .map(|slot| slot["name"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["a-checked", "b-observed", "observer", "z-per"]
    );
    for name in ["z-per", "b-observed", "a-checked", "observer"] {
        let mut changed = definition.clone();
        changed
            .slots
            .iter_mut()
            .find(|slot| slot.name == name)
            .unwrap()
            .required = true;
        assert_eq!(
            changed_parts(&before, &parts(&changed, &step_types)),
            ["requirement:review"],
            "{name}"
        );
    }
    definition.slots.reverse();
    assert_eq!(parts(&definition, &step_types), before);
}

#[test]
fn requirement_slots_include_direct_and_nested_observation_producers() {
    for nested in [false, true] {
        let (mut definition, step_types) = fixture();
        let observation = json!({"observation":{"word":"received","by":"observer"}});
        if nested {
            definition.requirements[0].holds =
                serde_json::from_value(json!([{"condition":{"name":"outer"}}])).unwrap();
            definition.conditions.push(
                serde_json::from_value(json!({
                    "name":"outer","holds":[{"condition":{"name":"inner"}}]
                }))
                .unwrap(),
            );
            definition.conditions.push(
                serde_json::from_value(json!({"name":"inner","holds":[observation]})).unwrap(),
            );
        } else {
            definition.requirements[0].holds =
                serde_json::from_value(json!([observation])).unwrap();
        }
        let before = parts(&definition, &step_types);
        assert_eq!(
            before["requirement:review"]["content"]["slots"][0]["name"],
            "observer"
        );
        for member in ["role", "kind", "defined_by"] {
            let mut changed = definition.clone();
            let slot = changed
                .slots
                .iter_mut()
                .find(|slot| slot.name == "observer")
                .unwrap();
            match member {
                "role" => slot.role = Some("inspector".into()),
                "kind" => slot.kind = Some("party".into()),
                "defined_by" => {
                    slot.defined_by = Some(
                        serde_json::from_value(json!({"relation":"owns","slot":"office"})).unwrap(),
                    )
                }
                _ => unreachable!(),
            }
            assert_eq!(
                changed_parts(&before, &parts(&changed, &step_types)),
                ["requirement:review"],
                "nested={nested}, {member}"
            );
        }
    }
}

#[test]
fn observation_without_producer_keeps_its_requirement_preimage_and_digest() {
    let (mut definition, step_types) = fixture();
    definition.requirements[0].holds =
        serde_json::from_value(json!([{"observation":{"word":"received"}}])).unwrap();
    let projected = parts(&definition, &step_types);
    let content = json!({
        "requirement": {
            "level":"hard", "resolved_by":"office",
            "holds":[{"observation":{"word":"received"}}]
        },
        "slots":[], "facts":[], "conditions":{}
    });
    let bytes = canonical_json(&json!({"part":"requirement:review", "content":content})).unwrap();
    assert_eq!(projected["requirement:review"]["content"], content);
    assert_eq!(
        projected["requirement:review"]["digest"],
        digest(bytes.as_bytes())
    );

    definition.slots[1].role = Some("inspector".into());
    assert!(changed_parts(&projected, &parts(&definition, &step_types)).is_empty());
}

#[test]
fn every_unordered_carried_array_has_a_stable_complete_preimage() {
    let (mut definition, step_types) = dependency_fixture();
    definition.variants[0].steps.push("D".into());
    definition.variants[1].steps.push("D".into());
    let w = definition
        .steps
        .iter_mut()
        .find(|step| step.name == "W")
        .unwrap();
    w.after = vec!["V".into(), "D".into()];
    w.derived_after = vec!["V".into(), "issue".into()];
    w.supplies = serde_json::from_value(json!([
        {"from":"V","field":"z","as":"b"},
        {"from":"V","field":"a","as":"z"},
        {"from":"D","field":"z","as":"a"},
        {"from":"V","field":"z","as":"a"}
    ]))
    .unwrap();
    definition.facts.as_mut().unwrap()[2].after = Some(vec!["V".into(), "D".into()]);
    definition.rules = serde_json::from_value(json!([
        {"step":"W","action":"activate","status":"active","unless":[],
         "when":[[{"fact":{"field":"parcel","slot":"observer","present":true}},
                  {"fact":{"field":"parcel","present":true}}]]}
    ]))
    .unwrap();
    let before = parts(&definition, &step_types);
    let w = projected_step(&before, "clerk", "W");
    assert_eq!(w["after"], json!(["D", "V"]));
    assert_eq!(w["derived_after"], json!(["V", "issue"]));
    assert_eq!(
        w["supplies"],
        json!([
            {"from":"D","field":"z","as":"a"},
            {"from":"V","field":"a","as":"z"},
            {"from":"V","field":"z","as":"a"},
            {"from":"V","field":"z","as":"b"}
        ])
    );
    assert_eq!(w["variants"][0]["steps"], json!(["D", "W"]));
    assert_eq!(
        w["variant_predecessors"],
        json!([
            {"step":"D","variants":["A","B","Later"]},
            {"step":"V","variants":["A"]}
        ])
    );
    assert_eq!(
        w["facts"],
        json!([
            {"field":"parcel","json_type":"string"},
            {"field":"parcel","slot":"observer","json_type":"string"},
            {"field":"ready","json_type":"boolean","after":["D","V"]}
        ])
    );
    for change in [
        "facts",
        "fact_after",
        "steps",
        "after",
        "derived_after",
        "supplies",
        "variant_steps",
        "conditions",
    ] {
        let mut reordered = definition.clone();
        match change {
            "facts" => reordered.facts.as_mut().unwrap().reverse(),
            "fact_after" => reordered.facts.as_mut().unwrap()[2]
                .after
                .as_mut()
                .unwrap()
                .reverse(),
            "steps" => reordered.steps.reverse(),
            "after" => reordered
                .steps
                .iter_mut()
                .find(|step| step.name == "W")
                .unwrap()
                .after
                .reverse(),
            "derived_after" => reordered
                .steps
                .iter_mut()
                .find(|step| step.name == "W")
                .unwrap()
                .derived_after
                .reverse(),
            "supplies" => reordered
                .steps
                .iter_mut()
                .find(|step| step.name == "W")
                .unwrap()
                .supplies
                .reverse(),
            "variant_steps" => {
                for variant in &mut reordered.variants {
                    variant.steps.reverse();
                }
            }
            "conditions" => reordered.conditions.reverse(),
            _ => unreachable!(),
        }
        assert_eq!(parts(&reordered, &step_types), before, "{change}");
    }
    // Normalization must not reorder or mutate the published definition itself.
    assert_eq!(
        definition.facts.as_ref().unwrap()[2].after,
        Some(vec!["V".into(), "D".into()])
    );
}

#[test]
fn global_rule_indices_are_not_content_but_each_steps_rule_order_is() {
    let (mut definition, step_types) = dependency_fixture();
    definition.rules = serde_json::from_value(json!([
        {"step":"W","action":"activate","status":"active","unless":[],
         "when":[[{"fact":{"field":"ready","present":true}}]]},
        {"step":"C","action":"skip","status":"active","unless":[],
         "when":[[{"fact":{"field":"parcel","present":false}}]]},
        {"step":"W","action":"skip","status":"active","unless":[],
         "when":[[{"fact":{"field":"ready","present":false}}]]}
    ]))
    .unwrap();
    let before = parts(&definition, &step_types);
    assert!(projected_step(&before, "clerk", "W")["rules"]
        .as_array()
        .unwrap()
        .iter()
        .all(|rule| rule.get("index").is_none()));
    let mut interleaved = definition.clone();
    interleaved.rules.swap(0, 1);
    assert_eq!(parts(&interleaved, &step_types), before);
    let mut inserted = definition.clone();
    let mut other = inserted.rules[1].clone();
    other.step = "D".into();
    inserted.rules.insert(0, other);
    assert_eq!(
        changed_parts(&before, &parts(&inserted, &step_types)),
        ["slot:other"]
    );
    definition.rules.swap(0, 2);
    assert_eq!(
        changed_parts(&before, &parts(&definition, &step_types)),
        ["slot:clerk"]
    );
}
