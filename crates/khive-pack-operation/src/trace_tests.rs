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

    // An act that gives its role reads it beside two roles bound to the slot it names.
    let given = [
        record(1, 10, 100, "b1", None, binding("s", "a", "applicant")),
        record(2, 11, 110, "b3", None, binding("s", "b", "preparer")),
        record(
            3,
            12,
            120,
            "x",
            None,
            json!({"kind": "act", "placed": {"act_type": "submit", "by": "s", "role": "preparer"}}),
        ),
    ];
    // Control: the same act without its role refuses.
    let not_given = [
        record(1, 10, 100, "b1", None, binding("s", "a", "applicant")),
        record(2, 11, 110, "b3", None, binding("s", "b", "preparer")),
        record(3, 12, 120, "x", None, act_by("submit", "s")),
    ];
    let refused = read("op", &not_given, None, Voided::Keep).expect_err("two roles");
    assert_eq!(refused.code, "trace_role_ambiguous");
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
    let (before, _, _) = before(&read.elements, &needs).expect("order");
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
        before(&read.elements, &needs_map).expect("order").0,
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
    let (all, _, rows) = before(&chain.elements, &needs).expect("order");
    assert_eq!(
        all,
        [BTreeSet::new(), BTreeSet::from([0]), BTreeSet::from([0, 1])]
    );
    assert_eq!(direct(&rows), [vec![], vec![0], vec![1]]);
    // With no t1 element between them, two t2 elements are unordered.
    let alone = [
        record(1, 10, 100, "a", None, document("t2", None)),
        record(3, 30, 300, "c", None, document("t2", None)),
    ];
    let apart = read("op", &alone, None, Voided::Keep).expect("read");
    assert!(before(&apart.elements, &needs)
        .expect("order")
        .0
        .iter()
        .all(BTreeSet::is_empty));
}

#[test]
#[allow(clippy::needless_range_loop)]
fn dense_order_closure_matches_independent_matrix() {
    const N: usize = 220;
    let elements: Vec<TraceElement> = (0..N)
        .map(|index| TraceElement {
            element: (None, Some(format!("type-{index}")), None),
            sequence: index as i64,
            observed_us: index as i64,
            document: None,
            fields_before: BTreeSet::new(),
            fields_after: BTreeSet::new(),
        })
        .collect();
    let mut needs = BTreeMap::new();
    let mut expected = vec![vec![false; N]; N];
    for later in 1..N {
        let mut needed = BTreeSet::new();
        for earlier in 0..later {
            if earlier + 1 == later || (later + earlier) % 7 != 0 {
                needed.insert(format!("type-{earlier}"));
                expected[later][earlier] = true;
            }
        }
        needs.insert(format!("type-{later}"), needed);
    }
    for via in 0..N {
        for later in 0..N {
            for earlier in 0..N {
                let through = expected[later][via] && expected[via][earlier];
                expected[later][earlier] |= through;
            }
        }
    }
    let expected: Vec<BTreeSet<usize>> = expected
        .iter()
        .map(|row| {
            row.iter()
                .enumerate()
                .filter_map(|(index, &reached)| reached.then_some(index))
                .collect()
        })
        .collect();
    assert_eq!(before(&elements, &needs).expect("order").0, expected);
}

/// At a trace's limit of 1,024 elements, the acts on each document read the earlier acts on that
/// document as a comparison of every pair of elements reads them, both when documents repeat and
/// when every act names its own.
#[test]
fn on_document_order_at_the_element_limit_matches_every_pair_compared() {
    const N: usize = 1024;
    let every_pair = |elements: &[TraceElement]| -> Vec<Vec<usize>> {
        elements
            .iter()
            .map(|later| match &later.document {
                None => Vec::new(),
                Some(document) => (0..elements.len())
                    .filter(|&index| {
                        elements[index].document.as_ref() == Some(document)
                            && elements[index].observed_us < later.observed_us
                    })
                    .collect(),
            })
            .collect()
    };
    let elements = |document: &dyn Fn(usize) -> Option<String>| -> Vec<TraceElement> {
        (0..N)
            .map(|index| TraceElement {
                element: (None, Some(format!("type-{index}")), None),
                sequence: index as i64,
                // Three acts share each observed time, so some acts on one document are unordered.
                observed_us: (index / 3) as i64,
                document: document(index),
                fields_before: BTreeSet::new(),
                fields_after: BTreeSet::new(),
            })
            .collect()
    };

    let repeated = elements(&|index| (index % 5 != 0).then(|| format!("doc-{}", index % 37)));
    let read = on_document_before(&repeated);
    assert_eq!(read, every_pair(&repeated));
    assert!(read.iter().any(|earlier| earlier.len() > 1));
    let pairs: usize = read.iter().map(Vec::len).sum();
    assert_eq!(on_document_pairs(&repeated).len(), pairs);

    let distinct = elements(&|index| Some(format!("doc-{index}")));
    let read = on_document_before(&distinct);
    assert_eq!(read, every_pair(&distinct));
    assert!(read.iter().all(Vec::is_empty));
    assert!(on_document_pairs(&distinct).is_empty());
}

#[test]
fn dense_order_closure_contains_every_earlier_element() {
    const N: usize = 300;
    let elements: Vec<TraceElement> = (0..N)
        .map(|index| TraceElement {
            element: (None, Some(format!("type-{index}")), None),
            sequence: index as i64,
            observed_us: index as i64,
            document: None,
            fields_before: BTreeSet::new(),
            fields_after: BTreeSet::new(),
        })
        .collect();
    let mut needs = BTreeMap::new();
    for later in 1..N {
        let needed = (0..later)
            .map(|earlier| format!("type-{earlier}"))
            .collect();
        needs.insert(format!("type-{later}"), needed);
    }
    let expected: Vec<BTreeSet<usize>> = (0..N).map(|later| (0..later).collect()).collect();
    let (all, merges, _) = before(&elements, &needs).expect("order");
    assert_eq!(all, expected);
    assert_eq!(merges, N * (N - 1) / 2);
}

#[test]
fn order_closure_follows_a_long_chain() {
    const N: usize = 130;
    let elements: Vec<TraceElement> = (0..N)
        .map(|index| TraceElement {
            element: (None, Some(format!("type-{index}")), None),
            sequence: index as i64,
            observed_us: index as i64,
            document: None,
            fields_before: BTreeSet::new(),
            fields_after: BTreeSet::new(),
        })
        .collect();
    let needs: BTreeMap<String, BTreeSet<String>> = (1..N)
        .map(|later| {
            (
                format!("type-{later}"),
                BTreeSet::from([format!("type-{}", later - 1)]),
            )
        })
        .collect();
    let (all, merges, rows) = before(&elements, &needs).expect("order");
    let expected: Vec<BTreeSet<usize>> = (0..N).map(|later| (0..later).collect()).collect();
    assert_eq!(all, expected);
    assert_eq!(merges, N - 1);
    let expected_direct: Vec<Vec<usize>> = (0..N)
        .map(|later| later.checked_sub(1).into_iter().collect())
        .collect();
    assert_eq!(direct(&rows), expected_direct);
}

#[test]
fn order_closure_follows_both_sides_of_a_diamond() {
    let records = [
        record(1, 10, 100, "a", None, document("a", None)),
        record(2, 20, 200, "b", None, document("b", None)),
        record(3, 30, 300, "c", None, document("c", None)),
        record(4, 40, 400, "d", None, document("d", None)),
    ];
    let needs = BTreeMap::from([
        ("b".to_owned(), BTreeSet::from(["a".to_owned()])),
        ("c".to_owned(), BTreeSet::from(["a".to_owned()])),
        (
            "d".to_owned(),
            BTreeSet::from(["b".to_owned(), "c".to_owned()]),
        ),
    ]);
    let read = read("op", &records, None, Voided::Keep).expect("read");
    let (all, merges, rows) = before(&read.elements, &needs).expect("order");
    assert_eq!(
        all,
        [
            BTreeSet::new(),
            BTreeSet::from([0]),
            BTreeSet::from([0]),
            BTreeSet::from([0, 1, 2]),
        ]
    );
    assert_eq!(merges, 4);
    assert_eq!(direct(&rows), [vec![], vec![0], vec![0], vec![1, 2]]);
}

#[test]
fn trace_element_limit_accepts_the_bound_and_refuses_one_more() {
    let mut elements: Vec<TraceElement> = (0..=MAX_TRACE_ELEMENTS)
        .map(|index| TraceElement {
            element: (None, None, None),
            sequence: index as i64,
            observed_us: index as i64,
            document: None,
            fields_before: BTreeSet::new(),
            fields_after: BTreeSet::new(),
        })
        .collect();
    let needs = BTreeMap::new();
    let refusal = before(&elements, &needs).expect_err("over the limit");
    assert_eq!(refusal.code, "trace_too_many_elements");
    assert!(refusal
        .message
        .contains(&(MAX_TRACE_ELEMENTS + 1).to_string()));
    assert!(refusal.message.contains(&MAX_TRACE_ELEMENTS.to_string()));
    elements.pop();
    let (all, merges, _) = before(&elements, &needs).expect("at the limit");
    assert_eq!(all.len(), MAX_TRACE_ELEMENTS);
    assert!(all.iter().all(BTreeSet::is_empty));
    assert_eq!(merges, 0);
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
    let filter = |document_type: Option<&str>, act_type: Option<&str>| Filter {
        document_type: document_type.map(str::to_owned),
        act_type: act_type.map(str::to_owned),
    };
    let keep = Voided::Keep;
    assert!(matches(&filter(None, None), &records, None, keep));
    assert!(matches(
        &filter(Some("w2"), Some("submit")),
        &records,
        None,
        keep
    ));
    assert!(!matches(&filter(Some("other"), None), &records, None, keep));
    assert!(!matches(&filter(None, Some("sign")), &records, None, keep));
}

fn sent_back(key: &str) -> Value {
    json!({"kind": "observation", "word": "returned", "producer": "registry", "about": [key]})
}

fn act_on(document: &str) -> Value {
    json!({"kind": "act", "placed": {"act_type": "file", "role": "clerk"}, "document": document})
}

#[test]
fn element_bound_counts_named_and_sent_back_records_in_each_mode() {
    let mut records: Vec<TraceRecord> = (0..MAX_TRACE_ELEMENTS - 1)
        .map(|index| {
            record(
                index as i64 + 1,
                10,
                100,
                &format!("a{index}"),
                None,
                act_by("file", "s"),
            )
        })
        .collect();
    records.push(record(1024, 20, 200, "d", None, document("w2", None)));
    records.push(record(1025, 30, 300, "x", None, act_on("d")));
    records.push(record(1026, 40, 400, "o1", None, sent_back("x")));

    // The act names the document under keep; under drop the document gives the element.
    for voided in [Voided::Keep, Voided::Drop] {
        assert_eq!(
            read("op", &records, None, voided)
                .expect("at the bound")
                .elements
                .len(),
            MAX_TRACE_ELEMENTS
        );
    }

    records.push(record(1027, 50, 500, "e", None, document("w2", None)));
    records.push(record(1028, 60, 600, "o2", None, sent_back("e")));
    let refusal = read("op", &records, None, Voided::Keep).expect_err("over the bound");
    assert_eq!(refusal.code, "trace_too_many_elements");
    assert!(refusal.message.contains("1025"));
    assert_eq!(
        read("op", &records, None, Voided::Drop)
            .expect("at the bound")
            .elements
            .len(),
        MAX_TRACE_ELEMENTS
    );

    records.push(record(1029, 70, 700, "o3", None, sent_back("d")));
    assert_eq!(
        read("op", &records, None, Voided::Drop)
            .expect("below the bound")
            .elements
            .len(),
        MAX_TRACE_ELEMENTS - 1
    );
}

#[test]
fn element_bound_is_checked_before_resolving_element_roles() {
    let mut records = vec![
        record(1, 1, 1, "b1", None, binding("s", "a", "applicant")),
        record(2, 2, 2, "b2", None, binding("s", "b", "preparer")),
    ];
    records.extend((0..=MAX_TRACE_ELEMENTS).map(|index| {
        record(
            index as i64 + 3,
            3,
            3,
            &format!("a{index}"),
            None,
            act_by("file", "s"),
        )
    }));
    let refusal = read("op", &records, None, Voided::Keep).expect_err("over the bound");
    assert_eq!(refusal.code, "trace_too_many_elements");
}

#[test]
fn under_drop_a_document_named_only_by_a_sent_back_act_is_an_element_of_its_own() {
    let act_back = [
        record(1, 10, 100, "d", None, document("w2", None)),
        record(2, 20, 200, "x", None, act_on("d")),
        record(3, 30, 300, "o", None, sent_back("x")),
    ];
    let kept = read("op", &act_back, None, Voided::Keep).expect("keep");
    assert_eq!(kept.elements.len(), 1);
    assert_eq!(
        kept.elements[0].element,
        (some("file"), some("w2"), some("clerk"))
    );
    let dropped = read("op", &act_back, None, Voided::Drop).expect("drop");
    assert_eq!(dropped.elements.len(), 1);
    assert_eq!(dropped.elements[0].element, (None, some("w2"), None));
    assert_eq!(dropped.elements[0].sequence, 1);
    assert_eq!(dropped.sent_back, [2]);
}

#[test]
fn under_drop_a_kept_act_naming_a_sent_back_document_keeps_its_type() {
    let document_back = [
        record(1, 10, 100, "d", None, document("w2", None)),
        record(2, 20, 200, "x", None, act_on("d")),
        record(3, 30, 300, "o", None, sent_back("d")),
    ];
    let dropped = read("op", &document_back, None, Voided::Drop).expect("drop");
    assert_eq!(dropped.elements.len(), 1);
    assert_eq!(
        dropped.elements[0].element,
        (some("file"), some("w2"), some("clerk"))
    );
    assert_eq!(dropped.sent_back, [1]);
}

#[test]
fn under_drop_the_filter_matches_the_records_the_trace_keeps() {
    let by_act = Filter {
        act_type: some("file"),
        ..Filter::default()
    };
    let by_type = Filter {
        document_type: some("w2"),
        ..Filter::default()
    };
    let act_back = [
        record(1, 10, 100, "d", None, document("w2", None)),
        record(2, 20, 200, "x", None, act_on("d")),
        record(3, 30, 300, "o", None, sent_back("x")),
    ];
    assert!(matches(&by_act, &act_back, None, Voided::Keep));
    assert!(!matches(&by_act, &act_back, None, Voided::Drop));
    // The document stays, so its type still matches.
    assert!(matches(&by_type, &act_back, None, Voided::Drop));

    // The document is sent back and the act naming it is kept: the act gives its type.
    let document_back = [
        record(1, 10, 100, "d", None, document("w2", None)),
        record(2, 20, 200, "x", None, act_on("d")),
        record(3, 30, 300, "o", None, sent_back("d")),
    ];
    assert!(matches(&by_type, &document_back, None, Voided::Drop));
    // Control: with no act naming it, a sent-back document matches under keep alone.
    let alone = [
        record(1, 10, 100, "d", None, document("w2", None)),
        record(2, 30, 300, "o", None, sent_back("d")),
    ];
    assert!(matches(&by_type, &alone, None, Voided::Keep));
    assert!(!matches(&by_type, &alone, None, Voided::Drop));
}

#[test]
fn direct_leaves_out_every_element_before_an_earlier_one() {
    let before = [
        BTreeSet::new(),
        BTreeSet::from([0]),
        BTreeSet::from([0]),
        BTreeSet::from([0, 1, 2]),
        BTreeSet::from([0, 1, 2, 3]),
    ];
    let rows: Vec<Vec<u64>> = before
        .iter()
        .map(|set| vec![set.iter().fold(0u64, |word, &index| word | (1u64 << index))])
        .collect();
    assert_eq!(
        direct(&rows),
        [vec![], vec![0], vec![0], vec![1, 2], vec![3]]
    );
}

#[test]
fn direct_finds_each_link_of_a_chain_at_the_element_limit() {
    let rows: Vec<Vec<u64>> = (0..MAX_TRACE_ELEMENTS)
        .map(|later| {
            let mut row = vec![0u64; MAX_TRACE_ELEMENTS.div_ceil(64)];
            for earlier in 0..later {
                row[earlier / 64] |= 1u64 << (earlier % 64);
            }
            row
        })
        .collect();
    let expected: Vec<Vec<usize>> = (0..MAX_TRACE_ELEMENTS)
        .map(|later| later.checked_sub(1).into_iter().collect())
        .collect();
    assert_eq!(direct(&rows), expected);
}

/// A step of a typed operation: its name, its step type's act, the slot it is done by and its
/// step type's document type.
type StepSpec<'a> = (&'a str, &'a str, &'a str, Option<&'a str>);

/// An operation type whose slots `applicant` and `co_applicant` carry the role applicant,
/// `clerk` the role clerk, and `owner` the role owner but is given by a relation, with the
/// steps given.
fn typed_fixture(steps: &[StepSpec<'_>]) -> (OperationType, HashMap<String, StepType>) {
    let definition: OperationType = serde_json::from_value(json!({
        "kind": "operation_type", "id": "filing", "version": 1,
        "slots": [
            {"name": "applicant", "repeats": false, "required": true, "role": "applicant"},
            {"name": "co_applicant", "repeats": false, "required": false, "role": "applicant"},
            {"name": "clerk", "repeats": false, "required": false, "role": "clerk"},
            {"name": "owner", "repeats": false, "required": false, "role": "owner",
                "defined_by": {"relation": "owns", "slot": "applicant"}}
        ],
        "steps": steps.iter().map(|(name, ..)| json!({"name": name,
            "step_type": {"id": name, "version": 1, "digest": "d"},
            "after": [], "outcome": false})).collect::<Vec<_>>(),
        "rules": []
    }))
    .expect("operation type");
    let step_types = steps
        .iter()
        .map(|(name, act, by, document_type)| {
            let mut value = json!({"kind": "step_type", "id": name, "version": 1,
                "name": name, "act": act, "by": by});
            if let Some(document_type) = document_type {
                value["document_type"] = json!(document_type);
            }
            (
                (*name).to_owned(),
                serde_json::from_value(value).expect("step type"),
            )
        })
        .collect();
    (definition, step_types)
}

fn on_steps(steps: &[&str]) -> Value {
    json!({"kind": "act", "steps": steps})
}

fn read_typed(steps: &[StepSpec<'_>], records: &[TraceRecord]) -> Result<Read, Refusal> {
    let (definition, step_types) = typed_fixture(steps);
    let typed = TypedSteps {
        definition: &definition,
        step_types: &step_types,
        from: None,
    };
    read("op", records, Some(&typed), Voided::Keep)
}

#[test]
fn a_typed_act_on_two_steps_that_read_alike_is_one_element() {
    let steps: &[StepSpec<'_>] = &[
        ("file_a", "file", "applicant", Some("w2")),
        ("file_b", "file", "co_applicant", Some("w2")),
    ];
    let records = [
        // A binding on a typed operation reads its slot's role, not one it gives.
        record(
            1,
            10,
            100,
            "b",
            None,
            json!({"kind": "binding", "slot": "applicant", "identity": person("a"), "role": "preparer"}),
        ),
        record(2, 20, 200, "x", None, on_steps(&["file_a", "file_b"])),
        // A typed act given by role reads its step's slot role.
        record(
            3,
            30,
            300,
            "y",
            None,
            json!({"kind": "act", "steps": ["file_a"], "placed": {"act_type": "file", "role": "preparer"}}),
        ),
        record(4, 40, 400, "d", None, document("w9", Some("a"))),
    ];
    let read = read_typed(steps, &records).expect("read");
    assert_eq!(read.elements.len(), 3);
    let filed = (some("file"), some("w2"), some("applicant"));
    assert_eq!(read.elements[0].element, filed);
    assert_eq!(read.elements[1].element, filed);
    assert_eq!(
        read.elements[2].element,
        (None, some("w9"), some("applicant"))
    );
}

#[test]
fn typed_steps_giving_different_document_types_refuse_a_null_included() {
    for other in [Some("w3"), None] {
        let steps: &[StepSpec<'_>] = &[
            ("file_a", "file", "applicant", Some("w2")),
            ("file_b", "file", "applicant", other),
        ];
        let records = [record(
            1,
            10,
            100,
            "x",
            None,
            on_steps(&["file_a", "file_b"]),
        )];
        let refused = read_typed(steps, &records).expect_err("two document types");
        assert_eq!(refused.code, "trace_document_type_ambiguous", "{other:?}");
        assert!(
            refused.message.contains(&shown(other)),
            "{}",
            refused.message
        );
    }
}

#[test]
fn typed_steps_giving_different_roles_refuse_a_relation_slots_null_included() {
    for (by, role) in [("clerk", Some("clerk")), ("owner", None)] {
        let steps: &[StepSpec<'_>] = &[
            ("file_a", "file", "applicant", Some("w2")),
            ("file_b", "file", by, Some("w2")),
        ];
        let records = [record(
            1,
            10,
            100,
            "x",
            None,
            on_steps(&["file_a", "file_b"]),
        )];
        let refused = read_typed(steps, &records).expect_err("two roles");
        assert_eq!(refused.code, "trace_role_ambiguous", "{by}");
        assert!(
            refused.message.contains(&shown(role)),
            "{}",
            refused.message
        );
    }
}

#[test]
fn document_type_and_role_both_differing_give_the_document_type_code_alone() {
    let steps: &[StepSpec<'_>] = &[
        ("file_a", "file", "applicant", Some("w2")),
        ("file_b", "file", "clerk", Some("w3")),
    ];
    let records = [record(
        1,
        10,
        100,
        "x",
        None,
        on_steps(&["file_a", "file_b"]),
    )];
    let refused = read_typed(steps, &records).expect_err("two document types");
    assert_eq!(refused.code, "trace_document_type_ambiguous");
    assert!(!refused.message.contains("clerk"), "{}", refused.message);
}

#[test]
fn of_two_refusing_records_the_first_in_section_9s_order_is_named() {
    let steps: &[StepSpec<'_>] = &[("file_a", "file", "applicant", None)];
    // Record 2 was written after record 1 and states an earlier time.
    let records = [
        record(1, 20, 100, "x", None, on_steps(&["nowhere"])),
        record(2, 10, 200, "y", None, on_steps(&["elsewhere"])),
    ];
    let refused = read_typed(steps, &records).expect_err("unknown steps");
    assert_eq!(refused.code, "trace_step_unknown");
    assert!(refused.message.contains("record 2 "), "{}", refused.message);
    assert!(refused.message.contains("elsewhere"), "{}", refused.message);
}

#[test]
fn a_typed_act_placed_on_no_step_refuses_as_an_unknown_step() {
    let steps: &[StepSpec<'_>] = &[("file_a", "file", "applicant", None)];
    let records = [record(
        1,
        10,
        100,
        "x",
        None,
        json!({"kind": "act", "placed": {"act_type": "file", "by": "applicant"}}),
    )];
    let refused = read_typed(steps, &records).expect_err("no step");
    assert_eq!(refused.code, "trace_step_unknown");
    assert!(
        refused.message.contains("placed on no step"),
        "{}",
        refused.message
    );
    // Control: the same act placed on its step is read.
    let placed = [record(
        1,
        10,
        100,
        "x",
        None,
        json!({"kind": "act", "steps": ["file_a"], "placed": {"act_type": "file", "by": "applicant"}}),
    )];
    assert_eq!(
        read_typed(steps, &placed).expect("placed").elements[0].element,
        (some("file"), None, some("applicant"))
    );
}

#[test]
fn a_typed_act_meets_the_filter_by_its_step_types_alone() {
    let steps: &[StepSpec<'_>] = &[("sign", "sign", "applicant", Some("w2"))];
    let (definition, step_types) = typed_fixture(steps);
    let typed = TypedSteps {
        definition: &definition,
        step_types: &step_types,
        from: None,
    };
    // An imported act placed on the sign step whose own fields give another act type, another
    // document type and a document of a third.
    let records = [
        record(1, 10, 100, "d", None, document("w9", None)),
        record(
            2,
            20,
            200,
            "x",
            None,
            json!({"kind": "act", "steps": ["sign"], "document": "d", "document_type": "w3",
                "placed": {"act_type": "request", "by": "applicant"}}),
        ),
    ];
    let elements: Vec<Element> = read("op", &records, Some(&typed), Voided::Keep)
        .expect("read")
        .elements
        .into_iter()
        .map(|element| element.element)
        .collect();
    assert_eq!(elements, [(some("sign"), some("w2"), some("applicant"))]);
    let filter = |document_type: Option<&str>, act_type: Option<&str>| Filter {
        document_type: document_type.map(str::to_owned),
        act_type: act_type.map(str::to_owned),
    };
    let keep = Voided::Keep;
    for (document_type, act_type) in [
        (None, Some("request")),
        (Some("w3"), None),
        (Some("w9"), None),
    ] {
        assert!(
            !matches(
                &filter(document_type, act_type),
                &records,
                Some(&typed),
                keep
            ),
            "{document_type:?} {act_type:?}"
        );
    }
    assert!(matches(
        &filter(Some("w2"), Some("sign")),
        &records,
        Some(&typed),
        keep
    ));
    // Control: read untyped, the act's own act type and its document's type are its element.
    assert!(matches(
        &filter(Some("w9"), Some("request")),
        &records,
        None,
        keep
    ));
    assert!(!matches(&filter(Some("w3"), None), &records, None, keep));
}
