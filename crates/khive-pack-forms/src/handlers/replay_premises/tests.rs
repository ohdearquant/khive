use super::*;
use serde_json::json;
use std::cell::Cell;

mod legacy;

thread_local! {
    // Only the repeated premise lookups: the unchanged outer validation walk
    // and initial content-key index are deliberately outside this counter.
    static VISITS: Cell<(usize, usize)> = const { Cell::new((0, 0)) };
}

pub(super) fn visit_node() {
    VISITS.with(|visits| {
        let (nodes, edges) = visits.get();
        visits.set((nodes + 1, edges));
    });
}

pub(super) fn visit_edge() {
    VISITS.with(|visits| {
        let (nodes, edges) = visits.get();
        visits.set((nodes, edges + 1));
    });
}

fn measured(
    check: impl FnOnce() -> Result<(), RuntimeError>,
) -> (Result<(), String>, (usize, usize)) {
    VISITS.with(|visits| visits.set((0, 0)));
    let result = check().map_err(|error| error.to_string());
    (result, VISITS.with(Cell::get))
}

fn document(rules: usize, padding: usize) -> Value {
    let mut nodes = vec![
        json!({"key":"field","type":FIELD}),
        json!({"key":"value","type":FIELD_VALUE}),
    ];
    let mut edges = vec![json!({"source":"field","relation":"contains","target":"value"})];
    for revision in ["a", "b"] {
        nodes.push(json!({"key":format!("form-{revision}"),"type":FORM}));
        nodes.push(
            json!({"key":format!("subject-{revision}"),"type":FORM_SUBJECT,
            "properties":{"form_key":format!("form-{revision}"),"subject_id":" Applicant "}}),
        );
        for index in 0..rules {
            let key = format!("rule-{revision}-{index}");
            nodes.push(json!({"key":key,"type":FORM_RULE,"properties":{
                "form_key":format!("form-{revision}"),
                "premise_groups":[[{"target":"value","subject":"applicant"}],
                    [{"target":"value","subject":"applicant"}]],
                "premises_pending":[]}}));
            edges.push(json!({"source":key,"relation":"depends_on","target":"value"}));
        }
    }
    for index in 0..padding {
        let key = format!("unrelated-{index}");
        nodes.push(json!({"key":key,"type":FIELD}));
        edges.push(json!({"source":key,"relation":"contains","target":"value"}));
    }
    json!({"format":"khive.forms/2","nodes":nodes,"edges":edges})
}

fn node<'a>(doc: &'a mut Value, key: &str) -> &'a mut Value {
    doc["nodes"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|node| node["key"] == key)
        .unwrap()
}

fn parity(doc: &Value, expected: Option<&str>) {
    let unchanged = doc.clone();
    let args = doc.as_object().unwrap();
    let old = measured(|| legacy::check(args)).0;
    let indexed = measured(|| check(args)).0;
    assert_eq!(indexed, old, "input: {doc}");
    match expected {
        None => assert_eq!(indexed, Ok(()), "input: {doc}"),
        Some(reason) => assert!(
            indexed.unwrap_err().contains(reason),
            "expected {reason}; input: {doc}"
        ),
    }
    assert_eq!(doc, &unchanged, "validation never mutates the document");
}

#[test]
fn indexed_guard_matches_legacy_refusals_and_raw_comparisons() {
    let base = document(2, 0);
    parity(&base, None);

    // Identical subject labels in different form revisions are independent.
    let mut duplicate_subject = base.clone();
    duplicate_subject["nodes"]
        .as_array_mut()
        .unwrap()
        .push(json!({
        "key":"duplicate-subject","type":FORM_SUBJECT,
        "properties":{"form_key":"form-b","subject_id":"applicant"}}));
    parity(&duplicate_subject, Some("not uniquely declared"));
    duplicate_subject["nodes"]
        .as_array_mut()
        .unwrap()
        .retain(|node| !node["key"].as_str().unwrap().starts_with("rule-b-"));
    parity(&duplicate_subject, None);

    let mut missing_subject = base.clone();
    node(&mut missing_subject, "subject-a")["properties"]
        .as_object_mut()
        .unwrap()
        .remove("subject_id");
    parity(&missing_subject, Some("not uniquely declared"));

    let mut duplicate_edge = base.clone();
    let repeated = duplicate_edge["edges"][1].clone();
    duplicate_edge["edges"]
        .as_array_mut()
        .unwrap()
        .push(repeated);
    parity(&duplicate_edge, Some("repeats a premise edge"));

    // Dependency text is trimmed; containment is deliberately raw JSON equality.
    let mut padded_dependency = base.clone();
    padded_dependency["edges"][1] =
        json!({"source":" rule-a-0 ","relation":" depends_on ","target":" value "});
    parity(&padded_dependency, None);
    let mut unobserved_edge_field = base.clone();
    unobserved_edge_field["edges"]
        .as_array_mut()
        .unwrap()
        .push(json!({"source":"unrelated"}));
    parity(&unobserved_edge_field, None);
    for field in ["source", "relation", "target"] {
        let mut padded_containment = base.clone();
        let raw = padded_containment["edges"][0][field].as_str().unwrap();
        padded_containment["edges"][0][field] = json!(format!(" {raw} "));
        parity(&padded_containment, Some("no containing field"));
    }
    let mut missing_containment = base.clone();
    missing_containment["edges"]
        .as_array_mut()
        .unwrap()
        .remove(0);
    parity(&missing_containment, Some("no containing field"));
    let mut missing_dependency = base.clone();
    missing_dependency["edges"]
        .as_array_mut()
        .unwrap()
        .remove(1);
    parity(&missing_dependency, Some("disagree with its premise edges"));

    let mut wrong_kind = base.clone();
    node(&mut wrong_kind, "value")["type"] = json!(FORM);
    parity(&wrong_kind, Some("must be a field or field value"));
    let mut wrong_owner = base.clone();
    node(&mut wrong_owner, "form-a")["type"] = json!(FIELD);
    parity(&wrong_owner, Some("owner must be a form"));
    node(&mut wrong_owner, "rule-a-0")["properties"]["form_key"] = json!("absent-form");
    parity(&wrong_owner, Some("owning form is missing"));

    let mut missing_target = base.clone();
    node(&mut missing_target, "rule-a-0")["properties"]["premise_groups"] = json!([
        [{"target":"missing-first"},{"target":"missing-second"}]]);
    parity(&missing_target, Some("target \"missing-first\" is missing"));
    node(&mut missing_target, "rule-a-0")["properties"]["premise_groups"][0]
        .as_array_mut()
        .unwrap()
        .reverse();
    parity(
        &missing_target,
        Some("target \"missing-second\" is missing"),
    );

    let mut pending = base.clone();
    node(&mut pending, "rule-a-0")["properties"]["premise_groups"] = json!([
        [{"target":"value"},{"pending":{"field":"missing-one"}}],
        [{"pending":{"field":"missing-two"}},{"pending":{"field":"missing-one"}}]]);
    node(&mut pending, "rule-a-0")["properties"]["premises_pending"] = json!([
        {"field":"missing-one"},{"field":"missing-two"},{"field":"missing-one"}]);
    parity(&pending, None);
    node(&mut pending, "rule-a-0")["properties"]["premises_pending"] = json!([
        {"field":"missing-one"},{"field":"missing-one"},{"field":"missing-two"}]);
    parity(&pending, Some("pending summary disagrees"));

    // Index construction must not reorder errors from unrelated malformed data.
    let mut malformed = base.clone();
    malformed["nodes"]
        .as_array_mut()
        .unwrap()
        .push(json!({"key":"late-invalid"}));
    node(&mut malformed, "rule-a-0")["properties"]["premise_groups"] = json!([]);
    parity(&malformed, Some("premise_groups needs"));
    node(&mut malformed, "rule-a-0")["properties"]["premise_groups"] = json!([
        [{"target":"missing","subject":"applicant"}]]);
    parity(&malformed, Some("type is required"));

    // The old duplicate wins before a later malformed edge; reversing their
    // encounter order changes the error. Both remain true with fallback.
    let mut duplicate_then_bad = duplicate_edge.clone();
    duplicate_then_bad["edges"]
        .as_array_mut()
        .unwrap()
        .push(json!({"target":"value"}));
    parity(&duplicate_then_bad, Some("repeats a premise edge"));
    duplicate_then_bad["edges"]
        .as_array_mut()
        .unwrap()
        .reverse();
    parity(&duplicate_then_bad, Some("source is required"));

    // A malformed subject id under a different owner is not inspected for A.
    let mut other_owner = base.clone();
    other_owner["nodes"]
        .as_array_mut()
        .unwrap()
        .retain(|node| !node["key"].as_str().unwrap().starts_with("rule-b-"));
    node(&mut other_owner, "subject-b")["properties"]["subject_id"] = json!([]);
    parity(&other_owner, None);
    node(&mut other_owner, "subject-b")["properties"]["form_key"] = json!([]);
    parity(&other_owner, Some("form_key must be a non-empty string"));

    // Missing/null collections and legacy rules retain their previous behavior.
    parity(&json!({"format":"khive.forms/1"}), None);
    parity(
        &json!({"format":"khive.forms/1","nodes":null,"edges":null}),
        None,
    );
    let mut legacy_rule = base.clone();
    legacy_rule["format"] = json!("khive.forms/1");
    parity(&legacy_rule, Some("grouped or scoped premises require"));
}

#[test]
fn indexed_lookup_work_is_one_document_pass_and_stays_lazy_without_grouped_rules() {
    for rules in [1, 32, 128] {
        let doc = document(rules, 128);
        let args = doc.as_object().unwrap();
        let (indexed, visits) = measured(|| check(args));
        assert_eq!(indexed, Ok(()));
        assert_eq!(
            visits,
            (
                doc["nodes"].as_array().unwrap().len(),
                doc["edges"].as_array().unwrap().len()
            )
        );
        let (legacy, repeated) = measured(|| legacy::check(args));
        assert_eq!(legacy, indexed);
        assert!(repeated.0 >= visits.0 * rules * 2);
        assert!(repeated.1 > visits.1);
    }
    let mut doc = document(0, 128);
    // Malformed fields unobserved by the old guard must remain unobserved.
    doc["edges"] = json!([null]);
    node(&mut doc, "subject-b")["type"] = json!([]);
    let (result, visits) = measured(|| check(doc.as_object().unwrap()));
    assert_eq!(result, Ok(()));
    assert_eq!(visits, (0, 0), "no grouped rule must not build the index");
    parity(&doc, None);
}
