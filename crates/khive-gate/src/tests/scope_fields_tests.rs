// ADR-007: a request names the namespace the call writes and the namespaces it reads.

fn fixture_namespace(name: &str) -> Namespace {
    Namespace::parse(name).expect("fixture namespace")
}

#[test]
fn a_request_without_the_scope_fields_parses_and_serializes_as_before() {
    let older = r#"{"actor":{"kind":"actor","id":"fixture-a"},"namespace":"local","verb":"list","args":{"kind":"note"},"context":{}}"#;
    let parsed: GateRequest = serde_json::from_str(older).expect("a request without the fields parses");
    assert_eq!(parsed.write_namespace, None);
    assert!(parsed.read_set.is_empty());
    assert_eq!(serde_json::to_string(&parsed).unwrap(), older);
    let built = GateRequest::new(
        ActorRef::new("actor", "fixture-a"),
        Namespace::local(),
        "list",
        json!({"kind": "note"}),
    );
    assert_eq!(serde_json::to_string(&built).unwrap(), older);
}

#[test]
fn the_scope_fields_serialize_and_parse_back() {
    let team = fixture_namespace("fixture-team");
    let request = GateRequest::new(
        ActorRef::new("actor", "fixture-a"),
        team.clone(),
        "create",
        json!({}),
    )
    .with_scope(Some(team.clone()), vec![team.clone(), Namespace::local()]);
    let value = serde_json::to_value(&request).unwrap();
    assert_eq!(value["write_namespace"], "fixture-team");
    assert_eq!(value["read_set"], json!(["fixture-team", "local"]));
    let back: GateRequest = serde_json::from_value(value).unwrap();
    assert_eq!(back.write_namespace, Some(team.clone()));
    assert_eq!(back.read_set, vec![team, Namespace::local()]);
}

#[test]
fn a_read_only_check_carries_no_write_namespace() {
    let shared = fixture_namespace("fixture-shared");
    let request = GateRequest::new(
        ActorRef::new("actor", "fixture-a"),
        shared.clone(),
        "authorize.visible",
        serde_json::Value::Null,
    )
    .with_scope(None, vec![shared]);
    let value = serde_json::to_value(&request).unwrap();
    assert!(value.get("write_namespace").is_none(), "{value}");
    assert_eq!(value["read_set"], json!(["fixture-shared"]));
}

/// No namespace binding exists yet, so the scope fields change no decision of the gates
/// that ship, and the enrollment fingerprint is the one these gates had before them.
#[test]
fn the_scope_fields_change_no_gate_decision_and_no_fingerprint() {
    let enrollment = CallerEnrollmentGate::new(vec!["fixture-a".into()], false);
    let gates: Vec<(&str, Box<dyn Gate>)> = vec![
        ("allow-all", Box::new(AllowAllGate)),
        (
            "enrollment",
            Box::new(CallerEnrollmentGate::new(vec!["fixture-a".into()], false)),
        ),
        (
            "write-denials",
            Box::new(CallerEnrollmentGate::with_write_denials(
                vec!["fixture-a".into(), "fixture-b".into()],
                false,
                vec!["fixture-b".into()],
            )),
        ),
    ];
    let team = fixture_namespace("fixture-team");
    let actors = [
        ActorRef::new("actor", "fixture-a"),
        ActorRef::new("actor", "fixture-b"),
        ActorRef::new("actor", "fixture-c"),
        ActorRef::anonymous(),
    ];
    let mut outcomes = std::collections::BTreeSet::new();
    for (name, gate) in &gates {
        for actor in &actors {
            for verb in ["list", "create"] {
                let plain = GateRequest::new(actor.clone(), team.clone(), verb, json!({}));
                let scoped = plain
                    .clone()
                    .with_scope(Some(team.clone()), vec![team.clone(), Namespace::local()]);
                let before = format!("{:?}", gate.check(&plain));
                let after = format!("{:?}", gate.check(&scoped));
                assert_eq!(before, after, "{name} {actor:?} {verb}");
                outcomes.insert(before);
            }
        }
    }
    assert!(outcomes.len() > 1, "the fixture reaches more than one outcome: {outcomes:?}");
    assert_eq!(enrollment.configuration_fingerprint(), Some("sha256:4b062024a5394ba455fac34d5c4d371c8b6a32ec2aa5be7fbe84e70fee04fce4"));
}
