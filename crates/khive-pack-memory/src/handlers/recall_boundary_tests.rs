use super::*;

#[test]
fn recall_work_phase_checks_the_pack_deadline_without_an_inherited_deadline() {
    use super::super::RecallWorkDeadline;
    use std::time::{Duration, Instant};

    let now = Instant::now();
    let expired = RecallWorkDeadline {
        started: now - Duration::from_secs(1),
        expires: Some(now),
    };
    assert!(
        matches!(expired.check(), Err(RuntimeError::DeadlineExceeded {
        operation, budget_ms: 1000, ..
    }) if operation == "memory.recall")
    );
    let active = RecallWorkDeadline {
        started: now,
        expires: None,
    };
    assert!(active.check().is_ok());
}

#[tokio::test]
#[serial(background_tasks)]
#[serial_test::serial(config_ledger)]
async fn exclude_ids_refills_a_lexical_page_after_the_first_window_is_filtered() {
    let (registry, local_one, local_two, _) = ns733_seed_three_memories().await;
    for gather_enabled in [false, true] {
        let mut params = json!({
            "query": "ns733 probe term",
            "fusion_strategy": "keyword_only",
            "limit": 1,
            "score_floor": 0.0,
            "include_timings": true,
            "config": {
                "candidate_limit": 1,
                "ann_overfetch_max_rounds": 1,
                "fts_gather": {"enabled": gather_enabled},
            },
        });
        let original = registry
            .dispatch("memory.recall", params.clone())
            .await
            .unwrap();
        assert_eq!(original["results"].as_array().unwrap().len(), 1);
        let first = original["results"][0]["full_id"].as_str().unwrap();
        let expected = [local_one.to_string(), local_two.to_string()]
            .into_iter()
            .find(|id| id != first)
            .unwrap();
        params["exclude_ids"] = json!([first, first]);
        let capped = registry
            .dispatch("memory.recall", params.clone())
            .await
            .unwrap();
        assert_eq!(
            capped["results"],
            json!([]),
            "the excluded top hit must leave the unwidened page empty"
        );
        assert_eq!(capped["timings"]["rounds"][0]["text_hits"], 0);
        assert_eq!(capped["timings"]["rounds"][0]["eligible"], 0);
        assert_eq!(capped["limit_truncated"], false);

        params["config"]["ann_overfetch_max_rounds"] = json!(2);
        let replacement = registry
            .dispatch("memory.recall", params.clone())
            .await
            .unwrap();
        assert_eq!(replacement["timings"]["retrieval_rounds"], 2);
        assert_eq!(replacement["results"].as_array().unwrap().len(), 1);
        assert_eq!(replacement["results"][0]["full_id"], expected);

        params["exclude_ids"] = json!([first]);
        let single = registry.dispatch("memory.recall", params).await.unwrap();
        assert_eq!(
            replacement["results"][0]["full_id"],
            single["results"][0]["full_id"]
        );
        assert_eq!(
            replacement["timings"]["retrieval_rounds"],
            single["timings"]["retrieval_rounds"]
        );
    }
}

#[tokio::test]
#[serial(background_tasks)]
#[serial_test::serial(config_ledger)]
async fn exclude_ids_empty_unknown_and_foreign_are_byte_identical_to_omission() {
    let (registry, local_one, local_two, foreign) = ns733_seed_three_memories().await;
    let mut params = json!({
        "query": "ns733 probe term",
        "fusion_strategy": "keyword_only",
        "score_floor": 0.0,
        "config": {"temporal_weight": 0.0, "decay_model": "none"},
    });
    let mut foreign_scope = params.clone();
    foreign_scope["namespace"] = json!("bench-a");
    let foreign_result = registry
        .dispatch("memory.recall", foreign_scope)
        .await
        .unwrap();
    assert_eq!(foreign_result[0]["full_id"], foreign.to_string());
    let omitted = registry
        .dispatch("memory.recall", params.clone())
        .await
        .unwrap();
    let returned: HashSet<_> = omitted
        .as_array()
        .unwrap()
        .iter()
        .map(|hit| hit["full_id"].as_str().unwrap().parse::<Uuid>().unwrap())
        .collect();
    assert_eq!(returned, HashSet::from([local_one, local_two]));
    let expected = serde_json::to_vec(&omitted).unwrap();
    for exclusions in [
        json!([]),
        json!([Uuid::nil()]),
        json!([foreign]),
        json!([foreign, Uuid::nil()]),
    ] {
        params["exclude_ids"] = exclusions;
        let response = registry
            .dispatch("memory.recall", params.clone())
            .await
            .unwrap();
        assert_eq!(serde_json::to_vec(&response).unwrap(), expected);
    }
}

#[tokio::test]
#[serial(background_tasks)]
#[serial_test::serial(config_ledger)]
async fn exclude_ids_checks_the_input_cap_before_deduplication_and_requires_canonical_uuids() {
    let (registry, local, _, _) = ns733_seed_three_memories().await;
    let mut params =
        json!({"query":"ns733 probe term","fusion_strategy":"keyword_only","score_floor":0.0});
    params["exclude_ids"] = json!(vec![local; 101]);
    let error = registry
        .dispatch("memory.recall", params.clone())
        .await
        .unwrap_err();
    assert!(
        matches!(error.refusal_source(), RuntimeError::InvalidInput(message)
        if message == "memory.recall: exclude_ids accepts at most 100 entries, got 101")
    );

    params["exclude_ids"] = json!(vec![local; 100]);
    let response = registry
        .dispatch("memory.recall", params.clone())
        .await
        .unwrap();
    assert_eq!(response.as_array().unwrap().len(), 1);
    assert_ne!(response[0]["full_id"], local.to_string());

    let full = "a1234567-b123-1234-1234-c12345678901";
    for invalid in [
        json!("a1234567"),
        json!(full.to_ascii_uppercase()),
        json!(full.replace('-', "")),
        json!(format!(" {full}")),
        json!(1),
    ] {
        params["exclude_ids"] = json!([invalid]);
        let error = registry
            .dispatch("memory.recall", params.clone())
            .await
            .unwrap_err();
        assert!(
            matches!(error.refusal_source(), RuntimeError::InvalidInput(message)
            if message == "memory.recall: exclude_ids[0] must be a canonical full UUID (lowercase, hyphenated)")
        );
    }
    params["exclude_ids"] = Value::Null;
    let error = registry
        .dispatch("memory.recall", params)
        .await
        .unwrap_err();
    assert!(
        matches!(error.refusal_source(), RuntimeError::InvalidInput(message)
        if message == "memory.recall: exclude_ids must be an array of canonical full UUIDs")
    );

    let error = registry
        .dispatch(
            "memory.recall_candidates",
            json!({
                "query": "ns733 probe term",
                "exclude_ids": [local],
            }),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(error.refusal_source(), RuntimeError::InvalidInput(message)
        if message.contains("unknown field `exclude_ids`"))
    );
}

/// `limit=0` returns no hits, the same as `top_k=0`; a lower clamp of one
/// used to turn it into a single hit.
#[tokio::test]
#[serial(background_tasks)]
#[serial_test::serial(config_ledger)]
async fn recall_limit_zero_returns_no_hits_like_top_k_zero() {
    let rt = KhiveRuntime::memory().expect("in-memory runtime");
    let ns = Namespace::parse("local").expect("local namespace");
    let token = rt.authorize(ns).expect("authorize local");
    for i in 0..3 {
        rt.create_note(
            &token,
            "memory",
            None,
            &format!("limit zero probe note {i}"),
            Some(0.7),
            None,
            vec![],
        )
        .await
        .expect("create note");
    }

    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(rt.clone()));
    builder.register(MemoryPack::new(
        crate::test_support::with_receipt_credentials(rt.clone()),
    ));
    let registry = builder.build().expect("registry");

    let hits_for = |params: serde_json::Value| {
        let registry = &registry;
        async move {
            let out = registry
                .dispatch("memory.recall", params)
                .await
                .expect("recall dispatch");
            match out {
                serde_json::Value::Array(items) => items.len(),
                serde_json::Value::Object(map) => map
                    .get("results")
                    .and_then(serde_json::Value::as_array)
                    .map(Vec::len)
                    .unwrap_or(0),
                _ => panic!("unexpected recall shape"),
            }
        }
    };

    let control = hits_for(serde_json::json!({"query": "limit zero probe note", "limit": 2})).await;
    assert_eq!(
        control, 2,
        "limit=2 is the control and must return two hits"
    );
    let by_top_k =
        hits_for(serde_json::json!({"query": "limit zero probe note", "top_k": 0})).await;
    assert_eq!(by_top_k, 0, "top_k=0 returns no hits");
    let by_limit =
        hits_for(serde_json::json!({"query": "limit zero probe note", "limit": 0})).await;
    assert_eq!(by_limit, 0, "limit=0 returns no hits, the same as top_k=0");
}

/// Exercises `$` sanitization; serialized because non-empty recall tracks background work.
#[tokio::test]
#[serial(background_tasks)]
#[serial_test::serial(config_ledger)]
async fn recall_with_dollar_sign_query_does_not_error() {
    let rt = KhiveRuntime::memory().expect("in-memory runtime");
    let ns = Namespace::parse("local").expect("local namespace");
    let token = rt.authorize(ns).expect("authorize local");

    rt.create_note(
        &token,
        "memory",
        None,
        "use $prev.id to chain calls",
        Some(0.7),
        None,
        vec![],
    )
    .await
    .expect("create note");

    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(rt.clone()));
    builder.register(MemoryPack::new(
        crate::test_support::with_receipt_credentials(rt.clone()),
    ));
    let registry = builder.build().expect("registry");

    let result = registry
        .dispatch(
            "memory.recall",
            serde_json::json!({
                "query": "$prev.id",
                "limit": 10
            }),
        )
        .await;

    assert!(
        result.is_ok(),
        "#388 memory.recall must not hard-fail on a '$'-bearing query, got: {:?}",
        result.err()
    );
}
