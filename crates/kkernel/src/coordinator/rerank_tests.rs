use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc,
};

use async_trait::async_trait;
use khive_mcp::coordinator::CoordinatorService;
use khive_pack_kg::{handlers::ValidatedSearchRequest, KgPack};
use khive_runtime::curation::entity_fts_document;
use khive_runtime::engine_config::EngineConfig;
use khive_runtime::{
    BackendId, EmbedderProvider, KhiveRuntime, Namespace, RankScoreKind, RuntimeConfig,
    RuntimeResult, VerbRegistry, VerbRegistryBuilder,
};
use khive_storage::Entity;
use khive_types::SubstrateKind;
use lattice_embed::{EmbedError, EmbeddingModel, EmbeddingService};
use serde_json::{json, Value};
use uuid::Uuid;

use super::{BackendRegistry, SubstrateCoordinator, SubstrateCoordinatorService};

const QUERY: &str = "coordinatorrerank";
const ENGINE: &str = "coordinator-rerank-fixture";

#[derive(Default)]
struct Calls {
    queries: AtomicUsize,
    fail: AtomicBool,
}
struct Provider(String, Arc<Calls>);
struct Service(Arc<Calls>);

#[async_trait]
impl EmbedderProvider for Provider {
    fn name(&self) -> &str {
        &self.0
    }
    fn dimensions(&self) -> usize {
        2
    }
    async fn build(&self) -> RuntimeResult<Arc<dyn EmbeddingService>> {
        Ok(Arc::new(Service(self.1.clone())))
    }
}

#[async_trait]
impl EmbeddingService for Service {
    async fn embed(&self, _: &[String], _: EmbeddingModel) -> Result<Vec<Vec<f32>>, EmbedError> {
        Err(EmbedError::Internal("unexpected document embedding".into()))
    }
    async fn embed_query(
        &self,
        texts: &[String],
        _: EmbeddingModel,
    ) -> Result<Vec<Vec<f32>>, EmbedError> {
        self.0.queries.fetch_add(1, Ordering::SeqCst);
        if self.0.fail.load(Ordering::SeqCst) {
            return Err(EmbedError::InferenceFailed(
                "coordinator rerank failure".into(),
            ));
        }
        Ok(texts.iter().map(|_| vec![1.0, 0.0]).collect())
    }
    fn supports_model(&self, _: EmbeddingModel) -> bool {
        true
    }
    fn name(&self) -> &'static str {
        "coordinator-rerank-fixture"
    }
}

fn fixture(engine: Option<&str>) -> (Arc<KhiveRuntime>, VerbRegistry, Arc<Calls>) {
    let runtime = Arc::new(
        KhiveRuntime::new(RuntimeConfig {
            db_path: None,
            packs: vec!["kg".into()],
            actor_id: Some("coordinator-rerank-test".into()),
            engines: Some(
                engine
                    .map(|name| {
                        vec![EngineConfig {
                            name: name.into(),
                            weight: 1.0,
                            dims: Some(2),
                        }]
                    })
                    .unwrap_or_default(),
            ),
            ..RuntimeConfig::no_embeddings()
        })
        .unwrap(),
    );
    let calls = Arc::new(Calls::default());
    if let Some(engine) = engine {
        runtime
            .try_register_embedder(Provider(engine.into(), calls.clone()))
            .unwrap();
    }
    let mut builder = VerbRegistryBuilder::new();
    builder.with_actor_id(Some("coordinator-rerank-test".into()));
    builder.register(KgPack::new((*runtime).clone()));
    (runtime, builder.build().unwrap(), calls)
}

async fn seed(runtime: &KhiveRuntime, id: u128, best_cosine: bool) -> Uuid {
    let token = runtime.authorize(Namespace::local()).unwrap();
    let id = Uuid::from_u128(id);
    let name = if best_cosine {
        format!("{QUERY} secondary")
    } else {
        QUERY.into()
    };
    let mut entity = Entity::new("local", "concept", name);
    entity.id = id;
    entity.created_at = if best_cosine { 1_000_000 } else { 2_000_000 };
    entity.updated_at = entity.created_at;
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
    if !runtime.default_embedder_name().is_empty() {
        let vector = if best_cosine {
            vec![1.0, 0.0]
        } else {
            vec![0.0, 1.0]
        };
        runtime
            .vectors_for_model(&token, runtime.default_embedder_name())
            .unwrap()
            .insert(id, SubstrateKind::Entity, "local", "fixture", vec![vector])
            .await
            .unwrap();
    }
    id
}

fn coordinator(a: Arc<KhiveRuntime>, b: Arc<KhiveRuntime>) -> SubstrateCoordinator {
    let mut backends = BackendRegistry::new();
    assert!(backends.register(BackendId::main(), a));
    assert!(backends.register(BackendId::parse("project-rerank").unwrap(), b));
    SubstrateCoordinator::new(backends)
}

fn args(extra: Value) -> Value {
    let mut args = json!({"kind":"entity","query":QUERY,"limit":1});
    args.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    args
}

#[tokio::test]
async fn real_scoped_service_reranks_after_backend_fusion_before_floor_and_cut() {
    let (a, registry, _) = fixture(Some(ENGINE));
    let (b, _, _) = fixture(Some(ENGINE));
    let lexical = seed(&a, 1, false).await;
    let cosine = seed(&b, 2, true).await;
    let token = a.authorize(Namespace::local()).unwrap();
    let service = SubstrateCoordinatorService::new(coordinator(a, b));
    for (extra, expected) in [
        (json!({}), lexical),
        (json!({"rerank":false}), lexical),
        (json!({"rerank":true}), cosine),
        (json!({"rerank":true,"min_rank_score":0.9}), cosine),
        (json!({"rerank":true,"order_by":"updated_at"}), lexical),
        (
            json!({"rerank":true,"created_before":"1970-01-01T00:00:01Z"}),
            cosine,
        ),
    ] {
        let args = args(extra);
        let request = ValidatedSearchRequest::from_value(args.clone(), &registry).unwrap();
        let reply = service
            .fan_out_search_scoped(&request, &token, &args, &[])
            .await
            .unwrap();
        assert!(!reply.partial);
        assert_eq!(reply.per_backend.len(), 2);
        assert_eq!(reply.entity_hits.len(), 1);
        assert_eq!(reply.entity_hits[0].entity_id, expected, "{args}");
        if request.rerank() {
            assert_eq!(reply.entity_hits[0].rank_score_kind, RankScoreKind::Vector);
            assert_eq!(
                reply.entity_hits[0].score.to_f64(),
                if expected == cosine { 1.0 } else { 0.0 }
            );
        }
    }
}

#[tokio::test]
async fn one_backend_coordinator_matches_real_kg_dispatch() {
    let (runtime, registry, _) = fixture(Some(ENGINE));
    seed(&runtime, 1, false).await;
    seed(&runtime, 2, true).await;
    let mut backends = BackendRegistry::new();
    backends.register(BackendId::main(), runtime);
    let coordinator = SubstrateCoordinator::new(backends);
    let args = args(json!({"rerank":true,"min_rank_score":0.9}));
    let request = ValidatedSearchRequest::from_value(args.clone(), &registry).unwrap();
    let direct = registry.dispatch("search", args).await.unwrap();
    let (hits, notes, _) = coordinator
        .fan_out_search(&request, &Namespace::local())
        .await
        .unwrap();
    assert!(notes.is_empty());
    assert_eq!(hits.len(), 1);
    assert_eq!(direct[0]["id"], hits[0].entity_id.to_string());
    assert_eq!(direct[0]["rank_score"], hits[0].score.to_f64());
}

#[tokio::test]
async fn disabled_rerank_preserves_no_engine_topologies() {
    let (a, registry, ca) = fixture(None);
    let (b, _, cb) = fixture(None);
    seed(&a, 1, false).await;
    seed(&b, 2, true).await;
    let coordinator = coordinator(a, b);
    let mut before = None;
    for extra in [json!({}), json!({"rerank":false})] {
        let request = ValidatedSearchRequest::from_value(args(extra), &registry).unwrap();
        let (hits, _, _) = coordinator
            .fan_out_search(&request, &Namespace::local())
            .await
            .unwrap();
        let ids: Vec<_> = hits.iter().map(|hit| hit.entity_id).collect();
        if let Some(expected) = &before {
            assert_eq!(&ids, expected);
        } else {
            before = Some(ids);
        }
    }
    assert_eq!(
        ca.queries.load(Ordering::SeqCst) + cb.queries.load(Ordering::SeqCst),
        0
    );
}

#[tokio::test]
async fn mixed_default_spaces_refuse_instead_of_comparing_unrelated_cosines() {
    let (a, registry, ca) = fixture(Some(ENGINE));
    let (b, _, cb) = fixture(Some("other-vector-space"));
    seed(&a, 1, false).await;
    seed(&b, 2, true).await;
    let coordinator = coordinator(a, b);
    let request =
        ValidatedSearchRequest::from_value(args(json!({"rerank":true})), &registry).unwrap();
    let error = coordinator
        .fan_out_search(&request, &Namespace::local())
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("same default embedding engine"),
        "{error}"
    );
    assert_eq!(ca.queries.load(Ordering::SeqCst), 0);
    assert_eq!(cb.queries.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn rerank_provider_failure_propagates_instead_of_returning_an_unreranked_page() {
    let (a, registry, _) = fixture(Some(ENGINE));
    let (b, _, calls) = fixture(Some(ENGINE));
    seed(&a, 1, false).await;
    seed(&b, 2, true).await;
    calls.fail.store(true, Ordering::SeqCst);
    let coordinator = coordinator(a, b);
    let request =
        ValidatedSearchRequest::from_value(args(json!({"rerank":true})), &registry).unwrap();
    let error = coordinator
        .fan_out_search(&request, &Namespace::local())
        .await
        .unwrap_err();
    let mut chain = vec![error.to_string()];
    let mut cause = std::error::Error::source(&error);
    while let Some(source) = cause {
        chain.push(source.to_string());
        cause = source.source();
    }
    assert!(
        chain
            .iter()
            .any(|message| message.contains("coordinator rerank failure")),
        "{chain:#?}"
    );
}
