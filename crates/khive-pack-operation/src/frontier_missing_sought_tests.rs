use super::*;

#[test]
fn reads_only_the_top_level_input_missing_items() {
    let nested = json!({"kind": INPUT_MISSING, "field": "nested", "slot": "x"});
    let view = json!({
        "items": [
            {"kind": INPUT_MISSING, "field": "income", "slot": "applicant", "identity": nested},
            {"kind": INPUT_MISSING, "field": "channel"},
            {"kind": "act_owed", "field": "not-an-input"},
        ],
        "groups": [{"supplier": {"slot": "office"}, "items": [
            {"kind": INPUT_MISSING, "field": "group-copy"}
        ]}],
        "not_asked": {"count": 1, "steps": [nested]},
    });
    let sought: Vec<_> = missing_sought(&view).into_iter().collect();
    assert_eq!(
        sought,
        vec![
            ("channel".to_owned(), None),
            ("income".to_owned(), Some("applicant".to_owned())),
        ]
    );
}
