use std::sync::Arc;
use std::time::Duration;

use khive_storage::{Event, EventFilter, PageRequest, SqlStatement, SqlValue};
use khive_types::{EventKind, EventOutcome};

use super::auto_feedback_unjudged::{
    auto_request, feedback_events, record_serve, training_state, warm,
};
use super::*;

const VERB: &str = "brain.auto_feedback";

#[tokio::test]
async fn bulk_shape_and_size_fail_before_the_pack_lock() {
    let (pack, rt) = make_pack();
    let registry = empty_registry();
    let token = rt.authorize(Namespace::local()).unwrap();
    let target = create_test_entity(&rt, &token).await;
    let payload = auto_request(&target, "useful");
    let gate = pack.dispatch_gate.lock().await;
    for (params, expected) in [
        (json!({"items": vec![payload.clone(); 101]}), "100 item cap"),
        (
            json!({"items": [payload, {"query":" ", "results": []}]}),
            "items[1]",
        ),
        (json!({"items": null}), "items must be an array"),
        (
            json!({"items": [], "namespace": null}),
            "batch namespace must be a string",
        ),
        (
            json!({"items": [{"namespace": null}]}),
            "items[0]: namespace must be a string",
        ),
        (
            json!({"items": [{"namespace": 7}]}),
            "items[0]: namespace must be a string",
        ),
        (json!({"items": "discard me"}), "items must be an array"),
        (
            json!({"items": [], "query": "discard me", "results": []}),
            "unknown field",
        ),
    ] {
        let error = tokio::time::timeout(
            Duration::from_secs(3),
            pack.dispatch(VERB, params, &registry, &token),
        )
        .await
        .expect("whole input validated before awaiting the gate")
        .unwrap_err();
        let message = error.to_string();
        assert!(message.contains(expected), "{error}");
        assert!(!message.contains("discard me"));
    }
    drop(gate);
    assert_eq!(
        pack.dispatch(VERB, json!({"items": []}), &registry, &token)
            .await
            .unwrap(),
        json!({"results": []})
    );
    assert!(feedback_events(&rt, &token).await.is_empty());
}

#[tokio::test]
async fn bulk_last_member_profile_refusal_rolls_back_earlier_writes_and_state() {
    let (pack, rt) = make_pack();
    let registry = empty_registry();
    let token = rt.authorize(Namespace::local()).unwrap();
    let target = create_test_entity(&rt, &token).await;
    warm(&pack, &token).await;
    let before = training_state(&pack, &rt, &token).await;

    let mut invalid = auto_request(&target, "useful");
    invalid["served_by_profile_id"] = json!("missing-profile-for-bulk-test");
    let error = pack
        .dispatch(
            VERB,
            json!({"items": [
                auto_request(&target, "implicit_positive"),
                auto_request(&target, "unjudged"),
                invalid,
            ]}),
            &registry,
            &token,
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("items[2]"), "{error}");
    assert!(
        error.to_string().contains("missing-profile-for-bulk-test"),
        "{error}"
    );
    assert_eq!(training_state(&pack, &rt, &token).await, before);
    assert!(feedback_events(&rt, &token).await.is_empty());
}

#[tokio::test]
async fn bulk_duplicate_sibling_is_an_ordered_noop_and_unjudged_keeps_its_event() {
    let (pack, rt) = make_pack();
    let registry = empty_registry();
    let token = rt.authorize(Namespace::local()).unwrap();
    let target = create_test_entity(&rt, &token).await;
    record_serve(
        &rt,
        "bulk-ledger",
        "local",
        &target,
        Some("balanced-recall-v1"),
        Some("profile"),
    )
    .await;
    rt.sql()
        .writer()
        .await
        .unwrap()
        .execute(SqlStatement::new(
            "CREATE TRIGGER forbid_second_scorer_claim BEFORE INSERT ON brain_scorer_dedup
             WHEN EXISTS (SELECT 1 FROM brain_scorer_dedup
                          WHERE scorer_run_id = NEW.scorer_run_id
                            AND serve_ledger_id = NEW.serve_ledger_id)
             BEGIN SELECT RAISE(ABORT, 'duplicate reached the writer claim'); END",
            vec![],
        ))
        .await
        .unwrap();
    let mut graded = auto_request(&target, "useful");
    graded["scorer_run_id"] = json!("bulk-run");
    graded["serve_ledger_id"] = json!("bulk-ledger");
    let mut replay = graded.clone();
    replay["signal"] = json!("not_useful");
    let result = pack
        .dispatch(
            VERB,
            json!({"items": [
                graded,
                replay,
                auto_request(&target, "unjudged"),
                {"query":"abstain", "results": []},
            ]}),
            &registry,
            &token,
        )
        .await
        .unwrap();
    let rows = result["results"].as_array().unwrap();
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[0]["emitted"], true);
    assert_eq!(rows[1]["emitted"], false);
    assert_eq!(rows[1]["deduped"], true);
    assert_eq!(rows[1]["signal"], "not_useful");
    assert_eq!(rows[1]["target_id"], target);
    assert_eq!(rows[2]["signal"], "unjudged");
    assert_eq!(rows[2]["emitted"], true);
    assert_eq!(
        rows[3],
        json!({"emitted":false,"verb":VERB,"reason":"no_results"})
    );
    let events = feedback_events(&rt, &token).await;
    assert_eq!(events.len(), 2);
    assert_eq!(pack.snapshot().balanced_recall.total_events, 1);
    assert_eq!(
        crate::serve_ledger::get_serve_row(rt.sql().as_ref(), "bulk-ledger")
            .await
            .unwrap()
            .unwrap()
            .grade
            .as_deref(),
        Some("useful")
    );
}

#[tokio::test]
async fn bulk_unattributed_feedback_matches_singleton_receipts_and_events() {
    let target = uuid::Uuid::from_u128(17);
    let mut parity = Vec::new();
    for batch in [false, true] {
        let (pack, rt) = make_pack();
        let registry = empty_registry();
        let token = rt.authorize(Namespace::local()).unwrap();
        rt.entities(&token)
            .unwrap()
            .upsert_entity(khive_storage::entity::Entity::minimal(
                target,
                "local",
                "concept",
                "comparison target",
                1,
                1,
            ))
            .await
            .unwrap();
        warm(&pack, &token).await;

        let submit = |mut item: Value| {
            if batch {
                item = json!({"items": [item]});
            }
            pack.dispatch(VERB, item, &registry, &token)
        };
        let mut judged = auto_request(&target.to_string(), "useful");
        judged["serve_attribution"] = json!("unattributed");
        let rejected = submit(judged).await.unwrap_err().to_string();
        assert!(rejected.contains(
            "unattributed serve feedback must use implicit_positive or implicit_negative"
        ));
        assert_eq!(rejected.contains("items[0]"), batch);
        assert!(feedback_events(&rt, &token).await.is_empty());

        let id = target.to_string();
        record_serve(
            &rt,
            "unattributed-ledger",
            "local",
            &id,
            None,
            Some("unattributed"),
        )
        .await;
        let before = training_state(&pack, &rt, &token).await;
        let mut implicit = auto_request(&id, "implicit_positive");
        implicit["serve_attribution"] = json!("unattributed");
        implicit["scorer_run_id"] = json!("parity-scorer");
        implicit["serve_ledger_id"] = json!("unattributed-ledger");

        let mut receipt = submit(implicit.clone()).await.unwrap();
        let mut dedup = submit(implicit).await.unwrap();
        if batch {
            receipt = receipt["results"][0].take();
            dedup = dedup["results"][0].take();
        }
        let mut events = feedback_events(&rt, &token).await;
        assert_eq!(events.len(), 1, "dedup must not append a second event");
        let mut event = events.pop().unwrap();
        assert_eq!(receipt["event_id"], event.id.to_string());
        assert_eq!(receipt["emitted"], true);
        assert_eq!(dedup["emitted"], false);
        assert_eq!(dedup["deduped"], true);
        assert_eq!(dedup["serve_ledger_id"], "unattributed-ledger");
        assert_eq!(event.kind, EventKind::FeedbackExplicit);
        assert_eq!(event.target_id, Some(target));
        assert_eq!(
            event.payload["gate"],
            json!({
                "effective_weight": 0.0, "mass_before": 0.0, "mass_after": 0.0,
                "forced_zero_weight": true
            })
        );
        assert!(event.created_at > 0 && event.duration_us > 0);
        let observations = rt
            .sql()
            .reader()
            .await
            .unwrap()
            .query_all(SqlStatement::new(
                "SELECT entity_id, referent_kind, role, position
                 FROM event_observations WHERE event_id = ?1 ORDER BY position",
                vec![SqlValue::Text(event.id.to_string())],
            ))
            .await
            .unwrap();
        assert_eq!(observations.len(), 1);
        let after = training_state(&pack, &rt, &token).await;
        for key in ["live", "durable", "replay"] {
            assert_eq!(
                after[key], before[key],
                "{key} changed for zero-weight feedback"
            );
        }
        assert_eq!(after["tables"]["mass"], before["tables"]["mass"]);
        assert_eq!(
            crate::serve_ledger::get_serve_row(rt.sql().as_ref(), "unattributed-ledger")
                .await
                .unwrap()
                .unwrap()
                .grade
                .as_deref(),
            Some("implicit_positive")
        );
        let mut receipt = receipt.as_object().unwrap().clone();
        receipt.remove("event_id");
        event.id = uuid::Uuid::nil();
        event.created_at = 0;
        event.duration_us = 0;
        parity.push((
            serde_json::to_vec(&receipt).unwrap(),
            serde_json::to_vec(&dedup).unwrap(),
            event,
            serde_json::to_value(observations).unwrap(),
        ));
    }
    assert_eq!(parity[0], parity[1]);
}

#[tokio::test]
async fn bulk_keeps_the_singleton_anonymous_judgment_refusal() {
    let (pack, rt) = make_anonymous_pack();
    let registry = empty_registry();
    let token = rt.authorize(Namespace::local()).unwrap();
    let target = create_test_entity(&rt, &token).await;
    let judged = auto_request(&target, "useful");
    let singleton = pack
        .dispatch(VERB, judged.clone(), &registry, &token)
        .await
        .unwrap_err();
    let batch = pack
        .dispatch(VERB, json!({"items": [judged]}), &registry, &token)
        .await
        .unwrap_err();
    assert_anonymous_feedback_refusal(singleton);
    assert!(matches!(
        batch,
        RuntimeError::InvalidInput(message)
            if message.contains("items[0]")
                && message.contains("explicit or correction feedback requires an attributed caller")
    ));
    assert!(feedback_events(&rt, &token).await.is_empty());
}

#[tokio::test]
async fn bulk_missing_ledger_preserves_not_found_and_rolled_back_disposition() {
    let (_, rt) = make_pack();
    let token = rt.authorize(Namespace::local()).unwrap();
    let target = create_test_entity(&rt, &token).await;
    let mut builder = VerbRegistryBuilder::new();
    builder.with_actor_id(Some("brain-test".into()));
    builder.register(khive_pack_kg::KgPack::new(rt.clone()));
    builder.register(BrainPack::new(rt.clone()));
    let registry = builder.build().unwrap();

    let mut missing = auto_request(&target, "useful");
    missing["scorer_run_id"] = json!("test-run");
    missing["serve_ledger_id"] = json!("no-such-ledger");
    let failure = registry
        .dispatch_with_disposition(
            VERB,
            json!({"items": [auto_request(&target, "useful"), missing]}),
            None,
        )
        .await
        .unwrap_err();
    let (error, disposition) = failure.into_parts();
    assert_eq!(disposition, khive_runtime::DomainDisposition::NotCommitted);
    let RuntimeError::BatchWrite { ref context } = error else {
        panic!("expected a writer outcome, got {error:?}");
    };
    assert!(matches!(
        context.source.as_ref(),
        RuntimeError::NotFound(message)
            if message.contains("items[1]") && message.contains("no-such-ledger")
    ));
    let projected = khive_runtime::runtime_error_value(error, disposition);
    assert_eq!(projected["kind"], "not_found");
    assert_eq!(projected["domain_disposition"], "not_committed");
    assert!(feedback_events(&rt, &token).await.is_empty());
}

#[tokio::test]
async fn bulk_storage_failure_retains_its_member_position_and_rollback() {
    let (pack, rt) = make_pack();
    let token = rt.authorize(Namespace::local()).unwrap();
    let target = create_test_entity(&rt, &token).await;
    warm(&pack, &token).await;
    rt.sql()
        .writer()
        .await
        .unwrap()
        .execute_script(
            "CREATE TRIGGER refuse_feedback_append BEFORE INSERT ON events
         WHEN NEW.kind = 'feedback_unjudged'
         BEGIN SELECT RAISE(ABORT, 'fixture append failure'); END"
                .into(),
        )
        .await
        .unwrap();
    let error = pack
        .dispatch(
            VERB,
            json!({"items": [
                auto_request(&target, "useful"), auto_request(&target, "unjudged")
            ]}),
            &empty_registry(),
            &token,
        )
        .await
        .unwrap_err();
    assert!(matches!(error.refusal_source(), RuntimeError::Storage(_)));
    let disposition = error.batch_write_disposition().unwrap();
    assert_eq!(disposition, khive_runtime::DomainDisposition::NotCommitted);
    let wire = khive_runtime::runtime_error_value(error, disposition);
    assert_eq!(wire["member_index"], 1);
    assert_eq!(wire["domain_disposition"], "not_committed");
    assert!(feedback_events(&rt, &token).await.is_empty());
}

#[derive(Debug)]
struct FeedbackBatchPolicy;

impl khive_runtime::Gate for FeedbackBatchPolicy {
    fn check(
        &self,
        request: &khive_runtime::GateRequest,
    ) -> Result<khive_runtime::GateDecision, khive_runtime::GateError> {
        let args = &request.args;
        let admitted = request.verb != VERB
            || args["items"].is_array()
            || matches!(args["signal"].as_str(), Some("useful" | "unjudged"))
            || (args.get("signal").is_none()
                && args["query"].is_string()
                && args["results"].is_array());
        Ok(if admitted {
            khive_runtime::GateDecision::allow()
        } else {
            khive_runtime::GateDecision::deny("unsupported feedback request")
        })
    }
}

async fn audits(rt: &KhiveRuntime, token: &NamespaceToken) -> Vec<Event> {
    rt.events(token)
        .unwrap()
        .query_events(
            EventFilter {
                kinds: vec![EventKind::Audit],
                verbs: vec![VERB.into()],
                ..Default::default()
            },
            PageRequest {
                limit: 20,
                offset: 0,
            },
        )
        .await
        .unwrap()
        .items
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn bulk_gate_checks_members_and_audits_the_wrapper_once_on_success() {
    let (_, rt) = make_pack();
    let token = rt.authorize(Namespace::local()).unwrap();
    let target = create_test_entity(&rt, &token).await;
    let other = create_test_entity(&rt, &token).await;
    let mut builder = VerbRegistryBuilder::new();
    builder.with_actor_id(Some("brain-test".into()));
    builder.with_event_store(rt.events(&token).unwrap());
    builder.with_gate(Arc::new(FeedbackBatchPolicy));
    builder.register(khive_pack_kg::KgPack::new(rt.clone()));
    builder.register(BrainPack::new(rt.clone()));
    let registry = builder.build().unwrap();

    let success = registry
        .dispatch(
            VERB,
            json!({"items":[
                auto_request(&target, "useful"),
                {"query":"abstain", "results": []},
                auto_request(&other, "unjudged"),
            ]}),
        )
        .await
        .unwrap();
    assert_eq!(success["results"].as_array().unwrap().len(), 3);
    let rows = audits(&rt, &token).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].outcome, EventOutcome::Success);
    assert_eq!(
        rows[0].payload["feedback_batch"],
        json!({"member_count":3,"target_ids":[target,null,other]})
    );
    let before = feedback_events(&rt, &token).await;

    let error = registry
        .dispatch(
            VERB,
            json!({"items":[
                auto_request(&target, "useful"),
                auto_request(&other, "wrong"),
            ]}),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(error, RuntimeError::PermissionDenied { reason, .. } if reason.contains("items[1]"))
    );
    assert_eq!(feedback_events(&rt, &token).await, before);
    assert!(audits(&rt, &token)
        .await
        .iter()
        .any(|row| row.outcome == EventOutcome::Denied && row.payload["member_index"] == 1));
}

#[tokio::test]
async fn singleton_auto_feedback_keeps_exact_receipt_bytes() {
    let (pack, rt) = make_pack();
    let registry = empty_registry();
    let token = rt.authorize(Namespace::local()).unwrap();
    let target = create_test_entity(&rt, &token).await;
    let result = pack
        .dispatch(VERB, auto_request(&target, "useful"), &registry, &token)
        .await
        .unwrap();
    let baseline = json!({
        "emitted":true,
        "event_id":result["event_id"],
        "verb":VERB,
        "signal":"useful",
        "target_id":target,
        "served_by_profile_id":"balanced-recall-v1",
        "serve_attribution":"unspecified",
        "feedback_verb":"brain.feedback",
        "result_count":1,
    });
    assert_eq!(
        serde_json::to_vec(&result).unwrap(),
        serde_json::to_vec(&baseline).unwrap()
    );
}
