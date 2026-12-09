//! The field names a document gives, and the canonical name each is written as.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use super::{conditions, fold};

/// Visit each field name a document gives: the field of every requirement and product of its
/// step types and of the steps of its operation types, and the `field` and `as` of every
/// supply. `visit` is told whether the name is a supply's.
fn each_field_name(document: &mut Value, visit: &mut dyn FnMut(&mut Value, bool)) {
    let mut visit_step = |step: &mut Value| {
        for (list, keys) in [
            ("requires", &["field"][..]),
            ("gap_codes", &["field"][..]),
            ("produces", &["field"][..]),
            ("supplies", &["field", "as"][..]),
        ] {
            let entries = step
                .get_mut(list)
                .and_then(Value::as_array_mut)
                .into_iter()
                .flatten();
            for entry in entries {
                for key in keys {
                    if let Some(name) = entry.get_mut(*key) {
                        visit(name, list == "supplies");
                    }
                }
            }
        }
    };
    let step_types = document
        .get_mut("step_types")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten();
    for step_type in step_types {
        visit_step(step_type);
    }
    let types = document
        .get_mut("operation_types")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten();
    for type_ in types {
        let steps = type_
            .get_mut("steps")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten();
        for step in steps {
            visit_step(step);
        }
    }
    // A requirement links to each field it reads as a fact (ADR-222 A3.7), so those fields
    // are named as a step's requirements are.
    let types = document
        .get_mut("operation_types")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten();
    for type_ in types {
        // Only conditions reached from requirements or variants participate in their Forms
        // field lookup. A rule or unused condition may read other facts.
        let required = conditions::required_condition_indices(type_);
        if let Some(conditions) = type_.get_mut("conditions").and_then(Value::as_array_mut) {
            for index in required {
                if let Some(terms) = conditions[index]
                    .get_mut("holds")
                    .and_then(Value::as_array_mut)
                {
                    for term in terms {
                        if let Some(field) =
                            term.get_mut("fact").and_then(|fact| fact.get_mut("field"))
                        {
                            visit(field, false);
                        }
                    }
                }
            }
        }
        for (list, conjunction) in [("requirements", "holds"), ("variants", "when")] {
            let terms = type_
                .get_mut(list)
                .and_then(Value::as_array_mut)
                .into_iter()
                .flatten()
                .filter_map(|entry| entry.get_mut(conjunction))
                .filter_map(Value::as_array_mut)
                .flatten();
            for term in terms {
                if let Some(name) = term.get_mut("fact").and_then(|fact| fact.get_mut("field")) {
                    visit(name, false);
                }
            }
        }
    }
    // A declared fact names a loaded field (ADR-222 A4.1).
    let types = document
        .get_mut("operation_types")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten();
    for type_ in types {
        let entries = type_
            .get_mut("facts")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten();
        for entry in entries {
            if let Some(name) = entry.get_mut("field") {
                visit(name, false);
            }
        }
    }
}

/// The field names a document's requirements and products give, as written.
pub(crate) fn named_fields(document: &Value) -> BTreeSet<String> {
    let mut document = document.clone();
    let mut named = BTreeSet::new();
    each_field_name(&mut document, &mut |name, supply| {
        if let (false, Some(name)) = (supply, name.as_str()) {
            named.insert(name.to_owned());
        }
    });
    named
}

/// Write each field name of a document, a supply's included, as the canonical name in
/// `canonical` (keyed by folded name) that it folds to, so that a requirement, a product and a
/// supply naming one field in another case or spacing compare equal and the stored bytes carry
/// the canonical name. A name that folds to none is left as written.
pub(crate) fn write_canonical_field_names(
    document: &mut Value,
    canonical: &BTreeMap<String, String>,
) {
    each_field_name(document, &mut |name, _| {
        if let Some(canonical) = name
            .as_str()
            .and_then(|written| canonical.get(&fold(written)))
        {
            *name = Value::String(canonical.clone());
        }
    });
}
