use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use khive_runtime::{
    EmbedderProvider, KhiveRuntime, Namespace, NamespaceToken, RuntimeConfig, RuntimeError,
    RuntimeResult, SearchHit, SearchSource,
};
use khive_storage::{Entity, TextDocument};
use khive_types::SubstrateKind;
use lattice_embed::{EmbedError, EmbeddingModel, EmbeddingService};
use uuid::Uuid;

const QUERY: &str = "vector eligibility search nonce";
const FAILING_QUERY: &str = "filtered embedding failure marker";
const MODEL: EmbeddingModel = EmbeddingModel::AllMiniLmL6V2;

struct CountingQueryEmbedder(Arc<AtomicUsize>);

#[async_trait]
impl EmbedderProvider for CountingQueryEmbedder {
    fn name(&self) -> &str {
        "all-minilm-l6-v2"
    }

    fn dimensions(&self) -> usize {
        MODEL.dimensions()
    }

    async fn build(&self) -> RuntimeResult<Arc<dyn EmbeddingService>> {
        Ok(Arc::new(CountingQueryEmbedder(Arc::clone(&self.0))))
    }
}

#[async_trait]
impl EmbeddingService for CountingQueryEmbedder {
    async fn embed(
        &self,
        texts: &[String],
        _: EmbeddingModel,
    ) -> Result<Vec<Vec<f32>>, EmbedError> {
        self.0.fetch_add(texts.len(), Ordering::SeqCst);
        if texts.iter().any(|text| text.contains(FAILING_QUERY)) {
            return Err(EmbedError::InferenceFailed(
                "entity filter fixture embedder failure".into(),
            ));
        }
        Ok(texts.iter().map(|_| vector(1.0, 0.0)).collect())
    }

    fn supports_model(&self, _: EmbeddingModel) -> bool {
        true
    }

    fn name(&self) -> &'static str {
        "counting-entity-query"
    }
}

fn vector(x: f32, y: f32) -> Vec<f32> {
    let mut vector = vec![0.0; MODEL.dimensions()];
    vector[0] = x;
    vector[1] = y;
    vector
}

async fn fixture() -> (KhiveRuntime, NamespaceToken, Arc<AtomicUsize>) {
    let runtime = KhiveRuntime::new(RuntimeConfig {
        db_path: None,
        actor_id: None,
        packs: vec![],
        default_namespace: Namespace::local(),
        embedding_model: Some(MODEL),
        ..RuntimeConfig::no_embeddings()
    })
    .expect("pathless vector fixture");
    let embeds = Arc::new(AtomicUsize::new(0));
    runtime
        .try_register_embedder(CountingQueryEmbedder(Arc::clone(&embeds)))
        .expect("install the fixture embedder before resolving a model");
    let token = runtime.authorize(Namespace::local()).unwrap();
    let entities = runtime.entities(&token).unwrap();
    let vectors = runtime.vectors(&token).unwrap();
    let mut rows = vec![
        (1, "concept", Some("rare"), "content", vector(0.8, 0.6)),
        (2, "document", Some("ordinary"), "content", vector(0.6, 0.8)),
        (
            3,
            "document",
            Some("rare"),
            "knowledge.atom",
            vector(1.0, 0.0),
        ),
    ];
    rows.extend((100..112).map(|id| (id, "concept", None, "content", vector(1.0, 0.0))));
    for (id, kind, entity_type, field, embedding) in rows {
        let id = Uuid::from_u128(id);
        entities
            .upsert_entity(
                Entity::minimal(id, "local", kind, format!("candidate {id}"), 1, 1)
                    .with_entity_type(entity_type),
            )
            .await
            .unwrap();
        vectors
            .insert(id, SubstrateKind::Entity, "local", field, vec![embedding])
            .await
            .unwrap();
    }
    (runtime, token, embeds)
}

fn ids(hits: &[SearchHit]) -> Vec<Uuid> {
    assert!(hits
        .iter()
        .all(|hit| matches!(hit.source, SearchSource::Vector)));
    hits.iter().map(|hit| hit.entity_id).collect()
}

#[tokio::test]
async fn kind_and_type_each_restrict_the_native_candidate_window() {
    let (runtime, token, embeds) = fixture().await;
    let query = vector(1.0, 0.0);
    let unfiltered = runtime
        .hybrid_search(&token, QUERY, Some(query.clone()), 1, None, None, &[], None)
        .await
        .unwrap();
    assert_eq!(ids(&unfiltered), [Uuid::from_u128(100)]);
    for (kind, entity_type, expected) in [(Some("document"), None, 2), (None, Some("rare"), 1)] {
        let hits = runtime
            .hybrid_search(
                &token,
                QUERY,
                Some(query.clone()),
                1,
                kind,
                entity_type,
                &[],
                None,
            )
            .await
            .unwrap();
        assert_eq!(ids(&hits), [Uuid::from_u128(expected)]);
    }
    assert!(runtime
        .hybrid_search(
            &token,
            QUERY,
            Some(query),
            1,
            Some("document"),
            Some("rare"),
            &[],
            None
        )
        .await
        .unwrap()
        .is_empty());
    assert_eq!(embeds.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn per_kind_native_windows_match_independent_queries_with_one_embedding() {
    let (runtime, token, embeds) = fixture().await;
    let kinds = ["concept", "document"];
    let mut independent = Vec::new();
    for kind in kinds {
        let hits = runtime
            .hybrid_search(
                &token,
                QUERY,
                Some(vector(1.0, 0.0)),
                1,
                Some(kind),
                None,
                &[],
                None,
            )
            .await
            .unwrap();
        independent.push(ids(&hits));
    }
    assert_eq!(
        independent,
        [vec![Uuid::from_u128(100)], vec![Uuid::from_u128(2)]]
    );
    let per_kind = runtime
        .hybrid_search_each_kind(&token, QUERY, None, 1, &kinds)
        .await
        .unwrap();
    let per_kind: Vec<_> = per_kind.iter().map(|hits| ids(hits)).collect();
    assert_eq!(per_kind, independent);
    assert_eq!(embeds.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn only_outcome_search_retains_lexical_hits_after_a_filtered_embedding_failure() {
    let (runtime, token, _) = fixture().await;
    assert!(
        runtime
            .vectors(&token)
            .unwrap()
            .capabilities()
            .supports_entity_filter
    );
    let id = Uuid::from_u128(2);
    runtime
        .text(&token)
        .unwrap()
        .upsert_document(TextDocument {
            subject_id: id,
            kind: SubstrateKind::Entity,
            record_kind: Some("document".into()),
            namespace: "local".into(),
            title: Some(FAILING_QUERY.into()),
            body: FAILING_QUERY.into(),
            tags: Vec::new(),
            metadata: None,
            updated_at: chrono::Utc::now(),
        })
        .await
        .unwrap();

    let ordinary = runtime
        .hybrid_search(
            &token,
            FAILING_QUERY,
            None,
            1,
            Some("document"),
            None,
            &[],
            None,
        )
        .await;
    let per_kind = runtime
        .hybrid_search_each_kind(&token, FAILING_QUERY, None, 1, &["document"])
        .await;
    for error in [ordinary.unwrap_err(), per_kind.unwrap_err()] {
        assert!(matches!(
            error,
            RuntimeError::Embedding(EmbedError::InferenceFailed(_))
        ));
    }

    let outcome = runtime
        .hybrid_search_outcome(&token, FAILING_QUERY, 1, Some("document"), None, &[], None)
        .await
        .unwrap();
    assert!(outcome
        .vector_error
        .as_deref()
        .is_some_and(|error| error.contains("entity filter fixture embedder failure")));
    assert_eq!(outcome.hits.len(), 1);
    assert_eq!(outcome.hits[0].entity_id, id);
    assert!(matches!(outcome.hits[0].source, SearchSource::Text));
}
