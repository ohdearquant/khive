//! Query expansion holds admission until both provider and generated retrieval settle.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use khive_retrieval::query_variants::{normalize_query_variants, QueryVariants};
use khive_storage::{
    capture_request_read_context, inherit_request_read_context, RequestReadStopReason,
};
use tokio::sync::{watch, OnceCell, Semaphore};
use tokio::time::{sleep_until, Instant};
use tokio_util::sync::CancellationToken;

use crate::{
    ExpansionLimits, KhiveRuntime, QueryExpanderIdentity, QueryExpansionPolicy, RuntimeError,
    RuntimeResult,
};

mod cache;
use cache::ExpansionCache;

/// One atomically registered, event-free generator.
#[async_trait]
pub trait QueryExpander: Send + Sync {
    /// Enforce the effective output-token ceiling in the sampler. Reaching
    /// that ceiling is an error; the returned strings carry no token count.
    async fn generate(
        &self,
        original_query_utf8_bytes: &[u8],
        deadline: Instant,
        cancelled: CancellationToken,
        limits: &ExpansionLimits,
    ) -> RuntimeResult<Vec<String>>;
}

/// Whether the registered generator can replay the same sampling decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExpansionSeedPolicy {
    /// All effective sampling inputs are recorded in the generator identity.
    Recorded,
    /// Time-derived or otherwise unrecorded sampling bypasses the cache.
    Unrecorded,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExpansionParentStop {
    Deadline,
    Cancelled,
}

pub struct QueryExpansionRequest<'a> {
    /// Exact bytes of the original query already used for baseline retrieval.
    pub original_query: &'a str,
    pub parent_deadline: Option<Instant>,
    pub parent_cancel: CancellationToken,
}

/// Inputs for generated retrieval. The original value remains with the caller.
pub struct ExpansionScope {
    pub variants: QueryVariants,
    pub identity: QueryExpanderIdentity,
    pub limits: ExpansionLimits,
    pub deadline: Instant,
    pub cancel: CancellationToken,
}

/// A request charges each observable unit before admitting its work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExpansionCharge {
    FtsCalls,
    FtsRows,
    EmbeddingCalls,
    AnnCalls,
    AnnRawCandidates,
    RowHydrations,
    NamespaceBackendCalls,
}

/// Aggregate ledgers for one generated retrieval phase.
pub struct ExpansionBudget {
    remaining: [usize; 7],
    exhausted: bool,
}

impl ExpansionBudget {
    pub fn new(limits: &ExpansionLimits) -> Self {
        Self {
            remaining: [
                limits.extra_fts_calls,
                limits.extra_fts_rows,
                limits.extra_embedding_calls,
                limits.extra_ann_calls,
                limits.extra_ann_raw_candidates,
                limits.extra_row_hydrations,
                limits.extra_namespace_backend_calls,
            ],
            exhausted: false,
        }
    }

    /// Return false when this or an earlier charge exhausted a dimension.
    pub fn charge(&mut self, kind: ExpansionCharge, units: usize) -> bool {
        let available = &mut self.remaining[kind as usize];
        match available.checked_sub(units) {
            Some(remaining) if !self.exhausted => {
                *available = remaining;
                true
            }
            _ => {
                self.exhausted = true;
                false
            }
        }
    }
}

type Provider = Arc<dyn QueryExpander>;
type ProviderFuture = Pin<Box<dyn Future<Output = RuntimeResult<Provider>> + Send>>;
type ProviderFactory = dyn Fn(Instant, CancellationToken) -> ProviderFuture + Send + Sync;

struct RegisteredExpander {
    identity: QueryExpanderIdentity,
    seed_policy: ExpansionSeedPolicy,
    factory: Box<ProviderFactory>,
    provider: OnceCell<Provider>,
}

pub(crate) struct QueryExpansionState {
    policy: Option<QueryExpansionPolicy>,
    registry: RwLock<HashMap<String, Arc<RegisteredExpander>>>,
    inflight: Arc<Semaphore>,
    cache: Mutex<ExpansionCache>,
}

impl QueryExpansionState {
    pub(crate) fn new(policy: Option<QueryExpansionPolicy>) -> Self {
        // TOML deserialization rejects invalid enabled policies. Direct Rust
        // callers can still supply fields manually; do not create a semaphore
        // from an unchecked limit before the policy guard.
        let policy = policy.filter(|policy| policy.validate().is_ok());
        let capacity = policy.as_ref().map_or(0, |p| p.limits.max_inflight);
        Self {
            policy,
            registry: RwLock::new(HashMap::new()),
            inflight: Arc::new(Semaphore::new(capacity)),
            cache: Mutex::new(ExpansionCache::default()),
        }
    }
}

struct ExpansionAttempt<'a> {
    generator: &'a QueryExpanderIdentity,
    started: Instant,
    outcome: &'static str,
    generated_variants: usize,
}

impl Drop for ExpansionAttempt<'_> {
    fn drop(&mut self) {
        tracing::debug!(
            generator_id = %self.generator.id,
            generator_revision = %self.generator.revision,
            generator_fingerprint = %self.generator.identity_fingerprint,
            elapsed_ms = self.started.elapsed().as_millis() as u64,
            outcome = self.outcome,
            generated_variants = self.generated_variants,
            "query expansion finished"
        );
    }
}

impl KhiveRuntime {
    /// Register the identity and lazy provider together. An existing name
    /// keeps its identity and factory.
    pub fn register_query_expander<F, Fut>(
        &self,
        identity: QueryExpanderIdentity,
        seed_policy: ExpansionSeedPolicy,
        factory: F,
    ) -> RuntimeResult<()>
    where
        F: Fn(Instant, CancellationToken) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = RuntimeResult<Arc<dyn QueryExpander>>> + Send + 'static,
    {
        identity.validate()?;
        let mut registry = self.query_expansion.registry.write().unwrap();
        match registry.entry(identity.id.clone()) {
            std::collections::hash_map::Entry::Vacant(slot) => {
                slot.insert(Arc::new(RegisteredExpander {
                    identity,
                    seed_policy,
                    factory: Box::new(move |deadline, cancel| Box::pin(factory(deadline, cancel))),
                    provider: OnceCell::new(),
                }));
                Ok(())
            }
            std::collections::hash_map::Entry::Occupied(_) => Err(RuntimeError::InvalidInput(
                "a query expander already uses this registry id".into(),
            )),
        }
    }

    pub fn query_expansion_enabled(&self) -> bool {
        self.query_expansion.policy.is_some()
    }

    /// Run opt-in expansion after baseline retrieval. `Ok(None)` leaves the
    /// frozen original value available to the caller. An outer request stop
    /// preserves the caller's existing timeout or cancellation behavior.
    pub async fn with_query_expansion<T, F, Fut>(
        &self,
        request: QueryExpansionRequest<'_>,
        retrieve: F,
    ) -> Result<Option<T>, ExpansionParentStop>
    where
        T: Send + 'static,
        F: FnOnce(ExpansionScope) -> Fut + Send + 'static,
        Fut: Future<Output = Option<T>> + Send + 'static,
    {
        let Some(policy) = self.query_expansion.policy.as_ref() else {
            return Ok(None);
        };
        let inherited = capture_request_read_context();
        let now = Instant::now();
        let mut attempt = ExpansionAttempt {
            generator: &policy.generator,
            started: now,
            outcome: "parent_already_stopped",
            generated_variants: 0,
        };
        let parent_deadline = match (request.parent_deadline, inherited.deadline()) {
            (Some(a), Some(b)) => Some(a.min(b.async_at())),
            (Some(deadline), None) => Some(deadline),
            (None, deadline) => deadline.map(|d| d.async_at()),
        };
        if request.parent_cancel.is_cancelled() {
            return Err(ExpansionParentStop::Cancelled);
        }
        if let Some(reason) = inherited.stop_reason() {
            return Err(parent_stop(reason));
        }
        if parent_deadline.is_some_and(|deadline| deadline <= now) {
            return Err(ExpansionParentStop::Deadline);
        }
        let Some(deadline) = child_deadline(now, parent_deadline, &policy.limits) else {
            attempt.outcome = "return_reserve";
            return Ok(None);
        };
        let registered = self
            .query_expansion
            .registry
            .read()
            .unwrap()
            .get(&policy.generator.id)
            .filter(|provider| provider.identity == policy.generator)
            .cloned();
        let Some(registered) = registered else {
            attempt.outcome = "provider_unavailable";
            return Ok(None);
        };
        let parent_stop = wait_for_parent_stop(inherited, &request.parent_cancel, parent_deadline);
        tokio::pin!(parent_stop);
        let shutdown = crate::daemon_shutdown_token();
        attempt.outcome = "waiter_dropped";
        let permit = tokio::select! {
            biased;
            stop = &mut parent_stop => {
                attempt.outcome = "parent_stopped";
                return Err(stop);
            },
            _ = shutdown.cancelled() => {
                attempt.outcome = "shutdown";
                return Ok(None);
            },
            _ = sleep_until(deadline) => {
                attempt.outcome = "admission_deadline";
                return Ok(None);
            },
            permit = self.query_expansion.inflight.clone().acquire_owned() => permit,
        };
        let Ok(permit) = permit else {
            attempt.outcome = "admission_closed";
            return Ok(None);
        };
        let child = shutdown.child_token();
        // A caller can drop this future without polling a cancellation branch.
        // The task still owns the permit until its provider/backend future returns.
        let _cancel_on_waiter_drop = child.clone().drop_guard();
        let scope = ChildWork {
            deadline,
            cancel: child.clone(),
            limits: policy.limits.as_ref().clone(),
        };
        let original = request.original_query.to_owned();
        let cacheable = policy.limits.cache_entries > 0
            && registered.seed_policy == ExpansionSeedPolicy::Recorded;
        let fingerprint = policy.generator.identity_fingerprint.clone();
        let cached = if cacheable {
            self.query_expansion
                .cache
                .lock()
                .unwrap()
                .get(&fingerprint, &original, Instant::now())
        } else {
            None
        };
        let expanded_query = original.clone();
        let job =
            inherit_request_read_context(khive_db::scope_read_worker_settlement(async move {
                let _permit = permit;
                execute_expansion(registered, expanded_query, cached, scope, retrieve).await
            }));
        let mut job = crate::spawn_named_tracked_task("query_expansion", job);
        let finished = tokio::select! {
            biased;
            stop = &mut parent_stop => {
                attempt.outcome = "parent_stopped";
                return Err(stop);
            },
            _ = shutdown.cancelled() => {
                attempt.outcome = "shutdown";
                return Ok(None);
            },
            _ = sleep_until(deadline) => {
                attempt.outcome = "child_deadline";
                return Ok(None);
            },
            finished = &mut job => finished,
        };
        let finished = match finished {
            Ok(Ok(finished)) => finished,
            Ok(Err(reason)) => {
                attempt.outcome = reason;
                return Ok(None);
            }
            Err(_) => {
                attempt.outcome = "worker_join";
                return Ok(None);
            }
        };
        attempt.outcome = if finished.value.is_some() {
            "expanded"
        } else {
            "empty_variants"
        };
        attempt.generated_variants = finished.generated_variants;
        // Cache publication belongs to the still-live waiter. A late worker
        // cannot populate it once timeout or cancellation has discarded work.
        if cacheable {
            if let Some(generated) = finished.cacheable_result {
                self.query_expansion.cache.lock().unwrap().insert(
                    fingerprint,
                    original,
                    generated,
                    &policy.limits,
                    Instant::now(),
                );
            }
        }
        Ok(finished.value)
    }
}

fn child_deadline(
    now: Instant,
    parent: Option<Instant>,
    limits: &ExpansionLimits,
) -> Option<Instant> {
    let configured = now.checked_add(Duration::from_millis(limits.child_deadline_ms))?;
    let deadline = match parent {
        Some(parent) => {
            configured.min(parent.checked_sub(Duration::from_millis(limits.return_reserve_ms))?)
        }
        None => configured,
    };
    (deadline > now).then_some(deadline)
}

fn parent_stop(reason: RequestReadStopReason) -> ExpansionParentStop {
    match reason {
        RequestReadStopReason::Deadline => ExpansionParentStop::Deadline,
        RequestReadStopReason::Cancelled => ExpansionParentStop::Cancelled,
    }
}

async fn wait_for_parent_stop(
    inherited: khive_storage::RequestReadContext,
    cancel: &CancellationToken,
    deadline: Option<Instant>,
) -> ExpansionParentStop {
    let deadline = async {
        match deadline {
            Some(deadline) => sleep_until(deadline).await,
            None => std::future::pending().await,
        }
    };
    tokio::select! {
        biased;
        _ = cancel.cancelled() => ExpansionParentStop::Cancelled,
        reason = inherited.wait_for_stop() => parent_stop(reason),
        _ = deadline => ExpansionParentStop::Deadline,
    }
}

struct ChildWork {
    deadline: Instant,
    cancel: CancellationToken,
    limits: ExpansionLimits,
}

impl ChildWork {
    fn active(&self) -> bool {
        !self.cancel.is_cancelled() && Instant::now() < self.deadline
    }
}

struct ExpansionResult<T> {
    value: Option<T>,
    cacheable_result: Option<Vec<String>>,
    generated_variants: usize,
}

async fn execute_expansion<T, F, Fut>(
    registered: Arc<RegisteredExpander>,
    original: String,
    cached: Option<Vec<String>>,
    child: ChildWork,
    retrieve: F,
) -> Result<ExpansionResult<T>, &'static str>
where
    F: FnOnce(ExpansionScope) -> Fut,
    Fut: Future<Output = Option<T>>,
{
    if !child.active() {
        return Err("child_stopped");
    }
    let cached_hit = cached.is_some();
    let generated = match cached {
        Some(cached) => cached,
        None => {
            let provider = registered
                .provider
                .get_or_try_init(|| async {
                    if !child.active() {
                        return Err(RuntimeError::InvalidInput(
                            "query expansion ended before provider initialization".into(),
                        ));
                    }
                    let provider =
                        (registered.factory)(child.deadline, child.cancel.clone()).await?;
                    if !child.active() {
                        return Err(RuntimeError::InvalidInput(
                            "query expansion ended during provider initialization".into(),
                        ));
                    }
                    Ok(provider)
                })
                .await
                .map_err(|_| "provider_initialization")?;
            if !child.active() {
                return Err("child_stopped");
            }
            provider
                .generate(
                    original.as_bytes(),
                    child.deadline,
                    child.cancel.clone(),
                    &child.limits,
                )
                .await
                .map_err(|_| "provider_generation")?
        }
    };
    if !child.active() {
        return Err("child_stopped");
    }
    let limits = child
        .limits
        .variant_limits()
        .map_err(|_| "invalid_effective_limits")?;
    // The adapter has already enforced the sampler count. Its configured cap
    // is a conservative upper bound for the existing structural validator,
    // not a measured token count or a tokenization of the returned strings.
    let variants =
        normalize_query_variants(&original, &generated, limits.max_output_tokens(), &limits);
    if variants.rejection().is_some() {
        return Err("invalid_provider_output");
    }
    if variants.variants().len() == 1 {
        return Ok(ExpansionResult {
            value: None,
            cacheable_result: (!cached_hit).then_some(generated),
            generated_variants: 0,
        });
    }
    let generated_variants = variants.variants().len() - 1;
    let scope = ExpansionScope {
        variants,
        identity: registered.identity.clone(),
        limits: child.limits.clone(),
        deadline: child.deadline,
        cancel: child.cancel.clone(),
    };
    let remaining = child.deadline.saturating_duration_since(Instant::now());
    let (stop, receiver) = watch::channel(false);
    let work = khive_storage::scope_request_read_deadline(
        remaining,
        khive_storage::scope_request_read_cancellation(receiver, retrieve(scope)),
    );
    tokio::pin!(work);
    let value = tokio::select! {
        biased;
        _ = child.cancel.cancelled() => {
            let _ = stop.send(true);
            let _ = work.await;
            return Err("child_stopped");
        },
        value = &mut work => value.ok_or("generated_retrieval_fallback")?,
    };
    child
        .active()
        .then_some(ExpansionResult {
            value: Some(value),
            cacheable_result: (!cached_hit).then_some(generated),
            generated_variants,
        })
        .ok_or("child_stopped")
}

#[cfg(test)]
mod tests;
