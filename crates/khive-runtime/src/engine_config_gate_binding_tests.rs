// `[[gate.namespace_bindings]]` and `namespace_binding_mode` (ADR-007), included
// into the engine_config tests module.

const BOUND_ROW: &str = "[[gate.namespace_bindings]]\nnamespace = 'private-a'\nread = ['reader', 'writer']\nwrite = ['writer']\n";

fn gate_with(body: &str) -> String {
    format!("[gate]\ngranted_actors = ['reader', 'writer', 'stranger']\n{body}")
}

fn gate_fingerprint(config: &KhiveConfig) -> String {
    crate::runtime_config_from_khive_config(config, in_memory_runtime_config())
        .gate
        .configuration_fingerprint()
        .expect("the enrollment gate has a fingerprint")
        .to_owned()
}

#[test]
fn a_binding_table_that_cannot_be_served_fails_config_load() {
    let dir = tempfile::tempdir().unwrap();
    let observe = "namespace_binding_mode = 'observe'\n";
    for (body, expected) in [
        (
            format!("{observe}{}", BOUND_ROW.replace("private-a", "local")),
            "`local`",
        ),
        (
            format!("{observe}{BOUND_ROW}{BOUND_ROW}"),
            "two namespace_bindings rows",
        ),
        (BOUND_ROW.to_owned(), "namespace_binding_mode is not set"),
        (observe.to_owned(), "has no rows"),
    ] {
        let path = write_toml(&dir, &gate_with(&body));
        let error = KhiveConfig::load(Some(&path)).expect_err(&body);
        assert!(
            matches!(
                config_error_root(&error),
                ConfigError::InvalidNamespaceBindings { reason } if reason.contains(expected)
            ),
            "{body}: {error}"
        );
    }
}

#[test]
fn the_binding_table_is_closed_and_accepts_observe_and_enforce() {
    let dir = tempfile::tempdir().unwrap();
    for body in [
        "namespace_binding_mode = 'refuse'\n[[gate.namespace_bindings]]\nnamespace = 'private-a'\nread = []\nwrite = []\n".to_owned(),
        format!("namespace_binding_mode = 'observe'\n{}", BOUND_ROW.replace("write = ", "writers = ")),
        "namespace_binding_mode = 'observe'\n[[gate.namespace_bindings]]\nnamespace = 'private-a'\nread = []\n".to_owned(),
    ] {
        let path = write_toml(&dir, &gate_with(&body));
        assert!(KhiveConfig::load(Some(&path)).is_err(), "{body}");
    }
    let path = write_toml(
        &dir,
        &gate_with(&format!("namespace_binding_mode = 'observe'\n{BOUND_ROW}")),
    );
    let config = KhiveConfig::load(Some(&path)).unwrap().unwrap();
    let gate = config.gate.as_ref().unwrap();
    assert_eq!(
        gate.namespace_binding_mode,
        Some(khive_gate::NamespaceBindingMode::Observe)
    );
    assert_eq!(gate.namespace_binding_table().unwrap().unwrap().len(), 1);
    let path = write_toml(
        &dir,
        &gate_with(&format!("namespace_binding_mode = 'enforce'\n{BOUND_ROW}")),
    );
    let config = KhiveConfig::load(Some(&path)).unwrap().unwrap();
    assert_eq!(
        config.gate.as_ref().unwrap().namespace_binding_mode,
        Some(khive_gate::NamespaceBindingMode::Enforce)
    );
}

fn with_actor(id: &str, visible: &str, gate: &str) -> String {
    format!("[actor]\nid = '{id}'\nvisible_namespaces = [{visible}]\n\n{gate}")
}

#[test]
fn enforce_refuses_a_configured_default_read_set_outside_the_read_list() {
    let dir = tempfile::tempdir().unwrap();
    let enforce = gate_with(&format!("namespace_binding_mode = 'enforce'\n{BOUND_ROW}"));
    for (actor, visible) in [("stranger", "'private-a'"), ("private-a", "")] {
        let path = write_toml(&dir, &with_actor(actor, visible, &enforce));
        let error = KhiveConfig::load(Some(&path)).expect_err(actor);
        assert!(
            matches!(
                config_error_root(&error),
                ConfigError::InvalidNamespaceBindings { reason }
                    if reason.contains("namespace_not_bound")
                        && reason.contains(&format!("{actor} may not read \"private-a\""))
            ),
            "{actor}: {error}"
        );
    }
    // Controls: an actor in the read list starts, and so does the same list
    // under observe, which reports it at boot instead.
    let path = write_toml(&dir, &with_actor("reader", "'private-a'", &enforce));
    KhiveConfig::load(Some(&path)).unwrap().unwrap();
    let observe = gate_with(&format!("namespace_binding_mode = 'observe'\n{BOUND_ROW}"));
    let path = write_toml(&dir, &with_actor("stranger", "'private-a'", &observe));
    KhiveConfig::load(Some(&path)).unwrap().unwrap();
}

#[test]
fn a_table_that_reaches_the_gate_unbuilt_fails_closed_only_under_enforce() {
    let dir = tempfile::tempdir().unwrap();
    let list = |actor: &str| {
        crate::GateRequest::new(
            crate::ActorRef::new("actor", actor),
            Namespace::local(),
            "list",
            serde_json::json!({}),
        )
        .with_scope(Some(Namespace::local()), vec![Namespace::local()])
    };
    for (mode, closed) in [("enforce", true), ("observe", false)] {
        let path = write_toml(
            &dir,
            &gate_with(&format!("namespace_binding_mode = '{mode}'\n{BOUND_ROW}")),
        );
        let mut config = KhiveConfig::load(Some(&path)).unwrap().unwrap();
        // A second row for the same namespace: the table no longer builds.
        let gate = config.gate.as_mut().unwrap();
        let row = gate.namespace_bindings[0].clone();
        gate.namespace_bindings.push(row);
        assert!(gate.namespace_binding_table().is_err());
        let runtime = crate::runtime_config_from_khive_config(&config, in_memory_runtime_config());
        let checked = runtime.gate.check(&list("reader"));
        if closed {
            assert!(
                matches!(&checked, Err(crate::GateError::Policy(reason)) if reason.contains("namespace_bindings")),
                "{mode}: {checked:?}"
            );
        } else {
            assert!(checked.unwrap().is_allow(), "{mode}");
        }
    }
}

#[test]
fn enforce_bindings_refuse_through_the_configured_gate() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_toml(
        &dir,
        &gate_with(&format!("namespace_binding_mode = 'enforce'\n{BOUND_ROW}")),
    );
    let config = KhiveConfig::load(Some(&path)).unwrap().unwrap();
    let runtime = crate::runtime_config_from_khive_config(&config, in_memory_runtime_config());
    let bound = Namespace::parse("private-a").unwrap();
    for (actor, refused) in [("stranger", true), ("reader", false)] {
        let req = crate::GateRequest::new(
            crate::ActorRef::new("actor", actor),
            bound.clone(),
            "list",
            serde_json::json!({"namespace": "private-a"}),
        )
        .with_scope(Some(bound.clone()), vec![bound.clone()]);
        assert_eq!(!runtime.gate.check(&req).unwrap().is_allow(), refused, "{actor}");
        assert!(runtime.gate.would_refuse(&req).is_empty(), "{actor}");
    }
}

#[test]
fn no_binding_rows_keep_the_gate_fingerprint_and_rows_change_it() {
    let dir = tempfile::tempdir().unwrap();
    let load = |body: &str| {
        let path = write_toml(&dir, &gate_with(body));
        KhiveConfig::load(Some(&path)).unwrap().unwrap()
    };
    let plain = load("");
    assert!(plain
        .gate
        .as_ref()
        .unwrap()
        .namespace_binding_table()
        .unwrap()
        .is_none());
    let expected = khive_gate::CallerEnrollmentGate::new(
        vec!["reader".into(), "writer".into(), "stranger".into()],
        false,
    );
    assert_eq!(
        Some(gate_fingerprint(&plain).as_str()),
        khive_gate::Gate::configuration_fingerprint(&expected)
    );
    let bound = load(&format!("namespace_binding_mode = 'observe'\n{BOUND_ROW}"));
    assert_ne!(gate_fingerprint(&bound), gate_fingerprint(&plain));
    let rebound = load(&format!(
        "namespace_binding_mode = 'observe'\n{}",
        BOUND_ROW.replace("read = ['reader', 'writer']", "read = ['stranger', 'writer']")
    ));
    assert_ne!(gate_fingerprint(&rebound), gate_fingerprint(&bound));
}

#[test]
fn observe_bindings_admit_and_report_through_the_configured_gate() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_toml(
        &dir,
        &gate_with(&format!("namespace_binding_mode = 'observe'\n{BOUND_ROW}")),
    );
    let config = KhiveConfig::load(Some(&path)).unwrap().unwrap();
    let runtime = crate::runtime_config_from_khive_config(&config, in_memory_runtime_config());
    let bound = Namespace::parse("private-a").unwrap();
    for (actor, refused) in [("stranger", true), ("reader", false)] {
        let req = crate::GateRequest::new(
            crate::ActorRef::new("actor", actor),
            bound.clone(),
            "list",
            serde_json::json!({"namespace": "private-a"}),
        )
        .with_scope(Some(bound.clone()), vec![bound.clone()]);
        assert!(runtime.gate.check(&req).unwrap().is_allow(), "{actor}");
        assert_eq!(!runtime.gate.would_refuse(&req).is_empty(), refused, "{actor}");
    }
}
