//! The pure reading of a trace (ADR-222 A15.4, Amendment 20) on untyped records.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{json, Value};

use super::*;

fn record(
    sequence: i64,
    observed_us: i64,
    recorded_us: i64,
    key: &str,
    change: Option<&str>,
    payload: Value,
) -> TraceRecord {
    TraceRecord {
        sequence,
        observed_us,
        recorded_us,
        key: key.to_owned(),
        change: change.map(str::to_owned),
        payload: serde_json::from_value(payload).expect("payload"),
    }
}

fn person(key: &str) -> Value {
    json!({"kind": "person", "key": key})
}

fn binding(slot: &str, who: &str, role: &str) -> Value {
    json!({"kind": "binding", "slot": slot, "identity": person(who), "role": role})
}

fn act_by(act_type: &str, by: &str) -> Value {
    json!({"kind": "act", "placed": {"act_type": act_type, "by": by}})
}

fn fact(field: &str) -> Value {
    json!({"kind": "fact", "field": field, "value": "not in any reply"})
}

fn document(document_type: &str, issuer: Option<&str>) -> Value {
    let mut payload = json!({"kind": "document", "document_type": document_type,
        "reference": "r", "digest": "d"});
    if let Some(issuer) = issuer {
        payload["issued_by"] = person(issuer);
    }
    payload
}

fn names(fields: &BTreeSet<String>) -> Vec<&str> {
    fields.iter().map(String::as_str).collect()
}

fn some(value: &str) -> Option<String> {
    Some(value.to_owned())
}

#[test]
fn a_fact_in_the_acts_change_is_after_it_and_a_later_calls_fact_is_in_neither() {
    let records = [
        record(1, 10, 100, "b", None, binding("s", "a", "applicant")),
        record(2, 20, 200, "x", Some("c1"), act_by("submit", "s")),
        record(3, 20, 200, "f1", Some("c1"), fact("income")),
        // The same change key at another recorded time starts a group of its own.
        record(4, 30, 300, "f2", Some("c1"), fact("assets")),
        record(5, 40, 400, "y", None, act_by("sign", "s")),
    ];
    let read = read("op", &records, None, Voided::Keep).expect("read");
    assert_eq!(read.elements.len(), 2);
    let submit = &read.elements[0];
    assert_eq!(submit.element, (some("submit"), None, some("applicant")));
    assert!(submit.fields_before.is_empty());
    assert_eq!(names(&submit.fields_after), ["income"]);
    let sign = &read.elements[1];
    assert_eq!(names(&sign.fields_before), ["assets", "income"]);
    assert_eq!(sign.fields_before, sign.fields_after);
    assert!(!read.reordered);
}

#[test]
fn records_with_one_key_and_one_recorded_time_consecutive_in_sequence_are_one_group() {
    let records = [
        record(1, 10, 100, "x", Some("c"), act_by("submit", "s")),
        record(2, 5, 100, "f", Some("c"), fact("income")),
        record(0, 1, 50, "b", None, binding("s", "a", "applicant")),
    ];
    let read = read("op", &records, None, Voided::Keep).expect("read");
    // The fact is read before the act in section 9's order and still in its group.
    assert!(read.elements[0].fields_before.is_empty());
    assert_eq!(names(&read.elements[0].fields_after), ["income"]);
    assert!(
        read.reordered,
        "record 2 states a time earlier than record 1"
    );
}

#[test]
fn a_second_role_bound_before_the_group_ends_refuses_and_after_it_does_not() {
    let before = [
        record(1, 10, 100, "b1", None, binding("s", "a", "applicant")),
        record(2, 11, 110, "b2", None, binding("s", "a", "applicant")),
        record(3, 12, 120, "b3", Some("c"), binding("s", "b", "preparer")),
        record(4, 12, 120, "x", Some("c"), act_by("submit", "s")),
    ];
    let refused = read("op", &before, None, Voided::Keep).expect_err("two roles");
    assert_eq!(refused.code, "trace_role_ambiguous");
    assert!(refused.message.contains("record 4"), "{}", refused.message);

    let after = [
        record(1, 10, 100, "b1", None, binding("s", "a", "applicant")),
        record(2, 11, 110, "b2", None, binding("s", "a", "applicant")),
        record(4, 12, 120, "x", Some("c"), act_by("submit", "s")),
        record(5, 13, 130, "b3", None, binding("s", "b", "preparer")),
    ];
    let read_after = read("op", &after, None, Voided::Keep).expect("control");
    assert_eq!(read_after.elements[0].element.2, some("applicant"));

    // An act that gives its role reads it beside such bindings.
    let given = [
        record(1, 10, 100, "b1", None, binding("s", "a", "applicant")),
        record(2, 11, 110, "b3", None, binding("s", "b", "preparer")),
        record(
            3,
            12,
            120,
            "x",
            None,
            json!({"kind": "act", "placed": {"act_type": "submit", "role": "preparer"}}),
        ),
    ];
    let read_given = read("op", &given, None, Voided::Keep).expect("role given");
    assert_eq!(read_given.elements[0].element.2, some("preparer"));
}

#[test]
fn nulls_are_read_where_nothing_gives_a_value() {
    let records = [
        record(1, 10, 100, "d", None, document("w2", Some("nobody"))),
        record(2, 20, 200, "x", None, act_by("submit", "unbound")),
    ];
    let read = read("op", &records, None, Voided::Keep).expect("read");
    assert_eq!(read.elements[0].element, (None, some("w2"), None));
    assert_eq!(read.elements[1].element, (some("submit"), None, None));
    let document_view = element_view(&read.elements[0].element);
    assert_eq!(document_view["act_type_key"], Value::Null);
    assert_eq!(document_view["document_type_key"], "forms/document_type/w2");
    let act_view = element_view(&read.elements[1].element);
    assert_eq!(act_view["act_type_key"], "operation/act_type/submit");
    assert_eq!(act_view["document_type_key"], Value::Null);
}

#[test]
fn a_document_an_act_names_is_read_through_the_act() {
    let records = [
        record(1, 10, 100, "d", None, document("w2", None)),
        record(
            2,
            20,
            200,
            "x",
            None,
            json!({"kind": "act", "placed": {"act_type": "file", "role": "clerk"}, "document": "d"}),
        ),
    ];
    let read = read("op", &records, None, Voided::Keep).expect("read");
    assert_eq!(read.elements.len(), 1);
    assert_eq!(
        read.elements[0].element,
        (some("file"), some("w2"), some("clerk"))
    );
}

fn trace_of(records: &[TraceRecord], needs: &[(&str, &[&str])], voided: Voided) -> (Read, String) {
    let needs: BTreeMap<String, BTreeSet<String>> = needs
        .iter()
        .map(|(document_type, needed)| {
            (
                (*document_type).to_owned(),
                needed.iter().map(|needed| (*needed).to_owned()).collect(),
            )
        })
        .collect();
    let read = read("op", records, None, voided).expect("read");
    let before = before(&read.elements, &needs);
    let key = key(voided, &pairs(&read.elements, &before)).expect("key");
    (read, key)
}

#[test]
fn an_element_comes_after_an_earlier_one_its_document_type_needs_and_not_at_an_equal_time() {
    let needs: &[(&str, &[&str])] = &[("permit", &["plan"])];
    let ordered = [
        record(1, 10, 100, "p", None, document("plan", None)),
        record(2, 20, 200, "q", None, document("permit", None)),
    ];
    let (read, ordered_key) = trace_of(&ordered, needs, Voided::Keep);
    let needs_map: BTreeMap<String, BTreeSet<String>> =
        BTreeMap::from([("permit".to_owned(), BTreeSet::from(["plan".to_owned()]))]);
    assert_eq!(
        before(&read.elements, &needs_map),
        [BTreeSet::new(), BTreeSet::from([0])]
    );
    let same_time = [
        record(1, 10, 100, "p", None, document("plan", None)),
        record(2, 10, 200, "q", None, document("permit", None)),
    ];
    let (_, unordered_key) = trace_of(&same_time, needs, Voided::Keep);
    assert_ne!(ordered_key, unordered_key);
    // With no need between them the pair is unordered, whatever the times.
    let (_, no_need_key) = trace_of(&ordered, &[], Voided::Keep);
    assert_eq!(no_need_key, unordered_key);
    // A key taken under one mode selects nothing under the other.
    let (_, dropped_key) = trace_of(&ordered, needs, Voided::Drop);
    assert_ne!(ordered_key, dropped_key);
}

#[test]
fn order_is_transitive_and_direct_names_the_nearest() {
    let records = [
        record(1, 10, 100, "a", None, document("t2", None)),
        record(2, 20, 200, "b", None, document("t1", None)),
        record(3, 30, 300, "c", None, document("t2", None)),
    ];
    let needs: BTreeMap<String, BTreeSet<String>> = BTreeMap::from([
        ("t1".to_owned(), BTreeSet::from(["t2".to_owned()])),
        ("t2".to_owned(), BTreeSet::from(["t1".to_owned()])),
    ]);
    let chain = read("op", &records, None, Voided::Keep).expect("read");
    let all = before(&chain.elements, &needs);
    assert_eq!(
        all,
        [BTreeSet::new(), BTreeSet::from([0]), BTreeSet::from([0, 1])]
    );
    assert_eq!(direct(&all), [vec![], vec![0], vec![1]]);
    // With no t1 element between them, two t2 elements are unordered.
    let alone = [
        record(1, 10, 100, "a", None, document("t2", None)),
        record(3, 30, 300, "c", None, document("t2", None)),
    ];
    let apart = read("op", &alone, None, Voided::Keep).expect("read");
    assert!(before(&apart.elements, &needs)
        .iter()
        .all(BTreeSet::is_empty));
}

#[test]
fn drop_leaves_out_what_an_observation_sent_back_and_keep_does_not() {
    let records = [
        record(1, 10, 100, "b", None, binding("s", "a", "applicant")),
        record(2, 20, 200, "x", None, act_by("submit", "s")),
        record(
            3,
            30,
            300,
            "o",
            None,
            json!({"kind": "observation", "word": "returned", "producer": "registry", "about": ["x"]}),
        ),
    ];
    let kept = read("op", &records, None, Voided::Keep).expect("keep");
    assert_eq!(kept.elements.len(), 1);
    assert_eq!(kept.sent_back, [2]);
    let dropped = read("op", &records, None, Voided::Drop).expect("drop");
    assert!(dropped.elements.is_empty());
    assert_eq!(dropped.sent_back, [2]);
}

#[test]
fn the_filter_reads_records_without_resolving_roles() {
    let records = [
        record(
            1,
            10,
            100,
            "g",
            None,
            json!({"kind": "goal", "goal": "permit"}),
        ),
        record(2, 20, 200, "x", None, act_by("submit", "s")),
        record(3, 30, 300, "d", None, document("w2", None)),
    ];
    let filter = |goal: Option<&str>, document_type: Option<&str>, act_type: Option<&str>| Filter {
        goal: goal.map(str::to_owned),
        document_type: document_type.map(str::to_owned),
        act_type: act_type.map(str::to_owned),
    };
    assert!(matches(&filter(None, None, None), &records, None));
    assert!(matches(
        &filter(Some("permit"), Some("w2"), Some("submit")),
        &records,
        None
    ));
    assert!(!matches(&filter(Some("other"), None, None), &records, None));
    assert!(!matches(&filter(None, Some("other"), None), &records, None));
    assert!(!matches(&filter(None, None, Some("sign")), &records, None));
}
