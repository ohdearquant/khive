//! Fresh runtime assembly shares model instances without sharing storage.

use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

use async_trait::async_trait;
use khive_db::StorageBackend;
use khive_runtime::{
    BackendId, EmbedderProvider, EngineConfig, KhiveRuntime, NamedVectorIdentity, Namespace,
    RuntimeConfig, RuntimeError, RuntimeResult,
};
use khive_types::SubstrateKind;
use lattice_embed::{EmbeddingModel, EmbeddingService};
use uuid::Uuid;

const MODEL: &str = "all-minilm-l6-v2";

struct CountingProvider(Arc<AtomicUsize>);
struct Service;

#[async_trait]
impl EmbedderProvider for CountingProvider {
    fn name(&self) -> &str {
        MODEL
    }
    fn dimensions(&self) -> usize {
        384
    }
    async fn build(&self) -> RuntimeResult<Arc<dyn EmbeddingService>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(Arc::new(Service))
    }
}

#[async_trait]
impl EmbeddingService for Service {
    async fn embed(
        &self,
        texts: &[String],
        _: EmbeddingModel,
    ) -> lattice_embed::Result<Vec<Vec<f32>>> {
        Ok(texts.iter().map(|_| vec![1.0; 384]).collect())
    }
    fn supports_model(&self, _: EmbeddingModel) -> bool {
        true
    }
    fn name(&self) -> &'static str {
        "shared-project-test"
    }
}

fn backend() -> Arc<StorageBackend> {
    let backend = Arc::new(StorageBackend::memory().unwrap());
    backend.prepare_core_schema().unwrap();
    backend
}

fn main_runtime() -> (KhiveRuntime, Arc<AtomicUsize>) {
    let main = KhiveRuntime::try_from_backend(
        backend(),
        RuntimeConfig {
            embedding_model: Some(EmbeddingModel::AllMiniLmL6V2),
            ..RuntimeConfig::no_embeddings()
        },
    )
    .unwrap();
    let builds = Arc::new(AtomicUsize::new(0));
    main.try_register_embedder(CountingProvider(builds.clone()))
        .unwrap();
    (main, builds)
}

fn project(main: &KhiveRuntime, name: &str) -> KhiveRuntime {
    let mut config = main.config().clone();
    config.backend_id = BackendId::parse(format!("project:{name}")).unwrap();
    let backend = backend();
    KhiveRuntime::try_from_backend_with_shared_embedders(backend.clone(), config, main)
        .unwrap()
        .with_core_backend(backend)
}

#[tokio::test]
async fn fresh_and_loaded_models_are_one_instance_across_three_runtimes() {
    for warm in [false, true] {
        let (main, builds) = main_runtime();
        let warmed = if warm {
            Some(main.embedder(MODEL).await.unwrap())
        } else {
            None
        };
        let first = project(&main, "first");
        let second = project(&main, "second");
        assert_eq!(builds.load(Ordering::SeqCst), usize::from(warm));
        let (main_service, first_service, second_service) = tokio::join!(
            main.embedder(MODEL),
            first.embedder(MODEL),
            second.embedder(MODEL)
        );
        let main_service = main_service.unwrap();
        assert!(Arc::ptr_eq(&main_service, &first_service.unwrap()));
        assert!(Arc::ptr_eq(&main_service, &second_service.unwrap()));
        if let Some(warmed) = warmed {
            assert!(Arc::ptr_eq(&main_service, &warmed));
        }
        for runtime in [&first, &second] {
            assert_eq!(
                runtime.default_embedder_name(),
                main.default_embedder_name()
            );
            assert_eq!(
                runtime.registered_embedding_model_names(),
                main.registered_embedding_model_names()
            );
            assert!(Arc::ptr_eq(
                &main_service,
                &runtime.core().embedder(MODEL).await.unwrap()
            ));
        }
        assert_eq!(builds.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn shared_models_keep_regular_and_named_vector_stores_in_each_backend() {
    let (main, _) = main_runtime();
    let first = project(&main, "first");
    let second = project(&main, "second");
    let runtimes = [main.core(), first.core(), second.core()];
    let ids = [Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4()];
    let identity = NamedVectorIdentity::new("shared_model_probe", "probe-model", 4).unwrap();
    let mut regular = Vec::new();
    let mut named = Vec::new();
    for (runtime, id) in runtimes.iter().zip(ids) {
        let token = runtime.authorize(Namespace::local()).unwrap();
        let vectors = runtime.vectors_for_model(&token, MODEL).unwrap();
        vectors
            .insert(
                id,
                SubstrateKind::Entity,
                "local",
                "body",
                vec![vec![1.0; 384]],
            )
            .await
            .unwrap();
        regular.push(vectors);
        let vectors = runtime
            .vectors_for_named_identity(&token, &identity)
            .await
            .unwrap();
        vectors
            .insert(
                id,
                SubstrateKind::Entity,
                "local",
                "probe",
                vec![vec![1.0; 4]],
            )
            .await
            .unwrap();
        named.push(vectors);
    }
    for index in 0..3 {
        assert_eq!(regular[index].count().await.unwrap(), 1);
        assert_eq!(named[index].count().await.unwrap(), 1);
        for (store, dimensions) in [(&regular[index], 384), (&named[index], 4)] {
            let hits = store
                .score_candidates(&vec![1.0; dimensions], &ids, Some(SubstrateKind::Entity))
                .await
                .unwrap();
            assert_eq!(
                hits.iter().map(|hit| hit.subject_id).collect::<Vec<_>>(),
                vec![ids[index]]
            );
        }
    }
    assert!(!Arc::ptr_eq(&named[0], &named[1]));
    assert!(!Arc::ptr_eq(&named[1], &named[2]));
    assert!(std::ptr::eq(first.backend(), first.core().backend()));
    assert!(std::ptr::eq(second.backend(), second.core().backend()));
    assert!(!std::ptr::eq(main.backend(), first.backend()));
}

#[test]
fn shared_construction_refuses_different_prepared_embedding_configuration() {
    let (main, builds) = main_runtime();
    for mismatch in ["disabled", "primary", "additional"] {
        let mut config = main.config().clone();
        match mismatch {
            "disabled" => config.disable_embedding_models(),
            "primary" => config.engines.as_mut().unwrap()[0].name = "embeddinggemma-2".into(),
            "additional" => config.engines.as_mut().unwrap().push(EngineConfig {
                name: "embeddinggemma-2".into(),
                weight: 1.0,
                dims: None,
            }),
            _ => unreachable!(),
        }
        config
            .prepare_engines()
            .expect("each mismatch is valid engine configuration");
        let error = KhiveRuntime::try_from_backend_with_shared_embedders(backend(), config, &main)
            .err()
            .expect("different configuration cannot borrow the source registry");
        assert!(
            matches!(error, RuntimeError::InvalidInput(ref message) if message.contains("same prepared embedding configuration")),
            "{mismatch}: {error}"
        );
    }
    assert_eq!(builds.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn ordinary_disabled_runtime_does_not_inherit_the_source_models() {
    let (main, builds) = main_runtime();
    let mut config = main.config().clone();
    config.disable_embedding_models();
    let disabled = KhiveRuntime::try_from_backend(backend(), config).unwrap();
    assert!(disabled.registered_embedding_model_names().is_empty());
    assert_eq!(disabled.default_embedder_name(), "");
    assert!(matches!(
        disabled.embedder(MODEL).await,
        Err(RuntimeError::UnknownModel(_))
    ));
    assert_eq!(builds.load(Ordering::SeqCst), 0);
    assert!(main.embedder(MODEL).await.is_ok());
    assert_eq!(builds.load(Ordering::SeqCst), 1);
}

#[test]
fn shared_construction_keeps_reduced_index_validation() {
    let config = RuntimeConfig {
        engines: Some(vec![EngineConfig {
            name: "embeddinggemma-2".into(),
            weight: 1.0,
            dims: Some(256),
        }]),
        ..RuntimeConfig::no_embeddings()
    };
    let main = KhiveRuntime::try_from_backend(backend(), config).unwrap();
    let destination = backend();
    destination
        .vectors("embeddinggemma_2_256", "embeddinggemma-2@256", 128)
        .unwrap();
    let normal = KhiveRuntime::try_from_backend(destination.clone(), main.config().clone())
        .err()
        .expect("ordinary constructor rejects the wrong index width");
    let shared = KhiveRuntime::try_from_backend_with_shared_embedders(
        destination,
        main.config().clone(),
        &main,
    )
    .err()
    .expect("shared constructor retains the same index validation");
    assert_eq!(shared.to_string(), normal.to_string());
    assert!(
        shared.to_string().contains("embeddinggemma_2_256"),
        "{shared}"
    );
}
