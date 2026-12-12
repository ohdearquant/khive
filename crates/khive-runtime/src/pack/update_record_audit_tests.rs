use super::{build_audit_storage_event, enrich_update_record_success, masked_audit_event};
use khive_gate::{ActorRef, GateDecision, GateRequest};
use khive_storage::{Event, EventOutcome};
use khive_types::Namespace;
use serde_json::{json, Value};

fn request(verb: &str) -> GateRequest {
    GateRequest::new(
        ActorRef::new("actor", "properties-audit-test"),
        Namespace::local(),
        verb,
        // The supplied patch is deliberately unlike the normalized result.
        json!({"id": "private-record", "properties": {"patch": true}}),
    )
}

fn event(request: &GateRequest, outcome: EventOutcome) -> Event {
    let audit = masked_audit_event(request, &GateDecision::allow(), "test");
    build_audit_storage_event(
        request,
        &audit,
        outcome,
        Some(json!({
            "work_class": "interactive", "cost_unit": 1,
            "units": {"db_round_trips": 3, "event_rows": 1}
        })),
    )
}

#[test]
fn properties_measure_compact_utf8_and_escapes_from_the_full_result() {
    for encoded in [
        r#"{"label":"naïve"}"#,
        r#"{"label":"é","nested":{"empty":{},"items":[null,"雪\n\u0001",true,1.25]}}"#,
    ] {
        let properties: Value = serde_json::from_str(encoded).unwrap();
        assert_eq!(serde_json::to_vec(&properties).unwrap(), encoded.as_bytes());
        let req = request("update");
        let mut audit = event(&req, EventOutcome::Success);
        let before = audit.clone();
        let result = json!({
            "id": "private-record", "kind": "observation",
            "name": "private title", "content": "private text",
            "properties": properties, "indexing": {"private": true}
        });
        enrich_update_record_success(&mut audit, &req, &result);
        assert_eq!(
            audit.payload["resource"]["record"],
            json!({
                "kind": "observation",
                "text_bytes": "private title".len() + "private text".len(),
                "properties_bytes": encoded.len()
            })
        );
        audit.payload["resource"]
            .as_object_mut()
            .unwrap()
            .remove("record");
        assert_eq!(
            serde_json::to_value(audit).unwrap(),
            serde_json::to_value(before).unwrap()
        );
    }
    assert_eq!(r#"{"label":"naïve"}"#.len(), 18);
}

#[test]
fn absent_null_and_empty_properties_remain_distinct_measurements() {
    for (result, expected) in [
        (json!({"kind": "concept"}), 0),
        (json!({"kind": "concept", "properties": null}), 0),
        (json!({"kind": "concept", "properties": {}}), 2),
        (
            json!({"kind": "concept", "properties": {"nested": null}}),
            15,
        ),
    ] {
        let req = request("update");
        let mut audit = event(&req, EventOutcome::Success);
        enrich_update_record_success(&mut audit, &req, &result);
        assert_eq!(
            audit.payload["resource"]["record"],
            json!({"kind": "concept", "text_bytes": 0, "properties_bytes": expected})
        );
    }
}

#[test]
fn captured_results_and_unchanged_success_keep_their_own_property_sizes() {
    let req = request("update");
    let mut first = event(&req, EventOutcome::Success);
    let mut later = event(&req, EventOutcome::Success);
    let mut unchanged = event(&req, EventOutcome::Success);
    let first_result = json!({"kind": "concept", "properties": {"label": "naïve"}, "version": 2});
    let later_result = json!({"kind": "concept", "properties": {}, "version": 3});
    enrich_update_record_success(&mut first, &req, &first_result);
    enrich_update_record_success(&mut later, &req, &later_result);
    let mut unchanged_result = first_result.clone();
    unchanged_result["unchanged"] = json!(true);
    enrich_update_record_success(&mut unchanged, &req, &unchanged_result);
    assert_eq!(first.payload["resource"]["record"]["properties_bytes"], 18);
    assert_eq!(later.payload["resource"]["record"]["properties_bytes"], 2);
    assert_eq!(
        first.payload["resource"]["record"],
        unchanged.payload["resource"]["record"]
    );
    assert_eq!(first_result["version"], 2);
    assert_eq!(unchanged_result["version"], 2);
}

#[test]
fn failure_other_verbs_and_historical_rows_keep_their_existing_shape() {
    let result = json!({"kind": "concept", "properties": {"label": "naïve"}});
    for (verb, outcome) in [
        ("update", EventOutcome::Error),
        ("update", EventOutcome::Denied),
        ("create", EventOutcome::Success),
    ] {
        let req = request(verb);
        let mut audit = event(&req, outcome);
        let before = serde_json::to_value(&audit).unwrap();
        enrich_update_record_success(&mut audit, &req, &result);
        assert_eq!(serde_json::to_value(audit).unwrap(), before);
    }
    let req = request("update");
    let mut historical = event(&req, EventOutcome::Success);
    historical.payload["resource"]["record"] = json!({"kind": "concept", "text_bytes": 0});
    let stored = serde_json::to_vec(&historical).unwrap();
    let decoded: Event = serde_json::from_slice(&stored).unwrap();
    assert_eq!(
        decoded.payload["resource"]["record"].get("properties_bytes"),
        None
    );
    assert_eq!(serde_json::to_vec(&decoded).unwrap(), stored);
}
