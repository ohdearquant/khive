use khive_types::Namespace;
use serde_json::json;

use super::*;
use crate::{ActorRef, GateRequest};

const N: &str = "private-a";
const RECORD: &str = "0d3c9a52-1f4e-4b7a-9a21-6c2f0e8b4d17";

fn ns(value: &str) -> Namespace {
    Namespace::parse(value).unwrap()
}

fn bindings() -> NamespaceBindings {
    NamespaceBindings::new(
        Some(NamespaceBindingMode::Observe),
        vec![NamespaceBinding {
            namespace: N.into(),
            read: vec!["reader".into(), "owner".into()],
            write: vec!["owner".into()],
        }],
    )
    .unwrap()
    .unwrap()
}

fn actor(id: &str) -> ActorRef {
    ActorRef::new("actor", id)
}

fn request(
    actor: ActorRef,
    verb: &str,
    args: serde_json::Value,
    write: Option<&str>,
    read: &[&str],
) -> GateRequest {
    let namespace = write.unwrap_or("local");
    GateRequest::new(actor, ns(namespace), verb, args)
        .with_scope(write.map(ns), read.iter().map(|value| ns(value)).collect())
}

fn refused(actor: &str, access: BindingAccess) -> WouldRefuse {
    WouldRefuse {
        actor: actor.into(),
        namespace: N.into(),
        access,
    }
}

fn row(namespace: &str) -> NamespaceBinding {
    NamespaceBinding {
        namespace: namespace.into(),
        read: vec!["reader".into(), "writer".into()],
        write: vec!["writer".into()],
    }
}

#[test]
fn a_table_without_mode_or_rows_is_no_bindings() {
    assert_eq!(NamespaceBindings::new(None, vec![]), Ok(None));
}

#[test]
fn a_table_that_cannot_be_served_is_refused() {
    let observe = Some(NamespaceBindingMode::Observe);
    let cases = [
        (None, vec![row(N)], NamespaceBindingError::RowsWithoutMode),
        (observe, vec![], NamespaceBindingError::ModeWithoutRows),
        (
            observe,
            vec![row("local")],
            NamespaceBindingError::LocalNamespace,
        ),
        (
            observe,
            vec![row("")],
            NamespaceBindingError::EmptyNamespace,
        ),
        (
            observe,
            vec![row(N), row(N)],
            NamespaceBindingError::DuplicateNamespace(N.into()),
        ),
        (
            observe,
            vec![NamespaceBinding {
                namespace: N.into(),
                read: vec![String::new()],
                write: vec![],
            }],
            NamespaceBindingError::EmptyActorId(N.into()),
        ),
        (
            observe,
            vec![NamespaceBinding {
                namespace: N.into(),
                read: vec!["reader".into()],
                write: vec!["reader".into(), "writer".into()],
            }],
            NamespaceBindingError::WriteOutsideRead(N.into(), "writer".into()),
        ),
    ];
    for (mode, rows, expected) in cases {
        assert_eq!(NamespaceBindings::new(mode, rows), Err(expected));
    }
}

#[test]
fn a_writer_outside_the_read_list_is_refused_at_startup_naming_both() {
    let observe = Some(NamespaceBindingMode::Observe);
    let refused = NamespaceBindings::new(
        observe,
        vec![NamespaceBinding {
            namespace: N.into(),
            read: vec!["owner".into()],
            write: vec!["owner".into(), "writer".into()],
        }],
    )
    .unwrap_err();
    assert_eq!(
        refused.to_string(),
        "the namespace_bindings row for \"private-a\" lists \"writer\" in write and not in read"
    );
    // Control: the same row with the writer in both lists is served.
    let served = NamespaceBindings::new(
        observe,
        vec![NamespaceBinding {
            namespace: N.into(),
            read: vec!["owner".into(), "writer".into()],
            write: vec!["owner".into(), "writer".into()],
        }],
    );
    assert!(matches!(served, Ok(Some(_))), "{served:?}");
}

#[test]
fn a_named_read_outside_the_read_list_is_one_read_and_no_write() {
    let b = bindings();
    let list = |who| request(actor(who), "list", json!({"namespace": N}), Some(N), &[N]);
    assert_eq!(
        b.would_refuse(&list("stranger")),
        vec![refused("stranger", BindingAccess::Read)]
    );
    // A read-only verb naming the namespace is not a write of it: an actor in
    // the read list and outside the write list lists it.
    assert!(b.would_refuse(&list("reader")).is_empty());
}

#[test]
fn a_named_write_outside_the_write_list_is_a_write() {
    let b = bindings();
    let create = |who| request(actor(who), "create", json!({"namespace": N}), Some(N), &[N]);
    assert_eq!(
        b.would_refuse(&create("reader")),
        vec![refused("reader", BindingAccess::Write)]
    );
    assert!(b.would_refuse(&create("owner")).is_empty());
}

#[test]
fn a_default_remember_into_a_bound_actor_namespace_is_a_write_of_it() {
    let b = NamespaceBindings::new(
        Some(NamespaceBindingMode::Observe),
        vec![NamespaceBinding {
            namespace: "actor-a".into(),
            read: vec!["owner".into()],
            write: vec!["owner".into()],
        }],
    )
    .unwrap()
    .unwrap();
    let remember = request(
        actor("actor-a"),
        "memory.remember",
        json!({"content": "x"}),
        Some("actor-a"),
        &["local", "actor-a"],
    );
    let entries = b.would_refuse(&remember);
    assert!(entries.iter().any(|e| e.namespace == "actor-a"
        && e.access == BindingAccess::Write
        && e.actor == "actor-a"));
    // Control: the unattributed caller's remember writes `local`.
    let anonymous = request(
        ActorRef::anonymous(),
        "memory.remember",
        json!({"content": "x"}),
        Some("local"),
        &["local"],
    );
    assert!(b.would_refuse(&anonymous).is_empty());
}

#[test]
fn the_unattributed_caller_never_matches_a_list() {
    let b = NamespaceBindings::new(
        Some(NamespaceBindingMode::Observe),
        vec![NamespaceBinding {
            namespace: N.into(),
            read: vec!["local".into()],
            write: vec!["local".into()],
        }],
    )
    .unwrap()
    .unwrap();
    let create = request(
        ActorRef::anonymous(),
        "create",
        json!({"namespace": N}),
        Some(N),
        &[N],
    );
    assert_eq!(
        b.would_refuse(&create),
        vec![
            refused("anonymous:local", BindingAccess::Read),
            refused("anonymous:local", BindingAccess::Write)
        ]
    );
    // Control: an attributed actor whose id is `local` is in the lists.
    let attributed = request(
        actor("local"),
        "create",
        json!({"namespace": N}),
        Some(N),
        &[N],
    );
    assert!(b.would_refuse(&attributed).is_empty());
}

#[test]
fn a_record_returned_by_id_outside_the_read_set_is_reported_with_its_parameter() {
    let b = bindings();
    let get = |who| {
        request(
            actor(who),
            "get",
            json!({"id": RECORD}),
            Some("local"),
            &["local", who],
        )
    };
    let result = json!({"id": RECORD, "namespace": N, "content": "x"});
    assert_eq!(
        b.would_refuse_by_id(&get("stranger"), &result),
        vec![WouldRefuseById {
            actor: "stranger".into(),
            namespace: N.into(),
            access: BindingAccess::Read,
            record_id: RECORD.into(),
            parameter: Some("id".into()),
        }]
    );
    assert!(b.would_refuse_by_id(&get("reader"), &result).is_empty());
    // A record of a namespace the request read is covered by `would_refuse`.
    let named = request(
        actor("stranger"),
        "get",
        json!({"id": RECORD}),
        Some(N),
        &[N],
    );
    assert!(b.would_refuse_by_id(&named, &result).is_empty());
    // A record of an unbound namespace is never reported.
    let unbound = json!({"id": RECORD, "namespace": "other"});
    assert!(b.would_refuse_by_id(&get("stranger"), &unbound).is_empty());
}

#[test]
fn a_short_id_argument_names_the_record() {
    let b = bindings();
    let get = request(
        actor("stranger"),
        "get",
        json!({"id": &RECORD[..8]}),
        Some("local"),
        &["local"],
    );
    let entries = b.would_refuse_by_id(&get, &json!({"id": RECORD, "namespace": N}));
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].parameter.as_deref(), Some("id"));
}

#[test]
fn a_write_by_id_outside_the_write_list_is_reported_as_a_write() {
    let b = bindings();
    let update = |who| {
        request(
            actor(who),
            "update",
            json!({"id": RECORD, "content": "y"}),
            Some("local"),
            &["local"],
        )
    };
    let result = json!({"id": RECORD, "namespace": N});
    let entries = b.would_refuse_by_id(&update("reader"), &result);
    assert_eq!(
        entries,
        vec![WouldRefuseById {
            actor: "reader".into(),
            namespace: N.into(),
            access: BindingAccess::Write,
            record_id: RECORD.into(),
            parameter: Some("id".into()),
        },]
    );
    assert!(b.would_refuse_by_id(&update("owner"), &result).is_empty());
}

#[test]
fn a_record_reached_by_traversal_has_no_parameter() {
    let b = bindings();
    let neighbors = request(
        actor("stranger"),
        "neighbors",
        json!({"id": "a8f1b2c3-0000-4000-8000-000000000001"}),
        Some("local"),
        &["local"],
    );
    let result = json!({"hits": [
        {"id": "a8f1b2c3-0000-4000-8000-000000000002", "namespace": "local"},
        {"edge": {"target": {"id": RECORD, "namespace": N}}},
        {"id": RECORD, "namespace": N},
    ]});
    assert_eq!(
        b.would_refuse_by_id(&neighbors, &result),
        vec![WouldRefuseById {
            actor: "stranger".into(),
            namespace: N.into(),
            access: BindingAccess::Read,
            record_id: RECORD.into(),
            parameter: None,
        }]
    );
}

#[test]
fn a_configured_default_read_set_reaching_a_bound_namespace_is_named() {
    let b = bindings();
    assert_eq!(
        b.default_read_set_refusals(Some("stranger"), &[N.to_owned()]),
        vec![refused("stranger", BindingAccess::Read)]
    );
    assert_eq!(
        b.default_read_set_refusals(Some(N), &[]),
        vec![refused(N, BindingAccess::Read)]
    );
    assert_eq!(
        b.default_read_set_refusals(None, &[N.to_owned()]),
        vec![refused("anonymous:local", BindingAccess::Read)]
    );
    assert!(b
        .default_read_set_refusals(Some("reader"), &[N.to_owned()])
        .is_empty());
    assert!(b
        .default_read_set_refusals(Some("stranger"), &[])
        .is_empty());
}

#[test]
fn the_fingerprint_moves_with_every_row_and_list() {
    let base = "sha256:base";
    let with = |read: &[&str], write: &[&str]| {
        NamespaceBindings::new(
            Some(NamespaceBindingMode::Observe),
            vec![NamespaceBinding {
                namespace: N.into(),
                read: read.iter().map(|s| s.to_string()).collect(),
                write: write.iter().map(|s| s.to_string()).collect(),
            }],
        )
        .unwrap()
        .unwrap()
        .fingerprint(base)
    };
    assert_eq!(with(&["a", "b"], &["b"]), with(&["a", "b"], &["b"]));
    assert_ne!(with(&["a", "b"], &["b"]), with(&["a", "b"], &["a"]));
    assert_ne!(with(&["a"], &[]), with(&["a"], &["a"]));
    assert_ne!(with(&["a"], &[]), with(&["a", "b"], &[]));
    assert_ne!(with(&["a", "b"], &["b"]), base);
}

#[test]
fn a_mailbox_gate_reports_what_its_inner_gate_observes() {
    use crate::Gate;
    let inner = crate::CallerEnrollmentGate::new(vec!["stranger".into()], false)
        .with_namespace_bindings(Some(bindings()));
    let gate = crate::MailboxReadGate::new(
        std::sync::Arc::new(inner),
        actor("owner"),
        vec![actor("reader")],
    )
    .unwrap();
    let named = request(actor("stranger"), "list", json!({}), None, &[N]);
    assert_eq!(
        gate.would_refuse(&named),
        vec![refused("stranger", BindingAccess::Read)]
    );
    let by_id = request(
        actor("stranger"),
        "get",
        json!({"id": RECORD}),
        None,
        &["local"],
    );
    let found = gate.would_refuse_by_id(&by_id, &json!({"id": RECORD, "namespace": N}));
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].record_id, RECORD);
    assert_eq!(found[0].parameter.as_deref(), Some("id"));
}

fn enforcing_gate(granted: &[&str], grant_unattributed: bool) -> crate::CallerEnrollmentGate {
    let enforced = NamespaceBindings::new(
        Some(NamespaceBindingMode::Enforce),
        vec![NamespaceBinding {
            namespace: N.into(),
            read: vec!["reader".into(), "owner".into()],
            write: vec!["owner".into()],
        }],
    )
    .unwrap();
    crate::CallerEnrollmentGate::new(
        granted.iter().map(|id| id.to_string()).collect(),
        grant_unattributed,
    )
    .with_namespace_bindings(enforced)
}

const ENROLLED: [&str; 4] = ["stranger", "reader", "writer", "owner"];

fn denial(gate: &crate::CallerEnrollmentGate, req: &GateRequest) -> Option<String> {
    use crate::Gate;
    match gate.check(req).expect("the gate decides") {
        crate::GateDecision::Allow { .. } => None,
        crate::GateDecision::Deny { reason } => Some(reason),
    }
}

#[test]
fn the_mode_is_spelled_enforce() {
    let mode: NamespaceBindingMode = serde_json::from_value(json!("enforce")).unwrap();
    assert_eq!(mode, NamespaceBindingMode::Enforce);
    assert_eq!(mode.as_str(), "enforce");
    let observe: NamespaceBindingMode = serde_json::from_value(json!("observe")).unwrap();
    assert_eq!(observe, NamespaceBindingMode::Observe);
    assert!(serde_json::from_value::<NamespaceBindingMode>(json!("refuse")).is_err());
}

#[test]
fn enforce_refuses_a_named_read_outside_the_read_list() {
    let gate = enforcing_gate(&ENROLLED, false);
    let list = |who| request(actor(who), "list", json!({"namespace": N}), Some(N), &[N]);
    assert_eq!(
        denial(&gate, &list("stranger")).as_deref(),
        Some("namespace_not_bound: stranger may not read \"private-a\"")
    );
    // Controls: a verb that writes nothing is not a write, so an actor in the
    // read list and outside the write list lists the namespace.
    assert_eq!(denial(&gate, &list("reader")), None);
    assert_eq!(denial(&gate, &list("owner")), None);
}

#[test]
fn enforce_refuses_a_named_write_outside_the_write_list() {
    let gate = enforcing_gate(&ENROLLED, false);
    let create = |who| request(actor(who), "create", json!({"namespace": N}), Some(N), &[N]);
    assert_eq!(
        denial(&gate, &create("reader")).as_deref(),
        Some("namespace_not_bound: reader may not write \"private-a\"")
    );
    assert_eq!(
        denial(&gate, &create("stranger")).as_deref(),
        Some("namespace_not_bound: stranger may not read \"private-a\", write \"private-a\"")
    );
    assert_eq!(denial(&gate, &create("owner")), None);
}

#[test]
fn enforce_refuses_a_default_read_set_holding_a_bound_namespace() {
    let gate = enforcing_gate(&ENROLLED, false);
    let list = |who| request(actor(who), "list", json!({}), Some("local"), &["local", N]);
    assert_eq!(
        denial(&gate, &list("stranger")).as_deref(),
        Some("namespace_not_bound: stranger may not read \"private-a\"")
    );
    assert_eq!(denial(&gate, &list("reader")), None);
    // Control: the same caller without the bound namespace in its set reads `local`.
    let plain = request(
        actor("stranger"),
        "list",
        json!({}),
        Some("local"),
        &["local"],
    );
    assert_eq!(denial(&gate, &plain), None);
}

#[test]
fn enforce_refuses_the_unattributed_caller_a_read_and_a_write() {
    let gate = enforcing_gate(&ENROLLED, true);
    let anonymous = |verb| {
        request(
            ActorRef::anonymous(),
            verb,
            json!({"namespace": N}),
            Some(N),
            &[N],
        )
    };
    assert_eq!(
        denial(&gate, &anonymous("list")).as_deref(),
        Some("namespace_not_bound: anonymous:local may not read \"private-a\"")
    );
    assert_eq!(
        denial(&gate, &anonymous("create")).as_deref(),
        Some(
            "namespace_not_bound: anonymous:local may not read \"private-a\", write \"private-a\""
        )
    );
    // Control: admitted by `grant_unattributed` where no binding applies.
    let local = request(
        ActorRef::anonymous(),
        "create",
        json!({}),
        Some("local"),
        &["local"],
    );
    assert_eq!(denial(&gate, &local), None);
}

#[test]
fn enforce_keeps_enrollment_ahead_of_bindings() {
    let gate = enforcing_gate(&["reader"], false);
    let list = request(
        actor("stranger"),
        "list",
        json!({"namespace": N}),
        Some(N),
        &[N],
    );
    assert_eq!(
        denial(&gate, &list).as_deref(),
        Some("actor is not enrolled")
    );
}

#[test]
fn enforce_admits_by_id_and_reports_nothing() {
    use crate::Gate;
    let gate = enforcing_gate(&ENROLLED, false);
    let get = request(
        actor("stranger"),
        "get",
        json!({"id": RECORD}),
        Some("local"),
        &["local"],
    );
    assert_eq!(denial(&gate, &get), None, "reads by id are admitted");
    let update = request(
        actor("reader"),
        "update",
        json!({"id": RECORD}),
        Some("local"),
        &["local"],
    );
    assert_eq!(denial(&gate, &update), None, "writes by id are admitted");
    let result = json!({"id": RECORD, "namespace": N});
    assert!(gate.would_refuse_by_id(&get, &result).is_empty());
    assert!(gate.would_refuse_by_id(&update, &result).is_empty());
    let named = request(
        actor("stranger"),
        "list",
        json!({"namespace": N}),
        Some(N),
        &[N],
    );
    assert!(gate.would_refuse(&named).is_empty());
    // Control: the same table in observe mode reports both.
    let observed = crate::CallerEnrollmentGate::new(ENROLLED.map(String::from).to_vec(), false)
        .with_namespace_bindings(Some(bindings()));
    assert_eq!(observed.would_refuse(&named).len(), 1);
    assert_eq!(observed.would_refuse_by_id(&get, &result).len(), 1);
    assert_eq!(denial(&observed, &named), None);
}

#[test]
fn enforce_and_observe_tables_have_different_fingerprints() {
    use crate::Gate;
    let observed = crate::CallerEnrollmentGate::new(ENROLLED.map(String::from).to_vec(), false)
        .with_namespace_bindings(Some(bindings()));
    let enforced = enforcing_gate(&ENROLLED, false);
    assert_ne!(
        observed.configuration_fingerprint(),
        enforced.configuration_fingerprint()
    );
}

#[test]
fn an_unservable_enforced_table_fails_every_check_closed() {
    use crate::Gate;
    let plain = || crate::CallerEnrollmentGate::new(ENROLLED.map(String::from).to_vec(), true);
    let gate = plain().with_unservable_namespace_bindings();
    for req in [
        request(actor("owner"), "list", json!({}), Some("local"), &["local"]),
        request(
            ActorRef::anonymous(),
            "get",
            json!({"id": RECORD}),
            Some("local"),
            &["local"],
        ),
    ] {
        assert!(
            matches!(gate.check(&req), Err(crate::GateError::Policy(reason)) if reason.contains("namespace_bindings")),
            "{:?}",
            gate.check(&req)
        );
        // Control: the same gate without the flag admits the request.
        assert!(plain().check(&req).unwrap().is_allow());
    }
    assert_ne!(
        gate.configuration_fingerprint(),
        plain().configuration_fingerprint()
    );
}
