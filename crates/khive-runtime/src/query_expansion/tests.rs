use std::sync::atomic::{AtomicUsize, Ordering};

use khive_db::StorageBackend;
use tokio::sync::Notify;

use super::*;
use crate::RuntimeConfig;

fn policy() -> QueryExpansionPolicy {
    QueryExpansionPolicy {
        generator: QueryExpanderIdentity {
            id: "bounded-test".into(),
            revision: "fixture-1".into(),
            identity_fingerprint: "f".repeat(64),
        },
        limits: Box::new(ExpansionLimits {
            cache_bytes: 2_048,
            cache_entries: 2,
            cache_ttl_seconds: 5,
            child_deadline_ms: 100,
            extra_ann_calls: 2,
            extra_ann_raw_candidates: 4,
            extra_embedding_calls: 3,
            extra_fts_calls: 3,
            extra_fts_rows: 12,
            extra_namespace_backend_calls: 4,
            extra_row_hydrations: 4,
            max_fused_candidates: 4,
            max_generated_bytes: 128,
            max_generated_variants: 2,
            max_inflight: 1,
            max_output_tokens: 64,
            max_variant_bytes: 64,
            return_reserve_ms: 10,
        }),
    }
}

fn runtime(expansion: Option<QueryExpansionPolicy>) -> KhiveRuntime {
    let config = RuntimeConfig {
        query_expansion: expansion,
        ..RuntimeConfig::no_embeddings()
    };
    KhiveRuntime::from_backend(Arc::new(StorageBackend::memory().unwrap()), config)
}

#[derive(Default)]
struct ProviderFixture {
    calls: AtomicUsize,
    inputs: Mutex<Vec<Vec<u8>>>,
    started: Notify,
    release: Notify,
    blocked: bool,
}

#[async_trait]
impl QueryExpander for ProviderFixture {
    async fn generate(
        &self,
        input: &[u8],
        _deadline: Instant,
        _cancelled: CancellationToken,
        _limits: &ExpansionLimits,
    ) -> RuntimeResult<Vec<String>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.inputs.lock().unwrap().push(input.to_vec());
        self.started.notify_one();
        if self.blocked {
            self.release.notified().await;
        }
        Ok(vec!["fixture expansion".into()])
    }
}

fn register(
    runtime: &KhiveRuntime,
    identity: QueryExpanderIdentity,
    seed: ExpansionSeedPolicy,
    provider: Arc<ProviderFixture>,
) -> RuntimeResult<()> {
    let provider: Arc<dyn QueryExpander> = provider;
    runtime.register_query_expander(identity, seed, move |_, _| {
        let provider = provider.clone();
        async move { Ok(provider) }
    })
}

async fn query(
    runtime: &KhiveRuntime,
    input: &str,
    parent_deadline: Option<Instant>,
) -> Result<Option<usize>, ExpansionParentStop> {
    runtime
        .with_query_expansion(
            QueryExpansionRequest {
                original_query: input,
                parent_deadline,
                parent_cancel: CancellationToken::new(),
            },
            |scope| async move { Some(scope.variants.variants().len()) },
        )
        .await
}

#[tokio::test]
async fn disabled_and_unmatched_identity_never_initialize_provider() {
    let policy = policy();
    for configured in [None, Some(policy.clone())] {
        let runtime = runtime(configured);
        let mut different = policy.generator.clone();
        different.revision.push_str("-other");
        let calls = Arc::new(AtomicUsize::new(0));
        let factory_calls = calls.clone();
        runtime
            .register_query_expander(different, ExpansionSeedPolicy::Recorded, move |_, _| {
                factory_calls.fetch_add(1, Ordering::SeqCst);
                async { panic!("disabled or unmatched provider must stay lazy") }
            })
            .unwrap();
        assert_eq!(query(&runtime, "original", None).await, Ok(None));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test(start_paused = true)]
async fn blocked_provider_leaves_frozen_result_at_child_deadline() {
    let policy = policy();
    let runtime = runtime(Some(policy.clone()));
    let provider = Arc::new(ProviderFixture {
        blocked: true,
        ..ProviderFixture::default()
    });
    register(
        &runtime,
        policy.generator,
        ExpansionSeedPolicy::Recorded,
        provider.clone(),
    )
    .unwrap();
    let started = Instant::now();
    let waiter = tokio::spawn({
        let runtime = runtime.clone();
        async move {
            query(
                &runtime,
                "original",
                Some(started + Duration::from_millis(45)),
            )
            .await
        }
    });
    provider.started.notified().await;
    // A separate virtual deadline makes an accidentally joined provider fail,
    // rather than leaving the test blocked waiting for the provider barrier.
    assert_eq!(
        tokio::time::timeout(Duration::from_millis(45), waiter)
            .await
            .expect("worker must return before the parent's deadline")
            .unwrap(),
        Ok(None)
    );
    assert!(Instant::now() < started + Duration::from_millis(45));
    assert_eq!(runtime.query_expansion.inflight.available_permits(), 0);
    provider.release.notify_one();
    let _permit = runtime.query_expansion.inflight.acquire().await.unwrap();
    assert!(runtime
        .query_expansion
        .cache
        .lock()
        .unwrap()
        .get(&"f".repeat(64), "original", Instant::now())
        .is_none());
}

#[tokio::test(start_paused = true)]
async fn dropped_waiter_keeps_lease_until_provider_settles() {
    let policy = policy();
    let runtime = runtime(Some(policy.clone()));
    let provider = Arc::new(ProviderFixture {
        blocked: true,
        ..ProviderFixture::default()
    });
    register(
        &runtime,
        policy.generator,
        ExpansionSeedPolicy::Recorded,
        provider.clone(),
    )
    .unwrap();
    let waiter = tokio::spawn({
        let runtime = runtime.clone();
        async move { query(&runtime, "original", None).await }
    });
    provider.started.notified().await;
    waiter.abort();
    assert!(waiter.await.unwrap_err().is_cancelled());
    assert_eq!(runtime.query_expansion.inflight.available_permits(), 0);
    let parent = Instant::now() + Duration::from_millis(30);
    assert_eq!(query(&runtime, "another", Some(parent)).await, Ok(None));
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    provider.release.notify_one();
    let _permit = runtime.query_expansion.inflight.acquire().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn cancelled_parent_is_not_fallback_while_generated_read_settles() {
    let policy = policy();
    let runtime = runtime(Some(policy.clone()));
    register(
        &runtime,
        policy.generator,
        ExpansionSeedPolicy::Unrecorded,
        Arc::new(ProviderFixture::default()),
    )
    .unwrap();
    let parent_cancel = CancellationToken::new();
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let cancellation_seen = Arc::new(Notify::new());
    let waiter = tokio::spawn({
        let runtime = runtime.clone();
        let parent_cancel = parent_cancel.clone();
        let entered = entered.clone();
        let release = release.clone();
        let cancellation_seen = cancellation_seen.clone();
        async move {
            runtime
                .with_query_expansion(
                    QueryExpansionRequest {
                        original_query: "original",
                        parent_deadline: None,
                        parent_cancel,
                    },
                    |scope| async move {
                        entered.notify_one();
                        scope.cancel.cancelled().await;
                        cancellation_seen.notify_one();
                        release.notified().await;
                        Some(())
                    },
                )
                .await
        }
    });
    entered.notified().await;
    parent_cancel.cancel();
    assert_eq!(waiter.await.unwrap(), Err(ExpansionParentStop::Cancelled));
    cancellation_seen.notified().await;
    assert_eq!(runtime.query_expansion.inflight.available_permits(), 0);
    release.notify_one();
    let _permit = runtime.query_expansion.inflight.acquire().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn unrecorded_seed_always_bypasses_cache() {
    let policy = policy();
    for (seed, expected) in [
        (ExpansionSeedPolicy::Unrecorded, 2),
        (ExpansionSeedPolicy::Recorded, 1),
    ] {
        let provider = Arc::new(ProviderFixture::default());
        let runtime = runtime(Some(policy.clone()));
        register(&runtime, policy.generator.clone(), seed, provider.clone()).unwrap();
        let mut replacement = policy.generator.clone();
        replacement.identity_fingerprint = "a".repeat(64);
        assert!(register(&runtime, replacement, seed, provider.clone()).is_err());
        for _ in 0..2 {
            assert_eq!(query(&runtime, "É exact", None).await, Ok(Some(2)));
        }
        assert_eq!(provider.calls.load(Ordering::SeqCst), expected);
        assert_eq!(query(&runtime, "É  exact", None).await, Ok(Some(2)));
        assert_eq!(
            provider.inputs.lock().unwrap().last().unwrap(),
            "É  exact".as_bytes()
        );
    }
}

#[test]
fn cache_uses_exact_keys_fifo_expiry_and_serialized_bytes() {
    let mut limits = policy().limits;
    let mut cache = ExpansionCache::default();
    let now = Instant::now();
    let bytes_for_one = serde_json::to_vec(&("id", "aa", vec!["variant"]))
        .unwrap()
        .len();
    limits.cache_bytes = bytes_for_one * 2;
    limits.cache_entries = 3;
    for query in ["aa", "bb", "cc"] {
        cache.insert(
            "id".into(),
            query.into(),
            vec!["variant".into()],
            &limits,
            now,
        );
    }
    assert!(cache.get("id", "aa", now).is_none());
    assert!(cache.get("id", "bb", now).is_some());
    assert!(cache.get("different", "bb", now).is_none());
    assert!(cache
        .get("id", "bb", now + Duration::from_secs(5))
        .is_none());
}

#[test]
fn aggregate_dimensions_are_independent_and_exhaustion_stays_fatal() {
    let mut budget = ExpansionBudget::new(&policy().limits);
    assert!(budget.charge(ExpansionCharge::AnnCalls, 2));
    assert!(budget.charge(ExpansionCharge::AnnRawCandidates, 3));
    assert!(budget.charge(ExpansionCharge::AnnRawCandidates, 1));
    assert!(!budget.charge(ExpansionCharge::AnnRawCandidates, 1));
    assert!(!budget.charge(ExpansionCharge::FtsCalls, 1));
}
