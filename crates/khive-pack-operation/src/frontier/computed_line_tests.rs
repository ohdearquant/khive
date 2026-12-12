//! A computed line is never asked (ADR-223 A12.5): the frontier prints no row of its field for it,
//! so no fact is handed to `forms.check` as an answer to it.

use serde_json::{json, Value};

use super::FormCheck;

fn check(items: Vec<Value>) -> FormCheck {
    FormCheck {
        items: items
            .into_iter()
            .enumerate()
            .map(|(index, item)| (index.to_string(), item))
            .collect(),
        ..FormCheck::default()
    }
}

#[test]
fn a_computing_line_prints_no_row_of_its_field() {
    let computing =
        json!({"about": "applicant", "field": "Age band", "relation": "computes", "repeats": 3});
    assert_eq!(
        check(vec![computing.clone()]).printed_rows("applicant", "Age band"),
        0
    );
    let asking = json!({"about": "applicant", "field": "Age band", "repeats": 2});
    assert_eq!(
        check(vec![computing, asking]).printed_rows("Applicant", "age band"),
        2
    );
}
