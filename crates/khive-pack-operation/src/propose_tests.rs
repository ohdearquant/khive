//! The pure reading of a version 1 from a trace group (ADR-222 A15.6, Amendment 23).

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde_json::{json, Value};

use super::*;
use crate::definition::{compile_document, Available};
use crate::trace::{self, Read, Voided};

fn numbered(at: usize) -> Element {
    (Some(format!("e{at}")), None, None)
}

/// The intermediate check answers as a scan of every pair does: for every ordered pair of 80
/// elements over a relation that is not transitive, and at the element limit on a strict order
/// of 1,024 elements, where a pair has an element between it exactly when it is not adjacent.
#[test]
fn intermediates_answer_as_a_scan_of_every_pair() {
    let mut pairs = BTreeSet::new();
    for earlier in 0..80 {
        for later in 0..80 {
            if earlier != later && (earlier * 7 + later * 3) % 11 == 0 {
                pairs.insert((numbered(earlier), numbered(later)));
            }
        }
    }
    let intermediates = Intermediates::new(&pairs);
    let mut found = 0;
    for earlier in 0..80 {
        for later in 0..80 {
            let (earlier, later) = (numbered(earlier), numbered(later));
            let scanned = pairs
                .iter()
                .any(|(from, to)| from == &earlier && pairs.contains(&(to.clone(), later.clone())));
            assert_eq!(
                intermediates.between(&earlier, &later),
                scanned,
                "{earlier:?} {later:?}"
            );
            found += usize::from(scanned);
        }
    }
    assert!(found > 0 && found < 80 * 80, "both answers occur: {found}");

    let mut chain = BTreeSet::new();
    for earlier in 0..1024 {
        for later in earlier + 1..1024 {
            chain.insert((numbered(earlier), numbered(later)));
        }
    }
    let intermediates = Intermediates::new(&chain);
    for earlier in 0..1024 {
        for later in earlier + 1..1024 {
            assert_eq!(
                intermediates.between(&numbered(earlier), &numbered(later)),
                later - earlier >= 2,
                "{earlier} {later}"
            );
        }
    }
}

fn record(sequence: i64, observed_us: i64, change: Option<&str>, payload: Value) -> TraceRecord {
    TraceRecord {
        sequence,
        observed_us,
        recorded_us: observed_us,
        key: format!("k{sequence}"),
        change: change.map(str::to_owned),
        payload: serde_json::from_value(payload).expect("payload"),
    }
}

fn identity(kind: &str, key: &str) -> Value {
    json!({"kind": kind, "key": key})
}

fn binding(slot: &str, kind: &str, who: &str, role: &str) -> Value {
    json!({"kind": "binding", "slot": slot, "identity": identity(kind, who), "role": role})
}

fn act(act_type: &str, by: &str, document_type: &str) -> Value {
    json!({"kind": "act", "placed": {"act_type": act_type, "by": by}, "document_type": document_type})
}

fn fact(field: &str) -> Value {
    json!({"kind": "fact", "field": field, "value": 1})
}

fn fact_about(field: &str, kind: &str, who: &str) -> Value {
    json!({"kind": "fact", "field": field, "value": 1, "identity": identity(kind, who)})
}

fn document(document_type: &str) -> Value {
    json!({"kind": "document", "document_type": document_type, "reference": "r", "digest": "d"})
}

/// One operation as its trace reads it.
struct Op {
    records: Vec<TraceRecord>,
    read: Read,
    before: Vec<BTreeSet<usize>>,
    pairs: Vec<(Element, Vec<Element>, usize)>,
}

fn traced(records: Vec<TraceRecord>, needs: &[(&str, &str)]) -> Op {
    let mut needed: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (later, earlier) in needs {
        needed
            .entry((*later).to_owned())
            .or_default()
            .insert((*earlier).to_owned());
    }
    let read = trace::read("op", &records, None, Voided::Keep).expect("read");
    let (before, _, _) = trace::before(&read.elements, &needed).unwrap();
    let pairs = trace::pairs(&read.elements, &before);
    Op {
        records,
        read,
        before,
        pairs,
    }
}

fn member<'a>(op: &'a Op, name: &'a str, forms: &Forms, reached: Option<(i64, i64)>) -> Member<'a> {
    let mut bindings = Vec::new();
    let mut slots: HashMap<String, (Option<String>, Option<String>)> = HashMap::new();
    let mut acts = HashMap::new();
    for record in &op.records {
        match &record.payload {
            Payload::Binding {
                slot,
                identity,
                role,
                qualifier,
            } => {
                slots.insert(slot.clone(), (role.clone(), qualifier.clone()));
                bindings.push(Bound {
                    identity: identity.clone(),
                    role: role.clone(),
                    qualifier: qualifier.clone(),
                });
            }
            Payload::Act {
                placed: Some(placed),
                ..
            } => {
                let by = match (&placed.by, &placed.role) {
                    (Some(by), _) => match slots.get(by) {
                        Some((Some(role), qualifier)) => {
                            By::Binding(role.clone(), qualifier.clone())
                        }
                        _ => By::Unknown,
                    },
                    (None, Some(role)) => By::Role(role.clone()),
                    (None, None) => By::Unknown,
                };
                acts.insert(record.sequence, by);
            }
            _ => {}
        }
    }
    Member {
        operation: name,
        records: &op.records,
        elements: &op.read.elements,
        before: &op.before,
        pairs: &op.pairs,
        bindings,
        acts,
        reached,
        forms: forms.clone(),
    }
}

/// The forms graph of these tests: `app` asks income, `report` states score.
fn forms() -> Forms {
    let mut forms = Forms::default();
    forms.asked.insert(
        "app".into(),
        BTreeMap::from([(
            "income".to_owned(),
            json!({"document_type": "app", "label": "Income"}),
        )]),
    );
    forms.stated.insert(
        "score".into(),
        BTreeMap::from([(
            "report".to_owned(),
            json!({"document_type": "report", "label": "Score"}),
        )]),
    );
    forms
}

/// An applicant submits the application with its income and the score its report states.
fn filing(with_score: bool) -> Op {
    let mut records = vec![
        record(1, 10, None, binding("me", "person", "a", "applicant")),
        record(2, 20, Some("c"), act("submit", "me", "app")),
        record(3, 20, Some("c"), fact("income")),
    ];
    if with_score {
        records.push(record(4, 20, Some("c"), document("report")));
        records.push(record(5, 20, Some("c"), fact("score")));
    }
    traced(records, &[])
}

fn step<'a>(built: &'a Built, name: &str) -> &'a Step {
    built
        .steps
        .iter()
        .find(|step| step.name == name)
        .unwrap_or_else(|| panic!("no step {name}: {:?}", built.steps))
}

#[test]
fn a_group_gives_its_asked_fields_as_requirements_and_the_rest_as_products() {
    let (one, two) = (filing(true), filing(true));
    let built = build(
        "key",
        &[
            member(&one, "op-1", &forms(), Some((30, 9))),
            member(&two, "op-2", &forms(), Some((30, 9))),
        ],
    )
    .expect("built");
    assert_eq!(
        built.slots,
        [
            json!({"name": "applicant", "role": "applicant", "kind": "person", "repeats": false, "required": true})
        ]
    );
    let submit = step(&built, "submit");
    assert_eq!(submit.by, "applicant");
    assert_eq!(submit.document_type.as_deref(), Some("app"));
    assert_eq!(submit.requires, [("income".to_owned(), None)]);
    assert_eq!(submit.produces, [("score".to_owned(), None, "read")]);
    assert!(submit.outcome);
    assert!(built.partial.is_empty());
    // The asked field and the read product carry the line the forms graph states.
    let declared: Vec<&Value> = built
        .lines
        .iter()
        .filter_map(|(_, declared, _)| declared.as_ref())
        .collect();
    assert_eq!(declared.len(), 2, "{:?}", built.lines);
}

#[test]
fn a_line_one_operation_lacks_is_left_out_and_listed_with_its_count() {
    let (one, two) = (filing(true), filing(false));
    let built = build(
        "key",
        &[
            member(&one, "op-1", &forms(), Some((30, 9))),
            member(&two, "op-2", &forms(), Some((30, 9))),
        ],
    )
    .expect("built");
    assert!(step(&built, "submit").produces.is_empty());
    assert_eq!(
        built.partial,
        [json!({"step": "submit", "produces": "score", "class": "read", "count": 1, "of": 2})]
    );
}

#[test]
fn a_fact_about_an_unbound_identity_is_listed_and_one_about_a_bound_one_names_its_slot() {
    let records = vec![
        record(1, 10, None, binding("me", "person", "a", "applicant")),
        record(2, 20, Some("c"), act("submit", "me", "app")),
        record(3, 20, Some("c"), fact_about("age", "person", "a")),
        record(4, 20, Some("c"), fact_about("age", "person", "nobody")),
    ];
    let op = traced(records, &[]);
    let built = build("key", &[member(&op, "op-1", &forms(), Some((30, 9)))]).expect("built");
    assert_eq!(
        step(&built, "submit").produces,
        [("age".to_owned(), Some("applicant".to_owned()), "stated")]
    );
    assert_eq!(
        built.unbound,
        [json!({"field": "age", "kind": "person", "count": 1, "of": 1})]
    );
}

#[test]
fn a_fact_does_not_choose_a_binding_with_a_colliding_colon_spelling() {
    let records = vec![
        record(
            1,
            10,
            None,
            binding("me", "person:dept", "boss", "applicant"),
        ),
        record(2, 20, Some("c"), act("submit", "me", "app")),
        record(3, 20, Some("c"), fact_about("age", "person:dept", "boss")),
        record(
            4,
            20,
            Some("c"),
            fact_about("income", "person", "dept:boss"),
        ),
    ];
    let op = traced(records, &[]);
    let built = build("key", &[member(&op, "op-1", &forms(), Some((30, 9)))]).expect("built");
    assert_eq!(
        step(&built, "submit").produces,
        [("age".to_owned(), Some("applicant".to_owned()), "stated")]
    );
    assert!(step(&built, "submit").requires.is_empty());
    assert_eq!(
        built.unbound,
        [json!({"field":"income", "kind":"person", "count":1, "of":1})]
    );
}

#[test]
fn two_acts_of_one_act_type_on_two_document_types_take_their_document_types() {
    let records = vec![
        record(1, 10, None, binding("me", "person", "a", "applicant")),
        record(2, 20, None, act("sign", "me", "w2")),
        record(3, 25, None, act("sign", "me", "w9")),
    ];
    let op = traced(records, &[]);
    let built = build("key", &[member(&op, "op-1", &forms(), Some((30, 9)))]).expect("built");
    let names: Vec<&str> = built.steps.iter().map(|step| step.name.as_str()).collect();
    assert_eq!(names, ["sign@w2", "sign@w9"]);

    // Control: one document type keeps the bare name.
    let records = vec![
        record(1, 10, None, binding("me", "person", "a", "applicant")),
        record(2, 20, None, act("sign", "me", "w2")),
        record(3, 25, None, act("file", "me", "w9")),
    ];
    let op = traced(records, &[]);
    let built = build("key", &[member(&op, "op-1", &forms(), Some((30, 9)))]).expect("built");
    let names: Vec<&str> = built.steps.iter().map(|step| step.name.as_str()).collect();
    assert_eq!(names, ["file", "sign"]);
}

#[test]
fn an_element_twice_is_numbered_by_the_elements_before_each_copy() {
    // inspect on b at 5 has nothing before it; inspect on b at 25 has the submit on a before it.
    let records = vec![
        record(1, 1, None, binding("me", "person", "a", "applicant")),
        record(2, 5, None, act("inspect", "me", "b")),
        record(3, 10, None, act("submit", "me", "a")),
        record(4, 25, None, act("inspect", "me", "b")),
    ];
    let op = traced(records, &[("b", "a")]);
    let built = build("key", &[member(&op, "op-1", &forms(), Some((30, 9)))]).expect("built");
    let names: Vec<&str> = built.steps.iter().map(|step| step.name.as_str()).collect();
    assert_eq!(names, ["inspect#1", "inspect#2", "submit"]);
    assert!(step(&built, "inspect#1").after.is_empty());
    assert_eq!(step(&built, "inspect#2").after, ["submit"]);
    assert!(step(&built, "inspect#2").outcome);
}

/// X produces f as stated, Y's document type asks f.
fn producer_then_requirer(needs: &[(&str, &str)]) -> Op {
    let records = vec![
        record(1, 1, None, binding("me", "person", "a", "applicant")),
        record(2, 10, Some("c1"), act("x", "me", "draft")),
        record(3, 10, Some("c1"), fact("income")),
        record(4, 20, Some("c2"), act("y", "me", "app")),
        record(5, 20, Some("c2"), fact("income")),
    ];
    traced(records, needs)
}

#[test]
fn a_product_whose_edge_the_trace_does_not_show_is_left_out_and_its_requirement_stays() {
    let op = producer_then_requirer(&[]);
    let built = build("key", &[member(&op, "op-1", &forms(), Some((30, 9)))]).expect("built");
    assert!(step(&built, "x").produces.is_empty());
    assert_eq!(step(&built, "y").requires, [("income".to_owned(), None)]);
    assert!(
        step(&built, "y").after.is_empty(),
        "the trace leaves x and y unordered"
    );
    assert_eq!(
        built.order_not_observed,
        [
            json!({"step": "x", "produces": "income", "class": "stated", "required_by": "y", "reason": "order_not_observed"})
        ]
    );

    // Control: app needs draft, so the trace places x before y and the product stays.
    let op = producer_then_requirer(&[("app", "draft")]);
    let built = build("key", &[member(&op, "op-1", &forms(), Some((30, 9)))]).expect("built");
    assert_eq!(
        step(&built, "x").produces,
        [("income".to_owned(), None, "stated")]
    );
    assert_eq!(step(&built, "y").after, ["x"]);
    assert!(built.order_not_observed.is_empty());
}

/// The candidate document `build` gives, in `define`'s grammar, each requirement typed text.
fn document_of(built: &Built) -> Value {
    let steps: Vec<Value> = built
        .steps
        .iter()
        .map(|step| {
            let requires: Vec<Value> = step
                .requires
                .iter()
                .map(|(field, _)| json!({"field": field, "value_type": "text"}))
                .collect();
            let produces: Vec<Value> = step
                .produces
                .iter()
                .map(|(field, _, class)| json!({"field": field, "class": class}))
                .collect();
            let mut view = json!({"name": step.name, "act": step.act, "by": step.by,
                "after": step.after, "outcome": step.outcome, "requires": requires,
                "produces": produces});
            if let Some(document_type) = &step.document_type {
                view["document_type"] = json!(document_type);
            }
            view
        })
        .collect();
    json!({"operation_types": [{"id": "t", "version": 1, "slots": built.slots, "steps": steps}]})
}

#[test]
fn the_unordered_candidate_compiles_with_its_steps_unordered() {
    let op = producer_then_requirer(&[]);
    let built = build("key", &[member(&op, "op-1", &forms(), Some((30, 9)))]).expect("built");
    assert!(step(&built, "y").after.is_empty() && step(&built, "x").after.is_empty());
    compile_document(&document_of(&built), &Available::new())
        .unwrap_or_else(|refusal| panic!("define refuses the candidate: {refusal}"));
}

#[test]
fn a_product_against_the_traces_order_is_left_out_and_define_refuses_no_cycle() {
    // y on app asks income in c1, x on draft states it in c2, and draft needs app: the trace
    // places y before x, and the edge from x's product to y's requirement would close a cycle.
    let records = vec![
        record(1, 1, None, binding("me", "person", "a", "applicant")),
        record(2, 10, Some("c1"), act("y", "me", "app")),
        record(3, 10, Some("c1"), fact("income")),
        record(4, 20, Some("c2"), act("x", "me", "draft")),
        record(5, 20, Some("c2"), fact("income")),
    ];
    let op = traced(records, &[("draft", "app")]);
    let built = build("key", &[member(&op, "op-1", &forms(), Some((30, 9)))]).expect("built");
    assert!(step(&built, "x").produces.is_empty(), "{:?}", built.steps);
    assert_eq!(step(&built, "x").after, ["y"]);
    assert_eq!(step(&built, "y").requires, [("income".to_owned(), None)]);
    assert_eq!(
        built.order_not_observed,
        [
            json!({"step": "x", "produces": "income", "class": "stated", "required_by": "y", "reason": "order_not_observed"})
        ]
    );
    let document = document_of(&built);
    compile_document(&document, &Available::new())
        .unwrap_or_else(|refusal| panic!("define refuses the candidate: {refusal}"));

    // Control: with the product put back, define refuses the cycle its edge closes.
    let mut cyclic = document;
    for held in cyclic["operation_types"][0]["steps"]
        .as_array_mut()
        .expect("steps")
    {
        if held["name"] == "x" {
            held["produces"] = json!([{"field": "income", "class": "stated"}]);
        }
    }
    let refused = compile_document(&cyclic, &Available::new()).expect_err("a cycle");
    assert_eq!(refused.code, "derived_cycle", "{refused}");
}

#[test]
fn two_copies_with_the_same_elements_before_them_are_numbered_by_the_elements_after() {
    // file on c needs b: the inspect at 5 is before it, the inspect at 7 after. Neither inspect
    // has an element before it, so the elements after them order the two.
    let records = vec![
        record(1, 1, None, binding("me", "person", "a", "applicant")),
        record(2, 5, None, act("inspect", "me", "b")),
        record(3, 6, None, act("file", "me", "c")),
        record(4, 7, None, act("inspect", "me", "b")),
    ];
    let op = traced(records, &[("c", "b")]);
    let built = build("key", &[member(&op, "op-1", &forms(), Some((30, 9)))]).expect("built");
    let names: Vec<&str> = built.steps.iter().map(|step| step.name.as_str()).collect();
    assert_eq!(names, ["file", "inspect#1", "inspect#2"]);
    assert!(step(&built, "inspect#1").after.is_empty());
    assert!(step(&built, "inspect#2").after.is_empty());
    // The copy with file after it sorts first: the canonical form of [file] before that of [].
    assert_eq!(step(&built, "file").after, ["inspect#1"]);
    assert!(step(&built, "inspect#2").outcome);
}

#[test]
fn a_field_two_operations_spell_in_two_cases_gives_one_line() {
    let one = filing(true);
    let two = traced(
        vec![
            record(1, 10, None, binding("me", "person", "a", "applicant")),
            record(2, 20, Some("c"), act("submit", "me", "app")),
            record(3, 20, Some("c"), fact("Income")),
            record(4, 20, Some("c"), document("report")),
            record(5, 20, Some("c"), fact("SCORE")),
        ],
        &[],
    );
    let built = build(
        "key",
        &[
            member(&one, "op-1", &forms(), Some((30, 9))),
            member(&two, "op-2", &forms(), Some((30, 9))),
        ],
    )
    .expect("built");
    let submit = step(&built, "submit");
    assert_eq!(submit.requires, [("income".to_owned(), None)]);
    assert_eq!(submit.produces, [("score".to_owned(), None, "read")]);
    assert!(built.partial.is_empty(), "{:?}", built.partial);
}

#[test]
fn bindings_of_one_role_with_two_kinds_refuse_slot_kind_mixed() {
    let person = traced(
        vec![
            record(1, 1, None, binding("me", "person", "a", "applicant")),
            record(2, 10, None, act("submit", "me", "app")),
        ],
        &[],
    );
    let company = traced(
        vec![
            record(1, 1, None, binding("me", "company", "c", "applicant")),
            record(2, 10, None, act("submit", "me", "app")),
        ],
        &[],
    );
    let refused = build(
        "key",
        &[
            member(&person, "op-1", &forms(), Some((30, 9))),
            member(&company, "op-2", &forms(), Some((30, 9))),
        ],
    )
    .expect_err("mixed");
    assert_eq!(refused.code, "slot_kind_mixed");
    assert!(refused.message.contains("applicant"), "{}", refused.message);
}

#[test]
fn the_outcome_must_be_one_step_and_must_exist() {
    let records = || {
        vec![
            record(1, 1, None, binding("me", "person", "a", "applicant")),
            record(2, 10, None, act("submit", "me", "app")),
            record(3, 20, None, act("file", "me", "other")),
        ]
    };
    let (one, two) = (traced(records(), &[]), traced(records(), &[]));
    let refused = build(
        "key",
        &[
            member(&one, "op-1", &forms(), Some((15, 9))),
            member(&two, "op-2", &forms(), Some((25, 9))),
        ],
    )
    .expect_err("mixed");
    assert_eq!(refused.code, "outcome_mixed");
    assert!(refused.message.contains("file: 1") && refused.message.contains("submit: 1"));

    let refused = build(
        "key",
        &[
            member(&one, "op-1", &forms(), Some((15, 9))),
            member(&two, "op-2", &forms(), None),
        ],
    )
    .expect_err("none");
    assert_eq!(refused.code, "no_outcome");
    assert!(refused.message.contains("op-2"), "{}", refused.message);
}

#[test]
fn acts_of_one_element_under_two_qualifiers_refuse_slot_unresolved() {
    let qualified = |qualifier: &str| {
        traced(
            vec![
                record(
                    1,
                    1,
                    None,
                    json!({"kind": "binding", "slot": "me", "identity": identity("person", "a"),
                        "role": "applicant", "qualifier": qualifier}),
                ),
                record(2, 10, None, act("submit", "me", "app")),
            ],
            &[],
        )
    };
    let (one, two) = (qualified("first"), qualified("second"));
    let refused = build(
        "key",
        &[
            member(&one, "op-1", &forms(), Some((30, 9))),
            member(&two, "op-2", &forms(), Some((30, 9))),
        ],
    )
    .expect_err("two qualifiers");
    assert_eq!(refused.code, "slot_unresolved");
}
