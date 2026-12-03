//! Public event declaration contract; no event-store routing is exercised here.
use khive_types::{EventKind, EventSink};

const EXISTING_KIND_NAMES: [&str; 47] = [
    "audit",
    "recall_executed",
    "rerank_executed",
    "search_executed",
    "tool_check_decided",
    "tool_registration_changed",
    "link_created",
    "entity_created",
    "entity_updated",
    "entity_deleted",
    "entity_merged",
    "note_merged",
    "note_created",
    "note_updated",
    "note_deleted",
    "edge_updated",
    "edge_deleted",
    "task_transitioned",
    "feedback_explicit",
    "feedback_unjudged",
    "profile_resolution_recommended",
    "profile_merged",
    "embedding_model_changed",
    "embedding_migration_completed",
    "embedding_migration_failed",
    "embedding_drift_detected",
    "embedder_initialized",
    "proposal_created",
    "proposal_reviewed",
    "proposal_applied",
    "proposal_withdrawn",
    "channel_poll_started",
    "channel_poll_succeeded",
    "channel_poll_failed",
    "channel_backoff_armed",
    "channel_backoff_reset",
    "channel_heartbeat_persist_failed",
    "config_locked",
    "checkpoint_outcome_recorded",
    "phase_started",
    "phase_completed",
    "phase_cancelled",
    "refusal",
    "grant_change",
    "tool_source_corrected",
    "tool_registration_restored",
    "tool_called",
];

#[test]
fn current_kind_set_has_explicit_caller_store_declarations() {
    let actual = EventKind::ALL.map(EventKind::name);
    assert_eq!(actual, EXISTING_KIND_NAMES);
    for (kind, expected_name) in EventKind::ALL.into_iter().zip(EXISTING_KIND_NAMES) {
        assert_eq!(kind.sink(), EventSink::CallerEventStore, "{expected_name}");
        assert_eq!(expected_name.parse::<EventKind>().unwrap(), kind);
    }
}

#[test]
fn closed_sink_names_and_declarations_are_const_usable() {
    const CALLER: &str = EventSink::CallerEventStore.name();
    const OPERATOR: &str = EventSink::OperatorAudit.name();
    const AUDIT: EventSink = EventKind::Audit.sink();
    assert_eq!(CALLER, "caller_event_store");
    assert_eq!(OPERATOR, "operator_audit");
    assert_eq!(AUDIT, EventSink::CallerEventStore);
    assert_ne!(EventSink::CallerEventStore, EventSink::OperatorAudit);
}

#[cfg(feature = "serde")]
#[test]
fn sink_serde_accepts_only_the_two_canonical_names() {
    for sink in [EventSink::CallerEventStore, EventSink::OperatorAudit] {
        let encoded = serde_json::to_value(sink).unwrap();
        assert_eq!(encoded, serde_json::json!(sink.name()));
        assert_eq!(serde_json::from_value::<EventSink>(encoded).unwrap(), sink);
    }
    for value in [
        serde_json::json!("unknown"),
        serde_json::json!("caller"),
        serde_json::json!("CallerEventStore"),
        serde_json::json!("operator-audit"),
        serde_json::json!(" operator_audit"),
        serde_json::json!(""),
        serde_json::json!(null),
        serde_json::json!(0),
        serde_json::json!({"sink": "operator_audit"}),
    ] {
        assert!(
            serde_json::from_value::<EventSink>(value.clone()).is_err(),
            "{value}"
        );
    }
}

#[cfg(feature = "serde")]
#[test]
fn existing_kind_wire_names_remain_unchanged() {
    for (kind, expected_name) in EventKind::ALL.into_iter().zip(EXISTING_KIND_NAMES) {
        let value = serde_json::to_value(kind).unwrap();
        assert_eq!(value, serde_json::json!(expected_name));
        assert_eq!(serde_json::from_value::<EventKind>(value).unwrap(), kind);
    }
}

#[cfg(feature = "serde")]
#[test]
fn registration_change_payload_has_only_identity_and_digests() {
    let payload = khive_types::ToolRegistrationChangedPayload {
        actor: "actor:registration-corrector".into(),
        id: "00000000-0000-0000-0000-000000000001".into(),
        digest_before: "1".repeat(64),
        digest_after: "2".repeat(64),
    };
    let value = serde_json::to_value(&payload).unwrap();
    assert_eq!(
        value,
        serde_json::json!({
            "actor": "actor:registration-corrector",
            "id": "00000000-0000-0000-0000-000000000001",
            "digest_before": "1".repeat(64),
            "digest_after": "2".repeat(64),
        })
    );
    assert_eq!(
        serde_json::from_value::<khive_types::ToolRegistrationChangedPayload>(value).unwrap(),
        payload
    );
    let typed = khive_types::EventPayload::ToolRegistrationChanged(payload);
    let wire = serde_json::to_value(&typed).unwrap();
    assert_eq!(wire["kind"], "tool_registration_changed");
    assert_eq!(
        serde_json::from_value::<khive_types::EventPayload>(wire).unwrap(),
        typed
    );
    let error = "unknown".parse::<EventKind>().unwrap_err();
    assert!(error.valid.contains(&"tool_registration_changed"));
}

#[cfg(feature = "serde")]
#[test]
fn source_correction_payload_carries_both_sources_and_retired_policies() {
    let payload = khive_types::ToolSourceCorrectedPayload {
        actor: "actor:source-corrector".into(),
        id: "00000000-0000-0000-0000-000000000002".into(),
        source_before: "skills:old".into(),
        source_after: "skills:new".into(),
        policies_retired: vec!["00000000-0000-0000-0000-000000000003".into()],
    };
    let value = serde_json::to_value(&payload).unwrap();
    assert_eq!(
        value,
        serde_json::json!({
            "actor": "actor:source-corrector",
            "id": "00000000-0000-0000-0000-000000000002",
            "source_before": "skills:old",
            "source_after": "skills:new",
            "policies_retired": ["00000000-0000-0000-0000-000000000003"],
        })
    );
    let typed = khive_types::EventPayload::ToolSourceCorrected(payload);
    let wire = serde_json::to_value(&typed).unwrap();
    assert_eq!(wire["kind"], "tool_source_corrected");
    assert_eq!(
        serde_json::from_value::<khive_types::EventPayload>(wire).unwrap(),
        typed
    );
    assert_eq!(
        "tool_source_corrected".parse::<EventKind>().unwrap(),
        EventKind::ToolSourceCorrected
    );
}

#[cfg(feature = "serde")]
#[test]
fn restore_payload_carries_both_timestamps() {
    let payload = khive_types::ToolRegistrationRestoredPayload {
        actor: "actor:restorer".into(),
        id: "00000000-0000-0000-0000-000000000004".into(),
        retired_at: 1_700_000_000_000_000,
        restored_at: 1_700_000_000_000_001,
    };
    let value = serde_json::to_value(&payload).unwrap();
    assert_eq!(
        value,
        serde_json::json!({
            "actor": "actor:restorer",
            "id": "00000000-0000-0000-0000-000000000004",
            "retired_at": 1_700_000_000_000_000_i64,
            "restored_at": 1_700_000_000_000_001_i64,
        })
    );
    let typed = khive_types::EventPayload::ToolRegistrationRestored(payload);
    let wire = serde_json::to_value(&typed).unwrap();
    assert_eq!(wire["kind"], "tool_registration_restored");
    assert_eq!(
        serde_json::from_value::<khive_types::EventPayload>(wire).unwrap(),
        typed
    );
    assert_eq!(
        "tool_registration_restored".parse::<EventKind>().unwrap(),
        EventKind::ToolRegistrationRestored
    );
}

#[cfg(feature = "serde")]
#[test]
fn tool_called_payload_names_the_call_and_never_its_arguments_or_result() {
    let payload = khive_types::ToolCalledPayload {
        actor: "agent:caller".into(),
        tool: "stats".into(),
        registry_id: Some("00000000-0000-0000-0000-000000000004".into()),
        source: Some("khive:kg".into()),
        target_verb: Some("stats".into()),
        decision_source: "grant".into(),
        decision_id: Some("00000000-0000-0000-0000-000000000005".into()),
        uses_left: Some(0),
        outcome: "ok".into(),
        error_class: None,
        error_reason: None,
        args_digest: Some("0".repeat(64)),
        request_id: None,
        resumed: None,
    };
    let value = serde_json::to_value(&payload).unwrap();
    let mut keys: Vec<&str> = value
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "actor",
            "args_digest",
            "decision_id",
            "decision_source",
            "error_class",
            "error_reason",
            "outcome",
            "registry_id",
            "source",
            "target_verb",
            "tool",
            "uses_left",
        ]
    );
    let typed = khive_types::EventPayload::ToolCalled(payload);
    let wire = serde_json::to_value(&typed).unwrap();
    assert_eq!(wire["kind"], "tool_called");
    assert_eq!(
        serde_json::from_value::<khive_types::EventPayload>(wire).unwrap(),
        typed
    );
    assert_eq!(
        "tool_called".parse::<EventKind>().unwrap(),
        EventKind::ToolCalled
    );

    // A call run from a request names the request and that it was resumed.
    let resumed = khive_types::ToolCalledPayload {
        decision_source: "request".into(),
        request_id: Some("00000000-0000-0000-0000-000000000006".into()),
        resumed: Some(true),
        ..match typed {
            khive_types::EventPayload::ToolCalled(payload) => payload,
            _ => unreachable!(),
        }
    };
    let value = serde_json::to_value(&resumed).unwrap();
    assert_eq!(value["request_id"], "00000000-0000-0000-0000-000000000006");
    assert_eq!(value["resumed"], true);
    assert_eq!(
        serde_json::from_value::<khive_types::ToolCalledPayload>(value).unwrap(),
        resumed
    );
}

#[cfg(feature = "serde")]
#[test]
fn a_decision_payload_without_a_registration_pin_reads_and_writes_as_before() {
    let stored = serde_json::json!({
        "actor": "agent:caller", "tool": "stats", "registered": true, "decision": "allow",
        "source": "default", "id": null, "scope": null, "caller_verb": "tool.check",
    });
    let payload: khive_types::ToolCheckDecidedPayload =
        serde_json::from_value(stored.clone()).unwrap();
    assert_eq!(payload.registry_id, None);
    assert_eq!(payload.definition_digest, None);
    assert_eq!(payload.args_digest, None);
    assert_eq!(serde_json::to_value(&payload).unwrap(), stored);
}
