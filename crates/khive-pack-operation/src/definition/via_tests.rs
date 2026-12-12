use super::*;
use serde_json::json;

fn document() -> Value {
    json!({"operation_types": [{
        "id":"filing", "version":1,
        "slots":[{"name":"applicant","repeats":true},{"name":"office"}],
        "steps":[{"name":"sign","by":"applicant","via":"office","outcome":true}]
    }]})
}

#[test]
fn via_is_owned_by_the_inline_or_published_step_type() {
    let inline = compile_document(&document(), &Available::new()).unwrap();
    let stored = &inline.operation_types[0].step_types[0];
    let step: StepType = serde_json::from_slice(&stored.bytes).unwrap();
    assert_eq!(step.via.as_deref(), Some("office"));
    assert_eq!(
        inline.operation_types[0].definition.steps[0]
            .step_type
            .digest,
        stored.digest
    );

    let mut source = document();
    source["step_types"] = json!([{
        "id":"signature", "version":1, "by":"applicant", "via":"office", "quantifier":"all_of"
    }]);
    source["operation_types"][0]["steps"][0] = json!({
        "name":"sign", "step_type":{"id":"signature","version":1}, "outcome":true
    });
    let pinned = compile_document(&source, &Available::new()).unwrap();
    let step: StepType = serde_json::from_slice(&pinned.step_types[0].bytes).unwrap();
    assert_eq!(step.via.as_deref(), Some("office"));
    assert_eq!(
        pinned.operation_types[0].definition.steps[0]
            .step_type
            .digest,
        pinned.step_types[0].digest
    );

    // A published type must be checked against each operation's own slot declarations too.
    let available = Available::from([(
        (step.id.clone(), step.version),
        (step, pinned.step_types[0].digest.clone()),
    )]);
    source.as_object_mut().unwrap().remove("step_types");
    assert!(compile_document(&source, &available).is_ok());
    source["operation_types"][0]["slots"][1]["repeats"] = json!(true);
    assert_eq!(
        compile_document(&source, &available).unwrap_err().code,
        "via_repeats"
    );
}

#[test]
fn unknown_repeating_and_overridden_carriers_are_refused() {
    for (carrier, code) in [("absent", "unknown_slot"), ("applicant", "via_repeats")] {
        let mut source = document();
        source["operation_types"][0]["steps"][0]["via"] = json!(carrier);
        let refusal = compile_document(&source, &Available::new()).unwrap_err();
        assert_eq!(refusal.code, code);
        assert!(refusal.message.contains(carrier));
    }
    let mut source = document();
    source["step_types"] = json!([{
        "id":"signature", "version":1, "by":"applicant", "via":"office", "quantifier":"all_of"
    }]);
    source["operation_types"][0]["steps"][0] = json!({
        "name":"sign", "step_type":{"id":"signature","version":1}, "via":"office", "outcome":true
    });
    assert_eq!(
        compile_document(&source, &Available::new())
            .unwrap_err()
            .code,
        "pinned_step_shape"
    );
}

#[test]
fn absent_via_preserves_historical_canonical_bytes_and_digest() {
    let source = json!({"id":"stamp","version":1,"by":"clerk"});
    let (stored, step) = compile_step_type(&source, "step_types[0]").unwrap();
    let historical = br#"{"act":"stamp","by":"clerk","id":"stamp","kind":"step_type","name":"stamp","version":1}"#;
    assert_eq!(stored.bytes.as_slice(), historical);
    assert_eq!(
        stored.digest,
        "blake3:7beedbad2f617faf4621fc83ea37632e990c36408c24eb9380ee2668a575a590"
    );
    assert_eq!(step.via, None);
    let decoded: StepType = serde_json::from_slice(historical).unwrap();
    assert_eq!(
        canonical_json(&serde_json::to_value(decoded).unwrap())
            .unwrap()
            .as_bytes(),
        historical
    );

    let mut source = document();
    source["operation_types"][0]["steps"][0]
        .as_object_mut()
        .unwrap()
        .remove("via");
    let old = compile_document(&source, &Available::new()).unwrap();
    source["operation_types"][0]["steps"][0]["via"] = Value::Null;
    let absent = compile_document(&source, &Available::new()).unwrap();
    let old = &old.operation_types[0];
    let absent = &absent.operation_types[0];
    assert_eq!(old.operation_type.bytes, absent.operation_type.bytes);
    assert_eq!(old.operation_type.digest, absent.operation_type.digest);
    assert_eq!(old.step_types[0].bytes, absent.step_types[0].bytes);
    assert_eq!(old.step_types[0].digest, absent.step_types[0].digest);
    let changed = compile_document(&document(), &Available::new()).unwrap();
    assert_ne!(
        changed.operation_types[0].operation_type.digest,
        old.operation_type.digest
    );
    assert_ne!(
        changed.operation_types[0].step_types[0].digest,
        old.step_types[0].digest
    );
}
