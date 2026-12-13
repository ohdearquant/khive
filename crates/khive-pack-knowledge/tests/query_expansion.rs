//! Real registry controls for opt-in query expansion over a private synthetic corpus.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use khive_pack_kg::KgPack;
use khive_pack_knowledge::KnowledgePack;
use khive_runtime::{
    EmbedderProvider, ExpansionLimits, ExpansionSeedPolicy, KhiveRuntime, QueryExpander,
    QueryExpansionPolicy, RuntimeConfig, RuntimeError, RuntimeResult, VerbRegistry,
    VerbRegistryBuilder,
};
use khive_storage::SqlStatement;
use lattice_embed::{EmbedError, EmbeddingModel, EmbeddingService};
use serde_json::{json, Value};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

const CONTENT: &str = "orchard citrus fixture records describe growing fruit trees and seasonal harvest planning with enough distinct words to exercise actual knowledge validation retrieval ranking and filtering without external model services";

fn policy(raw_candidates: usize) -> QueryExpansionPolicy {
    serde_json::from_value(json!({
        "generator": {
            "id": "fixture-expander", "revision": "fixture-v1",
            "identity_fingerprint": "a".repeat(64)
        },
        "limits": {
            "cache_bytes": 0, "cache_entries": 0, "cache_ttl_seconds": 0,
            "child_deadline_ms": 10_000, "return_reserve_ms": 1_000,
            "max_inflight": 1, "extra_fts_calls": 3, "extra_fts_rows": 768,
            "extra_embedding_calls": 4, "extra_ann_calls": 12,
            "extra_ann_raw_candidates": raw_candidates, "extra_row_hydrations": 1536,
            "extra_namespace_backend_calls": 192, "max_fused_candidates": 127,
            "max_generated_variants": 3, "max_variant_bytes": 256,
            "max_generated_bytes": 1024, "max_output_tokens": 192
        }
    }))
    .expect("explicit valid D9 policy")
}

#[derive(Clone)]
enum Generated {
    Error,
    Texts(Vec<String>),
    Pending {
        started: tokio::sync::mpsc::UnboundedSender<Instant>,
        stopped: CancellationToken,
    },
}

struct Generator {
    initialized: AtomicUsize,
    calls: AtomicUsize,
    originals: Mutex<Vec<Vec<u8>>>,
    next: Mutex<Generated>,
}

impl Generator {
    fn new(next: Generated) -> Arc<Self> {
        Arc::new(Self {
            initialized: AtomicUsize::new(0),
            calls: AtomicUsize::new(0),
            originals: Mutex::new(Vec::new()),
            next: Mutex::new(next),
        })
    }
}

#[async_trait]
impl QueryExpander for Generator {
    async fn generate(
        &self,
        original_query_utf8_bytes: &[u8],
        deadline: Instant,
        cancelled: CancellationToken,
        limits: &ExpansionLimits,
    ) -> RuntimeResult<Vec<String>> {
        limits.validate()?;
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.originals
            .lock()
            .unwrap()
            .push(original_query_utf8_bytes.to_vec());
        let next = self.next.lock().unwrap().clone();
        match next {
            Generated::Error => Err(RuntimeError::InvalidInput(
                "controlled provider error".into(),
            )),
            Generated::Texts(texts) => Ok(texts),
            Generated::Pending { started, stopped } => {
                started.send(deadline).unwrap();
                cancelled.cancelled().await;
                stopped.cancel();
                Ok(vec!["citrus".into()])
            }
        }
    }
}

#[derive(Default)]
struct VectorCalls {
    queries: Mutex<Vec<String>>,
    batches: Mutex<Vec<Vec<String>>>,
    refuse_original_query: AtomicBool,
}

struct Vectors(Arc<VectorCalls>);

fn vector() -> Vec<f32> {
    let mut vector = vec![0.0; 384];
    vector[0] = 1.0;
    vector
}

#[async_trait]
impl EmbeddingService for Vectors {
    async fn embed(
        &self,
        texts: &[String],
        _: EmbeddingModel,
    ) -> Result<Vec<Vec<f32>>, EmbedError> {
        self.0.batches.lock().unwrap().push(texts.to_vec());
        Ok(texts.iter().map(|_| vector()).collect())
    }

    async fn embed_query(
        &self,
        texts: &[String],
        _: EmbeddingModel,
    ) -> Result<Vec<Vec<f32>>, EmbedError> {
        self.0.queries.lock().unwrap().extend(texts.iter().cloned());
        if self.0.refuse_original_query.load(Ordering::SeqCst)
            && texts.iter().any(|text| text == "orchard")
        {
            return Err(EmbedError::InferenceFailed(
                "controlled original-query failure".into(),
            ));
        }
        Ok(texts.iter().map(|_| vector()).collect())
    }

    fn supports_model(&self, _: EmbeddingModel) -> bool {
        true
    }

    fn name(&self) -> &'static str {
        "query-expansion-fixture-vectors"
    }
}

struct VectorProvider(Arc<VectorCalls>);

#[async_trait]
impl EmbedderProvider for VectorProvider {
    fn name(&self) -> &str {
        "all-minilm-l6-v2"
    }

    fn dimensions(&self) -> usize {
        384
    }

    async fn build(&self) -> RuntimeResult<Arc<dyn EmbeddingService>> {
        Ok(Arc::new(Vectors(self.0.clone())))
    }
}

struct Fixture {
    runtime: KhiveRuntime,
    registry: VerbRegistry,
    vectors: Arc<VectorCalls>,
}

impl Fixture {
    async fn new(policy: Option<QueryExpansionPolicy>, embedding: bool) -> Self {
        let runtime = KhiveRuntime::new(RuntimeConfig {
            db_path: None,
            volume_lock_dir: None,
            actor_id: None,
            brain_profile: None,
            packs: vec!["kg".into(), "knowledge".into()],
            embedding_model: embedding.then_some(EmbeddingModel::AllMiniLmL6V2),
            query_expansion: policy,
            ..RuntimeConfig::no_embeddings()
        })
        .expect("private memory runtime");
        assert!(runtime.backend().pool().canonical_path().is_none());
        assert!(runtime.backend_ann_root().is_none());
        let vectors = Arc::new(VectorCalls::default());
        if embedding {
            runtime
                .try_register_embedder(VectorProvider(vectors.clone()))
                .unwrap();
        }
        let mut builder = VerbRegistryBuilder::new();
        builder.register(KgPack::new(runtime.clone()));
        builder.register(KnowledgePack::new_with_index_role(runtime.clone(), false));
        let registry = builder.build().unwrap();
        registry.apply_schema_plans(runtime.backend());
        runtime.install_edge_rules(registry.all_edge_rules());
        let seeded = registry.dispatch("knowledge.upsert_atoms", json!({"atoms": [
            {"slug": "orchard-alpha", "name": "Orchard Alpha", "content": CONTENT, "finalized": true},
            {"slug": "orchard-beta", "name": "Orchard Beta", "content": CONTENT, "finalized": true},
            {"slug": "orchard-draft", "name": "Orchard Draft", "content": CONTENT, "finalized": false}
        ]})).await.unwrap();
        assert_eq!(seeded["created"], 3);
        if embedding {
            let indexed = registry
                .dispatch("knowledge.index", json!({"rebuild_ann": true}))
                .await
                .unwrap();
            assert_eq!(indexed["indexed"], 3);
            assert_eq!(indexed["failed"], 0);
            assert_eq!(indexed["ann_vectors"], 3);
            assert_eq!(indexed["ann_failed"], false);
        }
        Self {
            runtime,
            registry,
            vectors,
        }
    }

    fn register(&self, generator: &Arc<Generator>) {
        let generator = generator.clone();
        self.runtime
            .register_query_expander(
                policy(1536).generator,
                ExpansionSeedPolicy::Recorded,
                move |_, _| {
                    generator.initialized.fetch_add(1, Ordering::SeqCst);
                    let provider: Arc<dyn QueryExpander> = generator.clone();
                    async move { Ok(provider) }
                },
            )
            .unwrap();
    }

    async fn search(&self) -> Value {
        self.search_with_rerank(true).await
    }

    async fn search_with_rerank(&self, rerank: bool) -> Value {
        self.registry
            .dispatch(
                "knowledge.search",
                json!({
                    "query": " \t orchard \n", "kind": "atom", "limit": 10,
                    "rerank": rerank, "min_score": 0.0
                }),
            )
            .await
            .expect("ordinary search dispatch")
    }

    async fn maintenance_snapshot(&self) -> Value {
        let sql = self.runtime.sql();
        let mut reader = sql.reader().await.unwrap();
        let mut snapshot = Vec::new();
        for statement in [
            "SELECT * FROM ann_consumer_watermark ORDER BY consumer, namespace, embedding_model",
            "SELECT * FROM ann_write_log ORDER BY seq",
            "SELECT * FROM retrieval_snapshots ORDER BY namespace, index_type",
        ] {
            snapshot.push(
                reader
                    .query_all(SqlStatement::new(statement, vec![]))
                    .await
                    .unwrap(),
            );
        }
        serde_json::to_value(snapshot).unwrap()
    }
}

fn rows(response: &Value) -> &[Value] {
    response["results"].as_array().expect("canonical results")
}

fn assert_baseline(response: &Value) {
    assert_eq!(response["total"], 2);
    assert_eq!(rows(response).len(), 2);
    assert!(response.get("query_expansion").is_none());
    for row in rows(response) {
        assert!(row.get("variant_attribution").is_none());
        assert_ne!(row["slug"], "orchard-draft");
    }
}

#[tokio::test]
async fn disabled_policy_never_initializes_registered_provider_and_preserves_reply() {
    let fixture = Fixture::new(None, true).await;
    let baseline = fixture.search().await;
    assert_baseline(&baseline);
    let generator = Generator::new(Generated::Texts(vec!["citrus".into()]));
    fixture.register(&generator);
    let actual = fixture.search().await;
    assert_eq!(
        serde_json::to_vec(&actual).unwrap(),
        serde_json::to_vec(&baseline).unwrap()
    );
    assert_eq!(generator.initialized.load(Ordering::SeqCst), 0);
    assert_eq!(generator.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn missing_model_and_explicit_no_rerank_preserve_caller_scoring_without_generation() {
    for embedding in [false, true] {
        let fixture = Fixture::new(Some(policy(1536)), embedding).await;
        let rerank = !embedding;
        let baseline = fixture.search_with_rerank(rerank).await;
        assert_baseline(&baseline);
        let generator = Generator::new(Generated::Texts(vec!["citrus".into()]));
        fixture.register(&generator);
        let actual = fixture.search_with_rerank(rerank).await;
        assert_eq!(
            serde_json::to_vec(&actual).unwrap(),
            serde_json::to_vec(&baseline).unwrap()
        );
        assert_eq!(generator.initialized.load(Ordering::SeqCst), 0);
        assert_eq!(generator.calls.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test]
async fn missing_failed_empty_and_invalid_generation_return_exact_canonical_baseline() {
    let fixture = Fixture::new(Some(policy(1536)), true).await;
    let baseline = fixture.search().await;
    assert_baseline(&baseline);
    let generator = Generator::new(Generated::Error);
    fixture.register(&generator);
    let cases = [
        Generated::Error,
        Generated::Texts(vec![]),
        Generated::Texts(vec!["orchard".into()]),
        Generated::Texts(vec![" \t\r\n".into()]),
        Generated::Texts(vec!["bad\0variant".into()]),
        Generated::Texts(vec!["x".repeat(257)]),
        Generated::Texts(vec![
            "one".into(),
            "two".into(),
            "three".into(),
            "four".into(),
        ]),
    ];
    for (index, case) in cases.into_iter().enumerate() {
        *generator.next.lock().unwrap() = case;
        let actual = fixture.search().await;
        assert_eq!(
            serde_json::to_vec(&actual).unwrap(),
            serde_json::to_vec(&baseline).unwrap(),
            "case {index}"
        );
        assert_eq!(generator.calls.load(Ordering::SeqCst), index + 1);
    }
    assert_eq!(generator.initialized.load(Ordering::SeqCst), 1);
    assert!(generator
        .originals
        .lock()
        .unwrap()
        .iter()
        .all(|bytes| bytes == b"orchard"));
}

#[tokio::test]
async fn provider_deadline_returns_the_exact_canonical_reply_and_cancels_generation() {
    let fixture = Fixture::new(Some(policy(1536)), true).await;
    let baseline = fixture.search().await;
    assert_baseline(&baseline);
    let (started, mut entered) = tokio::sync::mpsc::unbounded_channel();
    let stopped = CancellationToken::new();
    let generator = Generator::new(Generated::Pending {
        started,
        stopped: stopped.clone(),
    });
    fixture.register(&generator);

    // Keep real time for the database work. Pause only once the provider is
    // inside generate and cannot finish until the supervisor cancels it.
    let search = fixture.search();
    tokio::pin!(search);
    let deadline = tokio::select! {
        _ = &mut search => panic!("search returned before generation blocked"),
        result = tokio::time::timeout(Duration::from_secs(60), entered.recv()) => {
            result.expect("provider did not start").expect("provider dropped")
        }
    };
    tokio::time::pause();
    assert!(Instant::now() < deadline);
    let limit = deadline + Duration::from_secs(1);
    let actual = tokio::time::timeout_at(limit, search)
        .await
        .expect("search waited for a stalled generator");
    assert!(Instant::now() >= deadline);
    tokio::time::timeout_at(limit, stopped.cancelled())
        .await
        .expect("provider did not observe cancellation");
    tokio::time::resume();
    assert_eq!(generator.calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        serde_json::to_vec(&actual).unwrap(),
        serde_json::to_vec(&baseline).unwrap()
    );
}

#[tokio::test]
async fn successful_expansion_scores_original_once_and_keeps_status_filter() {
    let mut limits = policy(1536);
    // Ordinary term expansion emits both "citru" and "citrus". The
    // generated lexical leg must still fit in a single admitted MATCH.
    limits.limits.extra_fts_calls = 1;
    let fixture = Fixture::new(Some(limits), true).await;
    let baseline = fixture.search().await;
    assert_baseline(&baseline);
    let generator = Generator::new(Generated::Texts(vec![
        " \tcitrus\n".into(),
        "orchard".into(),
        "citrus".into(),
    ]));
    fixture.register(&generator);
    let before = fixture.maintenance_snapshot().await;
    fixture.vectors.batches.lock().unwrap().clear();
    let actual = fixture.search().await;
    let batches = fixture.vectors.batches.lock().unwrap().clone();
    assert_eq!(batches.len(), 1, "one final fresh scoring batch");
    assert_eq!(batches[0].len(), 3, "original query and two admitted atoms");
    assert_eq!(batches[0][0], "orchard");
    assert!(batches[0][1..].iter().all(|text| text.contains(CONTENT)));
    assert_eq!(
        actual["query_expansion"]["generator"],
        serde_json::to_value(policy(1536).generator).unwrap()
    );
    assert_eq!(
        actual["query_expansion"]["variants"],
        json!([
            {"id": 0, "origin": "original", "text": "orchard"},
            {"id": 1, "origin": "generated", "text": "citrus"}
        ])
    );
    assert_eq!(actual["total"], 2);
    for row in rows(&actual) {
        assert_ne!(row["slug"], "orchard-draft");
        assert_eq!(row["kind"], "atom");
        assert_eq!(row["status"], "reviewed");
        assert!((0.0..=1.0).contains(&row["score"].as_f64().unwrap()));
        let attribution = row["variant_attribution"].as_array().unwrap();
        assert!(attribution
            .iter()
            .any(|entry| entry["variant_id"] == 1 && entry["source"] == "lexical"));
        assert!(attribution
            .iter()
            .all(|entry| entry["source_rank"].as_u64().is_some_and(|rank| rank > 0)));
    }
    assert_eq!(
        generator.originals.lock().unwrap().as_slice(),
        &[b"orchard".to_vec()]
    );
    assert_eq!(fixture.maintenance_snapshot().await, before);
}

#[tokio::test]
async fn raw_ann_prefix_exhaustion_discards_expansion_while_larger_budget_succeeds() {
    for raw_budget in [1, 1536] {
        let fixture = Fixture::new(Some(policy(raw_budget)), true).await;
        let baseline = fixture.search().await;
        assert_baseline(&baseline);
        let generator = Generator::new(Generated::Texts(vec!["citrus".into()]));
        fixture.register(&generator);
        fixture.vectors.queries.lock().unwrap().clear();
        let before = fixture.maintenance_snapshot().await;
        let actual = fixture.search().await;
        assert_eq!(generator.calls.load(Ordering::SeqCst), 1);
        assert!(fixture
            .vectors
            .queries
            .lock()
            .unwrap()
            .iter()
            .any(|query| query == "citrus"));
        if raw_budget == 1 {
            assert_eq!(
                serde_json::to_vec(&actual).unwrap(),
                serde_json::to_vec(&baseline).unwrap()
            );
        } else {
            assert!(
                actual.get("query_expansion").is_some(),
                "ample raw budget must exercise the positive path: {actual}"
            );
            assert!(rows(&actual).iter().any(|row| row["variant_attribution"]
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry["variant_id"] == 1 && entry["source"] == "ann")));
        }
        assert_eq!(fixture.maintenance_snapshot().await, before);
    }
}

#[tokio::test]
async fn zero_row_fts_call_consumes_budget_before_the_next_variant() {
    for calls in [1, 3] {
        let mut limits = policy(1536);
        limits.limits.extra_fts_calls = calls;
        let fixture = Fixture::new(Some(limits), true).await;
        let baseline = fixture.search().await;
        let generator = Generator::new(Generated::Texts(vec![
            "zzfixtureabsent".into(),
            "citrus".into(),
        ]));
        fixture.register(&generator);
        fixture.vectors.queries.lock().unwrap().clear();
        let actual = fixture.search().await;
        let queries = fixture.vectors.queries.lock().unwrap().clone();
        assert!(
            queries.iter().any(|query| query == "zzfixtureabsent"),
            "zero-row first lexical leg still reaches its independent ANN leg"
        );
        if calls == 1 {
            assert_eq!(
                serde_json::to_vec(&actual).unwrap(),
                serde_json::to_vec(&baseline).unwrap()
            );
            assert!(
                !queries.iter().any(|query| query == "citrus"),
                "the second MATCH must be refused before its embedding call"
            );
        } else {
            assert!(
                actual.get("query_expansion").is_some(),
                "positive call-budget control: {actual}"
            );
            assert!(queries.iter().any(|query| query == "citrus"));
        }
    }
}

#[tokio::test]
async fn generated_only_candidate_is_admitted_without_domain_writes() {
    let fixture = Fixture::new(Some(policy(1536)), true).await;
    let created = fixture.registry.dispatch("knowledge.upsert_atoms", json!({"atoms":[{
        "slug":"citrus-only", "name":"Citrus Exclusive", "finalized":true,
        "content":"Citrus groves require lemon orange irrigation pruning and soil nutrients throughout warm seasonal cycles while growers monitor roots leaves flowers ripening pests rainfall and water conservation using careful agricultural observations and cultivation records"
    }]})).await.unwrap();
    assert_eq!(created["created"], 1);
    let indexed = fixture
        .registry
        .dispatch("knowledge.index", json!({"rebuild_ann":true}))
        .await
        .unwrap();
    assert_eq!(indexed["failed"], 0);
    assert_eq!(indexed["ann_vectors"], 4);
    assert_eq!(indexed["ann_failed"], false);
    let token = fixture
        .runtime
        .authorize(khive_runtime::Namespace::local())
        .unwrap();
    fixture.runtime.entities(&token).unwrap();
    fixture.runtime.graph(&token).unwrap();
    fixture.runtime.notes_async(&token).await.unwrap();
    fixture.runtime.events(&token).unwrap();
    fixture
        .vectors
        .refuse_original_query
        .store(true, Ordering::SeqCst);
    let baseline = fixture.search().await;
    assert_baseline(&baseline);
    assert!(rows(&baseline)
        .iter()
        .all(|row| row["slug"] != "citrus-only"));
    let snapshot = || async {
        let sql = fixture.runtime.sql();
        let mut reader = sql.reader().await.unwrap();
        let mut rows = Vec::new();
        for statement in [
            "SELECT * FROM knowledge_atoms ORDER BY id",
            "SELECT * FROM knowledge_domains ORDER BY id",
            "SELECT * FROM fts_knowledge_data ORDER BY id",
            "SELECT * FROM fts_knowledge_idx ORDER BY segid, term",
            "SELECT * FROM entities ORDER BY id",
            "SELECT * FROM graph_edges ORDER BY id",
            "SELECT * FROM notes ORDER BY id",
            "SELECT * FROM events WHERE kind != 'audit' ORDER BY id",
        ] {
            rows.push(
                reader
                    .query_all(SqlStatement::new(statement, vec![]))
                    .await
                    .unwrap(),
            );
        }
        serde_json::to_value(rows).unwrap()
    };
    let before = snapshot().await;
    let maintenance = fixture.maintenance_snapshot().await;
    let generator = Generator::new(Generated::Texts(vec!["citrus".into()]));
    fixture.register(&generator);
    fixture.vectors.batches.lock().unwrap().clear();
    let actual = fixture.search().await;
    let introduced = rows(&actual)
        .iter()
        .find(|row| row["slug"] == "citrus-only")
        .expect("generated query admits the otherwise missing candidate");
    let attribution = introduced["variant_attribution"].as_array().unwrap();
    assert!(!attribution.is_empty());
    assert!(attribution.iter().all(|entry| entry["variant_id"] == 1));
    assert!(attribution.iter().any(|entry| entry["source"] == "lexical"));
    let batches = fixture.vectors.batches.lock().unwrap().clone();
    assert_eq!(batches.len(), 1);
    assert_eq!(batches[0].len(), 4);
    assert_eq!(batches[0][0], "orchard");
    assert_eq!(
        snapshot().await,
        before,
        "no atom, graph, note or domain event write"
    );
    assert_eq!(fixture.maintenance_snapshot().await, maintenance);
}
