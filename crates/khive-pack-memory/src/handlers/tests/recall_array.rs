use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex,
};
use std::time::Duration;

use async_trait::async_trait;
use khive_pack_brain::BrainPack;
use khive_pack_kg::KgPack;
use khive_runtime::{
    EmbedderProvider, Gate, GateDecision, GateError, GateRequest, KhiveRuntime, Namespace,
    RuntimeError, VerbRegistry, VerbRegistryBuilder,
};
use khive_storage::{Event, EventFilter, PageRequest, SqlStatement};
use khive_types::EventKind;
use lattice_embed::{EmbedError, EmbeddingModel, EmbeddingService};
use serde_json::{json, Value};
use serial_test::serial;
use tokio::sync::Notify;
use tokio::time::Instant;

use super::super::common::retrieval_failpoints;
use crate::{ann, MemoryPack};

const MODEL: &str = "recall-array-fixture";
const ACTOR: &str = "recall-array-actor";
const FIRST: &str = "opallexical";
const SECOND: &str = "garnetsemantic";
const BLOCKED: &str = "blockedinput";
const FIRST_NOTE: &str = "opallexical precise match";
const SECOND_NOTE: &str = "vectorforge precise match";
const SHARED_NOTE: &str = "opallexical bridge memory";
const WAIT: Duration = Duration::from_secs(6);

type EmbedCalls = Arc<Mutex<Vec<(String, Option<Instant>)>>>;

#[derive(Clone)]
struct ArrayEmbedder {
    calls: EmbedCalls,
    blocked: Arc<Notify>,
    first_delay_ms: Arc<AtomicUsize>,
}

#[async_trait]
impl EmbeddingService for ArrayEmbedder {
    async fn embed(
        &self,
        texts: &[String],
        _model: EmbeddingModel,
    ) -> Result<Vec<Vec<f32>>, EmbedError> {
        let deadline = khive_storage::capture_request_read_context()
            .deadline()
            .map(|deadline| deadline.async_at());
        let mut vectors = Vec::new();
        for input in texts {
            self.calls.lock().unwrap().push((input.clone(), deadline));
            if input == FIRST {
                let delay = self.first_delay_ms.load(Ordering::SeqCst);
                if delay > 0 {
                    tokio::time::sleep(Duration::from_millis(delay as u64)).await;
                }
            }
            if input == BLOCKED {
                self.blocked.notify_one();
                std::future::pending::<()>().await;
            }
            let (first, second) = match input.as_str() {
                SECOND | SECOND_NOTE => (0.0, 1.0),
                SHARED_NOTE => (0.8, 0.6),
                _ => (1.0, 0.0),
            };
            vectors.push(vec![first, second, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
        }
        Ok(vectors)
    }

    fn supports_model(&self, _model: EmbeddingModel) -> bool {
        true
    }

    fn name(&self) -> &'static str {
        MODEL
    }
}

#[async_trait]
impl EmbedderProvider for ArrayEmbedder {
    fn name(&self) -> &str {
        MODEL
    }

    fn dimensions(&self) -> usize {
        8
    }

    async fn build(&self) -> Result<Arc<dyn EmbeddingService>, RuntimeError> {
        Ok(Arc::new(self.clone()))
    }
}

#[derive(Debug, Default)]
struct CountServeCalls(AtomicUsize);

impl Gate for CountServeCalls {
    fn check(&self, request: &GateRequest) -> Result<GateDecision, GateError> {
        if request.verb == "brain.record_serve" {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
        Ok(GateDecision::allow())
    }
}

struct Fixture {
    runtime: KhiveRuntime,
    registry: VerbRegistry,
    calls: EmbedCalls,
    blocked: Arc<Notify>,
    first_delay_ms: Arc<AtomicUsize>,
    serves: Arc<CountServeCalls>,
    ids: Vec<String>,
}

impl Fixture {
    async fn seeded(contents: &[&str]) -> Self {
        let runtime = KhiveRuntime::memory().unwrap();
        let calls = EmbedCalls::default();
        let blocked = Arc::new(Notify::new());
        let first_delay_ms = Arc::new(AtomicUsize::new(0));
        runtime.register_embedder(ArrayEmbedder {
            calls: calls.clone(),
            blocked: blocked.clone(),
            first_delay_ms: first_delay_ms.clone(),
        });
        let memory = MemoryPack::new(crate::test_support::with_receipt_credentials(
            runtime.clone(),
        ));
        let ann = memory.ann_for_test();
        let key = ann::AnnKey::from_token(MODEL);
        let warm_lock = ann::hold_model_warm_lock_for_test(&ann, &key).await;
        let serves = Arc::new(CountServeCalls::default());
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some(ACTOR.into()));
        builder.with_gate(serves.clone());
        builder.register(KgPack::new(runtime.clone()));
        builder.register(BrainPack::new(runtime.clone()));
        builder.register(memory);
        let registry = builder.build().unwrap();
        let mut ids = Vec::new();
        for content in contents {
            let row = registry
                .dispatch(
                    "memory.remember",
                    json!({"content": content, "memory_type": "semantic", "salience": 0.85}),
                )
                .await
                .unwrap();
            ids.push(row["id"].as_str().unwrap().to_owned());
        }
        drop(warm_lock);
        if !contents.is_empty() {
            let token = runtime.authorize(Namespace::local()).unwrap();
            tokio::time::timeout(WAIT, async {
                ann::ensure_ann_for_model(&runtime, &token, &ann, MODEL)
                    .await
                    .unwrap();
                ann::wait_until_warm_idle(&ann, &key).await;
                assert!(ann::is_current(&ann, &key).await);
            })
            .await
            .expect("fixture ANN must be ready");
        }
        calls.lock().unwrap().clear();
        Self {
            runtime,
            registry,
            calls,
            blocked,
            first_delay_ms,
            serves,
            ids,
        }
    }

    async fn recall(&self, args: Value) -> Value {
        self.registry.dispatch("memory.recall", args).await.unwrap()
    }

    async fn events(&self) -> Vec<Event> {
        let token = self.runtime.authorize(Namespace::local()).unwrap();
        self.runtime
            .events(&token)
            .unwrap()
            .query_events(
                EventFilter {
                    kinds: vec![EventKind::RecallExecuted],
                    ..Default::default()
                },
                PageRequest {
                    limit: 40,
                    offset: 0,
                },
            )
            .await
            .unwrap()
            .items
    }

    async fn assert_no_serve(&self) {
        wait_for_serves().await;
        assert!(self.events().await.is_empty());
        let rows = self
            .runtime
            .sql()
            .reader()
            .await
            .unwrap()
            .query_all(SqlStatement::new(
                "SELECT id FROM brain_serve_ledger",
                vec![],
            ))
            .await
            .unwrap();
        assert!(rows.is_empty());
        assert_eq!(self.serves.0.load(Ordering::SeqCst), 0);
    }
}

async fn wait_for_serves() {
    tokio::time::timeout(WAIT, async {
        while khive_runtime::recall_ledger_snapshot().pending > 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("background recall accounting did not settle");
}

fn hits(response: &Value) -> &[Value] {
    response
        .as_array()
        .or_else(|| response["results"].as_array())
        .expect("recall response carries results")
}

fn find_hit<'a>(response: &'a Value, id: &str) -> Option<&'a Value> {
    hits(response).iter().find(|row| row["full_id"] == id)
}

fn ranked_args(query: Value) -> Value {
    json!({
        "query": query, "fusion_strategy": "rrf", "min_score": 0.0,
        "include_breakdown": true, "limit": 10,
        "config": {
            "relevance_weight": 1.0, "temporal_weight": 0.0,
            "salience_weight": 0.0, "decay_model": "none"
        }
    })
}

fn boundary_witness_queries() -> [String; 8] {
    // The acceptance witnesses have eight distinct 512-byte terms.
    let queries = [
        ("Orion \"étoile\" \\ 雲 ", 97, "stars"),
        ("Lyra field ", 99, "starsi"),
        ("Aquila field ", 99, "star"),
        ("Draco field ", 99, "stars"),
        ("Pavo field ", 99, "starsi"),
        ("Hydra field ", 99, "stars"),
        ("Corvus field ", 99, "star"),
        ("Vela field ", 99, "starsi"),
    ]
    .map(|(prefix, repeats, suffix)| format!("{prefix}{}{suffix}", "star ".repeat(repeats)));
    for query in &queries {
        assert_eq!(query.len(), 512);
        assert!(crate::scoring::is_meaningful_recall_query(query));
    }
    queries
}

#[tokio::test]
#[serial(background_tasks)]
#[serial(config_ledger)]
async fn array_recall_combines_real_fts_and_ann_with_per_query_score_evidence() {
    let f = Fixture::seeded(&[FIRST_NOTE, SECOND_NOTE, SHARED_NOTE]).await;
    let first = f.recall(ranked_args(json!(FIRST))).await;
    let second = f.recall(ranked_args(json!(SECOND))).await;
    let mut lexical_args = ranked_args(json!(FIRST));
    lexical_args["fusion_strategy"] = json!("keyword_only");
    let lexical = f.recall(lexical_args).await;
    assert!(find_hit(&lexical, &f.ids[0]).is_some());
    assert!(find_hit(&lexical, &f.ids[1]).is_none());

    let mut array_args = ranked_args(json!([format!(" {FIRST} "), SECOND, FIRST]));
    array_args["include_timings"] = json!(true);
    let both = f.recall(array_args).await;
    let rounds = both["timings"]["rounds"].as_array().unwrap();
    assert_eq!(
        rounds.len(),
        2,
        "only the two distinct query legs should run"
    );
    assert!(rounds[0]["text_hits"].as_u64().unwrap() > 0);
    assert!(rounds[0]["vector_hits"].as_u64().unwrap() > 0);
    assert_eq!(rounds[1]["text_hits"], 0);
    assert!(rounds[1]["vector_hits"].as_u64().unwrap() > 0);
    assert_eq!(hits(&both).len(), 3);
    for (index, queries) in [json!([FIRST]), json!([SECOND]), json!([FIRST, SECOND])]
        .into_iter()
        .enumerate()
    {
        let hit = find_hit(&both, &f.ids[index]).unwrap();
        assert_eq!(hit["matched_queries"], queries);
        let arms = [
            find_hit(&first, &f.ids[index]),
            find_hit(&second, &f.ids[index]),
        ];
        let winner = match arms {
            [Some(first), Some(second)]
                if second["rank_score"].as_f64() > first["rank_score"].as_f64() =>
            {
                second
            }
            [Some(first), _] => first,
            [None, Some(second)] => second,
            _ => panic!("no scalar evidence for {}", f.ids[index]),
        };
        for field in ["score", "raw_score", "rank_score"] {
            assert_eq!(
                hit[field], winner[field],
                "{field} differs for {}",
                f.ids[index]
            );
        }
        assert!(hit["breakdown"].is_object());
        assert!(hit["breakdown"].get("fused_score").is_none());
    }
    let vector_only_hit = find_hit(&both, &f.ids[1]).unwrap();
    assert!(vector_only_hit["raw_score"]
        .as_f64()
        .is_some_and(|score| score > 0.5));
    wait_for_serves().await;
}

#[tokio::test]
#[serial(background_tasks)]
#[serial(config_ledger)]
async fn singleton_array_keeps_scalar_order_scores_and_projection_contract() {
    let f = Fixture::seeded(&[FIRST_NOTE, SHARED_NOTE]).await;
    let scalar = f.recall(ranked_args(json!(FIRST))).await;
    let array = f
        .recall(ranked_args(json!([format!(" {FIRST} "), FIRST])))
        .await;
    assert_eq!(hits(&scalar).len(), 2);
    assert_eq!(hits(&array).len(), 2);
    for (scalar, array) in hits(&scalar).iter().zip(hits(&array)) {
        for field in ["full_id", "score", "raw_score", "rank_score"] {
            assert_eq!(array[field], scalar[field], "singleton parity for {field}");
        }
        assert!(scalar.get("matched_queries").is_none());
        assert_eq!(array["matched_queries"], json!([FIRST]));
        assert!(scalar["breakdown"].get("fused_score").is_some());
        assert!(array["breakdown"].get("fused_score").is_none());
    }

    let mut projected = ranked_args(json!(FIRST));
    projected["fields"] = json!(["full_id", "content"]);
    let expected = hits(&scalar)
        .iter()
        .map(|row| json!({"full_id": row["full_id"], "content": row["content"]}))
        .collect::<Vec<_>>();
    let scalar_bytes = serde_json::to_vec(&f.recall(projected.clone()).await).unwrap();
    assert_eq!(scalar_bytes, serde_json::to_vec(&expected).unwrap());
    projected["query"] = json!([FIRST]);
    assert_eq!(
        serde_json::to_vec(&f.recall(projected.clone()).await).unwrap(),
        scalar_bytes,
        "projection can omit array metadata"
    );
    projected["fields"] = json!(["matched_queries"]);
    assert_eq!(
        f.recall(projected.clone()).await,
        json!([{"matched_queries": [FIRST]}, {"matched_queries": [FIRST]}])
    );
    projected["query"] = json!(FIRST);
    assert_eq!(
        f.recall(projected).await,
        json!([{"matched_queries": null}, {"matched_queries": null}])
    );
    wait_for_serves().await;
}

#[tokio::test]
#[serial(background_tasks)]
#[serial(config_ledger)]
async fn array_outer_admission_caps_overlap_and_breaks_equal_votes_by_uuid() {
    let f = Fixture::seeded(&[
        "opallexical alder",
        "garnetsemantic brass",
        "opallexical garnetsemantic autumn canyon drift evergreen foam grove horizon island",
    ])
    .await;
    let mut args = ranked_args(json!(FIRST));
    args["fusion_strategy"] = json!("keyword_only");
    args["config"]["candidate_limit"] = json!(2);
    args["config"]["ann_overfetch_max_rounds"] = json!(1);
    args["config"]["scoring"] = json!({"max_recall_candidates": 2});
    // Each inner FTS list has a distinct top hit and the same second hit.
    // The overlap gets two RRF votes and the one-vote candidates tie.
    for (query, exclusive) in [(FIRST, &f.ids[0]), (SECOND, &f.ids[1])] {
        args["query"] = json!(query);
        let scalar = f.recall(args.clone()).await;
        assert_eq!(hits(&scalar).len(), 2);
        assert_eq!(hits(&scalar)[0]["full_id"], exclusive.as_str());
        assert_eq!(hits(&scalar)[1]["full_id"], f.ids[2]);
    }
    let tie_winner = f.ids[0].as_str().min(f.ids[1].as_str());
    for queries in [[FIRST, SECOND], [SECOND, FIRST]] {
        args["query"] = json!(queries);
        let array = f.recall(args.clone()).await;
        assert_eq!(hits(&array).len(), 2, "outer cap counts unique candidates");
        assert_eq!(
            find_hit(&array, &f.ids[2]).unwrap()["matched_queries"],
            json!(queries)
        );
        assert!(find_hit(&array, tie_winner).is_some());
    }
    wait_for_serves().await;
}

#[tokio::test]
#[serial(background_tasks)]
#[serial(config_ledger)]
async fn array_excludes_the_shared_hit_before_outer_admission_and_serving() {
    let f = Fixture::seeded(&[
        "opallexical alder",
        "garnetsemantic brass",
        "opallexical garnetsemantic autumn canyon drift evergreen foam grove horizon island",
    ])
    .await;
    let mut args = ranked_args(json!([FIRST, SECOND]));
    args["fusion_strategy"] = json!("keyword_only");
    args["exclude_ids"] = json!([f.ids[2]]);
    args["limit"] = json!(2);
    args["config"]["candidate_limit"] = json!(2);
    args["config"]["scoring"] = json!({"max_recall_candidates": 2});
    let response = f.recall(args).await;
    let selected: Vec<_> = hits(&response)
        .iter()
        .map(|hit| hit["full_id"].as_str().unwrap())
        .collect();
    assert_eq!(selected.len(), 2);
    assert!(find_hit(&response, &f.ids[2]).is_none());
    for (index, term) in [FIRST, SECOND].iter().enumerate() {
        assert_eq!(
            find_hit(&response, &f.ids[index]).unwrap()["matched_queries"],
            json!([term])
        );
    }
    wait_for_serves().await;
    let events = f.events().await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].payload["selected"], json!(selected));
    assert_eq!(events[0].payload["candidates"], json!(selected));
    assert_eq!(f.serves.0.load(Ordering::SeqCst), 1);
    let rows = f
        .runtime
        .sql()
        .reader()
        .await
        .unwrap()
        .query_all(SqlStatement::new(
            "SELECT target_id FROM brain_serve_ledger ORDER BY rank",
            vec![],
        ))
        .await
        .unwrap();
    assert_eq!(rows.len(), selected.len());
    for (row, id) in rows.iter().zip(selected) {
        assert_eq!(row.text("target_id").unwrap(), id);
    }
}

#[tokio::test]
#[serial(background_tasks)]
#[serial(config_ledger)]
async fn array_supersedes_prefix_uses_composite_order_without_mmr() {
    const EARLIER_ID: &str = "deadcafe-0000-4000-8000-000000000001";
    const OVERLAP_ID: &str = "deadcafe-0000-4000-8000-000000000002";
    const SUCCESSOR_ID: &str = "feedcafe-0000-4000-8000-000000000003";

    let f = Fixture::seeded(&[]).await;
    let namespace = Namespace::local();
    let token = f.runtime.authorize(namespace.clone()).unwrap();
    let notes = f.runtime.notes(&token).unwrap();
    let text = f.runtime.text_for_notes(&token).unwrap();
    for (id, content, properties) in [
        (EARLIER_ID, format!("{FIRST} only"), None),
        (OVERLAP_ID, format!("{FIRST} {SECOND} overlap"), None),
        (
            SUCCESSOR_ID,
            format!("{FIRST} successor"),
            Some(json!({"supersedes": "deadcafe"})),
        ),
    ] {
        let mut note = khive_storage::Note::new(namespace.as_str(), "memory", content);
        note.id = id.parse().unwrap();
        note.properties = properties;
        let document = khive_runtime::note_fts_document(&note);
        notes.upsert_note(note).await.unwrap();
        text.upsert_document(document).await.unwrap();
    }

    // The overlap has two outer votes, but the candidates' composites are
    // all equal. Prefix resolution must choose the lowest canonical ID.
    let mut args = ranked_args(json!([FIRST, SECOND]));
    args["fusion_strategy"] = json!("keyword_only");
    args["config"]["scoring"] = json!({
        "weights": {"relevance": 0.0},
        "adjustments": [],
        "mmr_penalty": 0.0,
        "enable_supersedes_suppression": false,
    });
    let admitted = f.recall(args.clone()).await;
    assert_eq!(hits(&admitted).len(), 3);
    assert!(hits(&admitted).iter().all(|row| row["rank_score"] == 0.0));
    assert_eq!(
        find_hit(&admitted, OVERLAP_ID).unwrap()["matched_queries"],
        json!([FIRST, SECOND]),
    );

    args["config"]["scoring"]["enable_supersedes_suppression"] = json!(true);
    let suppressed = f.recall(args).await;
    assert_eq!(hits(&suppressed).len(), 2);
    assert!(find_hit(&suppressed, EARLIER_ID).is_none());
    assert!(find_hit(&suppressed, OVERLAP_ID).is_some());
    assert!(find_hit(&suppressed, SUCCESSOR_ID).is_some());
    wait_for_serves().await;
}

#[tokio::test]
#[serial(background_tasks)]
#[serial(config_ledger)]
async fn array_byte_boundary_keeps_exact_escaped_evidence_and_one_ranked_serve() {
    let admitted = boundary_witness_queries();
    let f = Fixture::seeded(&[admitted[1].as_str(), admitted[2].as_str(), FIRST_NOTE]).await;
    let mut inputs = admitted.to_vec();
    inputs[0] = format!("  {}  ", admitted[0]);
    inputs.insert(3, admitted[0].clone());
    let compact = serde_json::to_string(&admitted).unwrap();
    assert_eq!(compact.len(), 4124);
    let result = f
        .recall(json!({
            "query": inputs,
            "fusion_strategy": "rrf", "limit": 2, "min_score": 0.0,
            "include_timings": true,
            "fields": ["full_id", "matched_queries"], "label": "array-byte-boundary"
        }))
        .await;
    let rounds = result["timings"]["rounds"].as_array().unwrap();
    assert!(rounds
        .iter()
        .any(|round| round["text_hits"].as_u64().unwrap() > 0));
    assert!(rounds
        .iter()
        .any(|round| round["vector_hits"].as_u64().unwrap() > 0));
    let selected: Vec<_> = hits(&result)
        .iter()
        .map(|row| row["full_id"].as_str().unwrap())
        .collect();
    assert_eq!(selected.len(), 2);
    assert_ne!(selected[0], selected[1]);
    wait_for_serves().await;

    let events = f.events().await;
    assert_eq!(events.len(), 1);
    assert_eq!(f.serves.0.load(Ordering::SeqCst), 1);
    let event = &events[0];
    let class = khive_brain_core::compute_query_class(&admitted.join(" "));
    assert_eq!(event.actor, format!("actor:{ACTOR}"));
    assert_eq!(event.namespace, "local");
    assert_eq!(event.payload["query"], compact);
    assert_eq!(
        serde_json::from_str::<Vec<String>>(event.payload["query"].as_str().unwrap()).unwrap(),
        admitted
    );
    assert_eq!(event.payload["query_class"], class);
    assert_eq!(event.payload["selected"], json!(selected));
    assert_eq!(event.payload["candidates"], json!(selected));
    assert_eq!(event.payload["result_count"], 2);
    assert_eq!(event.payload["label"], "array-byte-boundary");
    let rows = f
        .runtime
        .sql()
        .reader()
        .await
        .unwrap()
        .query_all(SqlStatement::new(
            "SELECT query_raw, query_class, target_id, rank, namespace, served_at
             FROM brain_serve_ledger ORDER BY rank",
            vec![],
        ))
        .await
        .unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(
        rows[0].i64_or_none("served_at"),
        rows[1].i64_or_none("served_at")
    );
    for (rank, row) in rows.iter().enumerate() {
        let stored = row.text("query_raw").unwrap();
        assert_eq!(stored, compact);
        assert_eq!(
            serde_json::from_str::<Vec<String>>(stored).unwrap(),
            admitted
        );
        assert_eq!(row.text("query_class").unwrap(), class);
        assert_eq!(row.text("target_id").unwrap(), selected[rank]);
        assert_eq!(row.text("namespace").unwrap(), "local");
        assert_eq!(row.i64_or_none("rank"), Some(rank as i64));
    }
}

#[tokio::test]
#[serial(background_tasks)]
#[serial(config_ledger)]
async fn empty_array_recall_emits_one_event_and_no_ledger_targets() {
    let f = Fixture::seeded(&[]).await;
    let result = f
        .recall(json!({"query": [FIRST, SECOND], "fusion_strategy": "keyword_only"}))
        .await;
    assert!(hits(&result).is_empty());
    wait_for_serves().await;
    let events = f.events().await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].payload["selected"], json!([]));
    assert_eq!(events[0].payload["result_count"], 0);
    assert_eq!(events[0].payload["degraded"], false);
    let rows = f
        .runtime
        .sql()
        .reader()
        .await
        .unwrap()
        .query_all(SqlStatement::new(
            "SELECT id FROM brain_serve_ledger",
            vec![],
        ))
        .await
        .unwrap();
    assert!(rows.is_empty());
}

#[tokio::test]
#[serial(background_tasks)]
#[serial(config_ledger)]
async fn array_recall_degraded_to_fts_still_serves_only_final_ids() {
    struct Fault;
    impl Drop for Fault {
        fn drop(&mut self) {
            retrieval_failpoints::clear_ann(MODEL);
            retrieval_failpoints::clear_vec(MODEL);
        }
    }

    let f = Fixture::seeded(&[FIRST_NOTE]).await;
    retrieval_failpoints::fail_ann(MODEL);
    retrieval_failpoints::fail_vec(MODEL);
    let _fault = Fault;
    let result = f.recall(ranked_args(json!([FIRST, SECOND]))).await;
    assert_eq!(hits(&result).len(), 1);
    assert_eq!(hits(&result)[0]["full_id"], f.ids[0]);
    assert_eq!(hits(&result)[0]["matched_queries"], json!([FIRST]));
    wait_for_serves().await;
    let events = f.events().await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].payload["degraded"], true);
    assert_eq!(events[0].payload["selected"], json!([f.ids[0]]));
    assert_eq!(f.serves.0.load(Ordering::SeqCst), 1);
}

#[tokio::test]
#[serial(background_tasks)]
#[serial(config_ledger)]
async fn scalar_recall_preserves_validation_order_for_mixed_errors() {
    let f = Fixture::seeded(&[]).await;
    for (args, expected) in [
        (
            json!({"query": "", "memory_type": "unknown"}),
            "query must not be empty",
        ),
        (
            json!({"query": "", "created_after": "invalid-date"}),
            "created_after",
        ),
    ] {
        let err = f
            .registry
            .dispatch("memory.recall", args)
            .await
            .unwrap_err();
        assert!(err.to_string().contains(expected), "{err}");
    }
    f.assert_no_serve().await;
}

#[tokio::test]
#[serial(background_tasks)]
#[serial(config_ledger)]
async fn invalid_arrays_refuse_before_any_query_embedding_or_serve() {
    let f = Fixture::seeded(&[FIRST_NOTE]).await;
    let witnesses = boundary_witness_queries();
    let mut nine = witnesses.to_vec();
    nine.push("a ninth constellation".into());
    let mut too_many_bytes = witnesses;
    too_many_bytes[7].push('z');
    assert!(crate::scoring::is_meaningful_recall_query(
        &too_many_bytes[7]
    ));
    assert_eq!(too_many_bytes.iter().map(String::len).sum::<usize>(), 4097);
    for (query, expected) in [
        (json!([]), "query array must not be empty"),
        (json!([FIRST, 17]), "query[1] must be a string"),
        (json!([FIRST, "   "]), "query must not be empty"),
        (json!(nine), "exceeds 8 distinct terms"),
        (json!(too_many_bytes), "exceeds 4096 UTF-8 bytes"),
    ] {
        let error = f
            .registry
            .dispatch("memory.recall", ranked_args(query))
            .await
            .unwrap_err();
        assert!(
            matches!(error, RuntimeError::InvalidInput(ref message) if message.contains(expected)),
            "{error}"
        );
    }
    assert!(f.calls.lock().unwrap().is_empty());
    f.assert_no_serve().await;
}

#[tokio::test]
#[serial(background_tasks)]
#[serial(config_ledger)]
async fn array_later_query_uses_one_deadline_and_cancels_without_serve() {
    for use_cancel in [true, false] {
        let f = Fixture::seeded(&[FIRST_NOTE]).await;
        if !use_cancel {
            f.first_delay_ms.store(1500, Ordering::SeqCst);
        }
        let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
        let registry = f.registry.clone();
        let request = tokio::spawn(async move {
            // The daemon also gives storage phases an inherited deadline.
            // Its budget exceeds both the correct pack deadline and a
            // would-be reset of the pack budget on the second input.
            khive_storage::scope_request_read_deadline(
                WAIT,
                khive_storage::scope_request_read_cancellation(
                    cancel_rx,
                    registry.dispatch(
                        "memory.recall",
                        json!({
                            "query": [FIRST, BLOCKED], "fusion_strategy": "rrf",
                            "config": {"recall_deadline_ms": 2500}
                        }),
                    ),
                ),
            )
            .await
        });
        tokio::time::timeout(WAIT, f.blocked.notified())
            .await
            .expect("the second input must enter its real embedding leg");
        {
            let calls = f.calls.lock().unwrap();
            assert_eq!(calls.len(), 2);
            assert_eq!(calls[0].0, FIRST);
            assert_eq!(calls[1].0, BLOCKED);
            assert!(
                calls[0].1.is_some(),
                "first input must have a request deadline"
            );
            assert_eq!(
                calls[0].1, calls[1].1,
                "later input must reuse the deadline"
            );
        }
        if use_cancel {
            cancel_tx.send(true).unwrap();
        }
        // Input one used 1.5 seconds in the deadline arm. Input two can
        // consume the remainder but must not receive a fresh 2.5 seconds.
        let error = tokio::time::timeout(Duration::from_secs(2), request)
            .await
            .expect("request must stop despite the blocked provider")
            .unwrap()
            .unwrap_err();
        if use_cancel {
            assert!(
                matches!(
                    error,
                    RuntimeError::Storage(khive_storage::StorageError::Timeout { ref operation })
                        if operation.starts_with("memory.recall")
                ),
                "{error}"
            );
        } else {
            assert!(
                matches!(
                    error,
                    RuntimeError::DeadlineExceeded {
                        budget_ms: 2500,
                        ..
                    }
                ),
                "{error}"
            );
        }
        f.assert_no_serve().await;
    }
}
