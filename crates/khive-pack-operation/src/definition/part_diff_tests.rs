use serde_json::{json, Value};

use super::diff;

/// A part as `contract_parts::project` gives it, its digest standing in as its content's text.
fn part(name: &str, content: Value) -> Value {
    json!({ "part": name, "content": content, "digest": content.to_string(), "approvers": ["clerk"] })
}

fn step(name: &str, rules: Value, variants: Value) -> Value {
    json!({ "name": name, "definition": { "act": name, "by": "clerk" }, "after": [], "rules": rules, "variants": variants })
}

fn slot_part(steps: Value) -> Value {
    part(
        "slot:clerk",
        json!({ "slot": { "role": "clerk" }, "steps": steps }),
    )
}

fn requirement_part(name: &str, holds: Value) -> Value {
    part(
        &format!("requirement:{name}"),
        json!({
            "requirement": { "holds": holds },
            "slots": [{ "name": "applicant", "definition": { "role": "applicant" } }],
            "facts": [],
            "conditions": {},
        }),
    )
}

fn outcome(step: &str) -> Value {
    part("outcome", json!({ "step": step }))
}

fn entry<'a>(entries: &'a [Value], name: &str) -> &'a Value {
    entries
        .iter()
        .find(|entry| entry["part"] == json!(name))
        .unwrap_or_else(|| panic!("no entry for {name} in {entries:?}"))
}

#[test]
fn identical_versions_mark_every_part_unchanged_and_name_nothing_under_it() {
    let base = vec![
        requirement_part("identity", json!(["a"])),
        slot_part(json!([step("file", json!([]), json!([]))])),
        outcome("file"),
    ];
    let entries = diff(&base, &base);
    assert_eq!(entries.len(), 3);
    for entry in &entries {
        assert_eq!(entry["change"], json!("unchanged"), "{entry}");
        assert_eq!(entry["digest"], entry["base_digest"], "{entry}");
        for kind in ["requirements", "slots", "steps", "rules", "variants"] {
            assert!(entry.get(kind).is_none(), "{entry}");
        }
    }
}

#[test]
fn an_added_step_changes_its_slot_part_and_leaves_the_others_unchanged() {
    let base = vec![
        requirement_part("identity", json!(["a"])),
        slot_part(json!([step("file", json!([]), json!([]))])),
        outcome("file"),
    ];
    let proposed = vec![
        requirement_part("identity", json!(["a"])),
        slot_part(json!([
            step("file", json!([]), json!([])),
            step("stamp", json!([]), json!([]))
        ])),
        outcome("file"),
    ];
    let entries = diff(&base, &proposed);
    let slot = entry(&entries, "slot:clerk");
    assert_eq!(slot["change"], json!("changed"));
    assert_eq!(slot["steps"], json!({ "added": ["stamp"] }));
    assert!(slot.get("slots").is_none(), "{slot}");
    assert_eq!(
        entry(&entries, "requirement:identity")["change"],
        json!("unchanged")
    );
    assert_eq!(entry(&entries, "outcome")["change"], json!("unchanged"));
}

#[test]
fn a_removed_requirement_is_listed_with_its_base_digest_and_no_digest() {
    let removed = requirement_part("identity", json!(["a"]));
    let base = vec![removed.clone(), outcome("file")];
    let proposed = vec![outcome("file")];
    let entries = diff(&base, &proposed);
    let entry = entry(&entries, "requirement:identity");
    assert_eq!(entry["change"], json!("removed"));
    assert_eq!(entry["base_digest"], removed["digest"]);
    assert!(entry.get("digest").is_none(), "{entry}");
    assert_eq!(entry["requirements"], json!({ "removed": ["identity"] }));
    assert_eq!(entry["slots"], json!({ "removed": ["applicant"] }));
}

#[test]
fn an_added_part_has_a_digest_and_no_base_digest() {
    let base = vec![outcome("file")];
    let proposed = vec![requirement_part("identity", json!(["a"])), outcome("file")];
    let entries = diff(&base, &proposed);
    let entry = entry(&entries, "requirement:identity");
    assert_eq!(entry["change"], json!("added"));
    assert!(entry.get("base_digest").is_none(), "{entry}");
    assert_eq!(entry["requirements"], json!({ "added": ["identity"] }));
}

#[test]
fn a_changed_requirement_names_the_requirement_and_not_its_unchanged_slot() {
    let base = vec![requirement_part("identity", json!(["a"]))];
    let proposed = vec![requirement_part("identity", json!(["b"]))];
    let entries = diff(&base, &proposed);
    let entry = entry(&entries, "requirement:identity");
    assert_eq!(entry["change"], json!("changed"));
    assert_eq!(entry["requirements"], json!({ "changed": ["identity"] }));
    assert!(entry.get("slots").is_none(), "{entry}");
}

#[test]
fn rules_are_named_by_step_action_and_requirement_and_numbered_when_two_share_a_name() {
    let rule = |requirement: &str, status: &str| json!({ "step": "file", "action": "require", "requirement": requirement, "when": [], "unless": [], "status": status });
    let base = vec![slot_part(json!([step(
        "file",
        json!([rule("identity", "active"), rule("identity", "active")]),
        json!([])
    )]))];
    let proposed = vec![slot_part(json!([step(
        "file",
        json!([
            rule("identity", "active"),
            rule("identity", "retired"),
            rule("residence", "active")
        ]),
        json!([])
    )]))];
    let entries = diff(&base, &proposed);
    let slot = entry(&entries, "slot:clerk");
    assert_eq!(
        slot["rules"],
        json!({ "added": ["file/require/residence"], "changed": ["file/require/identity#2"] })
    );
    assert!(slot.get("steps").is_none(), "{slot}");
}

#[test]
fn a_variant_added_or_changed_under_a_step_is_named_once() {
    let variant = |when: Value| json!({ "name": "in_person", "position": 0, "when": when, "steps": ["file", "stamp"], "conditions": {} });
    let other = json!({ "name": "by_post", "position": 1, "when": [], "steps": ["mail"], "conditions": {} });
    let base = vec![slot_part(json!([
        step("file", json!([]), json!([variant(json!([1]))])),
        step("stamp", json!([]), json!([variant(json!([1]))]))
    ]))];
    let proposed = vec![slot_part(json!([
        step(
            "file",
            json!([]),
            json!([variant(json!([2])), other.clone()])
        ),
        step("stamp", json!([]), json!([variant(json!([2])), other]))
    ]))];
    let entries = diff(&base, &proposed);
    let slot = entry(&entries, "slot:clerk");
    assert_eq!(
        slot["variants"],
        json!({ "added": ["by_post"], "changed": ["in_person"] })
    );
    assert!(slot.get("steps").is_none(), "{slot}");
}

#[test]
fn a_moved_outcome_names_the_step_it_leaves_and_the_one_it_takes() {
    let entries = diff(&[outcome("file")], &[outcome("stamp")]);
    let entry = entry(&entries, "outcome");
    assert_eq!(entry["change"], json!("changed"));
    assert_eq!(
        entry["steps"],
        json!({ "added": ["stamp"], "removed": ["file"] })
    );
}

#[test]
fn a_changed_slot_definition_is_named_under_the_slot_part() {
    let base = vec![slot_part(json!([step("file", json!([]), json!([]))]))];
    let mut proposed = base.clone();
    proposed[0]["content"]["slot"] = json!({ "role": "registrar" });
    proposed[0]["digest"] = json!(proposed[0]["content"].to_string());
    let entries = diff(&base, &proposed);
    assert_eq!(
        entry(&entries, "slot:clerk")["slots"],
        json!({ "changed": ["clerk"] })
    );
}
