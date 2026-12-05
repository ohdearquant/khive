//! Existing pure drain tests, copied without changing their assertions.
use super::dispatch::action_failures;
use super::recurrence::{
    advance_repeat_past_missed, next_trigger_at, reminder_subject, INVALID_MONTHLY_ANCHOR,
};
use super::*;

#[test]
fn final_disposition_counters_are_branch_local() {
    let mut summary = DrainSummary {
        fired: 7,
        advanced: 11,
        ..DrainSummary::default()
    };
    apply_final_disposition(&mut summary, FinalDisposition::Advanced);
    assert_eq!(summary.fired, 7, "advance must not alter prior fire count");
    assert_eq!(summary.advanced, 12);
    assert_eq!(summary.finalized, 1);

    apply_final_disposition(&mut summary, FinalDisposition::Fired);
    assert_eq!(summary.fired, 8);
    assert_eq!(
        summary.advanced, 12,
        "fire must not alter prior advance count"
    );
    assert_eq!(summary.finalized, 2);
}

#[test]
fn reminder_subject_marks_and_truncates_the_content_head() {
    let content = format!("  {}\n tail", "x".repeat(90));
    let subject = reminder_subject(&content);
    assert!(subject.starts_with("[Reminder] "));
    assert!(subject.ends_with('…'));
    assert_eq!(subject.chars().count(), "[Reminder] ".chars().count() + 81);
}

#[test]
fn action_failure_disposition_distinguishes_committed_from_not_committed() {
    for (disposition, uncertain) in [
        ("committed", true),
        ("unknown", true),
        ("not_committed", false),
    ] {
        let entry = json!({
            "ok": false,
            "error": {
                "kind": "internal",
                "message": "post-commit maintenance failed",
                "domain_disposition": disposition,
            },
        });
        let error = action_failures(&[&entry]);
        assert_eq!(error.outcome_uncertain, uncertain, "{disposition}");
        assert_eq!(error.disposition_only_uncertain, uncertain, "{disposition}");
    }

    let entry_only = json!({
        "ok": false,
        "domain_disposition": "committed",
        "error": {"kind": "internal", "message": "obligation failed"},
    });
    let error = action_failures(&[&entry_only]);
    assert!(error.disposition_only_uncertain);
    assert_eq!(
        error.failure.payload.as_ref().unwrap()["entry_domain_disposition"],
        "committed"
    );

    let conflicting = json!({
        "ok": false,
        "domain_disposition": "unknown",
        "error": {
            "kind": "internal",
            "message": "the entry is authoritative too",
            "domain_disposition": "not_committed",
        },
    });
    assert!(action_failures(&[&conflicting]).disposition_only_uncertain);

    let legacy_hold = json!({
        "ok": false,
        "error": {
            "code": "side_effects_unknown",
            "message": "delivery outcome is uncertain",
            "domain_disposition": "not_committed",
        },
    });
    let error = action_failures(&[&legacy_hold]);
    assert!(error.outcome_uncertain);
    assert!(!error.disposition_only_uncertain);
}

#[test]
fn committed_error_without_next_occurrence_finishes_indeterminate() {
    let trigger_at = Utc::now();
    let failure = DispatchFailure::with_payload(
        "post-commit maintenance failed",
        json!({"kind": "internal", "domain_disposition": "committed"}),
    );
    let receipt = json!({
        "state": "failed",
        "completed_at": trigger_at.timestamp_micros(),
        "error_payload": failure.payload.clone(),
    });
    let completion = DispatchCompletion::Failed(failure);
    let (properties, disposition) = final_properties_after_dispatch(
        json!({"event_type": "schedule"}),
        receipt,
        &completion,
        trigger_at,
        FixedOffset::east_opt(0).unwrap(),
        &None,
    );
    assert_eq!(disposition, FinalDisposition::Indeterminate);
    assert_eq!(properties["status"], "failed");
    assert_eq!(properties["dispatch_receipt"]["state"], "indeterminate");
}

#[test]
fn committed_error_with_unadvanceable_repeat_keeps_indeterminate_receipt() {
    let trigger_at = Utc::now();
    let failure = DispatchFailure::with_payload(
        "post-commit maintenance failed",
        json!({"kind": "internal", "domain_disposition": "committed"}),
    );
    let receipt = json!({
        "state": "failed",
        "completed_at": trigger_at.timestamp_micros(),
        "error_payload": failure.payload.clone(),
    });
    let repeat = Some("every:100000000d".to_string());
    let (properties, disposition) = final_properties_after_dispatch(
        json!({
            "event_type": "schedule",
            "repeat": "every:100000000d",
            "trigger_at": trigger_at.to_rfc3339(),
        }),
        receipt,
        &DispatchCompletion::Failed(failure),
        trigger_at,
        FixedOffset::east_opt(0).unwrap(),
        &repeat,
    );
    assert_eq!(disposition, FinalDisposition::RecurrenceFailed);
    assert_eq!(properties["status"], "failed");
    assert_eq!(properties["recurrence_error"], UNADVANCEABLE_REPEAT);
    assert!(properties["recurrence_failed_at"].as_str().is_some());
    assert_eq!(properties["trigger_at"], trigger_at.to_rfc3339());
    assert_eq!(properties["dispatch_receipt"]["state"], "indeterminate");
}

#[test]
fn unknown_error_with_unadvanceable_repeat_keeps_indeterminate_receipt() {
    let trigger_at = Utc::now();
    let failure = DispatchFailure::with_payload(
        "handler outcome is unknown",
        json!({"kind": "internal", "domain_disposition": "unknown"}),
    );
    let receipt = json!({
        "state": "failed",
        "completed_at": trigger_at.timestamp_micros(),
        "error_payload": failure.payload.clone(),
    });
    let repeat = Some("every:100000000d".to_string());
    let (properties, disposition) = final_properties_after_dispatch(
        json!({
            "event_type": "schedule",
            "repeat": "every:100000000d",
            "trigger_at": trigger_at.to_rfc3339(),
        }),
        receipt,
        &DispatchCompletion::Failed(failure),
        trigger_at,
        FixedOffset::east_opt(0).unwrap(),
        &repeat,
    );
    assert_eq!(disposition, FinalDisposition::RecurrenceFailed);
    assert_eq!(properties["status"], "failed");
    assert_eq!(properties["recurrence_error"], UNADVANCEABLE_REPEAT);
    assert_eq!(properties["dispatch_receipt"]["state"], "indeterminate");
}

#[test]
fn next_trigger_at_daily() {
    let base: DateTime<Utc> = "2026-06-01T09:00:00Z".parse().unwrap();
    let next = next_trigger_at(&Some("daily".to_string()), base).unwrap();
    assert_eq!(next, base + Duration::days(1));
}

#[test]
fn next_trigger_at_weekly() {
    let base: DateTime<Utc> = "2026-06-01T09:00:00Z".parse().unwrap();
    let next = next_trigger_at(&Some("weekly".to_string()), base).unwrap();
    assert_eq!(next, base + Duration::weeks(1));
}

#[test]
fn next_trigger_at_monthly() {
    let base: DateTime<Utc> = "2026-06-01T09:00:00Z".parse().unwrap();
    let next = next_trigger_at(&Some("monthly".to_string()), base).unwrap();
    // June 1 + 1 month = July 1
    let expected: DateTime<Utc> = "2026-07-01T09:00:00Z".parse().unwrap();
    assert_eq!(next, expected);
}

#[test]
fn monthly_anchor_restores_day_after_nonleap_february_and_april() {
    let anchor = "2027-01-31T09:30:00Z";
    let mut properties = json!({
        "event_type": "schedule",
        "trigger_at": anchor,
        "repeat": "monthly",
        "repeat_anchor": anchor,
    });
    let mut current = anchor;
    for expected in [
        "2027-02-28T09:30:00+00:00",
        "2027-03-31T09:30:00+00:00",
        "2027-04-30T09:30:00+00:00",
    ] {
        properties = complete_repeating_occurrence(properties, current, "monthly");
        assert_eq!(properties["trigger_at"], expected);
        assert_eq!(properties["repeat_anchor"], anchor);
        current = expected;
    }
}

#[test]
fn monthly_anchor_restores_day_after_leap_february() {
    let anchor = "2028-01-31T09:30:00Z";
    let mut properties = json!({
        "event_type": "schedule",
        "trigger_at": anchor,
        "repeat": "monthly",
        "repeat_anchor": anchor,
    });
    let mut current = anchor;
    for expected in ["2028-02-29T09:30:00+00:00", "2028-03-31T09:30:00+00:00"] {
        properties = complete_repeating_occurrence(properties, current, "monthly");
        assert_eq!(properties["trigger_at"], expected);
        assert_eq!(properties["repeat_anchor"], anchor);
        current = expected;
    }
}

#[test]
fn failed_monthly_attempt_rearms_from_anchor_after_february() {
    let anchor = "2027-01-31T09:30:00Z";
    let february: DateTime<Utc> = "2027-02-28T09:30:00Z".parse().unwrap();
    let (properties, disposition) = final_properties_after_dispatch(
        json!({
            "event_type": "schedule",
            "trigger_at": "2027-02-28T09:30:00Z",
            "repeat": "monthly",
            "repeat_anchor": anchor,
        }),
        json!({"completed_at": february.timestamp_micros()}),
        &DispatchCompletion::Failed(DispatchFailure::plain("test failure")),
        february,
        FixedOffset::east_opt(0).expect("UTC offset"),
        &Some("monthly".to_string()),
    );
    assert_eq!(disposition, FinalDisposition::Advanced);
    assert_eq!(properties["trigger_at"], "2027-03-31T09:30:00+00:00");
    assert_eq!(properties["repeat_anchor"], anchor);
}

#[test]
fn legacy_monthly_row_adopts_current_trigger_once_and_stops_drifting() {
    let jan_anchor = "2027-01-31T09:30:00Z";
    let first = complete_repeating_occurrence(
        json!({"event_type": "schedule", "trigger_at": jan_anchor, "repeat": "monthly"}),
        jan_anchor,
        "monthly",
    );
    assert_eq!(first["trigger_at"], "2027-02-28T09:30:00+00:00");
    assert_eq!(first["repeat_anchor"], jan_anchor);
    let second = complete_repeating_occurrence(first, "2027-02-28T09:30:00+00:00", "monthly");
    assert_eq!(second["trigger_at"], "2027-03-31T09:30:00+00:00");
    assert_eq!(second["repeat_anchor"], jan_anchor);

    let clamped_legacy = "2027-02-28T09:30:00Z";
    let advanced = complete_repeating_occurrence(
        json!({
            "event_type": "schedule",
            "trigger_at": clamped_legacy,
            "repeat": "monthly"
        }),
        clamped_legacy,
        "monthly",
    );
    assert_eq!(advanced["trigger_at"], "2027-03-28T09:30:00+00:00");
    assert_eq!(advanced["repeat_anchor"], clamped_legacy);
}

#[test]
fn nonmonthly_forms_advance_without_creating_repeat_anchor() {
    let current = "2026-06-01T09:00:00Z";
    for (repeat, expected) in [
        ("daily", "2026-06-02T09:00:00+00:00"),
        ("weekly", "2026-06-08T09:00:00+00:00"),
        ("every:15m", "2026-06-01T09:15:00+00:00"),
        ("0 9 * * 1", "2026-06-08T09:00:00+00:00"),
    ] {
        let advanced = complete_repeating_occurrence(
            json!({"event_type": "schedule", "trigger_at": current, "repeat": repeat}),
            current,
            repeat,
        );
        assert_eq!(advanced["trigger_at"], expected, "{repeat}");
        assert!(
            advanced.get("repeat_anchor").is_none(),
            "{repeat} must not write a monthly anchor"
        );
    }
}

#[test]
fn next_trigger_at_none_repeat_returns_none() {
    let base: DateTime<Utc> = "2026-06-01T09:00:00Z".parse().unwrap();
    assert!(next_trigger_at(&None, base).is_none());
}

#[test]
fn next_trigger_at_every_adds_the_interval_to_the_previous_trigger() {
    let base: DateTime<Utc> = "2026-06-01T09:00:00Z".parse().unwrap();
    let next = next_trigger_at(&Some("every:15m".to_string()), base).unwrap();
    assert_eq!(next, base + Duration::minutes(15));
    let next = next_trigger_at(&Some("every:2h".to_string()), base).unwrap();
    assert_eq!(next, base + Duration::hours(2));
}

#[test]
fn next_trigger_at_cron_advances_to_the_next_match_in_utc() {
    // 2026-06-01 is a Monday; the next Monday 09:00 is a week later.
    let base: DateTime<Utc> = "2026-06-01T09:00:00Z".parse().unwrap();
    let next = next_trigger_at(&Some("0 9 * * 1".to_string()), base).unwrap();
    let expected: DateTime<Utc> = "2026-06-08T09:00:00Z".parse().unwrap();
    assert_eq!(next, expected);
    let next = next_trigger_at(&Some("*/15 * * * *".to_string()), base).unwrap();
    assert_eq!(next, base + Duration::minutes(15));
}

#[test]
fn next_trigger_at_unparseable_legacy_row_fails_closed() {
    let base: DateTime<Utc> = "2026-06-01T09:00:00Z".parse().unwrap();
    assert!(next_trigger_at(&Some("99 * * * *".to_string()), base).is_none());
    assert!(next_trigger_at(&Some("every:0s".to_string()), base).is_none());
}

#[test]
fn advance_repeat_past_missed_skips_all_accumulated_occurrences() {
    let now: DateTime<Utc> = "2026-06-15T09:00:00Z".parse().unwrap();
    let original: DateTime<Utc> = "2026-06-01T09:00:00Z".parse().unwrap();
    let next = advance_repeat_past_missed(&Some("daily".to_string()), original, now).unwrap();
    assert!(next > now, "advanced occurrence must be strictly future");
    assert!(
        next <= now + Duration::days(1),
        "must land on the very next occurrence, not skip further than one interval past now"
    );
    assert_eq!(
        next,
        original + Duration::days(15),
        "must be exactly the first daily occurrence after now (single advance, no burst)"
    );
}

#[test]
fn missed_january_monthly_occurrence_rearms_on_march_anchor_day() {
    let jan_31: DateTime<Utc> = "2027-01-31T09:30:00Z".parse().unwrap();
    let mid_march: DateTime<Utc> = "2027-03-15T12:00:00Z".parse().unwrap();
    let next = advance_repeat_past_missed(&Some("monthly".to_string()), jan_31, mid_march);
    assert_eq!(
        next,
        Some("2027-03-31T09:30:00Z".parse().unwrap()),
        "tick time is only a bound; February's clamp must not become the base"
    );
}

#[test]
fn missed_february_monthly_occurrence_reads_stored_january_anchor() {
    let february: DateTime<Utc> = "2027-02-28T09:30:00Z".parse().unwrap();
    let mid_march: DateTime<Utc> = "2027-03-15T12:00:00Z".parse().unwrap();
    let mut properties = json!({
        "event_type": "schedule",
        "trigger_at": "2027-02-28T09:30:00Z",
        "repeat": "monthly",
        "repeat_anchor": "2027-01-31T09:30:00Z",
    });
    let next = advance_repeat_past_missed_for_event(
        &mut properties,
        &Some("monthly".to_string()),
        february,
        mid_march,
    )
    .expect("stored monthly anchor");
    assert_eq!(next, Some("2027-03-31T09:30:00Z".parse().unwrap()));
    assert_eq!(properties["repeat_anchor"], "2027-01-31T09:30:00Z");
}

#[test]
fn malformed_stored_monthly_anchor_does_not_advance() {
    let current: DateTime<Utc> = "2027-02-28T09:30:00Z".parse().unwrap();
    let mut properties = json!({
        "trigger_at": "2027-02-28T09:30:00Z",
        "repeat_anchor": "not-a-timestamp",
    });
    assert!(
        next_trigger_at_for_event(&mut properties, &Some("monthly".to_string()), current,).is_err()
    );
    assert_eq!(properties["trigger_at"], "2027-02-28T09:30:00Z");
    assert_eq!(properties["repeat_anchor"], "not-a-timestamp");
}

#[test]
fn monthly_anchor_rejects_nonstring_and_later_than_trigger() {
    let current: DateTime<Utc> = "2027-02-28T09:30:00Z".parse().unwrap();
    for anchor in [json!(42), json!("2027-03-01T09:30:00Z")] {
        let mut properties = json!({
            "trigger_at": "2027-02-28T09:30:00Z",
            "repeat": "monthly",
            "repeat_anchor": anchor,
        });
        assert_eq!(
            next_trigger_at_for_event(&mut properties, &Some("monthly".to_string()), current),
            Err(INVALID_MONTHLY_ANCHOR)
        );
        assert_eq!(properties["repeat_anchor"], anchor);
    }
}

#[test]
fn advance_repeat_past_missed_interval_lands_on_the_first_future_occurrence() {
    let original: DateTime<Utc> = "2026-06-01T09:00:00Z".parse().unwrap();
    let now: DateTime<Utc> = "2026-06-15T09:07:00Z".parse().unwrap();
    let next = advance_repeat_past_missed(&Some("every:15m".to_string()), original, now).unwrap();
    let expected: DateTime<Utc> = "2026-06-15T09:15:00Z".parse().unwrap();
    assert_eq!(
        next, expected,
        "phase-locked to the original trigger, strictly after now"
    );
    let on_the_dot: DateTime<Utc> = "2026-06-15T09:15:00Z".parse().unwrap();
    let next =
        advance_repeat_past_missed(&Some("every:15m".to_string()), original, on_the_dot).unwrap();
    assert_eq!(next, on_the_dot + Duration::minutes(15));
}

#[test]
fn advance_repeat_past_missed_cron_asks_the_pattern_from_now() {
    let original: DateTime<Utc> = "2026-06-01T09:00:00Z".parse().unwrap();
    let now: DateTime<Utc> = "2026-06-17T10:00:00Z".parse().unwrap();
    let next = advance_repeat_past_missed(&Some("0 9 * * 1".to_string()), original, now).unwrap();
    let expected: DateTime<Utc> = "2026-06-22T09:00:00Z".parse().unwrap();
    assert_eq!(next, expected);
}

#[test]
fn advance_repeat_past_missed_no_repeat_returns_none() {
    let now: DateTime<Utc> = "2026-06-15T09:00:00Z".parse().unwrap();
    let original: DateTime<Utc> = "2026-06-01T09:00:00Z".parse().unwrap();
    assert!(advance_repeat_past_missed(&None, original, now).is_none());
}

#[test]
fn mask_json_content_masks_object_keys_and_disambiguates_collisions() {
    const CREDENTIAL: &str = "AKIAIOSFODNN7EXAMPLE"; // gitleaks:allow
    const OTHER_CREDENTIAL: &str = "ASIAFAKEKEY00000000000"; // gitleaks:allow

    let keyed = json!({ CREDENTIAL: "ordinary value" });
    let masked = mask_json_content(&keyed);
    let masked_text = masked.to_string();
    assert!(
        !masked_text.contains(CREDENTIAL),
        "a credential used as an object key must never survive unmasked: {masked_text}"
    );
    assert!(
        masked_text.contains("***MASKED***"),
        "a masked key must carry the masked form: {masked_text}"
    );

    // Both fixtures are whole-string credential matches -- the
    // aws-access-key-id detector's AKIA and ASIA prefixes, each with
    // nothing left over once the marker is substituted in -- so they
    // mask down to the identical base string: the collision this
    // function must disambiguate rather than let the second entry
    // silently replace the first. Assert that precondition explicitly,
    // so a detector change that breaks it fails here with a clear
    // message rather than inside the assertions below.
    let masked_base = khive_runtime::secret_gate::bounded_masked_log_text(CREDENTIAL);
    assert_eq!(
        khive_runtime::secret_gate::bounded_masked_log_text(OTHER_CREDENTIAL),
        masked_base,
        "fixture precondition: both credentials must mask to the identical \
             base string for this test to exercise the collision path"
    );

    let colliding = {
        let mut map = serde_json::Map::new();
        map.insert(CREDENTIAL.to_string(), json!("first"));
        map.insert(OTHER_CREDENTIAL.to_string(), json!("second"));
        Value::Object(map)
    };
    let masked = mask_json_content(&colliding);
    let object = masked.as_object().expect("masked value is an object");
    assert_eq!(
        object.len(),
        2,
        "colliding masked keys must both survive, not overwrite one another: {object:?}"
    );
    assert_eq!(object.get(masked_base.as_str()), Some(&json!("first")));
    assert_eq!(
        object.get(format!("{masked_base}#2").as_str()),
        Some(&json!("second")),
        "the second colliding key must be disambiguated with a #2 suffix: {object:?}"
    );
}

fn complete_repeating_occurrence(properties: Value, current: &str, repeat: &str) -> Value {
    let trigger_at: DateTime<Utc> = current.parse().expect("fixture trigger");
    let (properties, disposition) = final_properties_after_dispatch(
        properties,
        json!({"completed_at": trigger_at.timestamp_micros()}),
        &DispatchCompletion::Succeeded,
        trigger_at,
        FixedOffset::east_opt(0).expect("UTC offset"),
        &Some(repeat.to_string()),
    );
    assert_eq!(disposition, FinalDisposition::Advanced);
    assert_eq!(properties["status"], "pending");
    properties
}
