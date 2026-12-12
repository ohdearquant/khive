use super::*;

const OF: &str = "forms.check of form-a revision r1";

fn check(findings: Vec<Value>, requiring: Vec<Value>) -> FormCheck {
    let mut items = HashMap::new();
    items.insert(
        "line-1".to_owned(),
        json!({"id": "line-1", "necessity": "required"}),
    );
    FormCheck {
        form: "form-a".to_owned(),
        revision: "r1".to_owned(),
        items,
        findings,
        requiring,
        ..FormCheck::default()
    }
}

#[test]
fn a_reply_naming_its_printed_lines_passes() {
    let findings = vec![
        json!({"kind": "missing", "lines": [{"id": "line-1"}]}),
        json!({"kind": "line_without_field", "line": {"id": "line-1"}}),
    ];
    let requiring = vec![json!({"line": "line-1"})];
    assert_eq!(check_findings(&check(findings, requiring)), Ok(()));
    let declared = json!({"form": {"id": "form-a", "revision": "r1"}});
    assert_eq!(subjects_revision("form-a", &declared), Ok(("form-a", "r1")));
}

#[test]
fn a_subjects_reply_with_no_form_id_is_refused() {
    let declared = json!({"form": {"revision": "r1"}});
    assert_eq!(
        subjects_revision("form-a", &declared),
        Err("forms.subjects of form-a named no form_id".to_owned())
    );
}

#[test]
fn a_subjects_reply_with_no_revision_is_refused() {
    let declared = json!({"form": {"id": "form-a"}});
    assert_eq!(
        subjects_revision("form-a", &declared),
        Err("forms.subjects of form-a named no revision".to_owned())
    );
}

#[test]
fn a_missing_finding_with_no_lines_is_refused() {
    for finding in [
        json!({"kind": "missing"}),
        json!({"kind": "missing", "lines": []}),
    ] {
        assert_eq!(
            check_findings(&check(vec![finding], vec![])),
            Err(format!(
                "{OF} listed a missing finding with no printed line"
            ))
        );
    }
}

#[test]
fn a_line_without_field_finding_with_no_line_is_refused() {
    let finding = json!({"kind": "line_without_field"});
    assert_eq!(
        check_findings(&check(vec![finding], vec![])),
        Err(format!(
            "{OF} listed a line_without_field finding with no printed line"
        ))
    );
}

#[test]
fn a_printed_line_with_no_id_is_refused() {
    let finding = json!({"kind": "missing", "lines": [{"label": "Owner"}]});
    assert_eq!(
        check_findings(&check(vec![finding], vec![])),
        Err(format!("{OF} listed a missing line with no id"))
    );
}

#[test]
fn a_line_the_outline_does_not_print_is_refused() {
    let finding = json!({"kind": "missing", "lines": [{"id": "line-1"}, {"id": "line-9"}]});
    assert_eq!(
        check_findings(&check(vec![finding], vec![])),
        Err(format!(
            "{OF} listed line line-9, which the revision's outline does not print"
        ))
    );
}

#[test]
fn a_requiring_line_with_no_line_id_is_refused() {
    let requiring = vec![json!({"about": "applicant"})];
    assert_eq!(
        check_findings(&check(vec![], requiring)),
        Err(format!("{OF} listed a requiring line with no line id"))
    );
}

/// A `forms.check` reply with every part the frontier reads.
fn whole_reply() -> Value {
    json!({
        "findings": [
            {"kind": "missing", "lines": [{"id": "line-1"}]},
            {"kind": "rule_unmet", "form": "form-a"}
        ],
        "requiring": [{"line": "line-1", "asked": false}],
        "lines_not_asked": 2
    })
}

/// A whole reply with `key` given as `value`, or without `key` when `value` is none.
fn with(key: &str, value: Option<Value>) -> Value {
    let mut reply = whole_reply();
    let parts = reply.as_object_mut().expect("the reply is an object");
    match value {
        Some(value) => parts.insert(key.to_owned(), value),
        None => parts.remove(key),
    };
    reply
}

/// `reply` read into a fresh check of form-a revision r1.
fn read(reply: &Value) -> Result<FormCheck, String> {
    let mut read = check(vec![], vec![]);
    read_check_reply(&mut read, reply).map(|()| read)
}

/// The control: a whole reply is read, its other findings passed over.
#[test]
fn a_whole_check_reply_is_read() {
    let got = read(&whole_reply()).expect("a whole reply is read");
    assert_eq!(
        got.findings,
        vec![json!({"kind": "missing", "lines": [{"id": "line-1"}]})]
    );
    assert_eq!(
        got.requiring,
        vec![json!({"line": "line-1", "asked": false})]
    );
    assert_eq!(got.not_asked, 2);
    let mut empty = whole_reply();
    empty["findings"] = json!([]);
    empty["requiring"] = json!([]);
    empty["lines_not_asked"] = json!(0);
    assert!(
        read(&empty).is_ok(),
        "empty parts that are present are read"
    );
}

#[test]
fn a_check_reply_with_a_finding_without_a_kind_is_refused() {
    for finding in [
        json!({"lines": [{"id": "line-1"}]}),
        json!({"kind": null}),
        json!({"kind": 1}),
        json!("missing"),
    ] {
        let mut reply = whole_reply();
        reply["findings"]
            .as_array_mut()
            .expect("the findings are a list")
            .push(finding);
        assert_eq!(
            read(&reply).map(|_| ()),
            Err(format!("{OF} listed a finding with no `kind`"))
        );
    }
}

#[test]
fn a_check_reply_with_no_findings_list_is_refused() {
    for findings in [None, Some(json!({})), Some(json!("none"))] {
        assert_eq!(
            read(&with("findings", findings)).map(|_| ()),
            Err(format!("{OF} gave no `findings` list"))
        );
    }
}

#[test]
fn a_check_reply_with_no_requiring_list_is_refused() {
    for requiring in [None, Some(json!({"line": "line-1"})), Some(json!(null))] {
        assert_eq!(
            read(&with("requiring", requiring)).map(|_| ()),
            Err(format!("{OF} gave no `requiring` list"))
        );
    }
}

#[test]
fn a_check_reply_with_no_lines_not_asked_count_is_refused() {
    for count in [None, Some(json!("2")), Some(json!(-1)), Some(json!(1.5))] {
        assert_eq!(
            read(&with("lines_not_asked", count)).map(|_| ()),
            Err(format!("{OF} gave no `lines_not_asked` count"))
        );
    }
}

#[test]
fn a_requiring_entry_with_no_asked_flag_is_refused() {
    for entry in [
        json!({"line": "line-1"}),
        json!({"line": "line-1", "asked": "yes"}),
        json!({"line": "line-1", "asked": null}),
    ] {
        let reply = with(
            "requiring",
            Some(json!([{"line": "line-1", "asked": true}, entry])),
        );
        assert_eq!(
            read(&reply).map(|_| ()),
            Err(format!("{OF} listed a requiring line with no `asked` flag"))
        );
    }
}
