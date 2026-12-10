//! Exercise the exporter and all three real replay guards, not just the predicate.

use serde_json::{json, Value};

use super::super::super::{document_format, params, replay_premises, rule_origin};
use crate::vocab::{FIELD, FORM, FORM_ITEM, FORM_RULE, FORM_SUBJECT};

fn rule(properties: Value) -> Value {
    let mut properties = properties.as_object().unwrap().clone();
    properties.insert("form_key".to_owned(), json!("form:F@1"));
    json!({"key":"rule:F@1:R","type":FORM_RULE,"properties":properties})
}

fn item(properties: Value) -> Value {
    let mut properties = properties.as_object().unwrap().clone();
    properties.insert("item_kind".to_owned(), json!("text"));
    json!({"key":"item:F@1:I","type":FORM_ITEM,"properties":properties})
}

fn document(node: Value, format: &str) -> Value {
    json!({"format":format,"nodes":[
        {"key":"form:F@1","type":FORM,"properties":{}},
        {"key":"subject:F@1:party","type":FORM_SUBJECT,
            "properties":{"form_key":"form:F@1","subject_id":"party"}},
        node
    ],"edges":[]})
}

#[test]
fn role_issuer_format_includes_earlier_value_types_and_rejects_downgrades() {
    let node = json!({"type": FORM, "properties": {"role_issuer_classes": []}});
    assert_eq!(
        document_format::export_format(std::slice::from_ref(&node)),
        "khive.forms/4"
    );
    for format in ["khive.forms/1", "khive.forms/2", "khive.forms/3"] {
        let error = document_format::check_node(format, &node).expect_err("must refuse downgrade");
        assert!(error
            .to_string()
            .contains("require document format khive.forms/4"));
    }
    let boolean_field = json!({"type": FIELD, "properties": {"value_type": "boolean"}});
    assert!(document_format::check_node("khive.forms/4", &boolean_field).is_ok());
    assert!(document_format::check_node("khive.forms/4", &node).is_ok());
}

fn guards(doc: &Value) -> [(&'static str, Result<(), khive_runtime::RuntimeError>); 3] {
    let args = params::args(doc.clone()).unwrap();
    [
        ("necessity", super::check(&args)),
        ("premises", replay_premises::check(&args)),
        ("origin", rule_origin::replay(&args)),
    ]
}

#[test]
fn every_semantic_shape_has_the_same_export_and_three_replay_decisions() {
    let cases = [
        ("legacy printed", rule(json!({"source_page":1})), false),
        (
            "explicit printed",
            rule(json!({"origin":"printed","source_page":1})),
            false,
        ),
        (
            "legacy flat pending",
            rule(json!({"premises_pending":[{"field":"Missing"}]})),
            false,
        ),
        (
            "legacy required item",
            item(json!({"necessity":"required"})),
            false,
        ),
        (
            "legacy optional item",
            item(json!({"necessity":"optional"})),
            false,
        ),
        ("omitted necessity", item(json!({})), false),
        ("null necessity", item(json!({"necessity":null})), false),
        (
            "passive proposal",
            item(
                json!({"proposed_field":{"name":"Name","definition":"The name","value_type":"text"}}),
            ),
            false,
        ),
        (
            "raw when",
            rule(json!({"when":{"all":[{"field":"A"}]}})),
            true,
        ),
        ("null when", rule(json!({"when":null})), true),
        ("malformed when", rule(json!({"when":false})), true),
        ("empty when", rule(json!({"when":[]})), true),
        (
            "grouped pending",
            rule(json!({"premise_groups":[[{"pending":{"field":"Missing"}}]]})),
            true,
        ),
        (
            "scoped pending",
            rule(json!({"premise_groups":[[{"pending":{"field":"Missing"},"subject":"party"}]]})),
            true,
        ),
        (
            "scoped alternatives",
            rule(
                json!({"premise_groups":[[{"pending":{"field":"Missing"}}],[{"pending":{"field":"Other"},"subject":"party"}]]}),
            ),
            true,
        ),
        (
            "bound grouped",
            rule(json!({"premise_groups":[[{"target":"field:A"}]]})),
            true,
        ),
        ("null groups", rule(json!({"premise_groups":null})), true),
        (
            "learned",
            rule(json!({"origin":"learned","evidence":["opaque:1"]})),
            true,
        ),
        (
            "learned without evidence",
            rule(json!({"origin":"learned"})),
            true,
        ),
        (
            "learned grouped",
            rule(
                json!({"origin":"learned","evidence":["opaque:1"],"premise_groups":[[{"pending":{"field":"Missing"}}]]}),
            ),
            true,
        ),
        (
            "evidence without origin",
            rule(json!({"evidence":["opaque:1"]})),
            true,
        ),
        (
            "printed evidence",
            rule(json!({"origin":"printed","evidence":["opaque:1"]})),
            true,
        ),
        ("null evidence", rule(json!({"evidence":null})), true),
        (
            "explicit unstated",
            item(json!({"necessity":"not_stated"})),
            true,
        ),
    ];
    for (name, node, needs_v2) in cases {
        let doc = document(node, "khive.forms/1");
        let expected = if needs_v2 {
            "khive.forms/2"
        } else {
            "khive.forms/1"
        };
        assert_eq!(
            document_format::export_format(doc["nodes"].as_array().unwrap()),
            expected,
            "{name}"
        );
        for (guard, result) in guards(&doc) {
            if needs_v2 {
                let error = result.expect_err(name).to_string();
                assert!(
                    error.contains("requires document format khive.forms/2")
                        || error.contains("require document format khive.forms/2"),
                    "{name}, {guard}: {error}"
                );
            } else {
                result.unwrap_or_else(|error| panic!("{name}, {guard}: {error}"));
            }
        }
    }
}

#[test]
fn valid_v2_features_pass_every_guard_without_erasing_shape_checks() {
    for node in [
        rule(json!({"premise_groups":[[{"pending":{"field":"Missing"}}]]})),
        rule(json!({"premise_groups":[[{"pending":{"field":"Missing"},"subject":"party"}]]})),
        rule(
            json!({"origin":"learned","evidence":["opaque:1"],"premise_groups":[[{"pending":{"field":"Missing"}}]]}),
        ),
        item(json!({"necessity":"not_stated"})),
    ] {
        for (guard, result) in guards(&document(node, "khive.forms/2")) {
            result.unwrap_or_else(|error| panic!("{guard}: {error}"));
        }
    }
    let args = |node| params::args(document(node, "khive.forms/2")).unwrap();
    let error = replay_premises::check(&args(rule(json!({"premise_groups":null})))).unwrap_err();
    assert!(
        error.to_string().contains("invalid premise_groups"),
        "{error}"
    );
    let error = replay_premises::check(&args(rule(
        json!({"premise_groups":[[{"target":"field:missing"}]]}),
    )))
    .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("target \"field:missing\" is missing"),
        "{error}"
    );
    let error = replay_premises::check(&args(rule(
        json!({"premise_groups":[[{"pending":{"field":"Missing"},"subject":"undeclared"}]]}),
    )))
    .unwrap_err();
    assert!(
        error.to_string().contains("not uniquely declared"),
        "{error}"
    );
    let error = rule_origin::replay(&args(rule(json!({"evidence":null})))).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("printed rule has no learned evidence"),
        "{error}"
    );
    let error =
        rule_origin::replay(&args(rule(json!({"origin":"learned","evidence":[]})))).unwrap_err();
    assert!(
        error.to_string().contains("1–16 evidence references"),
        "{error}"
    );
    let error = super::check(&args(item(
        json!({"necessity":"not_stated","relation":"states"}),
    )))
    .unwrap_err();
    assert!(
        error.to_string().contains("stating line has no necessity"),
        "{error}"
    );
}

#[test]
fn field_value_types_and_proposals_require_version_three() {
    for value_type in ["boolean", "list"] {
        for kind in [FIELD.to_owned(), format!(" {FIELD} ")] {
            let node = json!({"key":"field:example", "type":kind,
                "properties":{"value_type":value_type}});
            assert_eq!(
                document_format::export_format(std::slice::from_ref(&node)),
                "khive.forms/3"
            );
            for marker in ["khive.forms/1", "khive.forms/2"] {
                for (guard, result) in guards(&document(node.clone(), marker)) {
                    let error = result.expect_err(guard).to_string();
                    assert!(
                        error.contains("require document format khive.forms/3"),
                        "{guard}: {error}"
                    );
                }
            }
            for (guard, result) in guards(&document(node, "khive.forms/3")) {
                result.unwrap_or_else(|error| panic!("{guard}: {error}"));
            }
        }
        for kind in [FORM_ITEM.to_owned(), format!(" {FORM_ITEM} ")] {
            let mut proposal = item(json!({"proposed_field": {
                "name":"Example", "definition":"An example", "value_type":value_type,
                "aliases":[], "values":[], "exclusive":false
            }}));
            proposal["type"] = json!(kind);
            assert_eq!(
                document_format::export_format(std::slice::from_ref(&proposal)),
                "khive.forms/3"
            );
            for marker in ["khive.forms/1", "khive.forms/2"] {
                for (guard, result) in guards(&document(proposal.clone(), marker)) {
                    let error = result.expect_err(guard).to_string();
                    assert!(
                        error.contains("require document format khive.forms/3"),
                        "{guard}: {error}"
                    );
                }
            }
            for (guard, result) in guards(&document(proposal, "khive.forms/3")) {
                result.unwrap_or_else(|error| panic!("{guard}: {error}"));
            }
        }
    }
}

#[test]
fn text_only_proposals_keep_the_older_format() {
    let proposal = item(json!({"proposed_field": {
        "name":"Example", "definition":"An example", "value_type":"text",
        "aliases":[], "values":[], "exclusive":false
    }}));
    let doc = document(proposal, "khive.forms/1");
    assert_eq!(
        document_format::export_format(doc["nodes"].as_array().unwrap()),
        "khive.forms/1"
    );
    for (guard, result) in guards(&doc) {
        result.unwrap_or_else(|error| panic!("{guard}: {error}"));
    }
}

#[test]
fn padded_types_and_mixed_documents_cannot_bypass_the_shared_guard() {
    for mut node in [
        rule(json!({"when":null})),
        item(json!({"necessity":"not_stated"})),
    ] {
        node["type"] = json!(format!(" {} ", node["type"].as_str().unwrap()));
        let mut doc = document(node, " khive.forms/1 ");
        doc["nodes"]
            .as_array_mut()
            .unwrap()
            .push(json!({"key":"last","type":FORM,"properties":{}}));
        for reverse in [false, true] {
            if reverse {
                doc["nodes"].as_array_mut().unwrap().reverse();
            }
            assert_eq!(
                document_format::export_format(doc["nodes"].as_array().unwrap()),
                "khive.forms/2"
            );
            for (guard, result) in guards(&doc) {
                let error = result.unwrap_err().to_string();
                assert!(error.contains("khive.forms/2"), "{guard}: {error}");
            }
        }
    }
    assert_eq!(document_format::export_format(&[]), "khive.forms/1");
    for (_, result) in guards(&json!({"format":"khive.forms/1","nodes":[],"edges":[]})) {
        result.unwrap();
    }
}
