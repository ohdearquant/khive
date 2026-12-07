//! Real recall dispatch: exclusions affect retrieval eligibility, fusion and serving.
#[path = "../../khive-runtime/tests/support/receipt_credentials.rs"]
mod receipt_credentials;

use khive_pack_brain::BrainPack;
use khive_pack_kg::KgPack;
use khive_pack_memory::MemoryPack;
use khive_runtime::{
    KhiveRuntime, Namespace, RuntimeConfig, RuntimeError, VerbRegistry, VerbRegistryBuilder,
};
use khive_storage::{EventFilter, Note, PageRequest, SqlStatement, SqlValue};
use khive_types::{EventKind, Pack};
use serde_json::{json, Value};
use serial_test::serial;
use uuid::Uuid;

const QUERY: &str = "memoryexclusionverifier";

async fn fixture(count: usize) -> (KhiveRuntime, VerbRegistry, Vec<Note>) {
    let runtime = KhiveRuntime::new(RuntimeConfig {
        db_path: None,
        embedding_model: None,
        additional_embedding_models: vec![],
        ..RuntimeConfig::default()
    })
    .unwrap();
    let token = runtime.authorize(Namespace::local()).unwrap();
    let mut notes = Vec::new();
    for index in 0..count {
        notes.push(
            runtime
                .create_note(
                    &token,
                    "memory",
                    None,
                    &format!("{QUERY} fixture {index:03}"),
                    Some(0.75),
                    Some(json!({"memory_type": "semantic", "decay_factor": 0.0})),
                    vec![],
                )
                .await
                .unwrap(),
        );
    }
    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(runtime.clone()));
    builder.register(MemoryPack::new(
        receipt_credentials::with_receipt_credentials(runtime.clone()),
    ));
    builder.register(BrainPack::new(runtime.clone()));
    (runtime, builder.build().unwrap(), notes)
}

fn args(limit: usize, candidates: usize) -> Value {
    json!({
        "query": QUERY, "limit": limit, "fusion_strategy": "keyword_only",
        "fields": ["full_id", "content"], "min_score": 0.0,
        "config": {
            "candidate_limit": candidates, "ann_overfetch_max_rounds": 3,
            "temporal_weight": 0.0,
            "scoring": {"max_recall_candidates": 32, "mmr_penalty": 0.0}
        }
    })
}

fn ids(response: &Value) -> Vec<String> {
    response
        .as_array()
        .unwrap_or_else(|| response["results"].as_array().unwrap())
        .iter()
        .map(|row| row["full_id"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
#[serial(background_tasks)]
#[serial(config_ledger)]
async fn excluded_ids_empty_unknown_and_uuid_spellings_preserve_exact_identity() {
    let (_, registry, _) = fixture(4).await;
    let mut params = args(4, 8);
    let baseline = registry
        .dispatch("memory.recall", params.clone())
        .await
        .unwrap();
    assert_eq!(ids(&baseline).len(), 4);
    for excluded in [json!([]), Value::Null, json!([Uuid::new_v4().to_string()])] {
        params["exclude_ids"] = excluded;
        assert_eq!(
            registry
                .dispatch("memory.recall", params.clone())
                .await
                .unwrap(),
            baseline
        );
    }
    let first = ids(&baseline)[0].clone();
    params["exclude_ids"] = json!([first, format!("{{{}}}", first.to_uppercase()), first]);
    let filtered = registry.dispatch("memory.recall", params).await.unwrap();
    assert_eq!(ids(&filtered).len(), 3);
    assert!(!ids(&filtered).contains(&first));
    let declared = MemoryPack::HANDLERS
        .iter()
        .find(|h| h.name == "memory.recall")
        .unwrap();
    let field = declared
        .params
        .iter()
        .find(|p| p.name == "exclude_ids")
        .unwrap();
    assert_eq!(field.param_type, "array");
    assert!(!field.required);
}

#[tokio::test]
#[serial(background_tasks)]
#[serial(config_ledger)]
async fn excluded_ids_refill_past_the_first_window_before_the_result_limit() {
    let (_, registry, _) = fixture(12).await;
    let mut params = args(2, 2);
    let first = registry
        .dispatch("memory.recall", params.clone())
        .await
        .unwrap();
    let excluded = ids(&first);
    assert_eq!(excluded.len(), 2);
    params["exclude_ids"] = json!(excluded);
    params["include_timings"] = json!(true);
    let next = registry.dispatch("memory.recall", params).await.unwrap();
    assert_eq!(
        ids(&next).len(),
        2,
        "excluded rows must not consume the page"
    );
    assert!(ids(&next).iter().all(|id| !excluded.contains(id)));
    assert_eq!(next["timings"]["retrieval_rounds"], 2);
    assert_eq!(next["timings"]["rounds"][0]["eligible"], 0);
    assert_eq!(next["timings"]["rounds"][0]["hydrated"], 2);
    assert_eq!(next["timings"]["rounds"][1]["hydrated"], 8);
    assert_eq!(next["timings"]["rounds"][1]["candidate_limit"], 8);
}

#[tokio::test]
#[serial(background_tasks)]
#[serial(config_ledger)]
async fn excluded_ids_leave_existing_round_candidate_and_exhaustion_bounds_intact() {
    let (_, registry, notes) = fixture(8).await;
    let mut params = args(2, 2);
    let first = registry
        .dispatch("memory.recall", params.clone())
        .await
        .unwrap();
    params["exclude_ids"] = json!(ids(&first));
    params["include_timings"] = json!(true);
    params["config"]["ann_overfetch_max_rounds"] = json!(1);
    let bounded = registry
        .dispatch("memory.recall", params.clone())
        .await
        .unwrap();
    assert!(ids(&bounded).is_empty());
    assert_eq!(bounded["timings"]["retrieval_rounds"], 1);
    params["config"]["ann_overfetch_max_rounds"] = json!(3);
    params["config"]["scoring"]["max_recall_candidates"] = json!(2);
    let capped = registry
        .dispatch("memory.recall", params.clone())
        .await
        .unwrap();
    assert!(ids(&capped).is_empty());
    assert_eq!(capped["timings"]["retrieval_rounds"], 1);
    params["config"]["scoring"]["max_recall_candidates"] = json!(32);
    params["exclude_ids"] = json!(notes.iter().map(|n| n.id.to_string()).collect::<Vec<_>>());
    let exhausted = registry.dispatch("memory.recall", params).await.unwrap();
    assert!(ids(&exhausted).is_empty());
    assert_eq!(exhausted["timings"]["retrieval_rounds"], 3);
}

#[tokio::test]
#[serial(background_tasks)]
#[serial(config_ledger)]
async fn excluded_ids_are_removed_before_rrf_ranks_are_assigned() {
    let (_, registry, _) = fixture(4).await;
    let mut params = json!({"query": QUERY, "limit": 4, "config": {"candidate_limit": 8}});
    let original = registry
        .dispatch("memory.recall_fuse", params.clone())
        .await
        .unwrap();
    let original = original["fused_candidates"].as_array().unwrap();
    assert_eq!(original.len(), 4);
    params["exclude_ids"] = json!([original[0]["id"]]);
    let filtered = registry
        .dispatch("memory.recall_fuse", params)
        .await
        .unwrap();
    let filtered = filtered["fused_candidates"].as_array().unwrap();
    assert_eq!(filtered.len(), 3);
    assert_eq!(filtered[0]["id"], original[1]["id"]);
    assert_eq!(filtered[0]["fused_score"], original[0]["fused_score"]);
    assert!(
        filtered[0]["fused_score"].as_f64().unwrap() > original[1]["fused_score"].as_f64().unwrap()
    );
}

#[tokio::test]
#[serial(background_tasks)]
#[serial(config_ledger)]
async fn excluded_ids_reject_prefixes_names_and_malformed_members_before_serving() {
    let (runtime, registry, notes) = fixture(1).await;
    for bad in [
        json!([&notes[0].id.to_string()[..8]]),
        json!(["fixture"]),
        json!([""]),
        json!([null]),
        json!([4]),
        json!({"id": notes[0].id}),
        json!(notes[0].id),
    ] {
        let mut params = args(1, 8);
        let malformed_uuid = bad.as_array().is_some_and(|rows| rows[0].is_string());
        params["exclude_ids"] = bad;
        let error = registry
            .dispatch("memory.recall", params)
            .await
            .unwrap_err();
        assert!(matches!(error, RuntimeError::InvalidInput(_)), "{error}");
        if malformed_uuid {
            assert!(error.to_string().contains("exclude_ids[0]"), "{error}");
        }
    }
    let token = runtime.authorize(Namespace::local()).unwrap();
    let events = runtime
        .events(&token)
        .unwrap()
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
    assert!(
        events.items.is_empty(),
        "invalid exclusion never serves a recall"
    );
}

#[tokio::test]
#[serial(background_tasks)]
#[serial(config_ledger)]
async fn excluded_ids_never_enter_the_selected_event_or_actual_serve_ledger() {
    let (runtime, registry, notes) = fixture(3).await;
    let mut params = args(2, 8);
    params["exclude_ids"] = json!([notes[0].id]);
    let response = registry.dispatch("memory.recall", params).await.unwrap();
    let selected = ids(&response);
    assert_eq!(selected.len(), 2);
    assert!(!selected.contains(&notes[0].id.to_string()));
    let token = runtime.authorize(Namespace::local()).unwrap();
    let events = runtime.events(&token).unwrap();
    let event = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            let page = events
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
            if !page.items.is_empty() {
                assert_eq!(page.items.len(), 1);
                break page.items.into_iter().next().unwrap();
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the real recall event must arrive");
    assert_eq!(event.payload["selected"], json!(selected));
    assert_eq!(event.payload["result_count"], 2);
    let rows = runtime
        .sql()
        .reader()
        .await
        .unwrap()
        .query_all(SqlStatement {
            sql: "SELECT target_id FROM brain_serve_ledger WHERE query_raw = ?1 ORDER BY rowid"
                .into(),
            params: vec![SqlValue::Text(QUERY.into())],
            label: Some("test_excluded_recall_targets".into()),
        })
        .await
        .unwrap();
    let targets: Vec<_> = rows
        .iter()
        .map(|row| match row.get("target_id") {
            Some(SqlValue::Text(id)) => id.clone(),
            other => panic!("expected target id, got {other:?}"),
        })
        .collect();
    assert_eq!(targets, selected);
    let kept = runtime
        .notes(&token)
        .unwrap()
        .get_note(notes[0].id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(kept.content, notes[0].content);
    assert_eq!(kept.properties, notes[0].properties);
    assert!(kept.deleted_at.is_none());
}
