use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc,
};

use async_trait::async_trait;
use khive_pack_kg::{handlers::ValidatedSearchRequest, KgPack};
use khive_runtime::curation::entity_fts_document;
use khive_runtime::engine_config::EngineConfig;
use khive_runtime::{
    EmbedderProvider, KhiveRuntime, Namespace, RuntimeConfig, RuntimeError, RuntimeResult,
    VerbRegistry, VerbRegistryBuilder,
};
use khive_storage::Entity;
use khive_types::SubstrateKind;
use lattice_embed::{EmbedError, EmbeddingModel, EmbeddingService};
use serde_json::{json, Value};
use uuid::Uuid;

const QUERY: &str = "rerankfixture";
const ENGINE: &str = "rerank-fixture";

#[derive(Default)]
struct Calls {
    queries: AtomicUsize,
    documents: AtomicUsize,
    fail: AtomicBool,
}

struct Provider(Arc<Calls>);
struct Service(Arc<Calls>);

#[async_trait]
impl EmbedderProvider for Provider {
    fn name(&self) -> &str {
        ENGINE
    }
    fn dimensions(&self) -> usize {
        2
    }
    async fn build(&self) -> RuntimeResult<Arc<dyn EmbeddingService>> {
        Ok(Arc::new(Service(self.0.clone())))
    }
}

#[async_trait]
impl EmbeddingService for Service {
    async fn embed(&self, _: &[String], _: EmbeddingModel) -> Result<Vec<Vec<f32>>, EmbedError> {
        self.0.documents.fetch_add(1, Ordering::SeqCst);
        Err(EmbedError::Internal("unexpected document embedding".into()))
    }
    async fn embed_query(
        &self,
        texts: &[String],
        _: EmbeddingModel,
    ) -> Result<Vec<Vec<f32>>, EmbedError> {
        self.0.queries.fetch_add(1, Ordering::SeqCst);
        if self.0.fail.load(Ordering::SeqCst) {
            return Err(EmbedError::InferenceFailed("fixture rerank failure".into()));
        }
        Ok(texts.iter().map(|_| vec![1.0, 0.0]).collect())
    }
    fn supports_model(&self, _: EmbeddingModel) -> bool {
        true
    }
    fn name(&self) -> &'static str {
        "search-rerank-fixture"
    }
}

fn fixture(embedding: bool) -> (KhiveRuntime, VerbRegistry, Arc<Calls>) {
    let runtime = KhiveRuntime::new(RuntimeConfig {
        db_path: None,
        packs: vec!["kg".into()],
        actor_id: Some("search-rerank-test".into()),
        engines: Some(if embedding {
            vec![EngineConfig {
                name: ENGINE.into(),
                weight: 1.0,
                dims: Some(2),
            }]
        } else {
            vec![]
        }),
        ..RuntimeConfig::no_embeddings()
    })
    .unwrap();
    let calls = Arc::new(Calls::default());
    if embedding {
        runtime
            .try_register_embedder(Provider(calls.clone()))
            .unwrap();
    }
    let mut builder = VerbRegistryBuilder::new();
    builder.with_actor_id(Some("search-rerank-test".into()));
    builder.register(KgPack::new(runtime.clone()));
    (runtime, builder.build().unwrap(), calls)
}

async fn seed(runtime: &KhiveRuntime, vectors: bool) -> (Uuid, Uuid) {
    let token = runtime.authorize(Namespace::local()).unwrap();
    let lexical = Uuid::from_u128(1);
    let cosine = Uuid::from_u128(2);
    for (id, name, time, vector, keep) in [
        (lexical, QUERY.to_owned(), 2_000_000, vec![0.0, 1.0], false),
        (
            cosine,
            format!("{QUERY} secondary"),
            1_000_000,
            vec![1.0, 0.0],
            true,
        ),
    ] {
        let mut entity = Entity::new("local", "concept", name);
        entity.id = id;
        entity.created_at = time;
        entity.updated_at = time;
        entity.tags = vec![if keep { "keep" } else { "discard" }.into()];
        entity.properties = Some(json!({"keep": keep}));
        runtime
            .entities(&token)
            .unwrap()
            .upsert_entity(entity.clone())
            .await
            .unwrap();
        runtime
            .text(&token)
            .unwrap()
            .upsert_document(entity_fts_document(&entity))
            .await
            .unwrap();
        if vectors {
            runtime
                .vectors_for_model(&token, ENGINE)
                .unwrap()
                .insert(id, SubstrateKind::Entity, "local", "fixture", vec![vector])
                .await
                .unwrap();
        }
    }
    (lexical, cosine)
}

async fn search(registry: &VerbRegistry, extra: Value) -> Value {
    let mut args = json!({"kind":"entity", "query":QUERY, "limit":1});
    args.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    registry.dispatch("search", args).await.unwrap()
}

#[tokio::test]
async fn public_rerank_reorders_before_limit_and_reports_actual_cosine() {
    let (runtime, registry, calls) = fixture(true);
    let (lexical, cosine) = seed(&runtime, true).await;
    let before = search(&registry, json!({})).await;
    assert_eq!(
        before[0]["id"],
        lexical.to_string(),
        "actual lexical/exact-title baseline"
    );
    let baseline_calls = calls.queries.load(Ordering::SeqCst);
    let disabled = search(&registry, json!({"rerank":false})).await;
    assert_eq!(disabled, before);
    assert_eq!(
        calls.queries.load(Ordering::SeqCst) - baseline_calls,
        baseline_calls
    );
    let before_rerank = calls.queries.load(Ordering::SeqCst);
    let reranked = search(&registry, json!({"rerank":true})).await;
    assert_eq!(
        calls.queries.load(Ordering::SeqCst) - before_rerank,
        baseline_calls + 1
    );
    assert_eq!(reranked.as_array().unwrap().len(), 1);
    assert_eq!(reranked[0]["id"], cosine.to_string());
    assert_eq!(reranked[0]["rank_score"], 1.0);
    assert_eq!(reranked[0]["score"], reranked[0]["rank_score"]);
    assert_eq!(reranked[0]["rank_score_kind"], "vector");
    assert_eq!(reranked[0]["signals"]["vector_similarity"], 1.0);
    assert_eq!(calls.documents.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn rank_floor_filters_the_reranked_score_and_time_order_still_wins() {
    let (runtime, registry, _) = fixture(true);
    let (lexical, cosine) = seed(&runtime, true).await;
    let floored = search(
        &registry,
        json!({"rerank":true, "limit":2, "min_rank_score":0.9}),
    )
    .await;
    assert_eq!(floored.as_array().unwrap().len(), 1);
    assert_eq!(floored[0]["id"], cosine.to_string());
    for order in ["created_at", "updated_at"] {
        let recent = search(&registry, json!({"rerank":true, "order_by":order})).await;
        assert_eq!(recent[0]["id"], lexical.to_string());
    }
    let selected = search(
        &registry,
        json!({"rerank":true, "properties":{"keep":true}, "tags":["keep"]}),
    )
    .await;
    assert_eq!(selected[0]["id"], cosine.to_string());
    let older = search(
        &registry,
        json!({"rerank":true, "created_before":"1970-01-01T00:00:01Z"}),
    )
    .await;
    assert_eq!(older[0]["id"], cosine.to_string());
}

#[tokio::test]
async fn absent_or_false_needs_no_embedding_engine_and_missing_vectors_keep_evidence() {
    let (runtime, registry, calls) = fixture(false);
    let (lexical, _) = seed(&runtime, false).await;
    let before = search(&registry, json!({})).await;
    assert_eq!(before[0]["id"], lexical.to_string());
    assert_eq!(search(&registry, json!({"rerank":false})).await, before);
    assert_eq!(calls.queries.load(Ordering::SeqCst), 0);
    assert!(registry
        .dispatch(
            "search",
            json!({"kind":"entity", "query":QUERY, "rerank":true})
        )
        .await
        .is_err());

    let (runtime, registry, _) = fixture(true);
    seed(&runtime, false).await;
    let ordinary = search(&registry, json!({"limit":2})).await;
    let reranked = search(&registry, json!({"rerank":true, "limit":2})).await;
    assert_eq!(
        reranked, ordinary,
        "missing vectors preserve incoming scores and evidence"
    );
}

#[tokio::test]
async fn opt_in_validation_and_embedding_failures_are_not_silent_fallbacks() {
    let (runtime, registry, calls) = fixture(true);
    seed(&runtime, true).await;
    for args in [
        json!({"kind":"note", "query":QUERY, "rerank":true}),
        json!({"kind":"entity", "query":"  ", "rerank":true}),
        json!({"kind":"entity", "query":QUERY, "rerank":"yes"}),
    ] {
        let error = registry.dispatch("search", args).await.unwrap_err();
        assert!(matches!(error, RuntimeError::InvalidInput(_)), "{error}");
    }
    assert_eq!(calls.queries.load(Ordering::SeqCst), 0);
    calls.fail.store(true, Ordering::SeqCst);
    let error = registry
        .dispatch(
            "search",
            json!({"kind":"entity", "query":QUERY, "rerank":true}),
        )
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("fixture rerank failure"),
        "{error}"
    );
}

#[test]
fn registered_boolean_and_shared_candidate_window_preserve_the_disabled_contract() {
    let (_, registry, _) = fixture(false);
    let handler = registry
        .all_verbs()
        .into_iter()
        .find(|verb| verb.name == "search")
        .unwrap();
    let flag = handler
        .params
        .iter()
        .find(|param| param.name == "rerank")
        .unwrap();
    assert_eq!(flag.param_type, "boolean");
    assert!(!flag.required);
    for (limit, expected) in [(0, 0), (1, 50), (10, 500), (100, 500)] {
        let request = ValidatedSearchRequest::from_value(
            json!({"kind":"entity", "query":QUERY, "limit":limit, "rerank":true}),
            &registry,
        )
        .unwrap();
        assert!(request.rerank());
        assert_eq!(request.candidate_limit(), expected);
    }
    let request = ValidatedSearchRequest::from_value(
        json!({"kind":"entity", "query":QUERY, "limit":1}),
        &registry,
    )
    .unwrap();
    assert!(!request.rerank());
    assert_eq!(request.candidate_limit(), 1);
}
