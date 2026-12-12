use std::cmp::Ordering;

use khive_storage::SqlValue;

use super::{json_path_keys, Cmp, JsonAt};
use crate::params::{Param, Params};

fn at(params: &mut Params) -> JsonAt {
    JsonAt::new("n.properties", vec!["a".into(), "b".into()], params)
}

#[test]
fn only_dotted_paths_of_plain_keys_are_accepted() {
    assert_eq!(
        json_path_keys("$.a.b_2"),
        Some(vec!["a".to_owned(), "b_2".to_owned()])
    );
    for path in [
        "$", "$.", "$.a.", "$.a-b", "a.b", "$.a[0]", "$..a", "$.\u{e9}",
    ] {
        assert_eq!(json_path_keys(path), None, "{path}");
    }
}

#[test]
fn each_operator_holds_on_the_orderings_it_names() {
    let table = [
        (Cmp::Eq, [false, true, false]),
        (Cmp::Ne, [true, false, true]),
        (Cmp::Lt, [true, false, false]),
        (Cmp::Lte, [true, true, false]),
        (Cmp::Gt, [false, false, true]),
        (Cmp::Gte, [false, true, true]),
    ];
    for (cmp, expected) in table {
        let got = [Ordering::Less, Ordering::Equal, Ordering::Greater].map(|o| cmp.holds(o));
        assert_eq!(got, expected, "{cmp:?}");
    }
}

#[test]
fn the_path_is_one_text_array_parameter() {
    let mut params = Params::default();
    let value = at(&mut params);
    assert_eq!(
        params.values(),
        &[Param::TextArray(vec!["a".into(), "b".into()])]
    );
    assert_eq!(
        value.is_missing(),
        "(json_typeof((n.properties::json #> $1)) IS NULL)"
    );
}

#[test]
fn an_all_digit_segment_steps_only_from_an_object() {
    let mut params = Params::default();
    let value = JsonAt::new("n.properties", vec!["a".into(), "0".into()], &mut params);
    assert_eq!(
        params.values(),
        &[
            Param::TextArray(vec!["a".into()]),
            Param::TextArray(vec!["a".into(), "0".into()]),
        ]
    );
    assert_eq!(
        value.is_missing(),
        "(json_typeof((CASE WHEN json_typeof(n.properties::json #> $1) = 'object' \
         THEN n.properties::json #> $2 END)) IS NULL)"
    );

    let mut params = Params::default();
    let value = JsonAt::new("n.properties", vec!["7".into()], &mut params);
    assert_eq!(
        params.values(),
        &[
            Param::TextArray(Vec::new()),
            Param::TextArray(vec!["7".into()]),
        ]
    );
    assert_eq!(
        value.is_missing(),
        "(json_typeof((CASE WHEN json_typeof(n.properties::json #> $1) = 'object' \
         THEN n.properties::json #> $2 END)) IS NULL)"
    );
}

#[test]
fn an_sql_null_compares_as_nothing_and_binds_nothing() {
    let mut params = Params::default();
    let value = at(&mut params);
    assert_eq!(
        value.compare(Cmp::Eq, &SqlValue::Null, &mut params),
        "FALSE"
    );
    assert_eq!(
        value.compare(Cmp::Ne, &SqlValue::Null, &mut params),
        "FALSE"
    );
    assert_eq!(params.values().len(), 1);
}

#[test]
fn numbers_bind_as_integers_or_floats_and_sort_below_text() {
    let mut params = Params::default();
    let value = at(&mut params);
    let integer = value.compare(Cmp::Lt, &SqlValue::Integer(3), &mut params);
    assert!(integer.contains("END) < $2"), "{integer}");
    // A stored text never sorts below a number.
    assert!(integer.contains("THEN FALSE ELSE FALSE"), "{integer}");
    let float = value.compare(Cmp::Gte, &SqlValue::Float(2.5), &mut params);
    assert!(float.contains("::float8 >= $3"), "{float}");
    let boolean = value.compare(Cmp::Eq, &SqlValue::Bool(true), &mut params);
    assert!(boolean.contains("END) = $4"), "{boolean}");
    let text = value.compare(Cmp::Gt, &SqlValue::Text("m".into()), &mut params);
    assert!(text.contains("COLLATE \"C\" > $5"), "{text}");
    // A stored number never sorts above a text.
    assert!(text.contains("('number', 'boolean') THEN FALSE"), "{text}");
    assert_eq!(
        &params.values()[1..],
        &[
            Param::Int(3),
            Param::Float(2.5),
            Param::Int(1),
            Param::Text("m".into())
        ]
    );
}

#[test]
fn a_blob_sorts_above_every_json_value_and_binds_nothing() {
    let mut params = Params::default();
    let value = at(&mut params);
    let below = value.compare(Cmp::Lt, &SqlValue::Blob(vec![1]), &mut params);
    assert!(
        below.contains("('number', 'boolean') THEN TRUE")
            && below.contains("('string', 'object', 'array') THEN TRUE"),
        "{below}"
    );
    let equal = value.compare(Cmp::Eq, &SqlValue::Blob(vec![1]), &mut params);
    assert!(!equal.contains("TRUE"), "{equal}");
    assert_eq!(params.values().len(), 1);
}

#[test]
fn only_sqlite_json_type_names_match_anything() {
    let mut params = Params::default();
    let value = at(&mut params);
    for name in [
        "true", "false", "integer", "real", "text", "array", "object", "null",
    ] {
        assert_ne!(value.has_sqlite_type(name), "FALSE", "{name}");
    }
    for name in ["string", "number", "boolean", "TEXT", "", "x') OR TRUE --"] {
        assert_eq!(value.has_sqlite_type(name), "FALSE", "{name}");
    }
}
