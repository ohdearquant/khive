use super::super::*;
use serde_json::json;

fn source() -> Value {
    json!({"id":"permit", "version":1,
        "slots":[{"name":"municipality"},{"name":"applicant","repeats":true}],
        "steps":[{"name":"common","by":"municipality","outcome":true},{"name":"local","by":"municipality"}],
        "variants":[{"name":"town","when":[{"fact":{"field":"town","slot":"municipality","equals":"A"}}],"steps":["local"]}]
    })
}

fn compile(source: Value) -> Result<Compiled, Refusal> {
    compile_document(&json!({"operation_types":[source]}), &Available::new())
        .map(|mut document| document.operation_types.remove(0))
}

#[test]
fn variants_keep_declaration_order_shared_steps_and_empty_variant_steps() {
    let mut source = source();
    let mut second = source["variants"][0].clone();
    second["name"] = json!("other");
    source["variants"].as_array_mut().unwrap().push(second);
    source["variants"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name":"common_only","when":[],"steps":[]}));
    let compiled = compile(source).unwrap();
    assert_eq!(
        compiled
            .definition
            .variants
            .iter()
            .map(|v| v.name.as_str())
            .collect::<Vec<_>>(),
        ["town", "other", "common_only"]
    );
    assert_eq!(compiled.definition.variants[0].steps, ["local"]);
    assert_eq!(compiled.definition.variants[1].steps, ["local"]);
    assert!(compiled.definition.variants[2].steps.is_empty());
}

#[test]
fn variants_refuse_duplicate_unknown_steps_bad_names_alternatives_and_repeating_terms() {
    let good = source()["variants"][0].clone();
    let cases = [
        (json!([good, good]), "duplicate_variant"),
        (
            json!([{"name":"bad/name","when":[],"steps":[]}]),
            "invalid_name",
        ),
        (
            json!([{"name":"town","when":[],"steps":["missing"]}]),
            "unknown_step",
        ),
        (
            json!([{"name":"town","when":[[{"fact":{"field":"town","equals":"A"}}]],"steps":[]}]),
            "invalid_term",
        ),
        (
            json!([{"name":"town","when":[{"fact":{"field":"town","slot":"applicant","equals":"A"}}],"steps":[]}]),
            "fact_term_outside_expansion",
        ),
    ];
    for (variants, code) in cases {
        let mut source = source();
        source["variants"] = variants;
        assert_eq!(compile(source).unwrap_err().code, code);
    }
}

#[test]
fn a_slot_term_may_name_a_repeating_slot_wherever_a_term_is_read() {
    let mut source = source();
    let joined = json!({"slot":{"name":"applicant","bound":true}});
    source["conditions"] = json!([{"name":"joined","holds":[joined.clone()]}]);
    source["variants"][0]["when"] = json!([{"condition":{"name":"joined"}}]);
    source["variants"].as_array_mut().unwrap().push(
        json!({"name":"alone","when":[{"slot":{"name":"applicant","bound":false}}],"steps":[]}),
    );
    source["rules"] = json!([{"step":"local","action":"activate","when":[[joined.clone()]]}]);
    source["requirements"] =
        json!([{"name":"someone","level":"hard","resolved_by":"municipality","holds":[joined]}]);
    let compiled = compile(source).unwrap();
    assert_eq!(
        compiled.definition.variants[1].when,
        vec![Term::Slot(SlotTerm {
            name: "applicant".to_owned(),
            bound: false
        })]
    );
}

#[test]
fn a_slot_term_naming_no_slot_or_without_bound_is_refused() {
    let cases = [
        (
            json!({"slot":{"name":"nobody","bound":true}}),
            "unknown_slot",
        ),
        (json!({"slot":{"name":"applicant"}}), "invalid_term"),
        (
            json!({"slot":{"name":"applicant","bound":true,"identity":"x"}}),
            "invalid_term",
        ),
    ];
    for (term, code) in cases {
        let mut source = source();
        source["variants"][0]["when"] = json!([term]);
        assert_eq!(compile(source).unwrap_err().code, code, "{term}");
    }
}

#[test]
fn a_variant_rejects_a_condition_reading_a_repeating_slot() {
    let mut source = source();
    source["conditions"] = json!([{"name":"local","holds":[{"fact":{"field":"town","slot":"applicant","equals":"A"}}]}]);
    source["variants"][0]["when"] = json!([{"condition":{"name":"local"}}]);
    let refusal = compile(source).unwrap_err();
    assert_eq!(refusal.code, "fact_term_outside_expansion");
    assert!(refusal.message.contains("variant town"));
}

#[test]
fn a_selector_reading_a_variant_step_is_refused_and_a_common_step_is_not() {
    let refused = |variants: Value, conditions: Option<Value>| {
        let mut source = source();
        source["steps"]
            .as_array_mut()
            .unwrap()
            .push(json!({"name":"regional","by":"municipality"}));
        source["variants"] = variants;
        if let Some(conditions) = conditions {
            source["conditions"] = conditions;
        }
        compile(source)
    };
    let own =
        json!([{"name":"town","when":[{"step":{"name":"local","done":true}}],"steps":["local"]}]);
    let other = json!([
        {"name":"town","when":[{"step":{"name":"regional","done":true}}],"steps":["local"]},
        {"name":"county","when":[],"steps":["regional"]}
    ]);
    let not_done =
        json!([{"name":"town","when":[{"step":{"name":"local","done":false}}],"steps":["local"]}]);
    let through_condition =
        json!([{"name":"town","when":[{"condition":{"name":"reached"}}],"steps":["local"]}]);
    let reached = json!([{"name":"reached","holds":[{"step":{"name":"local","done":true}}]}]);
    for (variants, conditions, step, reads) in [
        (own, None, "local", "done"),
        (other, None, "regional", "done"),
        (not_done, None, "local", "not done"),
        (through_condition, Some(reached), "local", "done"),
    ] {
        let refusal = refused(variants, conditions).unwrap_err();
        assert_eq!(refusal.code, "selector_reads_variant_step");
        assert!(
            refusal
                .message
                .contains(&format!("variant town reads step {step} {reads}")),
            "{}",
            refusal.message
        );
    }
    let common =
        json!([{"name":"town","when":[{"step":{"name":"common","done":true}}],"steps":["local"]}]);
    assert!(refused(common, None).is_ok());
}

#[test]
fn variant_facts_obey_the_types_declared_facts() {
    let mut source = source();
    source["facts"] = json!([{"field":"other","slot":"municipality","json_type":"string"}]);
    assert_eq!(
        compile(source.clone()).unwrap_err().code,
        "unknown_fact_field"
    );
    source["facts"][0]["field"] = json!("town");
    assert!(compile(source).is_ok());
}

#[test]
fn empty_variants_preserve_pre_variant_published_bytes() {
    let mut source = source();
    source.as_object_mut().unwrap().remove("variants");
    let old = compile(source.clone()).unwrap();
    source["variants"] = json!([]);
    let empty = compile(source).unwrap();
    assert_eq!(old.operation_type.bytes, empty.operation_type.bytes);
    assert_eq!(old.operation_type.digest, empty.operation_type.digest);
    let recovered: OperationType = serde_json::from_slice(&old.operation_type.bytes).unwrap();
    assert!(recovered.variants.is_empty());
    assert!(serde_json::to_value(recovered)
        .unwrap()
        .get("variants")
        .is_none());
}

#[test]
fn variant_fields_and_named_conjuncts_use_the_canonical_forms_names() {
    let mut source = source();
    source["conditions"] = json!([
        {"name":"place","holds":[{"condition":{"name":"known"}}]},
        {"name":"known","holds":[{"fact":{"field":"Town  NAME","slot":"municipality","equals":"A"}}]},
        {"name":"unused","holds":[{"fact":{"field":"untyped","equals":true}}]}
    ]);
    source["variants"][0]["when"] = json!([
        {"condition":{"name":"place"}},
        {"fact":{"field":" Filing   DATE ","present":true}}
    ]);
    let mut document = json!({"operation_types":[source]});
    assert_eq!(
        named_fields(&document),
        BTreeSet::from(["Town  NAME".to_owned(), " Filing   DATE ".to_owned()])
    );
    write_canonical_field_names(
        &mut document,
        &BTreeMap::from([
            ("town name".to_owned(), "Town name".to_owned()),
            ("filing date".to_owned(), "Filing date".to_owned()),
        ]),
    );
    let operation = &document["operation_types"][0];
    assert_eq!(
        operation["variants"][0]["when"][1]["fact"]["field"],
        "Filing date"
    );
    assert_eq!(
        operation["conditions"][1]["holds"][0]["fact"]["field"],
        "Town name"
    );
    assert_eq!(
        operation["conditions"][2]["holds"][0]["fact"]["field"],
        "untyped"
    );
    assert!(compile_document(&document, &Available::new()).is_ok());
}
