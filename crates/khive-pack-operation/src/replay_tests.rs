use serde_json::json;

use super::{LabelTally, Owed, NOTHING_OWED};

fn owed(by: &[&str], via: &[&str]) -> Owed {
    Owed {
        by: by.iter().map(|slot| (*slot).to_owned()).collect(),
        via: via.iter().map(|slot| (*slot).to_owned()).collect(),
    }
}

#[test]
fn the_owed_set_is_the_by_slot_of_each_act_owed_item_and_its_via() {
    let view = json!({"items": [
        {"kind": "act_owed", "by": "signer", "via": {"slot": "registry"}},
        {"kind": "act_owed", "by": "clerk"},
        {"kind": "act_blocked", "by": "office", "via": {"slot": "portal"}},
        {"kind": "input_missing", "by": "office"},
        {"kind": "slot_unbound", "slot": "office"},
    ]});
    assert_eq!(Owed::of(&view), owed(&["clerk", "signer"], &["registry"]));
    assert_eq!(Owed::of(&json!({})), Owed::default());
}

#[test]
fn a_label_on_a_via_slot_agrees_and_does_not_agree_exactly() {
    let mut tally = LabelTally::default();
    tally.add("registry", &owed(&["signer"], &["registry"]));
    let counts = tally.counts();
    assert_eq!(counts["moments"], 1);
    assert_eq!(counts["agreed"], 1);
    assert_eq!(counts["agreed_exactly"], 0);
    assert_eq!(counts["misses"], json!([]));
}

#[test]
fn none_with_nothing_owed_agrees_exactly_and_with_an_act_owed_misses() {
    let mut tally = LabelTally::default();
    tally.add(NOTHING_OWED, &owed(&[], &[]));
    tally.add(NOTHING_OWED, &owed(&["signer"], &[]));
    let counts = tally.counts();
    assert_eq!(
        counts["labels"],
        json!([{"label": "none", "moments": 2, "agreed": 1, "agreed_exactly": 1}])
    );
    assert_eq!(
        counts["misses"],
        json!([{"label": "none", "owed": ["signer"], "count": 1}])
    );
}

#[test]
fn a_label_agrees_exactly_only_when_its_slot_alone_owes() {
    let mut tally = LabelTally::default();
    tally.add("signer", &owed(&["signer"], &[]));
    tally.add("signer", &owed(&["clerk", "signer"], &[]));
    tally.add("signer", &owed(&["clerk"], &[]));
    tally.add("signer", &owed(&[], &[]));
    tally.add("clerk", &owed(&["signer"], &[]));
    tally.add("signer", &owed(&["clerk"], &[]));
    let counts = tally.counts();
    assert_eq!(counts["moments"], 6);
    assert_eq!(counts["agreed"], 2);
    assert_eq!(counts["agreed_exactly"], 1);
    assert_eq!(
        counts["labels"],
        json!([
            {"label": "clerk", "moments": 1, "agreed": 0, "agreed_exactly": 0},
            {"label": "signer", "moments": 5, "agreed": 2, "agreed_exactly": 1},
        ])
    );
    // The largest miss first, then by label and owed set.
    assert_eq!(
        counts["misses"],
        json!([
            {"label": "signer", "owed": ["clerk"], "count": 2},
            {"label": "clerk", "owed": ["signer"], "count": 1},
            {"label": "signer", "owed": [], "count": 1},
        ])
    );
}
