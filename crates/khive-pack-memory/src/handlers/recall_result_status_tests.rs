use khive_pack_brain::BrainPack;
use khive_pack_kg::KgPack;
use khive_runtime::{KhiveRuntime, Namespace, VerbRegistry, VerbRegistryBuilder};
use khive_storage::{EventFilter, Note, PageRequest, SqlStatement, SqlValue};
use khive_types::EventKind;
use serde_json::{json, Value};
use serial_test::serial;

use crate::MemoryPack;

const QUERY: &str = "recallstatusverifier";

async fn seed(runtime: &KhiveRuntime, suffix: &str, tags: &[&str], salience: f64) -> Note {
    let token = runtime.authorize(Namespace::local()).unwrap();
    runtime
        .create_note(
            &token,
            "memory",
            None,
            &format!("{QUERY} {suffix}"),
            Some(salience),
            Some(json!({"tags": tags})),
            vec![],
        )
        .await
        .unwrap()
}

fn registry(runtime: &KhiveRuntime) -> VerbRegistry {
    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(runtime.clone()));
    builder.register(MemoryPack::new(
        crate::test_support::with_receipt_credentials(runtime.clone()),
    ));
    builder.register(BrainPack::new(runtime.clone()));
    builder.build().unwrap()
}

fn args() -> Value {
    json!({
        "query": QUERY, "fusion_strategy": "keyword_only", "min_score": 0.0,
        "fields": ["content"], "prefer_tags": ["first"],
    })
}

async fn recall(registry: &VerbRegistry, args: Value) -> Value {
    registry.dispatch("memory.recall", args).await.unwrap()
}

#[tokio::test]
#[serial(background_tasks)]
#[serial(config_ledger)]
async fn ranked_result_status_requires_an_extra_eligible_id() {
    let runtime = KhiveRuntime::memory().unwrap();
    let preferred = seed(&runtime, "first", &["first"], 0.75).await;
    let other = seed(&runtime, "second", &["exclude-me"], 0.75).await;
    let registry = registry(&runtime);
    let first = json!({"content": preferred.content});
    let second = json!({"content": other.content});

    // Check fewer, exactly as many, and more hits, plus the explicit zero boundary.
    for (limit, results, cut) in [
        (3, json!([first.clone(), second.clone()]), false),
        (2, json!([first.clone(), second.clone()]), false),
        (1, json!([first.clone()]), true),
        (0, json!([]), true),
    ] {
        let mut params = args();
        params["limit"] = json!(limit);
        let bare = recall(&registry, params.clone()).await;
        assert_eq!(
            serde_json::to_vec(&bare).unwrap(),
            serde_json::to_vec(&results).unwrap()
        );
        params["include_result_status"] = json!(true);
        assert_eq!(
            recall(&registry, params).await,
            json!({"results": results, "limit_truncated": cut}),
            "ranked cut must follow the eligible count at limit={limit}"
        );
    }

    let mut params = args();
    params["limit"] = json!(1);
    params["top_k"] = json!(2);
    params["include_result_status"] = json!(true);
    assert_eq!(
        recall(&registry, params.clone()).await,
        json!({"results": [first.clone(), second], "limit_truncated": false})
    );
    params["top_k"] = json!(0);
    assert_eq!(
        recall(&registry, params.clone()).await,
        json!({"results": [], "limit_truncated": true})
    );
    params["query"] = json!("wholly unrelated glacier");
    assert_eq!(
        recall(&registry, params).await,
        json!({"results": [], "limit_truncated": false})
    );

    let mut params = args();
    params["exclude_tags"] = json!(["exclude-me"]);
    params["limit"] = json!(1);
    params["include_result_status"] = json!(true);
    assert_eq!(
        recall(&registry, params).await,
        json!({"results": [first], "limit_truncated": false})
    );
}

#[tokio::test]
#[serial(background_tasks)]
#[serial(config_ledger)]
async fn ranked_result_status_clamps_count_and_respects_the_candidate_cap() {
    let runtime = KhiveRuntime::memory().unwrap();
    for i in 0..201 {
        seed(&runtime, &i.to_string(), &[], 0.75).await;
    }
    let registry = registry(&runtime);

    let mut defaults = args();
    defaults["include_result_status"] = json!(true);
    let default_limit = recall(&registry, defaults).await;
    assert_eq!(default_limit["results"].as_array().unwrap().len(), 10);
    assert_eq!(default_limit["limit_truncated"], true);

    let mut params = args();
    params["limit"] = json!(300);
    params["include_timings"] = json!(true);
    params["config"] = json!({"candidate_limit": 220, "scoring": {"max_recall_candidates": 220}});
    let with_witness = recall(&registry, params.clone()).await;
    assert_eq!(with_witness["results"].as_array().unwrap().len(), 200);
    assert_eq!(with_witness["limit_truncated"], true);
    assert!(with_witness["timings"].is_object());

    params["limit"] = json!(2);
    params["top_k"] = json!(300);
    let top_k_clamped = recall(&registry, params.clone()).await;
    assert_eq!(top_k_clamped["results"].as_array().unwrap().len(), 200);
    assert_eq!(top_k_clamped["limit_truncated"], true);
    params["config"]["scoring"]["max_recall_candidates"] = json!(200);
    let without_witness = recall(&registry, params).await;
    assert_eq!(without_witness["results"].as_array().unwrap().len(), 200);
    assert_eq!(without_witness["limit_truncated"], false);
}

#[tokio::test]
#[serial(background_tasks)]
#[serial(config_ledger)]
async fn ranked_result_status_keeps_one_serve_and_only_selected_targets() {
    let runtime = KhiveRuntime::memory().unwrap();
    let preferred = seed(&runtime, "first", &["first"], 0.75).await;
    seed(&runtime, "second", &[], 0.85).await;
    seed(&runtime, "third", &[], 0.15).await;
    let registry = registry(&runtime);
    let token = runtime.authorize(Namespace::local()).unwrap();
    let store = runtime.events(&token).unwrap();
    let mut params = args();
    params["limit"] = json!(2);
    params["fields"] = json!(["full_id", "content"]);

    let mut events = Vec::new();
    let mut expected_targets: Vec<String> = Vec::new();
    for (call, status_requested) in [false, true].into_iter().enumerate() {
        params["include_result_status"] = json!(status_requested);
        let response = recall(&registry, params.clone()).await;
        let results = if status_requested {
            assert_eq!(response["limit_truncated"], true);
            response["results"].as_array().unwrap()
        } else {
            response.as_array().unwrap()
        };
        let targets: Vec<_> = results
            .iter()
            .map(|row| row["full_id"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(targets.len(), 2);
        assert_eq!(targets[0], preferred.id.to_string());
        if call == 0 {
            expected_targets = targets;
        } else {
            assert_eq!(targets, expected_targets);
        }

        // The real serve ledger is completed before its paired event is appended.
        events = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                let page = store
                    .query_events(
                        EventFilter {
                            kinds: vec![EventKind::RecallExecuted],
                            ..Default::default()
                        },
                        PageRequest {
                            limit: 10,
                            offset: 0,
                        },
                    )
                    .await
                    .unwrap();
                if page.items.len() > call {
                    break page.items;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("background recall event must arrive");
        assert_eq!(events.len(), call + 1);
    }
    for event in events {
        assert_eq!(event.payload["result_count"], 2);
        assert_eq!(event.payload["selected"], json!(expected_targets));
    }
    let rows = runtime
        .sql()
        .reader()
        .await
        .unwrap()
        .query_all(SqlStatement {
            sql: "SELECT target_id FROM brain_serve_ledger WHERE query_raw = ?1 ORDER BY rowid"
                .into(),
            params: vec![SqlValue::Text(QUERY.into())],
            label: Some("test_ranked_recall_target_order".into()),
        })
        .await
        .unwrap();
    let targets: Vec<_> = rows
        .iter()
        .map(|row| match row.get("target_id") {
            Some(SqlValue::Text(id)) => id.clone(),
            other => panic!("expected a ledger target, got {other:?}"),
        })
        .collect();
    assert_eq!(
        targets,
        [expected_targets.as_slice(), expected_targets.as_slice()].concat()
    );
}

#[tokio::test]
#[serial(background_tasks)]
#[serial(config_ledger)]
async fn ranked_result_status_and_ledger_exclude_ids_before_count_cut() {
    let runtime = KhiveRuntime::memory().unwrap();
    let retained = seed(&runtime, "first", &["first"], 0.75).await;
    let excluded = seed(&runtime, "second", &[], 0.75).await;
    let registry = registry(&runtime);

    let mut params = args();
    params["fields"] = json!(["full_id"]);
    params["limit"] = json!(1);
    params["include_result_status"] = json!(true);
    let hit = json!({"full_id": retained.id});
    assert_eq!(
        recall(&registry, params.clone()).await,
        json!({"results": [hit.clone()], "limit_truncated": true})
    );
    params["exclude_ids"] = json!([excluded.id]);
    assert_eq!(
        recall(&registry, params).await,
        json!({"results": [hit], "limit_truncated": false})
    );

    // Each recall appends its event after attempting the matching ledger write.
    let token = runtime.authorize(Namespace::local()).unwrap();
    let store = runtime.events(&token).unwrap();
    let events = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            let page = store
                .query_events(
                    EventFilter {
                        kinds: vec![EventKind::RecallExecuted],
                        ..Default::default()
                    },
                    PageRequest {
                        limit: 10,
                        offset: 0,
                    },
                )
                .await
                .unwrap();
            if page.items.len() >= 2 {
                break page.items;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("both recall events must arrive");
    assert_eq!(events.len(), 2);
    for event in events {
        assert_eq!(event.payload["selected"], json!([retained.id]));
        assert_eq!(event.payload["result_count"], 1);
    }

    let rows = runtime
        .sql()
        .reader()
        .await
        .unwrap()
        .query_all(SqlStatement {
            sql: "SELECT target_id, rank FROM brain_serve_ledger WHERE query_raw = ?1".into(),
            params: vec![SqlValue::Text(QUERY.into())],
            label: Some("test_ranked_recall_exclusion_ledger".into()),
        })
        .await
        .unwrap();
    assert_eq!(rows.len(), 2);
    let retained_id = retained.id.to_string();
    for row in rows {
        assert_eq!(row.text_or_none("target_id"), Some(retained_id.as_str()));
        assert_eq!(row.i64_or_none("rank"), Some(0));
    }
}
