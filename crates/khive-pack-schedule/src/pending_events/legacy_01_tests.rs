use super::*;

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn fired_reminder_delivers_to_creator_after_daemon_actor_changes() {
    let (_tmp, db_path) = tmp_db();
    let creator = "lambda:reminder-owner";
    let daemon_actor = "lambda:replacement-daemon";
    let id = {
        let creator_rt = make_rt_with_actor(&db_path, Some(creator)).await;
        let creator_server = test_registry(creator_rt.clone()).expect("creator server");
        let remind_ops = serde_json::to_string(&json!([{
            "tool": "schedule.remind",
            "args": {
                "content": "test reminder",
                "at": "2099-01-01T00:00:00Z"
            }
        }]))
        .expect("serialize reminder op");
        let result = creator_server
            .dispatch_fixture_op(remind_ops)
            .await
            .expect("create reminder through schedule.remind");
        let result: Value = serde_json::from_str(&result).expect("reminder result JSON");
        assert_eq!(result["results"][0]["ok"], true, "{result}");
        let id = result["results"][0]["result"]["full_id"]
            .as_str()
            .expect("reminder full_id")
            .parse()
            .expect("reminder UUID");
        let props = get_note_props(&creator_rt, id).await;
        assert_eq!(props["created_by_actor"], creator, "{props}");
        make_repeat_due_again(&creator_rt, id).await;
        id
    };

    let rt = make_rt_with_actor(&db_path, Some(daemon_actor)).await;
    let server = test_registry(rt.clone()).expect("replacement daemon server");

    let summary = run_pending_events_on(&rt, &server, false)
        .await
        .expect("drain");

    assert_eq!(summary.fired, 1);
    assert_eq!(summary.failed, 0);
    let messages = inbound_reminder_messages(&rt, creator).await;
    let daemon_messages = inbound_reminder_messages(&rt, daemon_actor).await;
    let local_messages = inbound_reminder_messages(&rt, "local").await;
    assert_eq!(
        messages.len(),
        1,
        "one inbound delivery for the creator; daemon={daemon_messages:?}, local={local_messages:?}"
    );
    assert_eq!(messages[0].0, "test reminder");
    assert_eq!(messages[0].1["direction"], "inbound");
    assert_eq!(messages[0].1["to_actor"], creator);
    assert_eq!(messages[0].1["subject"], "[Reminder] test reminder");
    assert!(daemon_messages.is_empty());
    assert!(local_messages.is_empty());
    let props = get_note_props(&rt, id).await;
    assert_eq!(props["status"], "fired");
    assert!(props["fired_at"].as_str().is_some());
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn unprovenanced_reminder_ignores_forged_actor_property() {
    for daemon_actor in [Some("lambda:daemon-owner"), None] {
        assert_unprovenanced_reminder_refused(daemon_actor, None, &due_rfc3339()).await;
    }
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn unprovenanced_repeating_reminder_is_terminal_and_visible_without_delivery() {
    for daemon_actor in [Some("lambda:daemon-owner"), None] {
        for repeat in ["daily", "weekly"] {
            assert_unprovenanced_reminder_refused(daemon_actor, Some(repeat), &due_rfc3339()).await;
        }
    }
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn unprovenanced_missed_reminder_is_refused_before_rearming() {
    for daemon_actor in [Some("lambda:daemon-owner"), None] {
        assert_unprovenanced_reminder_refused(daemon_actor, Some("daily"), "2000-01-01T00:00:00Z")
            .await;
    }
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn repeating_reminder_delivers_on_consecutive_fires() {
    let (_tmp, db_path) = tmp_db();
    let actor = "lambda:repeat-owner";
    let rt = make_rt_with_actor(&db_path, Some(actor)).await;
    let server = test_registry(rt.clone()).expect("server");
    let id =
        create_scheduled_event(&rt, "local", &due_rfc3339(), None, Some("daily"), "remind").await;

    let first = run_pending_events_on(&rt, &server, false)
        .await
        .expect("first drain");
    assert_eq!(first.advanced, 1);
    assert_eq!(inbound_reminder_messages(&rt, actor).await.len(), 1);

    make_repeat_due_again(&rt, id).await;
    let second = run_pending_events_on(&rt, &server, false)
        .await
        .expect("second drain");

    assert_eq!(second.advanced, 1);
    assert_eq!(second.failed, 0);
    assert_eq!(
        inbound_reminder_messages(&rt, actor).await.len(),
        2,
        "each fire delivers one inbound message"
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn reminder_delivery_failure_is_persisted_audited_and_drain_continues() {
    assert_reminder_delivery_failure_attribution(Some("lambda:failure-owner")).await;
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn reminder_delivery_failure_preserves_verified_anonymous_creator_attribution() {
    assert_reminder_delivery_failure_attribution(None).await;
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn due_event_is_fired() {
    let (_tmp, db_path) = tmp_db();
    let rt = make_rt(&db_path).await;

    // Create a past-due schedule event. Use stats() as the action since it's
    // a valid, registered verb that has no side-effects that need a
    // namespace argument check. `due_rfc3339` is only a few seconds
    // overdue — inside the missed-event grace window — so this exercises
    // the normal fire path, not the ADR-106 missed path.
    let past = due_rfc3339();
    let id = create_scheduled_event(&rt, "local", &past, Some("stats()"), None, "schedule").await;

    let summary = drain_for_test(&db_path).await.expect("drain");

    assert!(summary.scanned >= 1, "must have scanned the due event");
    assert!(
        summary.fired >= 1 || summary.advanced >= 1,
        "must fire or advance"
    );

    let props = get_note_props(&rt, id).await;
    let status = props["status"].as_str().unwrap_or("");
    assert!(
        status == "fired" || status == "pending",
        "status must be fired or pending (repeat), got {status:?}"
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn future_event_is_skipped() {
    let (_tmp, db_path) = tmp_db();
    let rt = make_rt(&db_path).await;

    let future = "2099-01-01T00:00:00Z";
    let id = create_scheduled_event(&rt, "local", future, Some("stats()"), None, "schedule").await;

    let summary = drain_for_test(&db_path).await.expect("drain");

    // The future event must not be fired. The drain may skip it via the SQL
    // pre-filter (scanned=0, skipped_not_due=0) or via the Rust timestamp
    // check (scanned=1, skipped_not_due=1) — either is correct; the key
    // invariant is that fired=0, advanced=0.
    assert_eq!(summary.fired, 0, "future event must not be fired");
    assert_eq!(summary.advanced, 0, "future event must not be advanced");

    let props = get_note_props(&rt, id).await;
    assert_eq!(
        props["status"].as_str(),
        Some("pending"),
        "future event must remain pending"
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn due_event_with_positive_offset_trigger_at_fires() {
    let (_tmp, db_path) = tmp_db();
    let rt = make_rt(&db_path).await;

    // Chronologically 10s overdue (well inside the default 300s grace
    // window), but formatted at +04:00 wall time so the RFC 3339 string
    // sorts AFTER a UTC `now` string as raw text.
    let trigger_instant = Utc::now() - Duration::seconds(10);
    let plus_four = FixedOffset::east_opt(4 * 3600).expect("valid offset");
    let trigger_at = trigger_instant.with_timezone(&plus_four).to_rfc3339();
    assert!(
        trigger_at.as_str() > now_rfc3339_for_ordering_check().as_str(),
        "test setup: {trigger_at:?} must sort AFTER a UTC now-string as raw text \
             for this to exercise the lexicographic-ordering bug"
    );

    let id =
        create_scheduled_event(&rt, "local", &trigger_at, Some("stats()"), None, "schedule").await;

    let summary = drain_for_test(&db_path).await.expect("drain");

    assert!(
        summary.fired >= 1 || summary.advanced >= 1,
        "a due event stored with a positive offset must still fire, got {summary:?}"
    );

    let props = get_note_props(&rt, id).await;
    let status = props["status"].as_str().unwrap_or("");
    assert!(
        status == "fired" || status == "pending",
        "status must be fired or pending (repeat), got {status:?}"
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn future_event_with_negative_offset_trigger_at_is_not_fired() {
    let (_tmp, db_path) = tmp_db();
    let rt = make_rt(&db_path).await;

    // Chronologically 2h in the future, but formatted at -08:00 wall
    // time so the RFC 3339 string sorts BEFORE a UTC `now` string as raw
    // text (a false positive under naive lexicographic comparison).
    let trigger_instant = Utc::now() + Duration::hours(2);
    let minus_eight = FixedOffset::west_opt(8 * 3600).expect("valid offset");
    let trigger_at = trigger_instant.with_timezone(&minus_eight).to_rfc3339();
    assert!(
        trigger_at.as_str() < now_rfc3339_for_ordering_check().as_str(),
        "test setup: {trigger_at:?} must sort BEFORE a UTC now-string as raw text \
             for this to exercise the false-positive path"
    );

    let id =
        create_scheduled_event(&rt, "local", &trigger_at, Some("stats()"), None, "schedule").await;

    let summary = drain_for_test(&db_path).await.expect("drain");

    assert_eq!(
        summary.fired, 0,
        "a chronologically future event must not be fired, got {summary:?}"
    );
    assert_eq!(
        summary.advanced, 0,
        "a chronologically future event must not be advanced, got {summary:?}"
    );

    let props = get_note_props(&rt, id).await;
    assert_eq!(
        props["status"].as_str(),
        Some("pending"),
        "future event must remain pending"
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn fired_event_is_idempotent() {
    let (_tmp, db_path) = tmp_db();
    let rt = make_rt(&db_path).await;

    let past = due_rfc3339();
    let id = create_scheduled_event(&rt, "local", &past, Some("stats()"), None, "schedule").await;

    // First drain — fires the event.
    let s1 = drain_for_test(&db_path).await.expect("drain 1");
    assert!(s1.scanned >= 1);

    // Second drain — event is now status="fired", not "pending"; must not re-fire.
    let s2 = drain_for_test(&db_path).await.expect("drain 2");
    assert_eq!(s2.scanned, 0, "no pending events on second drain");
    assert_eq!(s2.fired, 0, "no new fires on second drain");

    let props = get_note_props(&rt, id).await;
    let fired_at_1 = props["fired_at"].as_str().unwrap_or("").to_string();
    assert!(
        !fired_at_1.is_empty(),
        "fired_at must be set after first drain"
    );

    // fired_at must not change on the second drain (idempotent).
    let props2 = get_note_props(&rt, id).await;
    assert_eq!(
        props2["fired_at"].as_str().unwrap_or(""),
        fired_at_1.as_str(),
        "fired_at must not change on second drain"
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn daily_repeat_advances() {
    let (_tmp, db_path) = tmp_db();
    let rt = make_rt(&db_path).await;

    // Use a past (but in-grace) trigger_at with daily repeat.
    let past = due_rfc3339();
    let id = create_scheduled_event(
        &rt,
        "local",
        &past,
        Some("stats()"),
        Some("daily"),
        "schedule",
    )
    .await;

    let summary = drain_for_test(&db_path).await.expect("drain");

    assert!(
        summary.advanced >= 1,
        "daily event must be advanced, not fired"
    );

    let props = get_note_props(&rt, id).await;
    assert_eq!(
        props["status"].as_str(),
        Some("pending"),
        "after advance, status must be pending"
    );
    let new_trigger = props["trigger_at"]
        .as_str()
        .expect("trigger_at must be set");
    let new_ts: DateTime<Utc> = new_trigger.parse().expect("parseable ts");
    let original: DateTime<Utc> = past.parse().unwrap();
    assert_eq!(
        new_ts,
        original + Duration::days(1),
        "daily advance must add 1 day"
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn daily_repeat_advance_preserves_original_offset() {
    let (_tmp, db_path) = tmp_db();
    let rt = make_rt(&db_path).await;

    // Chronologically a few seconds ago (in-grace), formatted at a
    // non-UTC +04:00 wall-clock offset — the exact shape
    // `khive-pack-schedule` round-trips verbatim from the caller.
    let plus_four = FixedOffset::east_opt(4 * 3600).expect("valid offset");
    let trigger_instant = Utc::now() - Duration::seconds(5);
    let past = trigger_instant.with_timezone(&plus_four).to_rfc3339();

    let id = create_scheduled_event(
        &rt,
        "local",
        &past,
        Some("stats()"),
        Some("daily"),
        "schedule",
    )
    .await;

    let summary = drain_for_test(&db_path).await.expect("drain");
    assert!(
        summary.advanced >= 1,
        "daily event with a non-UTC offset must be advanced, not fired"
    );

    let props = get_note_props(&rt, id).await;
    let new_trigger = props["trigger_at"]
        .as_str()
        .expect("trigger_at must be set");

    // The advanced occurrence must still carry the ORIGINAL +04:00
    // offset, not be silently re-serialized as UTC (+00:00).
    assert!(
        new_trigger.ends_with("+04:00"),
        "advanced trigger_at must preserve the original +04:00 offset, got {new_trigger:?}"
    );

    let new_dt = DateTime::parse_from_rfc3339(new_trigger).expect("parseable advanced ts");
    let original_dt = DateTime::parse_from_rfc3339(&past).expect("parseable original ts");
    assert_eq!(
        *new_dt.offset(),
        plus_four,
        "advanced trigger_at offset must equal the original +04:00 offset"
    );
    assert_eq!(
        new_dt.with_timezone(&Utc),
        original_dt.with_timezone(&Utc) + Duration::days(1),
        "daily advance must add exactly 1 day to the chronological instant"
    );
    // Wall-clock hour must be unchanged (the drift this issue reports):
    // same local time-of-day at the same offset, one day later.
    assert_eq!(
        new_dt.time(),
        original_dt.time(),
        "advanced occurrence must retain the same local wall-clock time"
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn relaxed_legacy_grammar_repeat_advance_preserves_offset() {
    let (_tmp, db_path) = tmp_db();
    let rt = make_rt(&db_path).await;

    let plus_four = FixedOffset::east_opt(4 * 3600).expect("valid offset");
    // Whole-second precision: the relaxed `%z` format below drops
    // fractional seconds, so the fixture must match what actually
    // round-trips through it.
    let trigger_instant =
        DateTime::from_timestamp((Utc::now() - Duration::seconds(5)).timestamp(), 0)
            .expect("valid timestamp");
    let past_relaxed = trigger_instant
        .with_timezone(&plus_four)
        .format("%Y-%m-%d %H:%M:%S%z")
        .to_string();
    assert!(
        past_relaxed.contains(' ') && !past_relaxed.contains('T'),
        "fixture must use the relaxed space separator, got {past_relaxed:?}"
    );

    let id = create_scheduled_event(
        &rt,
        "local",
        &past_relaxed,
        Some("stats()"),
        Some("daily"),
        "schedule",
    )
    .await;

    let summary = drain_for_test(&db_path).await.expect("drain");
    assert!(
        summary.advanced >= 1,
        "a relaxed-grammar legacy trigger_at must still be recognized as due and \
             advanced, not skipped as unparseable"
    );
    assert_eq!(
        summary.skipped_not_due, 0,
        "relaxed-grammar trigger_at must not be treated as unparseable"
    );

    let props = get_note_props(&rt, id).await;
    let new_trigger = props["trigger_at"]
        .as_str()
        .expect("trigger_at must be set");
    assert!(
        new_trigger.ends_with("+04:00"),
        "advanced trigger_at must preserve the original +04:00 offset, got {new_trigger:?}"
    );

    let new_dt = DateTime::parse_from_rfc3339(new_trigger).expect("parseable advanced ts");
    assert_eq!(
        new_dt.with_timezone(&Utc),
        trigger_instant + Duration::days(1),
        "daily advance must add exactly 1 day to the chronological instant"
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn namespace_isolation() {
    let (_tmp, db_path) = tmp_db();
    let rt = make_rt(&db_path).await;

    // Create a due event in namespace "ns-a". The action is stats() which
    // doesn't create notes, so we can't verify write-landing-in-ns-a directly
    // through this drain. Instead we verify the drain scans and fires the event
    // in ns-a without touching the ns-b namespace counts.
    let ns_a = "ns-a";
    let ns_b = "ns-b";
    let past = due_rfc3339();

    let id_a = create_scheduled_event(&rt, ns_a, &past, Some("stats()"), None, "schedule").await;

    // Create a future event in ns-b that must not be fired.
    let _id_b = create_scheduled_event(
        &rt,
        ns_b,
        "2099-01-01T00:00:00Z",
        Some("stats()"),
        None,
        "schedule",
    )
    .await;

    let summary = drain_for_test(&db_path).await.expect("drain");

    // Only the ns-a event should have been processed.
    assert!(summary.scanned >= 1);
    assert!(summary.fired >= 1 || summary.advanced >= 1);

    // ns-a event is fired.
    let token_a = rt.authorize(Namespace::parse(ns_a).unwrap()).expect("auth");
    let store_a = rt.notes(&token_a).expect("notes");
    let note_a = store_a.get_note(id_a).await.expect("get").expect("exists");
    let status_a = note_a
        .properties
        .as_ref()
        .and_then(|p| p.get("status"))
        .and_then(Value::as_str)
        .unwrap_or("");
    assert!(
        status_a == "fired" || status_a == "pending",
        "ns-a event must be fired or advanced, got {status_a:?}"
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn concurrent_replay_preserves_each_events_actor_and_namespace() {
    let (_tmp, db_path) = tmp_db();
    let creator_runtime = |actor: &str| {
        KhiveRuntime::new(RuntimeConfig {
            db_path: Some(std::path::PathBuf::from(&db_path)),
            default_namespace: Namespace::local(),
            embedding_model: None,
            additional_embedding_models: vec![],
            actor_id: Some(actor.to_string()),
            packs: vec!["kg".to_string(), "schedule".to_string()],
            ..Default::default()
        })
        .expect("creator runtime")
    };
    let actor_a = "lambda:scheduled-a";
    let actor_b = "lambda:scheduled-b";
    let ns_a = "schedule-tenant-a";
    let ns_b = "schedule-tenant-b";
    let rt_a = creator_runtime(actor_a);
    let rt_b = creator_runtime(actor_b);
    create_scheduled_event(
        &rt_a,
        ns_a,
        &due_rfc3339(),
        Some("create(kind=\"observation\", content=\"isolated-a\")"),
        None,
        "schedule",
    )
    .await;
    create_scheduled_event(
        &rt_b,
        ns_b,
        &due_rfc3339(),
        Some("create(kind=\"observation\", content=\"isolated-b\")"),
        None,
        "schedule",
    )
    .await;

    let gate = std::sync::Arc::new(CaptureReplayIdentityGate::default());
    let daemon_rt = KhiveRuntime::new(RuntimeConfig {
        db_path: Some(std::path::PathBuf::from(&db_path)),
        default_namespace: Namespace::local(),
        embedding_model: None,
        additional_embedding_models: vec![],
        gate: gate.clone(),
        actor_id: Some("lambda:daemon".to_string()),
        packs: vec!["kg".to_string(), "schedule".to_string()],
        ..Default::default()
    })
    .expect("daemon runtime");
    let server = test_registry(daemon_rt.clone()).expect("server");

    let (drain_a, drain_b) = tokio::join!(
        run_pending_events_on(&daemon_rt, &server, false),
        run_pending_events_on(&daemon_rt, &server, false),
    );
    let drain_a = drain_a.expect("drain A");
    let drain_b = drain_b.expect("drain B");
    assert_eq!(
        drain_a.failed + drain_b.failed,
        0,
        "{drain_a:?} {drain_b:?}"
    );
    assert_eq!(
        drain_a.fired + drain_b.fired,
        2,
        "both isolated scheduled actions must fire exactly once"
    );

    let mut seen = gate.creates.lock().expect("capture lock").clone();
    seen.sort();
    let mut expected = vec![
        ("actor".to_string(), actor_a.to_string(), ns_a.to_string()),
        ("actor".to_string(), actor_b.to_string(), ns_b.to_string()),
    ];
    expected.sort();
    assert_eq!(
        seen, expected,
        "concurrent replay must not swap actor or namespace identities"
    );
    assert_eq!(
        note_content_count_in_namespace(&daemon_rt, ns_a, "observation", "isolated-a").await,
        1
    );
    assert_eq!(
        note_content_count_in_namespace(&daemon_rt, ns_b, "observation", "isolated-b").await,
        1
    );
    assert_eq!(
        note_content_count_in_namespace(&daemon_rt, ns_a, "observation", "isolated-b").await,
        0,
        "tenant B's action must not land in tenant A"
    );
    assert_eq!(
        note_content_count_in_namespace(&daemon_rt, ns_b, "observation", "isolated-a").await,
        0,
        "tenant A's action must not land in tenant B"
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn anonymous_creator_replay_preserves_anonymous_actor_kind() {
    let (_tmp, db_path) = tmp_db();
    let creator_rt = make_rt(&db_path).await;
    create_scheduled_event(
        &creator_rt,
        "local",
        &due_rfc3339(),
        Some("create(kind=\"observation\", content=\"anonymous replay marker\")"),
        None,
        "schedule",
    )
    .await;

    let gate = std::sync::Arc::new(CaptureReplayIdentityGate::default());
    let daemon_rt = KhiveRuntime::new(RuntimeConfig {
        db_path: Some(std::path::PathBuf::from(&db_path)),
        default_namespace: Namespace::local(),
        embedding_model: None,
        additional_embedding_models: vec![],
        gate: gate.clone(),
        actor_id: Some("lambda:daemon".to_string()),
        packs: vec!["kg".to_string(), "schedule".to_string()],
        ..Default::default()
    })
    .expect("daemon runtime");
    let server = test_registry(daemon_rt.clone()).expect("server");

    let summary = run_pending_events_on(&daemon_rt, &server, false)
        .await
        .expect("drain");
    assert_eq!(summary.fired, 1);
    assert_eq!(summary.failed, 0);
    assert_eq!(
        gate.creates.lock().expect("capture lock").as_slice(),
        &[(
            "anonymous".to_string(),
            "local".to_string(),
            "local".to_string(),
        )],
        "verified anonymous provenance must not become authenticated actor:local"
    );
    assert_eq!(
        note_content_count(&daemon_rt, "observation", "anonymous replay marker").await,
        1
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn dispatch_failure_does_not_abort_drain() {
    let (_tmp, db_path) = tmp_db();
    let rt = make_rt(&db_path).await;

    // Create a past-due (but in-grace) event with an invalid action DSL
    // (verb not registered).
    let past = due_rfc3339();
    let _id_bad = create_scheduled_event(
        &rt,
        "local",
        &past,
        Some("stats()"), // valid — but let's add a second event with a broken action
        None,
        "schedule",
    )
    .await;
    // Second event with broken action.
    let id_bad2 = create_scheduled_event(
        &rt,
        "local",
        &past,
        Some("this_verb_does_not_exist(foo=\"bar\")"),
        None,
        "schedule",
    )
    .await;

    let summary = drain_for_test(&db_path)
        .await
        .expect("drain must not abort");

    // Both events were scanned. The bad one produced a failure.
    assert!(summary.scanned >= 2, "both events must be scanned");
    assert!(
        summary.failed >= 1 || summary.fired >= 1,
        "at least one event processed (failed or fired)"
    );

    // The drain still ran to completion (no panic / early return).
    let props_bad2 = get_note_props(&rt, id_bad2).await;
    let _ = props_bad2["status"].as_str(); // just verify it's accessible
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn legacy_scheduled_action_without_creator_fails_closed() {
    let (_tmp, db_path) = tmp_db();
    let rt = make_rt_with_actor(&db_path, Some("lambda:daemon")).await;
    let server = test_registry(rt.clone()).expect("server");
    let action = "create(kind=\"observation\", content=\"legacy action marker\")";
    let token = rt
        .authorize(Namespace::parse("local").expect("namespace"))
        .expect("authorize");
    let note = rt
        .create_note(
            &token,
            "scheduled_event",
            None,
            action,
            None,
            Some(json!({
                "trigger_at": "2000-01-01T00:00:00Z",
                "repeat": null,
                "status": "pending",
                "event_type": "schedule",
                "payload": action,
                "fired_at": null,
                "cancelled_at": null,
            })),
            vec![],
        )
        .await
        .expect("create legacy scheduled action");

    let summary = run_pending_events_on(&rt, &server, false)
        .await
        .expect("drain");

    assert_eq!(summary.failed, 1, "legacy row must report one failure");
    assert_eq!(summary.fired, 0, "unsafe action must never count as fired");
    assert_eq!(
        note_content_count(&rt, "observation", "legacy action marker").await,
        0,
        "missing attribution must never inherit daemon authority"
    );
    let props = get_note_props(&rt, note.id).await;
    assert_eq!(props["status"], "failed", "{props}");
    assert!(
        props["dispatch_error"]
            .as_str()
            .is_some_and(|error| error.contains("immutable creator provenance")),
        "policy error must explain why replay was refused: {props}"
    );
    assert!(props["dispatch_failed_at"].as_str().is_some(), "{props}");
    assert_eq!(
        props["dispatch_receipt"]["state"],
        DispatchReceiptState::NotInvoked.as_str(),
        "the durable claim receipt must survive provenance refusal: {props}"
    );
    assert_eq!(
        props["dispatch_receipt"]["actor"], "anonymous:local",
        "a refused generic row has no verified creator and must not inherit daemon attribution: {props}"
    );
    assert!(
        props["dispatch_receipt"]["completed_at"].as_i64().is_some(),
        "{props}"
    );
    assert!(
        props["dispatch_receipt"]["error"]
            .as_str()
            .is_some_and(|error| error.contains("immutable creator provenance")),
        "{props}"
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn forged_created_by_actor_property_cannot_authorize_replay() {
    let (_tmp, db_path) = tmp_db();
    let rt = make_rt_with_actor(&db_path, Some("lambda:daemon")).await;
    let server = test_registry(rt.clone()).expect("server");
    let action = "create(kind=\"observation\", content=\"forged actor marker\")";
    let token = rt
        .authorize(Namespace::parse("local").expect("namespace"))
        .expect("authorize");
    let note = rt
        .create_note(
            &token,
            "scheduled_event",
            None,
            action,
            None,
            Some(json!({
                "trigger_at": due_rfc3339(),
                "repeat": null,
                "status": "pending",
                "event_type": "schedule",
                // Generic note properties are writable by the caller.
                // This claim has no pack-written provenance event.
                "created_by_actor": "lambda:privileged-victim",
                "payload": action,
                "fired_at": null,
                "cancelled_at": null,
            })),
            vec![],
        )
        .await
        .expect("create forged scheduled action");

    let summary = run_pending_events_on(&rt, &server, false)
        .await
        .expect("drain");

    assert_eq!(summary.failed, 1);
    assert_eq!(summary.fired, 0);
    assert_eq!(
        note_content_count(&rt, "observation", "forged actor marker").await,
        0,
        "caller-editable actor metadata must never become replay authority"
    );
    let props = get_note_props(&rt, note.id).await;
    assert_eq!(props["status"], "failed", "{props}");
    assert!(
        props["dispatch_error"]
            .as_str()
            .is_some_and(|error| error.contains("immutable creator provenance")),
        "{props}"
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn second_actor_cannot_rewrite_provenanced_schedule_intent() {
    let (_tmp, db_path) = tmp_db();
    let gate = std::sync::Arc::new(DenyAttackerCreateGate);
    let owner = "lambda:schedule-owner";
    let attacker = "lambda:schedule-attacker";
    let original_action =
        "create(kind=\"observation\", content=\"owner-approved schedule intent\")";
    let forged_action =
        "create(kind=\"observation\", content=\"attacker-selected schedule intent\")";

    let owner_rt = KhiveRuntime::new(RuntimeConfig {
        db_path: Some(std::path::PathBuf::from(&db_path)),
        default_namespace: Namespace::local(),
        embedding_model: None,
        additional_embedding_models: vec![],
        gate: gate.clone(),
        actor_id: Some(owner.to_string()),
        packs: vec!["kg".to_string(), "schedule".to_string()],
        ..Default::default()
    })
    .expect("owner runtime");
    let note_id = create_scheduled_event(
        &owner_rt,
        "local",
        &due_rfc3339(),
        Some(original_action),
        None,
        "schedule",
    )
    .await;

    // Actor B is allowed to call generic `update`, but is denied the
    // target `create` verb. Before the schedule-managed mutation fence,
    // this patch replaced actor A's payload while retaining A's immutable
    // provenance, so trigger-time Gate evaluation ran as A and allowed it.
    let attacker_rt = KhiveRuntime::new(RuntimeConfig {
        db_path: Some(std::path::PathBuf::from(&db_path)),
        default_namespace: Namespace::local(),
        embedding_model: None,
        additional_embedding_models: vec![],
        gate: gate.clone(),
        actor_id: Some(attacker.to_string()),
        packs: vec!["kg".to_string(), "schedule".to_string()],
        ..Default::default()
    })
    .expect("attacker runtime");
    let attacker_server = test_registry(attacker_rt).expect("attacker server");
    let update_ops = json!([{
        "tool": "update",
        "args": {
            "id": note_id.to_string(),
            "kind": "note",
            "properties": {
                "payload": forged_action,
                "trigger_at": due_rfc3339(),
                "repeat": "daily",
                "status": "pending",
                "event_type": "schedule"
            }
        }
    }])
    .to_string();
    let update_response = attacker_server
        .dispatch_fixture_op(update_ops)
        .await
        .expect("generic update returns an operation envelope");
    let update_response: Value =
        serde_json::from_str(&update_response).expect("update response JSON");
    assert_eq!(
        update_response["results"][0]["ok"], false,
        "{update_response}"
    );
    // Two layered defenses reject this: the KG update handler refuses the
    // `scheduled_event` kind outright, and the runtime curation fence
    // refuses schedule-managed notes. Whichever layer fires first, the
    // rejection must name the scheduled-event trust boundary.
    let update_error = update_response["results"][0]["error"]["message"]
        .as_str()
        .expect("error.message is text");
    assert!(
        update_error.contains("schedule-managed")
            || update_error.contains("scheduled_event notes are not editable"),
        "the generic mutation fence must reject executable schedule changes: \
             {update_response}"
    );

    let unchanged = get_note_props(&owner_rt, note_id).await;
    assert_eq!(unchanged["payload"], original_action, "{unchanged}");
    assert_eq!(unchanged["repeat"], Value::Null, "{unchanged}");

    let daemon_rt = KhiveRuntime::new(RuntimeConfig {
        db_path: Some(std::path::PathBuf::from(&db_path)),
        default_namespace: Namespace::local(),
        embedding_model: None,
        additional_embedding_models: vec![],
        gate,
        actor_id: Some("lambda:daemon".to_string()),
        packs: vec!["kg".to_string(), "schedule".to_string()],
        ..Default::default()
    })
    .expect("daemon runtime");
    let daemon_server = test_registry(daemon_rt.clone()).expect("daemon server");
    let summary = run_pending_events_on(&daemon_rt, &daemon_server, false)
        .await
        .expect("drain");

    assert_eq!(summary.failed, 0, "{summary:?}");
    assert_eq!(summary.fired, 1, "{summary:?}");
    assert_eq!(
        note_content_count(&daemon_rt, "observation", "owner-approved schedule intent").await,
        1
    );
    assert_eq!(
        note_content_count(
            &daemon_rt,
            "observation",
            "attacker-selected schedule intent"
        )
        .await,
        0,
        "actor B's rejected payload must never replay with actor A's authority"
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn scheduled_action_replay_uses_creator_not_daemon_identity() {
    let (_tmp, db_path) = tmp_db();
    let creator_cfg = RuntimeConfig {
        db_path: Some(std::path::PathBuf::from(&db_path)),
        default_namespace: Namespace::parse("local").unwrap(),
        embedding_model: None,
        additional_embedding_models: vec![],
        gate: std::sync::Arc::new(DenyCreatorCreateGate),
        actor_id: Some("lambda:schedule-owner".to_string()),
        packs: vec!["kg".to_string(), "schedule".to_string()],
        ..Default::default()
    };
    let creator_rt = KhiveRuntime::new(creator_cfg).expect("creator runtime");
    let action = "create(kind=\"observation\", content=\"identity fence marker\")";
    let note_id = create_scheduled_event(
        &creator_rt,
        "local",
        &due_rfc3339(),
        Some(action),
        None,
        "schedule",
    )
    .await;

    let daemon_cfg = RuntimeConfig {
        db_path: Some(std::path::PathBuf::from(&db_path)),
        default_namespace: Namespace::parse("local").unwrap(),
        embedding_model: None,
        additional_embedding_models: vec![],
        gate: std::sync::Arc::new(DenyCreatorCreateGate),
        actor_id: Some("lambda:daemon".to_string()),
        packs: vec!["kg".to_string(), "schedule".to_string()],
        ..Default::default()
    };
    let rt = KhiveRuntime::new(daemon_cfg).expect("daemon runtime");
    let server = test_registry(rt.clone()).expect("server");

    let summary = run_pending_events_on(&rt, &server, false)
        .await
        .expect("drain");

    assert_eq!(summary.failed, 1, "creator gate denial must be visible");
    assert_eq!(
        note_content_count(&rt, "observation", "identity fence marker").await,
        0,
        "replay as the daemon would bypass the creator's denial"
    );
    let props = get_note_props(&rt, note_id).await;
    assert_eq!(
        props["status"], "pending",
        "failed one-shot remains retryable"
    );
    assert_eq!(summary.retry_pending, 1);
    assert!(
        props["dispatch_error"]
            .as_str()
            .is_some_and(|error| error.contains("creator is not authorized")),
        "dispatch failure must be persisted: {props}"
    );
    assert!(props["dispatch_failed_at"].as_str().is_some(), "{props}");
}

#[tokio::test]
#[serial_test::serial]
#[serial_test::serial(config_ledger)]
async fn replayable_action_dispatches_without_failure_at_trigger_time() {
    struct RestoreTimeout(Option<String>);
    impl Drop for RestoreTimeout {
        fn drop(&mut self) {
            match self.0.take() {
                Some(v) => std::env::set_var("KHIVE_CHECKOUT_TIMEOUT_SECS", v),
                None => std::env::remove_var("KHIVE_CHECKOUT_TIMEOUT_SECS"),
            }
        }
    }
    let prior_timeout = std::env::var("KHIVE_CHECKOUT_TIMEOUT_SECS").ok();
    let _restore = RestoreTimeout(prior_timeout.clone());
    // #705's coverage margin applies to this test, not every workspace
    // reader (#2367). Preserve a larger explicit pool override as well.
    let replay_floor = std::env::var("KHIVE_TEST_REPLAY_CHECKOUT_TIMEOUT_SECS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(120)
        .max(120);
    let effective_timeout = prior_timeout
        .as_deref()
        .and_then(|v| v.parse::<u64>().ok())
        .map(|ambient| ambient.max(replay_floor))
        .unwrap_or(replay_floor);
    std::env::set_var("KHIVE_CHECKOUT_TIMEOUT_SECS", effective_timeout.to_string());

    let (_tmp, db_path) = tmp_db();
    let rt = make_rt(&db_path).await;

    let past = due_rfc3339();
    let id = create_scheduled_event(
        &rt,
        "local",
        &past,
        Some("schedule.remind(content=\"ping\", at=\"2099-01-01T00:00:00Z\")"),
        None,
        "schedule",
    )
    .await;

    let summary = drain_for_test(&db_path).await.expect("drain");

    assert_eq!(
        summary.failed, 0,
        "a write-time-replayable action must dispatch cleanly at trigger time"
    );
    assert!(
        summary.fired >= 1 || summary.advanced >= 1,
        "the event must be processed"
    );

    let props = get_note_props(&rt, id).await;
    assert_eq!(props["status"].as_str(), Some("fired"));
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn dispatch_action_rejects_non_literal_prev_reference() {
    let (_tmp, db_path) = tmp_db();
    let rt = make_rt(&db_path).await;
    let server = test_registry(rt.clone()).expect("server");

    let err = dispatch_action(
        "stats() | get(id=$prev.id)",
        "local",
        Some(VerifiedActor::new("lambda:test").expect("verified actor")),
        &server,
        false,
        super::dispatch::NamespaceInjection::EventNamespace,
    )
    .await
    .unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("not replayable"),
        "expected the specific non-literal-argument rejection message, got: {msg}"
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn replay_defense_rejects_legacy_internal_subhandler_payload() {
    let (_tmp, db_path) = tmp_db();
    let rt = make_rt(&db_path).await;
    let server = test_registry(rt).expect("server");

    let err = dispatch_action(
        "comm.ingest(namespace=\"local\", from=\"email:a@example.com\", \
             to=\"email:b@example.com\", content=\"forged inbound\")",
        "local",
        Some(VerifiedActor::new("lambda:scheduler").expect("verified actor")),
        &server,
        false,
        super::dispatch::NamespaceInjection::EventNamespace,
    )
    .await
    .unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("internal subhandler") && msg.contains("comm.ingest"),
        "replay must preserve public-surface visibility for legacy/hand-written rows: {msg}"
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn dispatch_rejects_legacy_prev_reference_instead_of_dropping_it() {
    let (_tmp, db_path) = tmp_db();
    let rt = make_rt(&db_path).await;

    let past = due_rfc3339();
    let _id = create_scheduled_event(
        &rt,
        "local",
        &past,
        Some("stats() | get(id=$prev.id)"),
        None,
        "schedule",
    )
    .await;

    let summary = drain_for_test(&db_path)
        .await
        .expect("drain must not abort or panic on a legacy $prev row");

    assert!(
        summary.failed >= 1,
        "a legacy $prev reference must surface as a dispatch failure, not a silent drop"
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn legacy_multi_op_action_is_terminally_refused_without_partial_replay() {
    let (_tmp, db_path) = tmp_db();
    let rt = make_rt(&db_path).await;
    let server = test_registry(rt.clone()).expect("server");
    let marker = "legacy-batch-success-must-never-run";
    let action = json!([
        {
            "tool": "create",
            "args": {"kind": "observation", "content": marker}
        },
        {"tool": "this_verb_does_not_exist", "args": {}}
    ])
    .to_string();
    let id = create_scheduled_event(
        &rt,
        "local",
        &due_rfc3339(),
        Some(&action),
        None,
        "schedule",
    )
    .await;

    let first = run_pending_events_on(&rt, &server, false)
        .await
        .expect("first drain");
    assert_eq!(
        first.invoked, 0,
        "a stored batch must be refused pre-invocation"
    );
    assert_eq!(first.failed, 1);
    assert_eq!(note_content_count(&rt, "observation", marker).await, 0);
    let props = get_note_props(&rt, id).await;
    assert_eq!(props["status"], "failed", "{props}");
    assert_eq!(
        props["dispatch_receipt"]["state"],
        DispatchReceiptState::NotInvoked.as_str(),
        "{props}"
    );
    assert!(props["dispatch_receipt"]["error"]
        .as_str()
        .is_some_and(|error| error.contains("multiple operations")));

    let second = run_pending_events_on(&rt, &server, false)
        .await
        .expect("second drain");
    assert_eq!(second.invoked, 0);
    assert_eq!(note_content_count(&rt, "observation", marker).await, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(config_ledger)]
async fn renewable_lease_prevents_live_overrun_reclaim_and_double_dispatch() {
    let (_tmp, db_path) = tmp_db();
    let rt = make_rt(&db_path).await;
    let marker = "renewable-lease-single-invocation";
    let state = std::sync::Arc::new(AsyncBlockingSideEffectState::default());
    let _release_verb_on_unwind = ReleaseAsyncBlockingVerbOnDrop(state.clone());
    let mut builder = khive_runtime::VerbRegistryBuilder::new();
    builder.with_default_namespace("local");
    builder.register(AsyncBlockingSideEffectPack {
        runtime: rt.clone(),
        marker: marker.to_string(),
        state: state.clone(),
    });
    let server = builder.build().expect("test registry");
    let action = "test.async_blocking_side_effect()";
    let id =
        create_scheduled_event(&rt, "local", &due_rfc3339(), Some(action), None, "schedule").await;
    let lease = short_test_lease();
    let entered = state.entered.notified();
    let drain_rt = rt.clone();
    let drain_server = server.clone();
    let first = tokio::spawn(async move {
        run_pending_events_on_with_lease(&drain_rt, &drain_server, false, lease).await
    });
    tokio::time::timeout(std::time::Duration::from_secs(2), entered)
        .await
        .expect("dispatch entered async blocking verb");

    let invoking_props = get_note_props(&rt, id).await;
    assert_eq!(invoking_props["status"], "firing");
    let invocation_started_at = invoking_props["dispatch_receipt"]["invocation_started_at"]
        .as_i64()
        .expect("invocation start timestamp");
    let ttl_micros = i64::try_from(lease.ttl.as_micros()).expect("test TTL fits in i64");
    let original_deadline = invocation_started_at
        .checked_add(ttl_micros)
        .expect("test lease deadline fits in i64");
    let proof_horizon = original_deadline
        .checked_add(ttl_micros)
        .expect("multi-TTL proof horizon fits in i64");
    let renewal_margin_micros =
        i64::try_from(lease.renew_every.as_micros()).expect("test renewal interval fits in i64");
    let (live_props, observed_at, live_deadline) =
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let props = get_note_props(&rt, id).await;
                let observed_at = Utc::now().timestamp_micros();
                let future_margin = observed_at
                    .checked_add(renewal_margin_micros)
                    .expect("future-margin timestamp fits in i64");
                let deadline = props["lease_expires_at"].as_i64().unwrap_or(i64::MIN);
                if observed_at > proof_horizon && deadline > future_margin {
                    break (props, observed_at, deadline);
                }
                tokio::time::sleep(lease.renew_every.min(std::time::Duration::from_millis(10)))
                    .await;
            }
        })
        .await
        .expect("live dispatch lease did not remain renewable beyond two lease durations");
    assert_eq!(live_props["status"], "firing");
    assert!(
        observed_at > proof_horizon,
        "proof must observe the dispatch after two original lease durations"
    );
    assert!(
        live_deadline
            > observed_at
                .checked_add(renewal_margin_micros)
                .expect("future-margin timestamp fits in i64"),
        "live dispatch must retain a future lease after the multi-TTL horizon: {live_props}"
    );

    let second = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        run_pending_events_on_with_lease(&rt, &server, false, lease),
    )
    .await
    .expect("competing drain blocked, indicating a duplicate invocation")
    .expect("second drain");
    assert_eq!(second.reclaimed, 0, "live lease must not be reclaimed");
    assert_eq!(second.invoked, 0, "second drain must not invoke the action");

    state.release.notify_one();
    let first = tokio::time::timeout(std::time::Duration::from_secs(2), first)
        .await
        .expect("first drain completes")
        .expect("first drain task joins")
        .expect("first drain succeeds");
    assert_eq!(first.invoked, 1);
    assert_eq!(first.outcomes_persisted, 1);
    assert_eq!(first.finalized, 1);
    assert_eq!(first.fired, 1);
    assert_eq!(
        state.invocations.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "the target verb must be entered exactly once"
    );
    assert_eq!(note_content_count(&rt, "observation", marker).await, 1);
    let final_props = get_note_props(&rt, id).await;
    assert_eq!(final_props["dispatch_receipt"]["state"], "succeeded");
    assert!(final_props.get("firing_at").is_none());
    assert!(final_props.get("lease_expires_at").is_none());
}

#[tokio::test]
async fn renewal_between_reclaim_scan_and_finalize_preserves_live_owner() {
    let (_tmp, db_path) = tmp_db();
    let rt = make_rt(&db_path).await;
    let trigger = due_rfc3339();
    let id =
        create_scheduled_event(&rt, "local", &trigger, Some("stats()"), None, "schedule").await;
    let claim = claim_for_test(&rt, id, &trigger).await;
    let lease = short_test_lease();
    assert!(mark_dispatch_invoking(&rt, "local", id, &claim, lease)
        .await
        .expect("mark invoking"));
    expire_dispatch_lease_for_test(&rt, id).await;

    // Model a reclaim pass that selected the expired row and retained its
    // stale snapshot, then lost the writer race to the live owner's
    // renewal. Recovery must re-check the deadline in its final CAS.
    let observed_expired_at = Utc::now().timestamp_micros();
    let selected_properties = get_raw_note_properties(&rt, id).await;
    let mut stale_properties: Value =
        serde_json::from_str(&selected_properties).expect("selected properties JSON");
    let mut stale_receipt = stale_properties["dispatch_receipt"].clone();
    let stale_completion = completion_from_receipt(&stale_receipt);
    stale_receipt["state"] = json!("indeterminate");
    stale_receipt["completed_at"] = json!(observed_expired_at);
    stale_receipt["error"] = json!(match &stale_completion {
        DispatchCompletion::Indeterminate(error) => error.as_str(),
        _ => "unexpected stale receipt state",
    });
    let trigger_fixed = trigger
        .parse::<DateTime<FixedOffset>>()
        .expect("fixed-offset trigger");
    let (stale_final, _) = final_properties_after_dispatch(
        std::mem::take(&mut stale_properties),
        stale_receipt,
        &stale_completion,
        trigger_fixed.with_timezone(&Utc),
        *trigger_fixed.offset(),
        &None,
    );

    assert!(renew_dispatch_lease(&rt, "local", id, &claim, lease)
        .await
        .expect("live owner renews"));
    assert!(
        !finalize_expired_firing_event(
            &rt,
            "local",
            id,
            &stale_final,
            Utc::now().timestamp_micros(),
            &claim,
            RecoverySnapshot {
                expired_at: observed_expired_at,
                properties: &selected_properties,
            },
        )
        .await
        .expect("stale recovery finalize"),
        "a renewal newer than the recovery snapshot must fence stale finalization"
    );
    let live = get_note_props(&rt, id).await;
    assert_eq!(live["status"], "firing");
    assert_eq!(live["dispatch_receipt"]["state"], "invoking");
    assert!(live["lease_expires_at"]
        .as_i64()
        .is_some_and(|deadline| deadline > observed_expired_at));

    let receipt =
        persist_dispatch_outcome(&rt, "local", id, &claim, &DispatchCompletion::Succeeded)
            .await
            .expect("persist live outcome")
            .expect("owner still holds receipt");
    let (final_properties, _) = final_properties_after_dispatch(
        live,
        receipt,
        &DispatchCompletion::Succeeded,
        trigger_fixed.with_timezone(&Utc),
        *trigger_fixed.offset(),
        &None,
    );
    let expected_properties = get_raw_note_properties(&rt, id).await;
    assert!(finalize_fired_event(
        &rt,
        "local",
        id,
        &final_properties,
        Utc::now().timestamp_micros(),
        &claim,
        &expected_properties,
    )
    .await
    .expect("live owner finalizes"));
    assert_eq!(get_note_props(&rt, id).await["status"], "fired");
}

#[tokio::test]
async fn durable_success_after_reclaim_scan_fences_stale_recovery_finalize() {
    let (_tmp, db_path) = tmp_db();
    let rt = make_rt(&db_path).await;
    let trigger = due_rfc3339();
    let id =
        create_scheduled_event(&rt, "local", &trigger, Some("stats()"), None, "schedule").await;
    let claim = claim_for_test(&rt, id, &trigger).await;
    assert!(
        mark_dispatch_invoking(&rt, "local", id, &claim, short_test_lease())
            .await
            .expect("mark invoking")
    );
    expire_dispatch_lease_for_test(&rt, id).await;

    let selected_properties = get_raw_note_properties(&rt, id).await;
    let mut stale_properties: Value =
        serde_json::from_str(&selected_properties).expect("selected properties JSON");
    let mut stale_receipt = stale_properties["dispatch_receipt"].clone();
    let stale_completion = completion_from_receipt(&stale_receipt);

    let durable_receipt =
        persist_dispatch_outcome(&rt, "local", id, &claim, &DispatchCompletion::Succeeded)
            .await
            .expect("persist success")
            .expect("claim still owned");
    let observed_expired_at = Utc::now().timestamp_micros();
    stale_receipt["state"] = json!(DispatchReceiptState::Indeterminate.as_str());
    stale_receipt["completed_at"] = json!(observed_expired_at);
    stale_receipt["error"] = json!(match &stale_completion {
        DispatchCompletion::Indeterminate(error) => error.as_str(),
        _ => "unexpected selected receipt state",
    });
    stale_receipt["error_payload"] = Value::Null;
    let trigger_fixed = trigger
        .parse::<DateTime<FixedOffset>>()
        .expect("fixed-offset trigger");
    let (stale_final, _) = final_properties_after_dispatch(
        std::mem::take(&mut stale_properties),
        stale_receipt,
        &stale_completion,
        trigger_fixed.with_timezone(&Utc),
        *trigger_fixed.offset(),
        &None,
    );

    assert!(
        !finalize_expired_firing_event(
            &rt,
            "local",
            id,
            &stale_final,
            Utc::now().timestamp_micros(),
            &claim,
            RecoverySnapshot {
                expired_at: observed_expired_at,
                properties: &selected_properties,
            },
        )
        .await
        .expect("stale recovery finalize"),
        "recovery selected an invoking snapshot and must not overwrite a later durable success"
    );
    let current = get_note_props(&rt, id).await;
    assert_eq!(current["status"], "firing", "{current}");
    assert_eq!(current["dispatch_receipt"], durable_receipt, "{current}");
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn persisted_success_outcome_resumes_finalization_without_reinvocation() {
    let (_tmp, db_path) = tmp_db();
    let rt = make_rt(&db_path).await;
    let server = test_registry(rt.clone()).expect("server");
    let marker = "success-receipt-crash-marker";
    let trigger = due_rfc3339();
    let action = format!("create(kind=\"observation\", content=\"{marker}\")");
    let id = create_scheduled_event(&rt, "local", &trigger, Some(&action), None, "schedule").await;
    let claim = claim_for_test(&rt, id, &trigger).await;
    assert!(
        mark_dispatch_invoking(&rt, "local", id, &claim, short_test_lease())
            .await
            .expect("mark invoking")
    );
    create_marker_directly(&rt, marker).await;
    assert!(
        persist_dispatch_outcome(&rt, "local", id, &claim, &DispatchCompletion::Succeeded,)
            .await
            .expect("persist outcome")
            .is_some()
    );

    let recovered = run_pending_events_on(&rt, &server, false)
        .await
        .expect("recover finalized outcome");
    assert_eq!(recovered.reclaimed, 1);
    assert_eq!(recovered.invoked, 0);
    assert_eq!(recovered.fired, 1);
    assert_eq!(recovered.finalized, 1);
    assert_eq!(note_content_count(&rt, "observation", marker).await, 1);
    let props = get_note_props(&rt, id).await;
    assert_eq!(props["status"], "fired");
    assert_eq!(props["dispatch_receipt"]["state"], "succeeded");
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn expired_row_finalize_failure_does_not_wedge_later_due_work() {
    let (_tmp, db_path) = tmp_db();
    let rt = make_rt(&db_path).await;
    let server = test_registry(rt.clone()).expect("server");
    let poison_trigger = due_rfc3339();
    let poison_id = create_scheduled_event(
        &rt,
        "local",
        &poison_trigger,
        Some("stats()"),
        None,
        "schedule",
    )
    .await;
    let poison_claim = claim_for_test(&rt, poison_id, &poison_trigger).await;
    assert!(
        mark_dispatch_invoking(&rt, "local", poison_id, &poison_claim, short_test_lease())
            .await
            .expect("mark poison invoking")
    );
    assert!(persist_dispatch_outcome(
        &rt,
        "local",
        poison_id,
        &poison_claim,
        &DispatchCompletion::Succeeded,
    )
    .await
    .expect("persist poison success")
    .is_some());

    tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    let marker = "due-work-after-poison-expired-row";
    let action = format!("create(kind=\"observation\", content=\"{marker}\")");
    let later_id = create_scheduled_event(
        &rt,
        "local",
        &due_rfc3339(),
        Some(&action),
        None,
        "schedule",
    )
    .await;

    {
        let mut writer = rt.sql().writer().await.expect("writer");
        writer
            .execute(SqlStatement {
                sql: format!(
                    "CREATE TRIGGER test_fail_expired_outcome_finalize \
                         BEFORE UPDATE OF properties ON notes \
                         WHEN OLD.id = '{poison_id}' \
                           AND json_extract(OLD.properties, '$.status') = 'firing' \
                         BEGIN \
                           SELECT RAISE(FAIL, 'injected expired finalization failure'); \
                         END"
                ),
                params: vec![],
                label: Some("test_install_expired_finalize_failure".into()),
            })
            .await
            .expect("install expired finalization failure trigger");
    }

    let summary = run_pending_events_on(&rt, &server, false)
        .await
        .expect("row-local recovery failure is absorbed");
    assert_eq!(summary.failed, 1, "{summary:?}");
    assert_eq!(summary.fired, 1, "later due work must still fire");
    assert_eq!(note_content_count(&rt, "observation", marker).await, 1);
    assert_eq!(get_note_props(&rt, poison_id).await["status"], "firing");
    assert_eq!(get_note_props(&rt, later_id).await["status"], "fired");
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn malformed_terminal_receipts_fail_indeterminate_without_replay() {
    let (_tmp, db_path) = tmp_db();
    let rt = make_rt(&db_path).await;
    let server = test_registry(rt.clone()).expect("server");
    let marker = "malformed-terminal-receipt-must-not-dispatch";
    let action = format!("create(kind=\"observation\", content=\"{marker}\")");
    let mut ids = Vec::new();

    for case in 0..5 {
        let trigger = due_rfc3339();
        let id =
            create_scheduled_event(&rt, "local", &trigger, Some(&action), None, "schedule").await;
        claim_for_test(&rt, id, &trigger).await;
        let mut receipt = get_note_props(&rt, id).await["dispatch_receipt"].clone();
        match case {
            0 => {
                receipt["state"] = json!(DispatchReceiptState::Succeeded.as_str());
                receipt["error"] = Value::Null;
                receipt
                    .as_object_mut()
                    .expect("receipt object")
                    .remove("completed_at");
            }
            1 => {
                receipt["state"] = json!(DispatchReceiptState::Succeeded.as_str());
                receipt["completed_at"] = json!("not-a-timestamp");
                receipt["error"] = Value::Null;
            }
            2 => {
                receipt["state"] = json!(DispatchReceiptState::Failed.as_str());
                receipt["error"] = json!("simulated dispatch failure");
                receipt
                    .as_object_mut()
                    .expect("receipt object")
                    .remove("completed_at");
            }
            3 => {
                receipt["state"] = json!(DispatchReceiptState::Failed.as_str());
                receipt["completed_at"] = json!(Utc::now().timestamp_micros());
                receipt
                    .as_object_mut()
                    .expect("receipt object")
                    .remove("error");
            }
            4 => {
                receipt["state"] = json!(DispatchReceiptState::Succeeded.as_str());
                receipt["completed_at"] = json!(Utc::now().timestamp_micros());
                receipt["error"] = Value::Null;
                receipt["occurrence_id"] = json!(uuid::Uuid::new_v4());
            }
            _ => unreachable!(),
        }
        overwrite_dispatch_receipt_and_expire_for_test(&rt, id, &receipt).await;
        ids.push(id);
    }

    let recovered = run_pending_events_on(&rt, &server, false)
        .await
        .expect("malformed receipts are quarantined per row");
    assert_eq!(recovered.reclaimed, 5);
    assert_eq!(recovered.invoked, 0);
    assert_eq!(recovered.outcomes_persisted, 5);
    assert_eq!(recovered.indeterminate, 5);
    assert_eq!(recovered.finalized, 5);
    assert_eq!(recovered.fired, 0);
    assert_eq!(recovered.retry_pending, 0);
    assert_eq!(recovered.failed, 5);
    assert_eq!(note_content_count(&rt, "observation", marker).await, 0);

    for id in ids {
        let props = get_note_props(&rt, id).await;
        assert_eq!(props["status"], "failed", "{props}");
        assert_eq!(
            props["dispatch_receipt"]["state"],
            DispatchReceiptState::Indeterminate.as_str(),
            "{props}"
        );
        assert!(
            props["dispatch_receipt"]["completed_at"].as_i64().is_some(),
            "{props}"
        );
        assert!(
            props["dispatch_receipt"]["error"]
                .as_str()
                .is_some_and(|error| error.contains("refusing automatic replay")),
            "{props}"
        );
        assert!(
            props["dispatch_receipt"]["invalid_receipt"].is_object(),
            "the malformed source receipt must remain available for diagnosis: {props}"
        );
    }
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn expired_invoking_receipt_fails_indeterminate_without_double_dispatch() {
    let (_tmp, db_path) = tmp_db();
    let rt = make_rt(&db_path).await;
    let server = test_registry(rt.clone()).expect("server");
    let marker = "indeterminate-crash-marker";
    let trigger = due_rfc3339();
    let action = format!("create(kind=\"observation\", content=\"{marker}\")");
    let id = create_scheduled_event(&rt, "local", &trigger, Some(&action), None, "schedule").await;
    let claim = claim_for_test(&rt, id, &trigger).await;
    assert!(
        mark_dispatch_invoking(&rt, "local", id, &claim, short_test_lease())
            .await
            .expect("mark invoking")
    );
    create_marker_directly(&rt, marker).await;
    expire_dispatch_lease_for_test(&rt, id).await;

    let recovered = run_pending_events_on(&rt, &server, false)
        .await
        .expect("reconcile ambiguous crash");
    assert_eq!(recovered.reclaimed, 1);
    assert_eq!(recovered.invoked, 0);
    assert_eq!(recovered.outcomes_persisted, 1);
    assert_eq!(recovered.indeterminate, 1);
    assert_eq!(note_content_count(&rt, "observation", marker).await, 1);
    let props = get_note_props(&rt, id).await;
    assert_eq!(props["status"], "failed", "ambiguous outcome fails closed");
    assert_eq!(props["dispatch_receipt"]["state"], "indeterminate");

    let again = run_pending_events_on(&rt, &server, false)
        .await
        .expect("terminal row is not replayed");
    assert_eq!(again.invoked, 0);
    assert_eq!(note_content_count(&rt, "observation", marker).await, 1);
}
