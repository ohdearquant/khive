use super::*;

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn missed_monthly_drain_records_miss_and_rearms_on_anchor_calendar() {
    let (_tmp, db_path) = tmp_db();
    let rt = make_rt(&db_path).await;
    let anchor_text = "2025-01-31T09:30:00Z";
    let anchor: DateTime<Utc> = anchor_text.parse().expect("anchor timestamp");
    let id = create_scheduled_event(
        &rt,
        "local",
        anchor_text,
        Some("stats()"),
        Some("monthly"),
        "schedule",
    )
    .await;

    let before = Utc::now();
    let summary = drain_for_test(&db_path)
        .await
        .expect("missed monthly drain");
    let after = Utc::now();
    assert_eq!(summary.invoked, 0, "missed occurrence must not dispatch");
    assert!(
        summary.missed.contains(&id),
        "original occurrence recorded as missed"
    );

    let props = get_note_props(&rt, id).await;
    assert_eq!(props["status"], "pending", "monthly row re-armed");
    assert!(
        props["missed_at"].as_i64().is_some(),
        "missed instant recorded"
    );
    assert_eq!(props["dispatch_receipt"]["state"], "missed");
    assert_eq!(
        props["dispatch_receipt"]["occurrence_id"],
        dispatch_occurrence_id(id, anchor).to_string(),
        "receipt must identify the original missed occurrence"
    );
    assert_eq!(props["repeat_anchor"], anchor_text, "legacy anchor adopted");

    let next: DateTime<Utc> = props["trigger_at"]
        .as_str()
        .expect("next trigger")
        .parse()
        .expect("parse next trigger");
    let first_anchored_after = |bound| {
        (1..=1200)
            .find_map(|months| {
                anchor
                    .checked_add_months(chrono::Months::new(months))
                    .filter(|candidate| *candidate > bound)
            })
            .expect("next monthly occurrence within a century")
    };
    assert!(
        next == first_anchored_after(before) || next == first_anchored_after(after),
        "re-armed occurrence must be the first anchored date after the drain tick; got {next}"
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn missed_repeat_rearm_preserves_original_offset() {
    let (_tmp, db_path) = tmp_db();
    let rt = make_rt(&db_path).await;

    // 10 days overdue with a daily repeat, formatted at a non-UTC
    // +04:00 wall-clock offset.
    let plus_four = FixedOffset::east_opt(4 * 3600).expect("valid offset");
    let original_trigger = (Utc::now() - Duration::days(10)).with_timezone(&plus_four);
    let id = create_scheduled_event(
        &rt,
        "local",
        &original_trigger.to_rfc3339(),
        Some("stats()"),
        Some("daily"),
        "schedule",
    )
    .await;

    let summary = drain_for_test(&db_path).await.expect("drain");
    assert_eq!(
        summary.missed.len(),
        1,
        "exactly one missed occurrence recorded"
    );

    let props = get_note_props(&rt, id).await;
    let new_trigger = props["trigger_at"]
        .as_str()
        .expect("trigger_at must be set");
    assert!(
        new_trigger.ends_with("+04:00"),
        "re-armed trigger_at must preserve the original +04:00 offset, got {new_trigger:?}"
    );
    let new_dt = DateTime::parse_from_rfc3339(new_trigger).expect("parseable re-armed ts");
    assert_eq!(
        *new_dt.offset(),
        plus_four,
        "re-armed trigger_at offset must equal the original +04:00 offset"
    );
    assert_eq!(
        new_dt.time(),
        original_trigger.time(),
        "re-armed occurrence must retain the same local wall-clock time"
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn backlog_larger_than_page_size_is_fully_drained_in_one_pass() {
    let (_tmp, db_path) = tmp_db();
    let rt = make_rt(&db_path).await;

    const OVERDUE_ROW_COUNT: usize = 201; // PAGE_SIZE (200) + 1
    let past = "2000-01-01T00:00:00Z"; // far beyond the missed-event grace window
    let mut ids = Vec::with_capacity(OVERDUE_ROW_COUNT);
    for _ in 0..OVERDUE_ROW_COUNT {
        let id =
            create_scheduled_event(&rt, "local", past, Some("stats()"), None, "schedule").await;
        ids.push(id);
    }

    let summary = drain_for_test(&db_path).await.expect("drain");

    assert_eq!(
        summary.scanned, OVERDUE_ROW_COUNT as u64,
        "every overdue row across both pages must be scanned in one pass, got \
             summary={summary:?}"
    );
    assert_eq!(
        summary.missed.len(),
        OVERDUE_ROW_COUNT,
        "every overdue row across both pages must be marked missed in one pass \
             (the page-boundary row must not be skipped), got summary={summary:?}"
    );
    for id in &ids {
        assert!(
            summary.missed.contains(id),
            "missed list must name every row, including ones beyond the first page"
        );
    }
    for id in ids {
        let props = get_note_props(&rt, id).await;
        assert_eq!(
            props["status"].as_str(),
            Some("missed"),
            "note {id} must end in status=missed (not left pending past the page \
                 boundary), got {props:?}"
        );
    }
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn concurrent_drains_fire_each_row_exactly_once() {
    let (_tmp, db_path) = tmp_db();
    let rt = make_rt(&db_path).await;

    const ROW_COUNT: usize = 20;
    let past = due_rfc3339(); // in-grace: exercises the normal fire path, not missed
    let mut ids = Vec::with_capacity(ROW_COUNT);
    let mut markers = Vec::with_capacity(ROW_COUNT);
    for i in 0..ROW_COUNT {
        let marker = format!("concurrent-drain-marker-{i}");
        let action_dsl = format!("create(kind=\"observation\", content=\"{marker}\")");
        let id = create_scheduled_event(
            &rt,
            "local",
            &past,
            Some(action_dsl.as_str()),
            None,
            "schedule",
        )
        .await;
        ids.push(id);
        markers.push(marker);
    }

    let db_path_a = db_path.clone();
    let db_path_b = db_path.clone();
    let (summary_a, summary_b) = tokio::join!(
        async move { drain_for_test(&db_path_a).await },
        async move { drain_for_test(&db_path_b).await },
    );
    let summary_a = summary_a.expect("drain A");
    let summary_b = summary_b.expect("drain B");

    let total_dispatched =
        summary_a.fired + summary_a.advanced + summary_b.fired + summary_b.advanced;
    assert_eq!(
        total_dispatched, ROW_COUNT as u64,
        "every row must be dispatched exactly once across both concurrent drains, \
             got a={summary_a:?} b={summary_b:?}"
    );
    assert_eq!(
        summary_a.failed + summary_b.failed,
        0,
        "the CAS claim must make the losing drain skip cleanly (skipped_race), \
             never fail: a={summary_a:?} b={summary_b:?}"
    );

    for id in &ids {
        let props = get_note_props(&rt, *id).await;
        assert_eq!(
            props["status"].as_str(),
            Some("fired"),
            "note {id} must end fired exactly once, got {props:?}"
        );
    }

    // Strongest evidence: exactly one marker note per row. A
    // double-dispatch-one-finalize bug would leave the CAS-tracked
    // `status`/summary counters looking clean while still writing the
    // action's side effect twice for the row that raced — this is the
    // only assertion that would catch it.
    let ns = Namespace::parse("local").unwrap();
    let token = rt.authorize(ns).expect("authorize");
    let store = rt.notes(&token).expect("notes");
    let page = store
        .query_notes(
            "local",
            Some("observation"),
            PageRequest {
                limit: (ROW_COUNT as u32) + 10,
                offset: 0,
            },
        )
        .await
        .expect("query observation notes");
    for marker in &markers {
        let hits: Vec<_> = page.items.iter().filter(|n| &n.content == marker).collect();
        assert_eq!(
            hits.len(),
            1,
            "marker {marker:?} must appear exactly once (double-dispatch check), \
                 found {}: {hits:?}",
            hits.len()
        );
    }
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn dispatch_outcome_write_masks_credential_shaped_failure_content() {
    const CREDENTIAL: &str = "AKIAIOSFODNN7EXAMPLE"; // gitleaks:allow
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

    let credential_failure = DispatchCompletion::Failed(DispatchFailure::plain(format!(
        "action produced 1 failure(s): tool rejected credential {CREDENTIAL}"
    )));
    let receipt = persist_dispatch_outcome(&rt, "local", id, &claim, &credential_failure)
        .await
        .expect("a credential-shaped failure must be masked, never refused")
        .expect("claim still owned");

    // Assertion 1: the masked form, not the raw credential, is what is
    // returned AND what is durably stored.
    let receipt_text = receipt.to_string();
    assert!(
        !receipt_text.contains(CREDENTIAL),
        "the returned receipt must never carry the raw credential: {receipt_text}"
    );
    assert!(
        receipt_text.contains("***MASKED***"),
        "the returned receipt must carry the masked form: {receipt_text}"
    );
    let raw_props = get_raw_note_properties(&rt, id).await;
    assert!(
        !raw_props.contains(CREDENTIAL),
        "the stored scheduled-event record must never carry the raw credential: {raw_props}"
    );
    assert!(
        raw_props.contains("***MASKED***"),
        "the stored scheduled-event record must carry the masked form: {raw_props}"
    );

    // Assertion 2: the REAL outcome is persisted and durable. The
    // receipt names the true terminal state -- this dispatch failed --
    // rather than being left on the pre-outcome "invoking" a refusal
    // would leave behind.
    assert_eq!(receipt["state"], "failed");
    let live = get_note_props(&rt, id).await;
    assert_eq!(live["dispatch_receipt"]["state"], "failed");

    // Negative control, on a fresh row: ordinary failure text with no
    // detector match persists exactly as written -- the masker must not
    // over-mask benign content. This cannot reuse the claim above: that
    // write already advanced `dispatch_receipt.state` past `"invoking"`,
    // which is the CAS this function's UPDATE is keyed on.
    let ordinary_id =
        create_scheduled_event(&rt, "local", &trigger, Some("stats()"), None, "schedule").await;
    let ordinary_claim = claim_for_test(&rt, ordinary_id, &trigger).await;
    assert!(mark_dispatch_invoking(
        &rt,
        "local",
        ordinary_id,
        &ordinary_claim,
        short_test_lease()
    )
    .await
    .expect("mark invoking"));
    let ordinary_failure = DispatchCompletion::Failed(DispatchFailure::plain(
        "action produced 1 failure(s): tool timed out after 30s".to_string(),
    ));
    let ordinary_receipt = persist_dispatch_outcome(
        &rt,
        "local",
        ordinary_id,
        &ordinary_claim,
        &ordinary_failure,
    )
    .await
    .expect("ordinary failure content is not blocked")
    .expect("claim still owned");
    assert_eq!(
        ordinary_receipt["error"],
        "action produced 1 failure(s): tool timed out after 30s"
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn finalize_fired_event_masks_credential_shaped_final_properties() {
    const CREDENTIAL: &str = "AKIAIOSFODNN7EXAMPLE"; // gitleaks:allow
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
    let expected_properties = get_raw_note_properties(&rt, id).await;
    let mut final_properties: Value =
        serde_json::from_str(&expected_properties).expect("properties JSON");
    final_properties["dispatch_error"] = json!(format!("tool rejected credential {CREDENTIAL}"));
    final_properties["dispatch_receipt"]["state"] = json!("failed");
    final_properties["status"] = json!("pending");

    let finalized = finalize_fired_event(
        &rt,
        "local",
        id,
        &final_properties,
        Utc::now().timestamp_micros(),
        &claim,
        &expected_properties,
    )
    .await
    .expect("a credential-shaped dispatch_error must be masked, never refused");
    assert!(
        finalized,
        "the terminal write must land against its CAS guard"
    );

    // Assertion 1: the masked form, not the raw credential, is what
    // lands in storage.
    let raw_props = get_raw_note_properties(&rt, id).await;
    assert!(
        !raw_props.contains(CREDENTIAL),
        "the stored terminal record must never carry the raw credential: {raw_props}"
    );
    assert!(
        raw_props.contains("***MASKED***"),
        "the stored terminal record must carry the masked form: {raw_props}"
    );

    // Assertion 2: the REAL outcome is persisted and durable. The row
    // left `"firing"` for the status this write named, and
    // `dispatch_receipt.state` is the true terminal state rather than
    // being left for expired-lease recovery to reclassify.
    let live = get_note_props(&rt, id).await;
    assert_eq!(live["status"], "pending");
    assert_ne!(live["status"], "firing");
    assert_eq!(live["dispatch_receipt"]["state"], "failed");
}

#[tokio::test]
async fn expired_lease_recovery_masks_credential_shaped_final_properties() {
    const CREDENTIAL: &str = "AKIAIOSFODNN7EXAMPLE"; // gitleaks:allow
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
    let mut recovered_properties: Value =
        serde_json::from_str(&selected_properties).expect("selected properties JSON");
    recovered_properties["dispatch_receipt"]["state"] = json!("indeterminate");
    recovered_properties["dispatch_receipt"]["error"] = json!(format!(
        "dispatch lease expired holding credential {CREDENTIAL}"
    ));
    recovered_properties["dispatch_error"] = json!(format!(
        "dispatch lease expired holding credential {CREDENTIAL}"
    ));
    recovered_properties["status"] = json!("failed");
    let observed_expired_at = Utc::now().timestamp_micros();

    let finalized = finalize_expired_firing_event(
        &rt,
        "local",
        id,
        &recovered_properties,
        Utc::now().timestamp_micros(),
        &claim,
        RecoverySnapshot {
            expired_at: observed_expired_at,
            properties: &selected_properties,
        },
    )
    .await
    .expect("a credential-shaped recovered receipt must be masked, never refused");
    assert!(
        finalized,
        "the recovery finalize must land against its CAS guard"
    );

    // Assertion 1: the masked form, not the raw credential, is what
    // lands in storage.
    let raw_props = get_raw_note_properties(&rt, id).await;
    assert!(
        !raw_props.contains(CREDENTIAL),
        "the stored recovery record must never carry the raw credential: {raw_props}"
    );
    assert!(
        raw_props.contains("***MASKED***"),
        "the stored recovery record must carry the masked form: {raw_props}"
    );

    // Assertion 2: the REAL outcome is persisted and durable, and the
    // row leaves `"firing"` so a later recovery pass does not sweep it
    // up again.
    let live = get_note_props(&rt, id).await;
    assert_eq!(live["dispatch_receipt"]["state"], "indeterminate");
    assert_ne!(
        live["status"], "firing",
        "the row must leave \"firing\" so recovery does not re-examine it again"
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn reminder_delivery_failure_log_and_record_mask_credential_shaped_denial_reason() {
    const CREDENTIAL: &str = "AKIAIOSFODNN7EXAMPLE"; // gitleaks:allow
    let (_tmp, db_path) = tmp_db();
    let cfg = RuntimeConfig {
        db_path: Some(std::path::PathBuf::from(&db_path)),
        default_namespace: Namespace::parse("local").unwrap(),
        embedding_model: None,
        additional_embedding_models: vec![],
        gate: std::sync::Arc::new(DenyCommSendWithCredentialGate),
        actor_id: Some("lambda:credential-daemon".to_string()),
        ..Default::default()
    };
    let rt = KhiveRuntime::new(cfg).expect("runtime");
    let packs = vec!["kg".to_string(), "comm".to_string(), "schedule".to_string()];
    let server = test_registry_with_packs(rt.clone(), &packs)
        .expect("server with required reminder delivery pack");
    let id = create_scheduled_event(&rt, "local", &due_rfc3339(), None, None, "remind").await;

    let captured = CapturedDrainLog::default();
    // Capture only THIS module's log output, and do it at the subscriber
    // rather than by filtering captured text.
    //
    // The buffer would otherwise also hold `khive_runtime`'s `gate.check`
    // audit line, which serializes the whole `AuditEvent` -- `deny_reason`
    // included -- at INFO with no masking. That is a real sink of the same
    // shape, and it is deliberately not this change's subject: it belongs
    // to the gate-audit path in `khive-runtime`, it fires for every verb
    // rather than for scheduled dispatch, and masking it is a decision
    // about audit fidelity that a scheduled-dispatch fix has no business
    // making quietly.
    //
    // Filtering the captured text by target name does NOT work here, and
    // the way it fails is the reason this uses an `EnvFilter`: the audit
    // line's own JSON payload carries `"gate_impl":
    // "khive_pack_schedule::pending_events::tests::DenyCommSendWithCredentialGate"`,
    // so a substring match on this module's path keeps the very line it
    // was written to exclude. A target filter has to be applied where
    // targets are structured data, not after they have been flattened into
    // a message body that can quote them.
    let subscriber = tracing_subscriber::fmt()
        .with_writer(captured.clone())
        .with_ansi(false)
        .without_time()
        .with_env_filter(tracing_subscriber::EnvFilter::new(
            "khive_pack_schedule::pending_events=trace",
        ))
        .finish();
    let tracing_guard = tracing::subscriber::set_default(subscriber);
    let summary = run_pending_events_on(&rt, &server, false)
        .await
        .expect("drain continues after masking a credential-shaped failure");
    drop(tracing_guard);

    let log_text = captured.contents();
    // Non-vacuity control: a filter that admitted nothing would make every
    // masking assertion below pass for the wrong reason.
    assert!(
        log_text.contains("khive_pack_schedule::pending_events"),
        "no pending-events log line was captured, so the masking assertions \
             below would pass vacuously: {log_text:?}"
    );
    assert!(
        !log_text.contains("gate.check"),
        "the subscriber filter must exclude the gate-audit line; this test \
             asserts about this module's own sink only: {log_text}"
    );
    assert_eq!(summary.scanned, 1);
    assert_eq!(summary.invoked, 1);
    assert_eq!(
        summary.outcomes_persisted, 1,
        "the masked outcome must be durably persisted, not dropped"
    );
    assert_eq!(
        summary.finalized, 1,
        "finalization must complete instead of being aborted by a refusal"
    );
    assert!(
        !log_text.contains(CREDENTIAL),
        "the delivery-failure log must never carry the raw credential: {log_text}"
    );
    assert!(
        log_text.contains("***MASKED***"),
        "the delivery-failure log must carry the masked form: {log_text}"
    );

    let raw_props = get_raw_note_properties(&rt, id).await;
    assert!(
        !raw_props.contains(CREDENTIAL),
        "the stored scheduled-event record must never carry the raw credential: \
             {raw_props}"
    );
    assert!(
        raw_props.contains("***MASKED***"),
        "the stored scheduled-event record must carry the masked form: {raw_props}"
    );
    let props: Value = serde_json::from_str(&raw_props).expect("properties JSON");
    assert_eq!(
        props["dispatch_receipt"]["state"], "failed",
        "the real outcome must be the durable terminal state, not left on \"invoking\""
    );
    assert_eq!(
        props["status"], "pending",
        "a one-shot failure must return the row to \"pending\" rather than \
             strand it on \"firing\""
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn reminder_delivery_failure_event_masks_credential_shaped_error() {
    const CREDENTIAL: &str = "AKIAIOSFODNN7EXAMPLE"; // gitleaks:allow
    let (_tmp, db_path) = tmp_db();
    let rt = make_rt(&db_path).await;
    let packs = vec!["kg".to_string(), "comm".to_string(), "schedule".to_string()];
    let server = test_registry_with_packs(rt.clone(), &packs)
        .expect("server with required reminder delivery pack");
    let id = create_scheduled_event(&rt, "local", &due_rfc3339(), None, None, "remind").await;

    append_reminder_delivery_failure_event(
        &server,
        "local",
        id,
        "lambda:credential-daemon",
        "local",
        &format!("comm.send denied: credential {CREDENTIAL} in body"),
    )
    .await;
    append_reminder_delivery_failure_event(
        &server,
        "local",
        id,
        "lambda:credential-daemon",
        "local",
        "comm.send denied by ordinary policy check",
    )
    .await;

    let token = rt
        .authorize(Namespace::parse("local").expect("namespace"))
        .expect("authorize");
    let events = rt
        .events(&token)
        .expect("event store")
        .query_events(
            EventFilter {
                verbs: vec!["schedule.remind.fire".to_string()],
                ..Default::default()
            },
            PageRequest {
                limit: 10,
                offset: 0,
            },
        )
        .await
        .expect("query reminder failure events");
    assert_eq!(
        events.items.len(),
        2,
        "both delivery-failure events must be recorded"
    );

    let credential_event = events
        .items
        .iter()
        .find(|event| {
            event.payload["error"]
                .as_str()
                .is_some_and(|error| error.contains("***MASKED***"))
        })
        .expect("the credential-shaped event must have a masked payload");
    assert!(
        !credential_event.payload["error"]
            .as_str()
            .unwrap_or_default()
            .contains(CREDENTIAL),
        "the stored event must never carry the raw credential: {:?}",
        credential_event.payload
    );

    assert!(
        events
            .items
            .iter()
            .any(|event| event.payload["error"] == "comm.send denied by ordinary policy check"),
        "ordinary error text must survive unmasked and unchanged"
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn dispatch_action_masks_credential_shaped_stored_action_string_in_parse_failure() {
    const CREDENTIAL: &str = "AKIAIOSFODNN7EXAMPLE"; // gitleaks:allow
    let (_tmp, db_path) = tmp_db();
    let rt = make_rt(&db_path).await;
    let server = test_registry(rt.clone()).expect("server");

    let malformed_dsl = format!("stats({CREDENTIAL}");
    let err = dispatch_action(
        &malformed_dsl,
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
        !msg.contains(CREDENTIAL),
        "the parse-failure message must never carry the raw stored credential: {msg}"
    );
    assert!(
        msg.contains("***MASKED***"),
        "the parse-failure message must carry the masked stored action string: {msg}"
    );

    // Negative control: ordinary malformed DSL with no detector match is
    // echoed verbatim, so the fix does not degrade an operator's ability
    // to see what failed to parse.
    let ordinary_malformed_dsl = "stats(ordinarytoken";
    let err = dispatch_action(
        ordinary_malformed_dsl,
        "local",
        Some(VerifiedActor::new("lambda:test").expect("verified actor")),
        &server,
        false,
        super::dispatch::NamespaceInjection::EventNamespace,
    )
    .await
    .unwrap_err();
    assert!(
        err.to_string().contains(ordinary_malformed_dsl),
        "ordinary DSL text must survive unmasked: {err}"
    );
}

#[tokio::test]
async fn creator_provenance_lookup_seeks_its_index_without_statistics() {
    let (_dir, db_path) = tmp_db();
    let rt = make_rt(&db_path).await;
    let mut reader = rt.sql().reader().await.expect("open SQL reader");
    let rows = reader
        .explain(creator_provenance_statement(
            "local",
            uuid::Uuid::new_v4(),
            "reminder",
        ))
        .await
        .expect("explain the creator provenance lookup");
    let details: Vec<String> = rows
        .iter()
        .filter_map(|row| match row.get("detail") {
            Some(SqlValue::Text(detail)) => Some(detail.clone()),
            _ => None,
        })
        .collect();
    assert!(
        details.iter().any(|detail| {
            detail.contains("idx_schedule_creator_provenance") && detail.contains("target_id=?")
        }),
        "creator provenance must seek idx_schedule_creator_provenance: {details:?}"
    );
    assert!(
        !details
            .iter()
            .any(|detail| detail.contains("idx_events_ns_created")),
        "creator provenance must not walk the namespace in created_at order: {details:?}"
    );
}
