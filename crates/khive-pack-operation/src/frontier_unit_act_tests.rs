use super::*;

fn person(key: &str) -> Identity {
    Identity {
        kind: "person".to_owned(),
        key: key.to_owned(),
        label: None,
        entity_id: None,
    }
}

/// A state holding acts of one step `sign`, in the order given, each `(identity key,
/// sequence, voided)`.
fn signed(held: &[(Option<&str>, i64, bool)]) -> State {
    let mut state = State::default();
    state.acts.insert(
        "sign".to_owned(),
        held.iter()
            .map(|(key, sequence, voided)| ActHeld {
                identity: key.map(person),
                sequence: *sequence,
                voided_by: voided.then_some(99),
            })
            .collect(),
    );
    state
}

fn matched(state: &State, unit: Option<&str>, repeats: bool) -> Option<i64> {
    let unit = unit.map(|key| person(key).identity_key());
    state
        .unit_act("sign", unit.as_ref(), repeats)
        .map(|act| act.sequence)
}

#[test]
fn a_repeating_slot_takes_only_an_act_naming_its_identity() {
    let state = signed(&[
        (None, 1, false),
        (Some("b"), 2, false),
        (Some("a"), 3, false),
    ]);
    assert_eq!(matched(&state, Some("a"), true), Some(3));
    assert_eq!(matched(&state, Some("c"), true), None);
}

#[test]
fn a_slot_that_does_not_repeat_takes_the_first_act_naming_its_identity_or_none() {
    let state = signed(&[
        (Some("b"), 1, false),
        (Some("a"), 2, false),
        (None, 3, false),
    ]);
    assert_eq!(matched(&state, Some("a"), false), Some(2));
    let state = signed(&[
        (Some("b"), 1, false),
        (None, 2, false),
        (Some("a"), 3, false),
    ]);
    assert_eq!(matched(&state, Some("a"), false), Some(2));
    let state = signed(&[(Some("b"), 1, false)]);
    assert_eq!(matched(&state, Some("a"), false), None);
}

#[test]
fn a_unit_with_no_identity_takes_the_first_act_in_the_order_records_apply() {
    // Under the observed basis records apply in observed order, so a later sequence can
    // apply first.
    let state = signed(&[(Some("b"), 7, false), (None, 4, false)]);
    assert_eq!(matched(&state, None, false), Some(7));
    assert_eq!(matched(&state, None, true), Some(7));
}

#[test]
fn a_voided_act_is_never_taken() {
    let state = signed(&[(Some("a"), 1, true), (None, 2, true), (Some("a"), 3, false)]);
    assert_eq!(matched(&state, Some("a"), true), Some(3));
    assert_eq!(matched(&state, Some("a"), false), Some(3));
    assert_eq!(matched(&state, None, false), Some(3));
}

#[test]
fn same_field_facts_use_the_identity_pair_and_ignore_metadata() {
    let legacy = Identity {
        kind: "person:dept".into(),
        key: "boss".into(),
        label: None,
        entity_id: None,
    };
    let modern = Identity {
        kind: "person".into(),
        key: "dept:boss".into(),
        label: None,
        entity_id: None,
    };
    let mut modern_with_metadata = modern.clone();
    modern_with_metadata.label = Some("renamed".into());
    modern_with_metadata.entity_id = Some(uuid::Uuid::new_v4().to_string());
    let fact = |sequence, who: Identity, value| Applied {
        sequence,
        observed_us: sequence,
        key: format!("fact-{sequence}"),
        recorded_by: None,
        payload: Payload::Fact {
            field: "status".into(),
            value: serde_json::json!(value),
            identity: Some(who),
        },
    };
    let state = State::apply(
        &[
            fact(1, legacy.clone(), "legacy"),
            fact(2, modern.clone(), "modern old"),
            fact(3, modern_with_metadata, "modern current"),
        ],
        &BTreeMap::new(),
    );
    assert_eq!(state.facts.len(), 2);
    assert_eq!(
        state.facts[&("status".into(), Some(legacy.identity_key()))].value,
        "legacy"
    );
    assert_eq!(
        state.facts[&("status".into(), Some(modern.identity_key()))].value,
        "modern current"
    );
}
