use super::*;

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn failed_one_shot_is_retryable_and_succeeds_once_on_later_drain() {
    let (_tmp, db_path) = tmp_db();
    let gate = std::sync::Arc::new(FailFirstCreateGate::default());
    let rt = KhiveRuntime::new(RuntimeConfig {
        db_path: Some(std::path::PathBuf::from(&db_path)),
        default_namespace: Namespace::local(),
        embedding_model: None,
        additional_embedding_models: vec![],
        gate: gate.clone(),
        packs: vec!["kg".to_string(), "schedule".to_string()],
        ..Default::default()
    })
    .expect("runtime");
    let server = test_registry(rt.clone()).expect("server");
    let marker = "failed-one-shot-recovery-marker";
    let action = format!("create(kind=\"observation\", content=\"{marker}\")");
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
    assert_eq!(first.invoked, 1);
    assert_eq!(first.outcomes_persisted, 1);
    assert_eq!(first.retry_pending, 1);
    assert_eq!(first.fired, 0);
    let first_props = get_note_props(&rt, id).await;
    assert_eq!(first_props["status"], "pending");
    let first_occurrence = first_props["dispatch_receipt"]["occurrence_id"]
        .as_str()
        .expect("occurrence receipt")
        .to_string();
    let first_invocation = first_props["dispatch_receipt"]["invocation_id"]
        .as_str()
        .expect("invocation receipt")
        .to_string();
    assert_eq!(note_content_count(&rt, "observation", marker).await, 0);

    let second = run_pending_events_on(&rt, &server, false)
        .await
        .expect("retry drain");
    assert_eq!(second.invoked, 1);
    assert_eq!(second.outcomes_persisted, 1);
    assert_eq!(second.fired, 1);
    assert_eq!(note_content_count(&rt, "observation", marker).await, 1);
    let second_props = get_note_props(&rt, id).await;
    assert_eq!(second_props["status"], "fired");
    assert_eq!(
        second_props["dispatch_receipt"]["occurrence_id"].as_str(),
        Some(first_occurrence.as_str()),
        "retries share one deterministic occurrence identity"
    );
    assert_ne!(
        second_props["dispatch_receipt"]["invocation_id"].as_str(),
        Some(first_invocation.as_str()),
        "each retry receives a distinct invocation identity"
    );
    assert_eq!(
        gate.invocations.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "one failed invocation and one successful retry"
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn one_shot_handler_error_runs_once_across_two_drains() {
    let (_tmp, db_path) = tmp_db();
    let rt = make_rt(&db_path).await;
    let invocations = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut builder = khive_runtime::VerbRegistryBuilder::new();
    builder.with_default_namespace("local");
    builder.register(OrdinaryHandlerFailurePack {
        invocations: invocations.clone(),
    });
    let server = builder.build().expect("test registry");
    let id = create_scheduled_event(
        &rt,
        "local",
        &due_rfc3339(),
        Some("test.ordinary_handler_failure()"),
        None,
        "schedule",
    )
    .await;

    let first = run_pending_events_on(&rt, &server, false)
        .await
        .expect("first drain");
    assert_eq!(first.invoked, 1);
    assert_eq!(first.indeterminate, 1);
    assert_eq!(first.retry_pending, 0);
    let properties = get_note_props(&rt, id).await;
    assert_eq!(properties["status"], "failed");
    assert_eq!(properties["dispatch_receipt"]["state"], "indeterminate");
    assert_eq!(
        properties["dispatch_receipt"]["error_payload"]["domain_disposition"],
        "unknown"
    );

    let second = run_pending_events_on(&rt, &server, false)
        .await
        .expect("second drain");
    assert_eq!(second.invoked, 0);
    assert_eq!(invocations.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn repeating_handler_error_advances_with_error_recorded() {
    let (_tmp, db_path) = tmp_db();
    let rt = make_rt(&db_path).await;
    let invocations = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut builder = khive_runtime::VerbRegistryBuilder::new();
    builder.with_default_namespace("local");
    builder.register(OrdinaryHandlerFailurePack {
        invocations: invocations.clone(),
    });
    let server = builder.build().expect("test registry");
    let id = create_scheduled_event(
        &rt,
        "local",
        &due_rfc3339(),
        Some("test.ordinary_handler_failure()"),
        Some("daily"),
        "schedule",
    )
    .await;

    let first = run_pending_events_on(&rt, &server, false)
        .await
        .expect("first drain");
    assert_eq!(first.invoked, 1);
    assert_eq!(first.advanced, 1);
    assert_eq!(first.indeterminate, 0);
    let properties = get_note_props(&rt, id).await;
    assert_eq!(properties["status"], "pending");
    assert_eq!(properties["dispatch_receipt"]["state"], "failed");
    assert!(properties["dispatch_error"].as_str().is_some());
    let next = properties["trigger_at"]
        .as_str()
        .unwrap()
        .parse::<DateTime<FixedOffset>>()
        .unwrap();
    assert!(next.with_timezone(&Utc) > Utc::now());

    let second = run_pending_events_on(&rt, &server, false)
        .await
        .expect("second drain");
    assert_eq!(second.invoked, 0);
    assert_eq!(invocations.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn ambiguous_side_effect_is_indeterminate_and_never_blindly_retried() {
    let (_tmp, db_path) = tmp_db();
    let rt = make_rt(&db_path).await;
    let marker = "ambiguous-outcome-single-side-effect";
    let outbound_id = uuid::Uuid::new_v4();
    let invocations = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut builder = khive_runtime::VerbRegistryBuilder::new();
    builder.with_default_namespace("local");
    builder.register(AmbiguousSideEffectPack {
        runtime: rt.clone(),
        marker: marker.to_string(),
        outbound_id,
        invocations: invocations.clone(),
    });
    let server = builder.build().expect("test registry");
    let id = create_scheduled_event(
        &rt,
        "local",
        &due_rfc3339(),
        Some("test.ambiguous_side_effect()"),
        None,
        "schedule",
    )
    .await;

    let first = run_pending_events_on(&rt, &server, false)
        .await
        .expect("first drain");
    assert_eq!(first.invoked, 1);
    assert_eq!(first.outcomes_persisted, 1);
    assert_eq!(first.indeterminate, 1);
    assert_eq!(first.retry_pending, 0);
    assert_eq!(first.fired, 0);
    assert_eq!(note_content_count(&rt, "observation", marker).await, 1);
    assert_eq!(invocations.load(std::sync::atomic::Ordering::SeqCst), 1);
    let props = get_note_props(&rt, id).await;
    assert_eq!(props["status"], "failed", "{props}");
    assert_eq!(props["dispatch_receipt"]["state"], "indeterminate");
    assert_eq!(
        props["dispatch_receipt"]["error_payload"]["details"]["outbound_id"],
        outbound_id.to_string(),
        "the durable receipt must retain the comm.delivered correlation id: {props}"
    );

    let second = run_pending_events_on(&rt, &server, false)
        .await
        .expect("second drain");
    assert_eq!(second.invoked, 0);
    assert_eq!(note_content_count(&rt, "observation", marker).await, 1);
    assert_eq!(
        invocations.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "an ambiguous committed side effect must never be retried automatically"
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn legacy_unparseable_repeat_row_fails_closed_before_action_invocation() {
    let (_tmp, db_path) = tmp_db();
    let rt = make_rt(&db_path).await;
    let server = test_registry(rt.clone()).expect("server");
    let marker = "legacy-repeat-must-not-dispatch";
    let action = format!("create(kind=\"observation\", content=\"{marker}\")");
    let id = create_scheduled_event(
        &rt,
        "local",
        &due_rfc3339(),
        Some(&action),
        Some("hourly"),
        "schedule",
    )
    .await;

    let summary = run_pending_events_on(&rt, &server, false)
        .await
        .expect("legacy cron reconciliation");
    assert_eq!(summary.invoked, 0);
    assert_eq!(summary.failed, 1);
    assert_eq!(summary.finalized, 1);
    assert_eq!(note_content_count(&rt, "observation", marker).await, 0);
    let props = get_note_props(&rt, id).await;
    assert_eq!(props["status"], "failed");
    assert!(props["dispatch_error"]
        .as_str()
        .is_some_and(|error| error.contains("unsupported repeat")));
    assert_eq!(
        props["dispatch_receipt"]["state"],
        DispatchReceiptState::NotInvoked.as_str(),
        "the durable claim receipt must survive unsupported-repeat refusal: {props}"
    );
    assert!(props["dispatch_receipt"]["occurrence_id"]
        .as_str()
        .is_some());
    assert!(props["dispatch_receipt"]["invocation_id"]
        .as_str()
        .is_some());
    assert!(props["dispatch_receipt"]["completed_at"].as_i64().is_some());
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn empty_payload_finalization_retains_not_invoked_receipt() {
    let (_tmp, db_path) = tmp_db();
    let rt = make_rt(&db_path).await;
    let server = test_registry(rt.clone()).expect("server");
    let id = create_scheduled_event(&rt, "local", &due_rfc3339(), None, None, "schedule").await;

    let summary = run_pending_events_on(&rt, &server, false)
        .await
        .expect("empty payload is finalized per row");
    assert_eq!(summary.invoked, 0);
    assert_eq!(summary.failed, 1);
    assert_eq!(summary.finalized, 1);
    let props = get_note_props(&rt, id).await;
    assert_eq!(props["status"], "failed", "{props}");
    assert_eq!(
        props["dispatch_receipt"]["state"],
        DispatchReceiptState::NotInvoked.as_str(),
        "{props}"
    );
    assert!(props["dispatch_receipt"]["completed_at"].as_i64().is_some());
    assert!(props["dispatch_receipt"]["error"]
        .as_str()
        .is_some_and(|error| error.contains("no executable payload")));
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn unsupported_repeat_finalize_failure_does_not_abort_later_rows() {
    let (_tmp, db_path) = tmp_db();
    let rt = make_rt(&db_path).await;
    let server = test_registry(rt.clone()).expect("server");
    let legacy_id = create_scheduled_event(
        &rt,
        "local",
        &due_rfc3339(),
        Some("stats()"),
        Some("hourly"),
        "schedule",
    )
    .await;
    tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    let marker = "row-after-legacy-finalize-failure";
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
                    "CREATE TRIGGER test_fail_unsupported_repeat_finalize \
                         BEFORE UPDATE OF properties ON notes \
                         WHEN OLD.id = '{legacy_id}' \
                           AND json_extract(OLD.properties, '$.status') = 'firing' \
                           AND json_extract(NEW.properties, '$.status') = 'failed' \
                         BEGIN \
                           SELECT RAISE(FAIL, 'injected legacy finalization failure'); \
                         END"
                ),
                params: vec![],
                label: Some("test_install_legacy_finalize_failure".into()),
            })
            .await
            .expect("install finalization failure trigger");
    }

    let summary = run_pending_events_on(&rt, &server, false)
        .await
        .expect("one row-level finalization failure must not abort the drain");
    assert_eq!(summary.scanned, 2);
    assert_eq!(summary.invoked, 1);
    assert_eq!(summary.fired, 1);
    assert_eq!(summary.failed, 1);
    assert_eq!(note_content_count(&rt, "observation", marker).await, 1);
    assert_eq!(get_note_props(&rt, legacy_id).await["status"], "firing");
    assert_eq!(get_note_props(&rt, later_id).await["status"], "fired");
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn fire_claim_wins_race_against_concurrent_cancel() {
    let (_tmp, db_path) = tmp_db();
    let rt = make_rt(&db_path).await;
    let server = test_registry(rt.clone()).expect("server");

    let past = "2000-01-01T00:00:00Z";
    let id = create_scheduled_event(&rt, "local", past, Some("stats()"), None, "schedule").await;

    // Simulate the drain's claim (pending -> firing), which in the real
    // drain happens right after the page read and before dispatch.
    let claim = claim_for_test(&rt, id, past).await;

    // A `schedule.cancel` arriving after the claim in this race window
    // must now fail instead of clobbering the
    // in-flight fire.
    let cancel_ops = serde_json::to_string(&serde_json::json!([
        { "tool": "schedule.cancel", "args": { "id": id.to_string() } }
    ]))
    .expect("serialize cancel op");
    let cancel_result = server
        .dispatch_fixture_op(cancel_ops)
        .await
        .expect("dispatch_request_local must not error at the RPC layer");
    let cancel_json: Value = serde_json::from_str(&cancel_result).expect("valid JSON");
    let op_result = &cancel_json["results"][0];
    assert_eq!(
        op_result["ok"], false,
        "cancel of a claimed (firing) event must fail, not silently succeed: {cancel_json}"
    );
    let cancel_err = op_result["error"]["message"]
        .as_str()
        .expect("error.message is text");
    assert!(
        cancel_err.contains("not pending"),
        "cancel must report the event is no longer pending; got: {cancel_err}"
    );

    // Finalize the fire as the drain would, then confirm the terminal
    // state is "fired" — the cancel never got a chance to overwrite it.
    let expected_properties = get_raw_note_properties(&rt, id).await;
    let finalized = finalize_fired_event(
        &rt,
        "local",
        id,
        &serde_json::json!({
            "trigger_at": past,
            "repeat": null,
            "status": "fired",
            "event_type": "schedule",
            "payload": "stats()",
            "fired_at": Utc::now().to_rfc3339(),
            "cancelled_at": null,
        }),
        Utc::now().timestamp_micros(),
        &claim,
        &expected_properties,
    )
    .await
    .expect("finalize query");
    assert!(
        finalized,
        "finalize must succeed on a row still in \"firing\""
    );

    let props = get_note_props(&rt, id).await;
    assert_eq!(
        props["status"].as_str().unwrap_or(""),
        "fired",
        "terminal state must be \"fired\"; cancel must not have won the race"
    );
}

#[tokio::test]
async fn whole_object_dispatch_writes_refuse_carried_reserved_property() {
    let (_tmp, db_path) = tmp_db();
    let rt = make_rt(&db_path).await;
    let trigger = due_rfc3339();
    let lease = short_test_lease();

    let claim_id =
        create_scheduled_event(&rt, "local", &trigger, Some("stats()"), None, "schedule").await;
    let (_, before_claim) = plant_reserved_property(&rt, claim_id).await;
    let claim_error = claim_pending_event(
        &rt,
        "local",
        claim_id,
        dispatch_occurrence_id(claim_id, trigger.parse::<DateTime<Utc>>().unwrap()),
        &trigger,
        "actor:test",
        lease,
    )
    .await
    .expect_err("claim must refuse reserved property");
    assert_reserved_property_refusal(&claim_error);
    assert_eq!(get_raw_note_properties(&rt, claim_id).await, before_claim);

    let invoking_id =
        create_scheduled_event(&rt, "local", &trigger, Some("stats()"), None, "schedule").await;
    let invoking_claim = claim_for_test(&rt, invoking_id, &trigger).await;
    let (_, before_invoking) = plant_reserved_property(&rt, invoking_id).await;
    let invoking_error = mark_dispatch_invoking(&rt, "local", invoking_id, &invoking_claim, lease)
        .await
        .expect_err("invocation marker must refuse reserved property");
    assert_reserved_property_refusal(&invoking_error);
    assert_eq!(
        get_raw_note_properties(&rt, invoking_id).await,
        before_invoking
    );

    let outcome_id =
        create_scheduled_event(&rt, "local", &trigger, Some("stats()"), None, "schedule").await;
    let outcome_claim = claim_for_test(&rt, outcome_id, &trigger).await;
    assert!(
        mark_dispatch_invoking(&rt, "local", outcome_id, &outcome_claim, lease)
            .await
            .expect("mark clean row invoking")
    );
    let (_, before_outcome) = plant_reserved_property(&rt, outcome_id).await;
    let outcome_error = persist_dispatch_outcome(
        &rt,
        "local",
        outcome_id,
        &outcome_claim,
        &DispatchCompletion::Succeeded,
    )
    .await
    .expect_err("outcome persistence must refuse reserved property");
    assert_reserved_property_refusal(&outcome_error);
    assert_eq!(
        get_raw_note_properties(&rt, outcome_id).await,
        before_outcome
    );

    let legacy_id =
        create_scheduled_event(&rt, "local", &trigger, Some("stats()"), None, "schedule").await;
    let stale_firing_at = Utc::now().timestamp_micros() - (LEGACY_STALE_FIRING_TIMEOUT_MICROS * 2);
    let mut legacy = get_note_props(&rt, legacy_id).await;
    legacy["status"] = json!("firing");
    legacy["firing_at"] = json!(stale_firing_at);
    legacy["khive:secret_gate"] = json!("caller-forged");
    force_set_properties(&rt, legacy_id, &legacy).await;
    let before_legacy = get_raw_note_properties(&rt, legacy_id).await;
    let requeue_error =
        requeue_legacy_claim(&rt, "local", legacy_id, stale_firing_at, &before_legacy)
            .await
            .expect_err("legacy requeue must refuse reserved property");
    assert_reserved_property_refusal(&requeue_error);
    assert_eq!(get_raw_note_properties(&rt, legacy_id).await, before_legacy);

    let corrupt_error = finalize_corrupt_receipt(
        &rt,
        "local",
        legacy_id,
        stale_firing_at,
        &legacy,
        Utc::now().timestamp_micros(),
        &before_legacy,
    )
    .await
    .expect_err("corrupt receipt finalization must refuse reserved property");
    assert_reserved_property_refusal(&corrupt_error);
    assert_eq!(get_raw_note_properties(&rt, legacy_id).await, before_legacy);

    let final_id =
        create_scheduled_event(&rt, "local", &trigger, Some("stats()"), None, "schedule").await;
    let final_claim = claim_for_test(&rt, final_id, &trigger).await;
    assert!(
        mark_dispatch_invoking(&rt, "local", final_id, &final_claim, lease)
            .await
            .expect("mark final row invoking")
    );
    let (mut final_properties, before_final) = plant_reserved_property(&rt, final_id).await;
    final_properties["status"] = json!("fired");
    let final_error = finalize_fired_event(
        &rt,
        "local",
        final_id,
        &final_properties,
        Utc::now().timestamp_micros(),
        &final_claim,
        &before_final,
    )
    .await
    .expect_err("firing finalization must refuse reserved property");
    assert_reserved_property_refusal(&final_error);
    assert_eq!(get_raw_note_properties(&rt, final_id).await, before_final);
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn stale_firing_row_is_reclaimed_and_fired() {
    let (_tmp, db_path) = tmp_db();
    let rt = make_rt(&db_path).await;

    let past = due_rfc3339();
    let id = create_scheduled_event(&rt, "local", &past, Some("stats()"), None, "schedule").await;

    // Simulate a drain claiming the row, then crashing before finalize:
    // status="firing" with a firing_at well past the stale timeout.
    let stale_firing_at = Utc::now().timestamp_micros() - (LEGACY_STALE_FIRING_TIMEOUT_MICROS * 2);
    force_set_properties(
        &rt,
        id,
        &json!({
            "trigger_at": past,
            "repeat": null,
            "status": "firing",
            "event_type": "schedule",
            "created_by_actor": "local",
            "payload": "stats()",
            "fired_at": null,
            "cancelled_at": null,
            "firing_at": stale_firing_at,
        }),
    )
    .await;

    let summary = drain_for_test(&db_path).await.expect("drain");

    assert!(
        summary.reclaimed >= 1,
        "the stale firing row must be reclaimed, got summary={summary:?}"
    );
    assert!(
        summary.fired >= 1 || summary.advanced >= 1,
        "the reclaimed row must be fired (or advanced) in the same pass, \
             got summary={summary:?}"
    );

    let props = get_note_props(&rt, id).await;
    assert_eq!(
        props["status"].as_str(),
        Some("fired"),
        "a reclaimed non-repeating event must end in \"fired\", got {props:?}"
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn fresh_firing_row_is_not_reclaimed() {
    let (_tmp, db_path) = tmp_db();
    let rt = make_rt(&db_path).await;

    let past = "2000-01-01T00:00:00Z";
    let id = create_scheduled_event(&rt, "local", past, Some("stats()"), None, "schedule").await;

    // Fresh claim: firing_at = now, well under the stale threshold.
    let _claim = claim_for_test(&rt, id, past).await;

    let summary = drain_for_test(&db_path).await.expect("drain");

    assert_eq!(
        summary.reclaimed, 0,
        "a fresh firing row must not be reclaimed, got summary={summary:?}"
    );
    assert_eq!(
        summary.fired, 0,
        "a fresh firing row must not be fired by a drain pass that did not claim it"
    );

    let props = get_note_props(&rt, id).await;
    assert_eq!(
        props["status"].as_str(),
        Some("firing"),
        "a fresh firing row must remain firing (owned by the process that claimed it), \
             got {props:?}"
    );
}

#[tokio::test]
async fn stale_claimant_cannot_finalize_over_a_fresh_reclaim() {
    let (_tmp, db_path) = tmp_db();
    let rt = make_rt(&db_path).await;

    let past = "2000-01-01T00:00:00Z";
    let id = create_scheduled_event(&rt, "local", past, Some("stats()"), None, "schedule").await;

    let a_claim = claim_for_test(&rt, id, past).await;
    let mut writer = rt.sql().writer().await.expect("writer");
    assert_eq!(
        writer
            .execute(SqlStatement {
                sql: "UPDATE notes SET properties = json_set( \
                            properties, '$.lease_expires_at', ?1) WHERE id = ?2"
                    .to_string(),
                params: vec![
                    SqlValue::Integer(Utc::now().timestamp_micros() - 1),
                    SqlValue::Text(id.to_string()),
                ],
                label: Some("test_expire_a_dispatch_lease".into()),
            })
            .await
            .expect("expire A lease"),
        1
    );
    drop(writer);

    // A reclaim pass runs (as a live drain's periodic sweep would),
    // moving the row back to "pending" since A's firing_at is stale.
    let reclaimed = reclaim_stale_firing_events(&rt, Utc::now().timestamp_micros())
        .await
        .expect("reclaim query");
    assert_eq!(reclaimed.rows, 1, "A's stale claim must be reclaimed");
    assert_eq!(reclaimed.retry_pending, 1);
    assert_eq!(
        reclaimed.failed, 0,
        "an expired claimant that never began invocation is retryable, not a failed action"
    );
    let reclaimed_props = get_note_props(&rt, id).await;
    assert_eq!(reclaimed_props["status"], "pending", "{reclaimed_props}");
    assert_eq!(
        reclaimed_props["dispatch_receipt"]["state"],
        DispatchReceiptState::NotInvoked.as_str(),
        "claim expiry before invocation must be recorded truthfully: {reclaimed_props}"
    );
    assert!(
        reclaimed_props["dispatch_receipt"]["error"]
            .as_str()
            .is_some_and(|error| error.contains("before invocation began")),
        "the durable receipt must explain why no invocation occurred: {reclaimed_props}"
    );

    // Drain B re-claims the now-pending row, minting a fresh firing_at
    // token that differs from A's stale one.
    let b_claim = claim_for_test(&rt, id, past).await;
    assert_ne!(
        a_claim.invocation_id, b_claim.invocation_id,
        "B's invocation token must differ from A's stale token"
    );

    // A resumes (unaware it was reclaimed) and attempts to finalize using
    // its own stale claim token. This must be a no-op: it must NOT match
    // B's current firing_at, and must NOT clobber B's live claim.
    let expected_properties_for_a = get_raw_note_properties(&rt, id).await;
    let a_finalize_result = finalize_fired_event(
        &rt,
        "local",
        id,
        &json!({
            "trigger_at": past,
            "repeat": null,
            "status": "fired",
            "event_type": "schedule",
            "payload": "stats()",
            "fired_at": Utc::now().to_rfc3339(),
            "cancelled_at": null,
        }),
        Utc::now().timestamp_micros(),
        &a_claim,
        &expected_properties_for_a,
    )
    .await
    .expect("finalize query must not error");
    assert!(
        !a_finalize_result,
        "A's finalize with a stale claim token must be a no-op, not a successful write"
    );

    // B's claim must be completely intact: still "firing", still stamped
    // with B's own firing_at — A's stale finalize must not have touched it.
    let props_after_a = get_note_props(&rt, id).await;
    assert_eq!(
        props_after_a["status"].as_str(),
        Some("firing"),
        "B's claim must survive A's stale finalize attempt untouched, got {props_after_a:?}"
    );
    assert_eq!(
        props_after_a["firing_at"].as_i64(),
        Some(b_claim.firing_at),
        "B's firing_at token must be unchanged by A's stale finalize attempt"
    );

    // B now finalizes with its own (correct) claim token — this must
    // succeed, proving the fix doesn't wedge legitimate finalization.
    let expected_properties_for_b = get_raw_note_properties(&rt, id).await;
    let b_finalize_result = finalize_fired_event(
        &rt,
        "local",
        id,
        &json!({
            "trigger_at": past,
            "repeat": null,
            "status": "fired",
            "event_type": "schedule",
            "payload": "stats()",
            "fired_at": Utc::now().to_rfc3339(),
            "cancelled_at": null,
        }),
        Utc::now().timestamp_micros(),
        &b_claim,
        &expected_properties_for_b,
    )
    .await
    .expect("finalize query must not error");
    assert!(
        b_finalize_result,
        "B's finalize with its own claim token must succeed"
    );

    let final_props = get_note_props(&rt, id).await;
    assert_eq!(
        final_props["status"].as_str(),
        Some("fired"),
        "terminal state must be \"fired\" via B's own claim, got {final_props:?}"
    );
    assert!(
        final_props.get("firing_at").is_none() || final_props["firing_at"].is_null(),
        "firing_at must be cleared on terminal finalize, got {final_props:?}"
    );
}

#[tokio::test]
async fn normal_finalize_refuses_when_a_concurrent_writer_changed_properties_since_the_read() {
    let (_tmp, db_path) = tmp_db();
    let rt = make_rt(&db_path).await;

    let past = "2000-01-01T00:00:00Z";
    let id = create_scheduled_event(&rt, "local", past, Some("stats()"), None, "schedule").await;
    let claim = claim_for_test(&rt, id, past).await;

    // The finalizer's fresh pre-write read (what `current_note_properties_text`
    // returns right before finalizing in production).
    let expected_properties = get_raw_note_properties(&rt, id).await;

    // A concurrent writer mutates the row AFTER that read while leaving
    // every claim predicate (status/firing_at/invocation_id/lease)
    // valid — e.g. an external property patch racing the finalizer.
    let mut writer = rt.sql().writer().await.expect("writer");
    let rows = writer
        .execute(SqlStatement {
            sql: "UPDATE notes SET properties = json_set(properties, \
                      '$.concurrent_marker', 'yes') WHERE id = ?1"
                .to_string(),
            params: vec![SqlValue::Text(id.to_string())],
            label: Some("test_concurrent_property_write".into()),
        })
        .await
        .expect("concurrent write");
    assert_eq!(rows, 1);
    drop(writer);

    let final_props = json!({
        "trigger_at": past,
        "repeat": null,
        "status": "fired",
        "event_type": "schedule",
        "payload": "stats()",
        "fired_at": Utc::now().to_rfc3339(),
        "cancelled_at": null,
    });
    let finalized = finalize_fired_event(
        &rt,
        "local",
        id,
        &final_props,
        Utc::now().timestamp_micros(),
        &claim,
        &expected_properties,
    )
    .await
    .expect("finalize query must not error");
    assert!(
        !finalized,
        "finalize must refuse a terminal write when properties changed since the read it guards on"
    );

    let props_after = get_note_props(&rt, id).await;
    assert_eq!(
        props_after["status"].as_str(),
        Some("firing"),
        "the row must remain firing, not silently finalized over the concurrent writer's \
             change: {props_after:?}"
    );
    assert_eq!(
        props_after["concurrent_marker"].as_str(),
        Some("yes"),
        "the concurrent writer's field must survive the refused finalize: {props_after:?}"
    );

    // A finalize guarded on the CURRENT properties (as the real drain
    // loop does, re-reading right before this call) must still succeed.
    let fresh_properties = get_raw_note_properties(&rt, id).await;
    let finalized_fresh = finalize_fired_event(
        &rt,
        "local",
        id,
        &final_props,
        Utc::now().timestamp_micros(),
        &claim,
        &fresh_properties,
    )
    .await
    .expect("finalize query must not error");
    assert!(
        finalized_fresh,
        "finalize with a fresh snapshot must succeed"
    );
    assert_eq!(
        get_note_props(&rt, id).await["status"].as_str(),
        Some("fired")
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn production_drain_preserves_a_property_written_between_claim_and_current_read() {
    let (_tmp, db_path) = tmp_db();
    let rt = make_rt(&db_path).await;
    let id = create_scheduled_event(
        &rt,
        "local",
        &due_rfc3339(),
        Some("stats()"),
        None,
        "schedule",
    )
    .await;

    let gate = race_seam::PauseGate {
        at: race_seam::PausePoint::BeforeFinalizeRead,
        reached: std::sync::Arc::new(tokio::sync::Barrier::new(2)),
        release: std::sync::Arc::new(tokio::sync::Barrier::new(2)),
    };

    let drain_task = {
        let rt = rt.clone();
        let gate = gate.clone();
        tokio::spawn(race_seam::PAUSE_GATE.scope(gate, async move {
            let server = test_registry(rt.clone()).map_err(|e| anyhow::anyhow!("{e}"))?;
            run_pending_events_on(&rt, &server, false).await
        }))
    };

    // Block until the drain task has genuinely parked at the seam — which
    // sits AFTER the candidate-page query and the claim, immediately
    // before the fresh pre-finalize read — THEN write, THEN release it.
    // That placement is what makes the write land strictly between the
    // page-query snapshot and the fresh read: parked any earlier, the
    // write would already be inside the page snapshot and the test would
    // pass whether finalization used the stale page or the fresh read.
    gate.reached.wait().await;

    let mut writer = rt.sql().writer().await.expect("writer");
    let rows = writer
        .execute(SqlStatement {
            sql: "UPDATE notes SET properties = json_set(properties, \
                      '$.custom', 'added-concurrently') WHERE id = ?1"
                .to_string(),
            params: vec![SqlValue::Text(id.to_string())],
            label: Some("test_concurrent_property_add".into()),
        })
        .await
        .expect("concurrent write");
    assert_eq!(rows, 1);
    drop(writer);

    gate.release.wait().await;
    let summary = drain_task
        .await
        .expect("drain task")
        .expect("drain must not error");
    assert_eq!(summary.fired, 1, "the event must have fired: {summary:?}");

    let stored = get_note_props(&rt, id).await;
    assert_eq!(
        stored["custom"].as_str(),
        Some("added-concurrently"),
        "a property written between claim and the finalizer's current-properties read \
             must survive finalization, got {stored:?}"
    );
    assert_eq!(stored["status"].as_str(), Some("fired"));
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn production_drain_schedules_from_the_fresh_read_not_the_page_snapshot() {
    let (_tmp, db_path) = tmp_db();
    let rt = make_rt(&db_path).await;
    let id = create_scheduled_event(
        &rt,
        "local",
        &due_rfc3339(),
        Some("stats()"),
        Some("daily"),
        "schedule",
    )
    .await;

    let gate = race_seam::PauseGate {
        at: race_seam::PausePoint::BeforeFinalizeRead,
        reached: std::sync::Arc::new(tokio::sync::Barrier::new(2)),
        release: std::sync::Arc::new(tokio::sync::Barrier::new(2)),
    };

    let drain_task = {
        let rt = rt.clone();
        let gate = gate.clone();
        tokio::spawn(race_seam::PAUSE_GATE.scope(gate, async move {
            let server = test_registry(rt.clone()).map_err(|e| anyhow::anyhow!("{e}"))?;
            run_pending_events_on(&rt, &server, false).await
        }))
    };

    gate.reached.wait().await;

    let mut writer = rt.sql().writer().await.expect("writer");
    let rows = writer
        .execute(SqlStatement {
            sql: "UPDATE notes SET properties = json_set(properties, '$.repeat', json('null')) \
                      WHERE id = ?1"
                .to_string(),
            params: vec![SqlValue::Text(id.to_string())],
            label: Some("test_concurrent_repeat_clear".into()),
        })
        .await
        .expect("concurrent write");
    assert_eq!(rows, 1);
    drop(writer);

    gate.release.wait().await;
    let summary = drain_task
        .await
        .expect("drain task")
        .expect("drain must not error");
    assert_eq!(summary.fired, 1, "the event must have fired: {summary:?}");

    let stored = get_note_props(&rt, id).await;
    assert!(
        stored.get("repeat").is_none() || stored["repeat"].is_null(),
        "the concurrent clear of `repeat` must survive finalization, got {stored:?}"
    );
    assert_eq!(
        stored["status"].as_str(),
        Some("fired"),
        "finalization must schedule from the repeat it read fresh (cleared, so terminal), \
             not from the pre-claim page snapshot (\"daily\", which would reschedule to \
             pending): got {stored:?}"
    );
}

#[tokio::test]
async fn claim_refuses_when_a_concurrent_writer_rescheduled_since_the_page_read() {
    let (_tmp, db_path) = tmp_db();
    let rt = make_rt(&db_path).await;
    let snapshot_trigger = "2000-01-01T00:00:00Z";
    let id = create_scheduled_event(
        &rt,
        "local",
        snapshot_trigger,
        Some("stats()"),
        None,
        "schedule",
    )
    .await;

    // Positive control in the same test: the fence admits the claim when
    // the row still carries the snapshot's bytes. Without this arm a
    // refusal below would be consistent with a fence that refuses
    // everything, which proves nothing about the race.
    let admitted = claim_pending_event(
        &rt,
        "local",
        id,
        dispatch_occurrence_id(id, snapshot_trigger.parse::<DateTime<Utc>>().unwrap()),
        snapshot_trigger,
        "actor:test",
        short_test_lease(),
    )
    .await
    .expect("claim query must not error");
    assert!(
        admitted.is_some(),
        "the claim must be admitted when the row still holds the snapshot's trigger_at"
    );

    // Put the row back to pending so the refusal arm is testing the
    // trigger_at predicate and not the status one.
    let rescheduled_trigger = "2000-06-01T00:00:00Z";
    force_set_properties(
        &rt,
        id,
        &json!({
            "trigger_at": rescheduled_trigger,
            "status": "pending",
            "action": "stats()",
            "event_type": "schedule",
        }),
    )
    .await;

    let refused = claim_pending_event(
        &rt,
        "local",
        id,
        dispatch_occurrence_id(id, snapshot_trigger.parse::<DateTime<Utc>>().unwrap()),
        snapshot_trigger,
        "actor:test",
        short_test_lease(),
    )
    .await
    .expect("claim query must not error");
    assert!(
        refused.is_none(),
        "the claim must refuse once the row's trigger_at has moved away from the snapshot"
    );

    let stored = get_note_props(&rt, id).await;
    assert_eq!(
        stored["status"].as_str(),
        Some("pending"),
        "a refused claim must leave the row claimable by the next drain: {stored:?}"
    );
    assert_eq!(
        stored["trigger_at"].as_str(),
        Some(rescheduled_trigger),
        "a refused claim must leave the writer's reschedule intact: {stored:?}"
    );
    assert!(
        stored.get("dispatch_receipt").is_none() || stored["dispatch_receipt"].is_null(),
        "a refused claim must persist no receipt: {stored:?}"
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn production_drain_refuses_to_claim_an_event_rescheduled_in_the_claim_window() {
    let (_tmp, db_path) = tmp_db();
    let rt = make_rt(&db_path).await;
    let id = create_scheduled_event(
        &rt,
        "local",
        &due_rfc3339(),
        Some("stats()"),
        None,
        "schedule",
    )
    .await;

    let gate = race_seam::PauseGate {
        at: race_seam::PausePoint::BeforeClaim,
        reached: std::sync::Arc::new(tokio::sync::Barrier::new(2)),
        release: std::sync::Arc::new(tokio::sync::Barrier::new(2)),
    };

    let drain_task = {
        let rt = rt.clone();
        let gate = gate.clone();
        tokio::spawn(race_seam::PAUSE_GATE.scope(gate, async move {
            let server = test_registry(rt.clone()).map_err(|e| anyhow::anyhow!("{e}"))?;
            run_pending_events_on(&rt, &server, false).await
        }))
    };

    gate.reached.wait().await;

    // Still due, so the row stays a drain candidate and the refusal cannot
    // be confused with the event simply not being ready.
    let rescheduled_trigger = "2001-01-01T00:00:00Z";
    let mut writer = rt.sql().writer().await.expect("writer");
    let rows = writer
        .execute(SqlStatement {
            sql: "UPDATE notes SET properties = json_set(properties, '$.trigger_at', ?2) \
                      WHERE id = ?1"
                .to_string(),
            params: vec![
                SqlValue::Text(id.to_string()),
                SqlValue::Text(rescheduled_trigger.to_string()),
            ],
            label: Some("test_concurrent_reschedule".into()),
        })
        .await
        .expect("concurrent write");
    assert_eq!(rows, 1);
    drop(writer);

    gate.release.wait().await;
    let summary = drain_task
        .await
        .expect("drain task")
        .expect("drain must not error");
    assert_eq!(
        summary.fired, 0,
        "an event rescheduled inside the claim window must not fire on this pass: {summary:?}"
    );
    assert_eq!(
        summary.skipped_race, 1,
        "the pass must record the refusal as a lost race, not as a failure or a silent \
             no-candidate pass: {summary:?}"
    );
    assert_eq!(
        summary.failed, 0,
        "a refused claim is not an error: {summary:?}"
    );

    let stored = get_note_props(&rt, id).await;
    assert_eq!(
        stored["status"].as_str(),
        Some("pending"),
        "the refused row must stay pending for the next drain: {stored:?}"
    );
    assert_eq!(
        stored["trigger_at"].as_str(),
        Some(rescheduled_trigger),
        "the writer's reschedule must survive: {stored:?}"
    );
    assert!(
        stored.get("dispatch_receipt").is_none() || stored["dispatch_receipt"].is_null(),
        "no receipt may be persisted for a claim that never succeeded: {stored:?}"
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn production_drain_refuses_to_finalize_an_event_rescheduled_after_the_claim() {
    let (_tmp, db_path) = tmp_db();
    let rt = make_rt(&db_path).await;
    let id = create_scheduled_event(
        &rt,
        "local",
        &due_rfc3339(),
        Some("stats()"),
        None,
        "schedule",
    )
    .await;

    let gate = race_seam::PauseGate {
        at: race_seam::PausePoint::BeforeFinalizeRead,
        reached: std::sync::Arc::new(tokio::sync::Barrier::new(2)),
        release: std::sync::Arc::new(tokio::sync::Barrier::new(2)),
    };

    let drain_task = {
        let rt = rt.clone();
        let gate = gate.clone();
        tokio::spawn(race_seam::PAUSE_GATE.scope(gate, async move {
            let server = test_registry(rt.clone()).map_err(|e| anyhow::anyhow!("{e}"))?;
            run_pending_events_on(&rt, &server, false).await
        }))
    };

    // Parked AFTER claim and dispatch, so the claim's trigger_at fence has
    // already passed and this write cannot be caught by it. Still a valid
    // parseable instant, so the refusal cannot be confused with the
    // unparseable-trigger branch.
    gate.reached.wait().await;
    let rescheduled_trigger = "2002-01-01T00:00:00Z";
    let mut writer = rt.sql().writer().await.expect("writer");
    let rows = writer
        .execute(SqlStatement {
            sql: "UPDATE notes SET properties = json_set(properties, '$.trigger_at', ?2) \
                      WHERE id = ?1"
                .to_string(),
            params: vec![
                SqlValue::Text(id.to_string()),
                SqlValue::Text(rescheduled_trigger.to_string()),
            ],
            label: Some("test_reschedule_after_claim".into()),
        })
        .await
        .expect("concurrent write");
    assert_eq!(rows, 1);
    drop(writer);

    gate.release.wait().await;
    let summary = drain_task
        .await
        .expect("drain task")
        .expect("drain must not error");
    assert_eq!(
        summary.fired, 0,
        "no terminal row may be written for an occurrence the row no longer names: {summary:?}"
    );
    assert_eq!(
        summary.failed, 1,
        "the refusal must be recorded as a failed finalization, which is what leaves the row \
             for recovery: {summary:?}"
    );

    let stored = get_note_props(&rt, id).await;
    assert_eq!(
        stored["status"].as_str(),
        Some("firing"),
        "the row must stay firing so the recovery scan, which fences on status='firing', can \
             still reach it; a terminal row would be past that scan forever: {stored:?}"
    );
    assert_eq!(
        stored["trigger_at"].as_str(),
        Some(rescheduled_trigger),
        "the writer's reschedule must survive: {stored:?}"
    );
    assert!(
        stored.get("dispatch_receipt").is_some(),
        "the claim receipt stays on the row for the validator to adjudicate: {stored:?}"
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn cancel_on_stale_firing_row_still_fails_cleanly() {
    let (_tmp, db_path) = tmp_db();
    let rt = make_rt(&db_path).await;
    let server = test_registry(rt.clone()).expect("server");

    let past = "2000-01-01T00:00:00Z";
    let id = create_scheduled_event(&rt, "local", past, Some("stats()"), None, "schedule").await;

    let stale_firing_at = Utc::now().timestamp_micros() - (LEGACY_STALE_FIRING_TIMEOUT_MICROS * 2);
    force_set_properties(
        &rt,
        id,
        &json!({
            "trigger_at": past,
            "repeat": null,
            "status": "firing",
            "event_type": "schedule",
            "payload": "stats()",
            "fired_at": null,
            "cancelled_at": null,
            "firing_at": stale_firing_at,
        }),
    )
    .await;

    let cancel_ops = serde_json::to_string(&serde_json::json!([
        { "tool": "schedule.cancel", "args": { "id": id.to_string() } }
    ]))
    .expect("serialize cancel op");
    let cancel_result = server
        .dispatch_fixture_op(cancel_ops)
        .await
        .expect("dispatch_request_local must not error at the RPC layer");
    let cancel_json: Value = serde_json::from_str(&cancel_result).expect("valid JSON");
    let op_result = &cancel_json["results"][0];
    assert_eq!(
        op_result["ok"], false,
        "cancel of a stale-but-still-firing event must fail, not silently succeed \
             (reclaim happens on drain, not cancel): {cancel_json}"
    );
    let cancel_err = op_result["error"]["message"]
        .as_str()
        .expect("error.message is text");
    assert!(
        cancel_err.contains("not pending"),
        "cancel must report the event is no longer pending; got: {cancel_err}"
    );

    // The row is still "firing" (untouched by the failed cancel attempt).
    let props = get_note_props(&rt, id).await;
    assert_eq!(
        props["status"].as_str().unwrap_or(""),
        "firing",
        "a failed cancel must not alter the row's status"
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn stored_unadvanceable_interval_fails_after_success_without_becoming_one_shot() {
    let (_tmp, db_path) = tmp_db();
    let rt = make_rt(&db_path).await;
    let server = test_registry(rt.clone()).expect("server");
    let trigger = due_rfc3339();
    let id = create_scheduled_event(
        &rt,
        "local",
        &trigger,
        Some("stats()"),
        Some("every:100000000d"),
        "schedule",
    )
    .await;

    let summary = run_pending_events_on(&rt, &server, false)
        .await
        .expect("drain unadvanceable stored repeat");
    assert_eq!(summary.invoked, 1, "{summary:?}");
    assert_eq!(summary.finalized, 1, "{summary:?}");
    assert_eq!(summary.failed, 1, "{summary:?}");
    assert_eq!(summary.indeterminate, 0, "{summary:?}");
    assert_eq!(summary.fired, 0, "repeat must not become a one-shot");
    assert_eq!(
        summary.retry_pending, 0,
        "repeat must not retry at the same trigger"
    );
    let properties = get_note_props(&rt, id).await;
    assert_eq!(properties["status"], "failed", "{properties}");
    assert_eq!(properties["trigger_at"], trigger);
    assert_eq!(properties["recurrence_error"], UNADVANCEABLE_REPEAT);
    assert_eq!(properties["dispatch_receipt"]["state"], "succeeded");
    assert!(properties["fired_at"].as_str().is_some());

    let second = run_pending_events_on(&rt, &server, false)
        .await
        .expect("terminal row remains inert");
    assert_eq!(second.invoked, 0, "{second:?}");
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn successful_action_with_invalid_monthly_anchor_is_a_known_failed_row() {
    let (_tmp, db_path) = tmp_db();
    let rt = make_rt(&db_path).await;
    let server = test_registry(rt.clone()).expect("server");
    let id = create_scheduled_event(
        &rt,
        "local",
        &due_rfc3339(),
        Some("stats()"),
        Some("monthly"),
        "schedule",
    )
    .await;
    set_repeat_anchor_for_test(&rt, id, json!("not-a-timestamp")).await;

    let summary = run_pending_events_on(&rt, &server, false)
        .await
        .expect("drain invalid monthly anchor");
    assert_eq!(summary.invoked, 1, "{summary:?}");
    assert_eq!(summary.finalized, 1, "{summary:?}");
    assert_eq!(summary.failed, 1, "{summary:?}");
    assert_eq!(summary.indeterminate, 0, "{summary:?}");
    let properties = get_note_props(&rt, id).await;
    assert_eq!(properties["status"], "failed", "{properties}");
    assert_eq!(properties["dispatch_receipt"]["state"], "succeeded");
    assert_eq!(properties["recurrence_error"], INVALID_MONTHLY_ANCHOR);
    assert!(properties.get("dispatch_error").is_none());
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn failed_action_keeps_its_error_when_monthly_anchor_is_invalid() {
    let (_tmp, db_path) = tmp_db();
    let rt = make_rt(&db_path).await;
    let invocations = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let handler_invocations = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut builder = khive_runtime::VerbRegistryBuilder::new();
    builder.with_default_namespace("local");
    builder.with_gate(std::sync::Arc::new(DenyOrdinaryHandlerFailureGate {
        checks: invocations.clone(),
    }));
    builder.register(OrdinaryHandlerFailurePack {
        invocations: handler_invocations.clone(),
    });
    let server = builder.build().expect("test registry");
    let id = create_scheduled_event(
        &rt,
        "local",
        &due_rfc3339(),
        Some("test.ordinary_handler_failure()"),
        Some("monthly"),
        "schedule",
    )
    .await;
    set_repeat_anchor_for_test(&rt, id, json!("not-a-timestamp")).await;

    let summary = run_pending_events_on(&rt, &server, false)
        .await
        .expect("drain invalid monthly anchor");
    assert_eq!(summary.invoked, 1, "{summary:?}");
    assert_eq!(summary.finalized, 1, "{summary:?}");
    assert_eq!(
        summary.failed, 1,
        "action and calendar failure count one row"
    );
    assert_eq!(
        summary.indeterminate, 0,
        "known action outcome is not indeterminate"
    );
    let properties = get_note_props(&rt, id).await;
    assert_eq!(properties["status"], "failed", "{properties}");
    assert_eq!(properties["dispatch_receipt"]["state"], "failed");
    assert_eq!(
        properties["dispatch_receipt"]["error_payload"]["domain_disposition"],
        "not_committed"
    );
    assert_eq!(properties["recurrence_error"], INVALID_MONTHLY_ANCHOR);
    assert_eq!(
        properties["dispatch_error"], properties["dispatch_receipt"]["error"],
        "the action's error must not be replaced by the anchor error"
    );
    assert_ne!(properties["dispatch_error"], properties["recurrence_error"]);

    let second = run_pending_events_on(&rt, &server, false)
        .await
        .expect("terminal row remains inert");
    assert_eq!(second.invoked, 0, "{second:?}");
    assert_eq!(invocations.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(
        handler_invocations.load(std::sync::atomic::Ordering::SeqCst),
        0
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn recovered_known_success_with_invalid_anchor_counts_failed_not_indeterminate() {
    let (_tmp, db_path) = tmp_db();
    let rt = make_rt(&db_path).await;
    let server = test_registry(rt.clone()).expect("server");
    let trigger = due_rfc3339();
    let id = create_scheduled_event(
        &rt,
        "local",
        &trigger,
        Some("stats()"),
        Some("monthly"),
        "schedule",
    )
    .await;
    set_repeat_anchor_for_test(&rt, id, json!(42)).await;
    let claim = claim_for_test(&rt, id, &trigger).await;
    assert!(
        mark_dispatch_invoking(&rt, "local", id, &claim, short_test_lease())
            .await
            .expect("mark invoking")
    );
    let receipt =
        persist_dispatch_outcome(&rt, "local", id, &claim, &DispatchCompletion::Succeeded)
            .await
            .expect("persist outcome")
            .expect("claim still owned");
    expire_dispatch_lease_for_test(&rt, id).await;

    let summary = run_pending_events_on(&rt, &server, false)
        .await
        .expect("recover invalid monthly anchor");
    assert_eq!(summary.reclaimed, 1, "{summary:?}");
    assert_eq!(summary.invoked, 0, "{summary:?}");
    assert_eq!(summary.finalized, 1, "{summary:?}");
    assert_eq!(summary.failed, 1, "{summary:?}");
    assert_eq!(summary.indeterminate, 0, "{summary:?}");
    let properties = get_note_props(&rt, id).await;
    assert_eq!(properties["status"], "failed", "{properties}");
    assert_eq!(properties["recurrence_error"], INVALID_MONTHLY_ANCHOR);
    assert_eq!(properties["dispatch_receipt"], receipt);
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn missed_invalid_anchor_counts_once_and_does_not_enter_missed_list() {
    let (_tmp, db_path) = tmp_db();
    let rt = make_rt(&db_path).await;
    let server = test_registry(rt.clone()).expect("server");
    let id = create_scheduled_event(
        &rt,
        "local",
        "2000-01-01T00:00:00Z",
        Some("stats()"),
        Some("monthly"),
        "schedule",
    )
    .await;
    set_repeat_anchor_for_test(&rt, id, json!("not-a-timestamp")).await;

    let summary = run_pending_events_on(&rt, &server, false)
        .await
        .expect("drain missed invalid anchor");
    assert_eq!(summary.invoked, 0, "{summary:?}");
    assert_eq!(summary.finalized, 1, "{summary:?}");
    assert_eq!(summary.failed, 1, "{summary:?}");
    assert!(summary.missed.is_empty(), "failed row is not a missed row");
    let properties = get_note_props(&rt, id).await;
    assert_eq!(properties["status"], "failed", "{properties}");
    assert_eq!(properties["recurrence_error"], INVALID_MONTHLY_ANCHOR);
    assert_eq!(properties["dispatch_receipt"]["state"], "missed");
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn missed_reminder_receipt_retains_creator_not_daemon_actor() {
    let (_tmp, db_path) = tmp_db();
    let creator_rt = make_rt_with_actor(&db_path, Some("lambda:reminder-owner")).await;
    let id = create_scheduled_event(
        &creator_rt,
        "local",
        "2000-01-01T00:00:00Z",
        None,
        None,
        "remind",
    )
    .await;

    let daemon_rt = make_rt_with_actor(&db_path, Some("lambda:scheduler-daemon")).await;
    let server = test_registry(daemon_rt.clone()).expect("daemon server");
    let summary = run_pending_events_on(&daemon_rt, &server, false)
        .await
        .expect("missed reminder drain");
    assert_eq!(summary.invoked, 0);
    assert_eq!(summary.missed, vec![id]);

    let props = get_note_props(&daemon_rt, id).await;
    assert_eq!(props["status"], "missed", "{props}");
    assert_eq!(
        props["dispatch_receipt"]["actor"], "actor:lambda:reminder-owner",
        "a grace-policy receipt is still creator-attributed: {props}"
    );
    assert!(
        inbound_reminder_messages(&daemon_rt, "lambda:reminder-owner")
            .await
            .is_empty(),
        "a missed reminder must not dispatch"
    );
    assert!(
        inbound_reminder_messages(&daemon_rt, "lambda:scheduler-daemon")
            .await
            .is_empty(),
        "the daemon actor must neither receive nor own the missed reminder"
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn nine_overdue_events_beyond_grace_are_missed_with_zero_dispatch() {
    let (_tmp, db_path) = tmp_db();
    let rt = make_rt(&db_path).await;

    let past = "2000-01-01T00:00:00Z";
    let marker = "nine-overdue-zero-dispatch-marker";
    let action_dsl = format!("create(kind=\"observation\", content=\"{marker}\")");
    let mut ids = Vec::new();
    for _ in 0..9 {
        let id = create_scheduled_event(
            &rt,
            "local",
            past,
            Some(action_dsl.as_str()),
            None,
            "schedule",
        )
        .await;
        ids.push(id);
    }

    let summary = drain_for_test(&db_path).await.expect("drain");

    assert_eq!(summary.scanned, 9, "all 9 overdue rows must be scanned");
    assert_eq!(summary.fired, 0, "zero dispatches: nothing may be fired");
    assert_eq!(
        summary.advanced, 0,
        "zero dispatches: nothing may be advanced"
    );
    assert_eq!(summary.failed, 0, "the missed path is not a failure");
    assert_eq!(
        summary.missed.len(),
        9,
        "all 9 overdue rows must be marked missed, got summary={summary:?}"
    );
    for id in &ids {
        assert!(
            summary.missed.contains(id),
            "missed list must name every overdue id"
        );
    }

    for id in ids {
        let props = get_note_props(&rt, id).await;
        assert_eq!(
            props["status"].as_str(),
            Some("missed"),
            "note {id} must end in status=missed, got {props:?}"
        );
        assert!(
            props["missed_at"].as_i64().is_some(),
            "note {id} must have missed_at stamped, got {props:?}"
        );
        assert!(
            props["fired_at"].is_null(),
            "note {id} must never have fired_at set (never dispatched), got {props:?}"
        );
        assert_eq!(
            props["dispatch_receipt"]["state"],
            DispatchReceiptState::Missed.as_str(),
            "the durable claim receipt must survive missed finalization: {props}"
        );
        assert!(props["dispatch_receipt"]["completed_at"].as_i64().is_some());
        assert!(props["dispatch_receipt"]["error"].is_null());
    }

    // Strongest evidence: the side-effecting action's own output record
    // must be entirely absent — not merely "summary says zero fired".
    let ns = Namespace::parse("local").unwrap();
    let token = rt.authorize(ns).expect("authorize");
    let store = rt.notes(&token).expect("notes");
    let page = store
        .query_notes(
            "local",
            Some("observation"),
            PageRequest {
                limit: 50,
                offset: 0,
            },
        )
        .await
        .expect("query observation notes");
    let marker_hits: Vec<_> = page.items.iter().filter(|n| n.content == marker).collect();
    assert!(
        marker_hits.is_empty(),
        "the missed action must never dispatch: found {} marker note(s): {marker_hits:?}",
        marker_hits.len()
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn overdue_within_grace_still_fires() {
    let (_tmp, db_path) = tmp_db();
    let rt = make_rt(&db_path).await;

    // 60s overdue is comfortably inside the 300s default grace window.
    let trigger_at = (Utc::now() - Duration::seconds(60)).to_rfc3339();
    let id =
        create_scheduled_event(&rt, "local", &trigger_at, Some("stats()"), None, "schedule").await;

    let summary = drain_for_test(&db_path).await.expect("drain");

    assert!(
        summary.missed.is_empty(),
        "an event within grace must never be marked missed, got summary={summary:?}"
    );
    assert!(
        summary.fired >= 1 || summary.advanced >= 1,
        "an event within grace must be dispatched normally, got summary={summary:?}"
    );

    let props = get_note_props(&rt, id).await;
    assert_eq!(
        props["status"].as_str(),
        Some("fired"),
        "non-repeating in-grace event must end fired, got {props:?}"
    );
    assert!(
        props["fired_at"].as_str().is_some(),
        "in-grace event must have fired_at set, got {props:?}"
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn missed_repeat_is_rearmed_at_next_future_occurrence() {
    let (_tmp, db_path) = tmp_db();
    let rt = make_rt(&db_path).await;

    // 10 days overdue with a daily repeat: 10 accumulated occurrences,
    // all missed, must collapse into exactly one future re-arm.
    let original_trigger: DateTime<Utc> = Utc::now() - Duration::days(10);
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

    assert_eq!(summary.fired, 0, "a missed repeat must not fire");
    assert_eq!(
        summary.advanced, 0,
        "a missed repeat's re-arm is counted as missed, not advanced"
    );
    assert_eq!(
        summary.missed.len(),
        1,
        "exactly one missed occurrence recorded"
    );
    assert!(summary.missed.contains(&id));

    let props = get_note_props(&rt, id).await;
    assert_eq!(
        props["status"].as_str(),
        Some("pending"),
        "a missed repeat must be re-armed to pending, not left terminal, got {props:?}"
    );
    assert!(
        props["missed_at"].as_i64().is_some(),
        "missed_at must be stamped even though the row is re-armed, got {props:?}"
    );
    let new_trigger: DateTime<Utc> = props["trigger_at"]
        .as_str()
        .expect("trigger_at must be set")
        .parse()
        .expect("parseable trigger_at");
    let now = Utc::now();
    assert!(
        new_trigger > now,
        "re-armed trigger_at must be strictly in the future, got {new_trigger} (now={now})"
    );
    assert!(
        new_trigger <= now + Duration::days(1),
        "re-armed trigger_at must be the very next occurrence, not skip further \
             (no catch-up burst), got {new_trigger} (now={now})"
    );
}
