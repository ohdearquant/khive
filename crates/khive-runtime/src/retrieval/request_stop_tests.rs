//! Request-stop boundaries must precede the hybrid search's ordinary-error tolerance.

use std::future::{poll_fn, Future};
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use khive_db::stores::vectors::SqliteVecStore;
use khive_storage::{
    ensure_request_read_active, scope_request_read_cancellation, scope_request_read_deadline,
    Entity, StorageCapability, StorageError, TextDocument, VectorMetadataFilter, VectorStore,
};
use khive_types::SubstrateKind;
use lattice_embed::{EmbedError, EmbeddingModel, EmbeddingService};
use tokio::sync::{watch, Notify};
use uuid::Uuid;

use super::single_engine::{ENTITY_FILTER_CAPABILITIES_DOUBLE, ENTITY_FILTER_STORE_DOUBLE};
use crate::embedder_registry::EmbedderProvider;
use crate::runtime::RuntimeConfig;
use crate::stage_seam::{TextStageDouble, TEXT_STAGE_DOUBLE};
use crate::{KhiveRuntime, NamespaceToken, RuntimeError, RuntimeResult, SearchSource};

#[derive(Clone, Copy)]
enum ProviderMode {
    Success,
    ReadyFailure,
    CancelReadyFailure,
    WaitForRelease,
    LocalTimeout,
}

struct ControlledProvider {
    mode: ProviderMode,
    cancellation: watch::Sender<bool>,
    entered: AtomicUsize,
    returned: AtomicUsize,
    release: Notify,
}

#[async_trait::async_trait]
impl EmbeddingService for ControlledProvider {
    async fn embed(
        &self,
        texts: &[String],
        model: EmbeddingModel,
    ) -> lattice_embed::Result<Vec<Vec<f32>>> {
        self.entered.fetch_add(1, Ordering::SeqCst);
        let reason = match self.mode {
            ProviderMode::Success => {
                let mut vector = vec![0.0; model.dimensions()];
                vector[0] = 1.0;
                self.returned.fetch_add(1, Ordering::SeqCst);
                return Ok(vec![vector; texts.len()]);
            }
            ProviderMode::ReadyFailure => "ordinary-provider-failure",
            ProviderMode::CancelReadyFailure => {
                // Both the provider error and outer cancellation become ready in this poll.
                self.cancellation.send(true).expect("live request receiver");
                "same-poll-provider-failure"
            }
            ProviderMode::WaitForRelease => {
                self.release.notified().await;
                "released-provider-failure"
            }
            ProviderMode::LocalTimeout => {
                tokio::time::timeout(Duration::from_millis(5), std::future::pending::<()>())
                    .await
                    .expect_err("the provider's own shorter timeout expires");
                "local-provider-timeout"
            }
        };
        self.returned.fetch_add(1, Ordering::SeqCst);
        Err(EmbedError::ModelInitialization(reason.into()))
    }

    fn supports_model(&self, _model: EmbeddingModel) -> bool {
        true
    }

    fn name(&self) -> &'static str {
        "request-stop-controlled-provider"
    }
}

struct ProviderRegistration {
    name: String,
    service: Arc<ControlledProvider>,
}

#[async_trait::async_trait]
impl EmbedderProvider for ProviderRegistration {
    fn name(&self) -> &str {
        &self.name
    }

    fn dimensions(&self) -> usize {
        EmbeddingModel::AllMiniLmL6V2.dimensions()
    }

    async fn build(&self) -> RuntimeResult<Arc<dyn EmbeddingService>> {
        Ok(self.service.clone())
    }
}

async fn fixture(
    mode: ProviderMode,
) -> (KhiveRuntime, Arc<ControlledProvider>, watch::Receiver<bool>) {
    let (cancellation, receiver) = watch::channel(false);
    let service = Arc::new(ControlledProvider {
        mode,
        cancellation,
        entered: AtomicUsize::new(0),
        returned: AtomicUsize::new(0),
        release: Notify::new(),
    });
    let model = EmbeddingModel::AllMiniLmL6V2;
    let runtime = KhiveRuntime::new(RuntimeConfig {
        db_path: None,
        embedding_model: Some(model),
        packs: vec!["kg".into()],
        ..RuntimeConfig::no_embeddings()
    })
    .expect("in-memory runtime");
    runtime
        .try_register_embedder(ProviderRegistration {
            name: model.to_string(),
            service: Arc::clone(&service),
        })
        .expect("replace unresolved built-in provider");
    runtime
        .embedder(&model.to_string())
        .await
        .expect("resolve provider outside the stop scope");
    assert_eq!(service.entered.load(Ordering::SeqCst), 0);
    (runtime, service, receiver)
}

fn assert_stopped<T: std::fmt::Debug>(result: RuntimeResult<T>, operation: &str) {
    match &result {
        Err(RuntimeError::Storage(StorageError::Timeout { operation: actual }))
            if actual == operation => {}
        _ => panic!("expected request-stop timeout from {operation}, got {result:?}"),
    }
}

async fn poll_once<F: Future>(future: Pin<&mut F>) -> Poll<F::Output> {
    let mut future = future;
    poll_fn(|cx| Poll::Ready(future.as_mut().poll(cx))).await
}

#[tokio::test]
async fn vector_ready_error_cannot_hide_cancellation_in_the_same_poll() {
    let (runtime, provider, receiver) = fixture(ProviderMode::CancelReadyFailure).await;
    let token = NamespaceToken::local();
    let result = scope_request_read_cancellation(
        receiver,
        runtime.hybrid_vector_stage(&token, "query", None, 4, None, None, true),
    )
    .await;
    assert_eq!(provider.entered.load(Ordering::SeqCst), 1);
    assert_eq!(provider.returned.load(Ordering::SeqCst), 1);
    assert_stopped(result, "hybrid_search.vector");
}

#[tokio::test(start_paused = true)]
async fn inherited_deadline_drops_a_pending_custom_provider_without_waiting_for_it() {
    let (runtime, provider, _receiver) = fixture(ProviderMode::WaitForRelease).await;
    let token = NamespaceToken::local();
    let mut call = Box::pin(scope_request_read_deadline(
        Duration::from_millis(100),
        runtime.hybrid_vector_stage(&token, "query", None, 4, None, None, true),
    ));
    assert!(poll_once(call.as_mut()).await.is_pending());
    assert_eq!(provider.entered.load(Ordering::SeqCst), 1);
    tokio::time::advance(Duration::from_millis(100)).await;
    let stopped = poll_once(call.as_mut()).await;
    // Release even a regressed, still-pending provider before an assertion can panic.
    provider.release.notify_one();
    match stopped {
        Poll::Ready(result) => assert_stopped(result, "hybrid_search.vector"),
        Poll::Pending => {
            panic!("outer deadline was ignored while custom inference remained pending")
        }
    }
    assert_eq!(provider.returned.load(Ordering::SeqCst), 0);
}

#[tokio::test(start_paused = true)]
async fn active_request_still_tolerates_provider_failure_and_a_shorter_local_timeout() {
    for mode in [ProviderMode::ReadyFailure, ProviderMode::LocalTimeout] {
        let (runtime, provider, _receiver) = fixture(mode).await;
        let token = NamespaceToken::local();
        let (hits, error) = scope_request_read_deadline(Duration::from_secs(10), async {
            let result = runtime
                .hybrid_vector_stage(&token, "query", None, 4, None, None, true)
                .await;
            ensure_request_read_active("test.outer-still-active").expect("outer budget remains");
            result
        })
        .await
        .expect("ordinary vector failure remains tolerated");
        assert!(hits.is_empty());
        let expected = match mode {
            ProviderMode::ReadyFailure => "ordinary-provider-failure",
            ProviderMode::LocalTimeout => "local-provider-timeout",
            _ => unreachable!("the control chooses only ordinary failures"),
        };
        assert!(error.expect("degradation evidence").contains(expected));
        assert_eq!(provider.entered.load(Ordering::SeqCst), 1);
        assert_eq!(provider.returned.load(Ordering::SeqCst), 1);
    }
}

async fn searchable_document(runtime: &KhiveRuntime, token: &NamespaceToken, query: &str) -> Uuid {
    let id = Uuid::from_u128(31);
    runtime
        .entities(token)
        .unwrap()
        .upsert_entity(Entity::minimal(id, "local", "document", query, 1, 1))
        .await
        .unwrap();
    runtime
        .text(token)
        .unwrap()
        .upsert_document(TextDocument {
            subject_id: id,
            kind: SubstrateKind::Entity,
            record_kind: Some("document".into()),
            namespace: "local".into(),
            title: Some(query.into()),
            body: query.into(),
            tags: Vec::new(),
            metadata: None,
            updated_at: chrono::Utc::now(),
        })
        .await
        .unwrap();
    id
}

fn assert_vector_unsupported<T: std::fmt::Debug>(result: RuntimeResult<T>) {
    assert!(
        matches!(
            result,
            Err(RuntimeError::Storage(StorageError::Unsupported {
                capability: StorageCapability::Vectors,
                ..
            }))
        ),
        "expected vector capability or authority refusal, got {result:?}"
    );
}

async fn assert_filtered_entrypoints_refuse(
    runtime: &KhiveRuntime,
    token: &NamespaceToken,
    query: &str,
) {
    assert_vector_unsupported(
        runtime
            .hybrid_search(token, query, None, 1, Some("document"), None, &[], None)
            .await,
    );
    assert_vector_unsupported(
        runtime
            .hybrid_search_each_kind(token, query, None, 1, &["document"])
            .await,
    );
    assert_vector_unsupported(
        runtime
            .hybrid_search_outcome(token, query, 1, Some("document"), None, &[], None)
            .await,
    );
}

#[tokio::test]
async fn generic_filtering_cannot_enable_entity_eligibility_or_mask_its_refusal() {
    let (runtime, provider, _receiver) = fixture(ProviderMode::ReadyFailure).await;
    let token = NamespaceToken::local();
    let query = "authoritative eligibility nonce";
    let id = searchable_document(&runtime, &token, query).await;
    let baseline = runtime
        .hybrid_search_outcome(&token, query, 1, None, None, &[], None)
        .await
        .unwrap();
    assert_eq!(baseline.hits[0].entity_id, id);
    assert!(baseline.vector_error.is_some());
    let mut capabilities = runtime.vectors(&token).unwrap().capabilities().clone();
    capabilities.supports_filter = true;
    capabilities.supports_entity_filter = false;
    ENTITY_FILTER_CAPABILITIES_DOUBLE
        .scope(capabilities, async {
            assert_filtered_entrypoints_refuse(&runtime, &token, query).await;
            for filter in [
                VectorMetadataFilter {
                    namespaces: vec!["local".into()],
                    ..VectorMetadataFilter::default()
                },
                VectorMetadataFilter {
                    kinds: vec![SubstrateKind::Entity],
                    ..VectorMetadataFilter::default()
                },
            ] {
                assert_vector_unsupported(
                    runtime
                        .hybrid_vector_stage(&token, query, None, 1, Some(filter), None, true)
                        .await,
                );
            }
        })
        .await;
    // Only the unfiltered control should have reached the failing provider.
    assert_eq!(provider.entered.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn entity_capability_without_its_bound_authority_still_refuses() {
    let (runtime, _provider, _receiver) = fixture(ProviderMode::Success).await;
    let token = NamespaceToken::local();
    let query = "actual unbound route nonce";
    let id = searchable_document(&runtime, &token, query).await;
    let baseline = runtime
        .hybrid_search_outcome(&token, query, 1, Some("document"), None, &[], None)
        .await
        .unwrap();
    assert_eq!(baseline.hits[0].entity_id, id);
    assert!(baseline.vector_error.is_none());
    let model = EmbeddingModel::AllMiniLmL6V2;
    let unbound = SqliteVecStore::new(
        runtime.backend().pool_arc(),
        false,
        "all_minilm_l6_v2".into(),
        model.to_string(),
        model.dimensions(),
        "local".into(),
    )
    .expect("a direct store constructor can omit entity authority");
    assert!(unbound.capabilities().supports_entity_filter);
    ENTITY_FILTER_STORE_DOUBLE
        .scope(Arc::new(unbound), async {
            assert_filtered_entrypoints_refuse(&runtime, &token, query).await;
        })
        .await;
}

#[tokio::test]
async fn filtered_local_provider_timeout_degrades_only_the_outcome_entrypoint() {
    let (runtime, _provider, _receiver) = fixture(ProviderMode::LocalTimeout).await;
    let token = NamespaceToken::local();
    let query = "local vector timeout nonce";
    let id = searchable_document(&runtime, &token, query).await;
    let ordinary = runtime
        .hybrid_search(&token, query, None, 1, Some("document"), None, &[], None)
        .await;
    let per_kind = runtime
        .hybrid_search_each_kind(&token, query, None, 1, &["document"])
        .await;
    for error in [ordinary.unwrap_err(), per_kind.unwrap_err()] {
        assert!(matches!(
            error,
            RuntimeError::Embedding(EmbedError::ModelInitialization(reason))
                if reason == "local-provider-timeout"
        ));
    }
    let outcome = runtime
        .hybrid_search_outcome(&token, query, 1, Some("document"), None, &[], None)
        .await
        .unwrap();
    assert_eq!(outcome.hits.len(), 1);
    assert_eq!(outcome.hits[0].entity_id, id);
    assert!(matches!(outcome.hits[0].source, SearchSource::Text));
    assert!(outcome
        .vector_error
        .unwrap()
        .contains("local-provider-timeout"));
}

#[tokio::test]
async fn public_hybrid_boundary_catches_a_late_ready_text_stop_after_vector_completion() {
    for text_errors in [false, true] {
        let (runtime, provider, receiver) = fixture(ProviderMode::ReadyFailure).await;
        let token = NamespaceToken::local();
        runtime
            .text(&token)
            .expect("warm text capability before stop scope");
        let observed = Arc::clone(&provider);
        let text: TextStageDouble = Arc::new(move || {
            let provider = Arc::clone(&observed);
            Box::pin(async move {
                // The ready vector failure completes during this deliberate first Pending.
                tokio::task::yield_now().await;
                assert_eq!(provider.returned.load(Ordering::SeqCst), 1);
                provider
                    .cancellation
                    .send(true)
                    .expect("live request receiver");
                if text_errors {
                    Err(StorageError::Timeout {
                        operation: "local-text-error".into(),
                    })
                } else {
                    Ok(Vec::new())
                }
            })
        });
        let result = scope_request_read_cancellation(
            receiver,
            TEXT_STAGE_DOUBLE.scope(
                text,
                runtime.hybrid_search_outcome(&token, "query", 1, None, None, &[], None),
            ),
        )
        .await;
        assert_eq!(provider.returned.load(Ordering::SeqCst), 1);
        assert_stopped(result, "hybrid_search");
    }
}

#[tokio::test]
async fn an_already_stopped_request_cannot_succeed_through_a_skipped_vector_stage() {
    let runtime = KhiveRuntime::memory().expect("in-memory runtime without embedding");
    let token = NamespaceToken::local();
    let (cancel, receiver) = watch::channel(true);
    let result = scope_request_read_cancellation(
        receiver,
        runtime.hybrid_vector_stage(&token, "query", None, 4, None, None, true),
    )
    .await;
    assert_stopped(result, "hybrid_search.vector");
    drop(cancel);
}
