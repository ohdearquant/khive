//! SubstrateCoordinator — cross-backend dispatch (D2-D4).

#[cfg(test)]
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use sha2::{Digest, Sha256};
use tokio::task::JoinError;
use uuid::Uuid;

use khive_pack_kg::handlers::{SearchSubstrate, ValidatedSearchRequest};
use khive_retrieval::hybrid::{combine_best_ranked_evidence, fuse_labelled, HitLabel};
use khive_retrieval::DEFAULT_RRF_K;
use khive_runtime::{
    BackendId, EdgeEndpointKind, KhiveRuntime, NamespaceToken, NoteSearchHit, Resolved,
    RuntimeError, RuntimeResult, SearchHit, SearchSource,
};
use khive_score::DeterministicScore;
use khive_storage::EdgeRelation;
use khive_types::{namespace::Namespace, SubstrateKind};

use super::ensure_search_active;
use super::locator::LocatorCache;
use super::registry::BackendRegistry;
use super::search_profile;

#[cfg(all(test, feature = "pack-comm"))]
#[path = "message_search_scope_tests.rs"]
mod message_search_scope_tests;

/// Keep arbitrary configured backend identifiers safe and bounded before
/// they reach persistent coordinator diagnostics.  The raw identifier stays
/// on [`BackendSearchResult`] for internal routing; the MCP boundary applies
/// the same canonical secret masker before exposing it on the wire.
fn bounded_backend_id_for_log(backend_id: &str) -> String {
    const MAX_OUTPUT_CHARS: usize = 256;

    let backend_id_chars = backend_id.chars().count();
    // Bound the masker's own input window (see `secret_gate::mask_bounded`)
    // rather than masking the full, unbounded id. The window doubles as the
    // output cap here — this function applies its own further prefix +
    // fingerprint bounding below.
    let result = khive_runtime::secret_gate::mask_bounded(
        khive_runtime::secret_gate::RedactionSurface::McpDiagnostic,
        backend_id,
        khive_runtime::secret_gate::MASK_WINDOW_CHARS,
        khive_runtime::secret_gate::MASK_WINDOW_CHARS,
    );
    let was_masked = result.redacted || result.truncated || result.text.trim().is_empty();
    let sanitized = if result.text.trim().is_empty() {
        "masked-backend"
    } else {
        result.text.as_str()
    };
    if !was_masked && backend_id_chars <= MAX_OUTPUT_CHARS {
        return sanitized.to_string();
    }

    // Fingerprint the original value so independently configured secrets or
    // long identifiers do not collapse onto one diagnostic key after
    // masking/truncation.  The digest reveals no credential material.
    let fingerprint = format!("{:x}", Sha256::digest(backend_id.as_bytes()));
    let suffix = format!("…#{fingerprint}");
    let prefix_chars = MAX_OUTPUT_CHARS - suffix.chars().count();
    let prefix: String = sanitized.chars().take(prefix_chars).collect();
    format!("{prefix}{suffix}")
}

fn search_token(
    runtime: &KhiveRuntime,
    namespace: &Namespace,
    visible: &[Namespace],
    caller: Option<(&NamespaceToken, &serde_json::Value)>,
    search_notes: bool,
) -> Result<(NamespaceToken, Option<khive_runtime::MailboxView>), RuntimeError> {
    let _phase = khive_storage::request_context::enter_search_phase(
        khive_storage::request_context::SearchPhase::Authorization,
    );
    // Retain the old primary and per-extra namespace admission checks even
    // when message partitioning uses the sealed caller's actor.
    let authorized = runtime.authorize_with_visibility(namespace.clone(), visible.to_vec())?;
    if let Some((token, args)) = caller {
        let view = if search_notes {
            Some(runtime.authorize_mailbox_view(token, "search", None, args)?)
        } else {
            None
        };
        return Ok((token.clone(), view));
    }
    Ok((authorized, None))
}

async fn scope_note_search_hits(
    runtime: &KhiveRuntime,
    token: &NamespaceToken,
    view: &khive_runtime::MailboxView,
    hits: &mut Vec<NoteSearchHit>,
) -> Result<(), RuntimeError> {
    if hits.is_empty() {
        return Ok(());
    }
    let ids: Vec<_> = hits.iter().map(|hit| hit.note_id).collect();
    let hydration_phase = khive_storage::request_context::enter_search_phase(
        khive_storage::request_context::SearchPhase::MailboxScopeHydration,
    );
    let notes = runtime
        .notes_async(token)
        .await?
        .get_notes_batch(&ids)
        .await?;
    drop(hydration_phase);
    let _authorization_phase = khive_storage::request_context::enter_search_phase(
        khive_storage::request_context::SearchPhase::MailboxAuthorization,
    );
    let permitted: std::collections::HashSet<_> = notes
        .iter()
        .filter(|note| view.permits_message_note(token, note))
        .map(|note| note.id)
        .collect();
    hits.retain(|hit| permitted.contains(&hit.note_id));
    Ok(())
}

/// Bound and mask a backend failure cause before it reaches a warning.  This
/// mirrors the MCP wire boundary so the earlier coordinator diagnostic cannot
/// leak a credential that the response would later redact.
pub(super) fn bounded_backend_cause_for_log(message: &str) -> String {
    const MAX_OUTPUT_CHARS: usize = 1_024;
    const MISSING_CAUSE: &str = "backend search failed without diagnostic detail";

    // Bound the masker's own input window (see `secret_gate::mask_bounded`)
    // rather than masking the full, unbounded message: cost stays
    // proportional to the shared window regardless of message length, and a
    // token straddling the window is dropped whole rather than echoed
    // unmasked.
    let result = khive_runtime::secret_gate::mask_bounded(
        khive_runtime::secret_gate::RedactionSurface::McpDiagnostic,
        message,
        khive_runtime::secret_gate::MASK_WINDOW_CHARS,
        MAX_OUTPUT_CHARS,
    );
    if result.text.trim().is_empty() {
        return MISSING_CAUSE.to_string();
    }
    result.text
}

/// Stable classification for a failed fan-out backend leg.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BackendSearchFailureKind {
    BackendError,
    Timeout,
}

/// Typed failure for one fan-out backend leg.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BackendSearchFailure {
    pub kind: BackendSearchFailureKind,
    pub message: String,
}

impl BackendSearchFailure {
    fn timeout(timeout_ms: u64) -> Self {
        Self {
            kind: BackendSearchFailureKind::Timeout,
            message: format!("backend search timed out after {timeout_ms}ms"),
        }
    }

    pub(super) fn from_runtime_error(error: RuntimeError) -> Self {
        let kind = if matches!(
            &error,
            RuntimeError::Storage(khive_storage::StorageError::Timeout { .. })
                | RuntimeError::DeadlineExceeded { .. }
        ) {
            BackendSearchFailureKind::Timeout
        } else {
            BackendSearchFailureKind::BackendError
        };
        Self {
            kind,
            message: error.to_string(),
        }
    }
}

/// Result of a single backend's entity-search contribution to a fan-out.
///
/// `hits` may be empty when the backend returned no results.
/// `error` carries the backend-specific typed failure for a whole-backend
/// failure (text arm, or a fatal error before either arm ran); a backend that
/// reported one is treated as having contributed no hits at all.
/// `vector_error` instead carries a vector-arm-only failure: the text arm
/// still ran and `hits` still carries its results, so this backend is NOT
/// `error`-failed.
#[derive(Debug)]
pub struct BackendSearchResult {
    pub backend_id: BackendId,
    pub hits: Vec<SearchHit>,
    pub note_hits: Vec<NoteSearchHit>,
    pub error: Option<BackendSearchFailure>,
    pub vector_error: Option<String>,
}

/// A located edge endpoint: which backend owns it, and its substrate kind.
///
/// `kind` lets cross-backend `annotates` validation accept edge-substrate
/// targets (ADR-002 rule 1) without a second DB round-trip once located.
#[derive(Clone, Debug)]
struct LocatedEndpoint {
    backend_id: BackendId,
    kind: EdgeEndpointKind,
}

/// Cross-backend dispatch layer.
///
/// Owns node-to-backend location (D2), cross-backend link stamping (D3),
/// fan-out entity/note search with RRF (D4), traversal (D5, future),
/// and partition tolerance (D6, future).
pub struct SubstrateCoordinator {
    registry: BackendRegistry,
    locator: Arc<LocatorCache>,
    #[cfg(test)]
    pub(super) fail_backend_id: Option<String>,
    #[cfg(test)]
    pub(super) panic_backend_id: Option<String>,
    /// Test-only: named backend's fan-out search task never resolves,
    /// simulating a hung backend whose search must time out.
    #[cfg(test)]
    pub(super) hang_backend_ids: Vec<String>,
    /// Test-only: delay a backend result past the shared absolute deadline.
    #[cfg(test)]
    pub(super) delay_backend: Option<(String, Duration)>,
    #[cfg(test)]
    pub(super) phase_hold_backend: Option<(String, khive_storage::request_context::SearchPhase)>,
    /// Test-only: a named single backend enters this phase, waits for the request read
    /// deadline the way a deadline-aware reader admission does, then fails with a timeout.
    #[cfg(test)]
    pub(super) phase_deadline_error_backend:
        Option<(String, khive_storage::request_context::SearchPhase)>,
    /// Test-only: when set, a backend's entity fan-out task returns this
    /// list verbatim instead of calling `hybrid_search`, so RRF-merge
    /// tests can pin exact ranks/UUIDs for RRF merge ordering.
    #[cfg(test)]
    pub(super) entity_hits_override: Option<HashMap<String, Vec<SearchHit>>>,
    /// Test-only: same as `entity_hits_override`, for the note substrate.
    #[cfg(test)]
    pub(super) note_hits_override: Option<HashMap<String, Vec<NoteSearchHit>>>,
}

impl SubstrateCoordinator {
    /// Construct from a [`BackendRegistry`].
    pub fn new(registry: BackendRegistry) -> Self {
        Self {
            registry,
            locator: Arc::new(LocatorCache::new()),
            #[cfg(test)]
            fail_backend_id: None,
            #[cfg(test)]
            panic_backend_id: None,
            #[cfg(test)]
            hang_backend_ids: Vec::new(),
            #[cfg(test)]
            delay_backend: None,
            #[cfg(test)]
            phase_hold_backend: None,
            #[cfg(test)]
            phase_deadline_error_backend: None,
            #[cfg(test)]
            entity_hits_override: None,
            #[cfg(test)]
            note_hits_override: None,
        }
    }

    /// Construct from a [`BackendRegistry`] with a custom locator TTL.
    pub fn with_locator_ttl(registry: BackendRegistry, ttl: Duration) -> Self {
        Self {
            registry,
            locator: Arc::new(LocatorCache::with_ttl(ttl)),
            #[cfg(test)]
            fail_backend_id: None,
            #[cfg(test)]
            panic_backend_id: None,
            #[cfg(test)]
            hang_backend_ids: Vec::new(),
            #[cfg(test)]
            delay_backend: None,
            #[cfg(test)]
            phase_hold_backend: None,
            #[cfg(test)]
            phase_deadline_error_backend: None,
            #[cfg(test)]
            entity_hits_override: None,
            #[cfg(test)]
            note_hits_override: None,
        }
    }

    /// Construct with a single backend (single-backend deployment default).
    pub fn single(runtime: Arc<KhiveRuntime>) -> Self {
        let mut registry = BackendRegistry::new();
        registry.register(BackendId::main(), runtime);
        Self {
            registry,
            locator: Arc::new(LocatorCache::new()),
            #[cfg(test)]
            fail_backend_id: None,
            #[cfg(test)]
            panic_backend_id: None,
            #[cfg(test)]
            hang_backend_ids: Vec::new(),
            #[cfg(test)]
            delay_backend: None,
            #[cfg(test)]
            phase_hold_backend: None,
            #[cfg(test)]
            phase_deadline_error_backend: None,
            #[cfg(test)]
            entity_hits_override: None,
            #[cfg(test)]
            note_hits_override: None,
        }
    }

    /// Test-only: force `fan_out_search` to simulate a search failure for the named backend.
    #[cfg(test)]
    pub fn with_failing_backend(mut self, backend_id: &str) -> Self {
        self.fail_backend_id = Some(backend_id.to_string());
        self
    }

    /// Test-only: force a named backend's fan-out task to panic.
    #[cfg(test)]
    pub fn with_panicking_backend(mut self, backend_id: &str) -> Self {
        self.panic_backend_id = Some(backend_id.to_string());
        self
    }

    /// Test-only: force a named backend's fan-out search task to hang forever
    /// (never resolves), simulating an unresponsive backend.
    #[cfg(test)]
    pub fn with_hanging_backend(mut self, backend_id: &str) -> Self {
        self.hang_backend_ids = vec![backend_id.to_string()];
        self
    }

    /// Test-only: hang several concurrently-started backend tasks.
    #[cfg(test)]
    pub fn with_hanging_backends<I, S>(mut self, backend_ids: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.hang_backend_ids = backend_ids.into_iter().map(Into::into).collect();
        self
    }

    /// Test-only: delay one backend's result by `delay`.
    #[cfg(test)]
    pub fn with_delayed_backend(mut self, backend_id: &str, delay: Duration) -> Self {
        self.delay_backend = Some((backend_id.to_string(), delay));
        self
    }

    #[cfg(test)]
    pub fn with_phase_hold_backend(
        mut self,
        backend_id: &str,
        phase: khive_storage::request_context::SearchPhase,
    ) -> Self {
        self.phase_hold_backend = Some((backend_id.to_string(), phase));
        self
    }

    #[cfg(test)]
    pub fn with_phase_deadline_error_backend(
        mut self,
        backend_id: &str,
        phase: khive_storage::request_context::SearchPhase,
    ) -> Self {
        self.phase_deadline_error_backend = Some((backend_id.to_string(), phase));
        self
    }

    /// Test-only: pin a named backend's entity fan-out contribution to an
    /// exact, caller-supplied ranked list instead of querying storage.
    #[cfg(test)]
    pub fn with_entity_hits_override(mut self, overrides: HashMap<String, Vec<SearchHit>>) -> Self {
        self.entity_hits_override = Some(overrides);
        self
    }

    /// Test-only: pin a named backend's note fan-out contribution to an
    /// exact, caller-supplied ranked list instead of querying storage.
    #[cfg(test)]
    pub fn with_note_hits_override(
        mut self,
        overrides: HashMap<String, Vec<NoteSearchHit>>,
    ) -> Self {
        self.note_hits_override = Some(overrides);
        self
    }

    /// The underlying [`BackendRegistry`].
    pub fn registry(&self) -> &BackendRegistry {
        &self.registry
    }

    /// A shared reference to the locator cache (D2).
    pub fn locator_cache(&self) -> &Arc<LocatorCache> {
        &self.locator
    }

    /// The primary backend's runtime, or `None` if the registry is empty.
    pub fn primary_runtime(&self) -> Option<Arc<KhiveRuntime>> {
        self.registry.primary().map(|e| Arc::clone(&e.runtime))
    }

    /// List all registered backend ids.
    pub fn backend_ids(&self) -> Vec<BackendId> {
        self.registry.ids()
    }

    /// Number of registered backends.
    pub fn backend_count(&self) -> usize {
        self.registry.len()
    }

    /// True when this is a single-backend deployment.
    pub fn is_single_backend(&self) -> bool {
        self.registry.len() <= 1
    }

    // ---- D2: Locator cache ----

    /// Resolve which backend owns the substrate node identified by `id`.
    ///
    /// Namespace-agnostic per ADR-007 Rev 3: presence of the record on a backend
    /// is sufficient — the stored namespace is NOT compared to the caller namespace.
    /// The `namespace` parameter is used only for `runtime.authorize()` capability checks.
    ///
    /// Delegates to the private `locate_endpoint`, which resolves in the same
    /// substrate order as `get` (entity/note/event, then edge — #674), so a
    /// full-UUID `link` endpoint locates exactly what `get` resolves for the
    /// same UUID.
    pub async fn locate(&self, id: Uuid, namespace: &Namespace) -> Option<BackendId> {
        self.locate_endpoint(id, namespace)
            .await
            .map(|e| e.backend_id)
    }

    /// Resolve which backend owns the substrate node identified by `id`,
    /// together with its endpoint kind (entity, note, event, or edge).
    ///
    /// Namespace-agnostic per ADR-007 Rev 3, same contract as [`Self::locate`].
    /// Checks the locator cache first; on a miss, scans all backends concurrently.
    /// Resolves in the same substrate order as `get` (ADR-002 rule 1 parity,
    /// #674): entity/note/event via `resolve_edge_endpoint`, then edge via
    /// `get_edge`.
    async fn locate_endpoint(&self, id: Uuid, namespace: &Namespace) -> Option<LocatedEndpoint> {
        if let Some(backend_id) = self.locator.get(id) {
            let runtime = self
                .registry
                .get(&backend_id)
                .map(|e| Arc::clone(&e.runtime))?;
            let kind = Self::probe_endpoint_kind(&runtime, namespace, id).await?;
            return Some(LocatedEndpoint { backend_id, kind });
        }

        let entries: Vec<(BackendId, Arc<KhiveRuntime>)> = self
            .registry
            .iter()
            .map(|e| (e.id.clone(), Arc::clone(&e.runtime)))
            .collect();

        if entries.is_empty() {
            return None;
        }

        if entries.len() == 1 {
            let (backend_id, runtime) = &entries[0];
            let kind = Self::probe_endpoint_kind(runtime, namespace, id).await?;
            self.locator.insert(id, backend_id.clone());
            return Some(LocatedEndpoint {
                backend_id: backend_id.clone(),
                kind,
            });
        }

        let ns_clone = namespace.clone();
        let locator = Arc::clone(&self.locator);

        let mut handles = Vec::with_capacity(entries.len());
        for (backend_id, runtime) in entries {
            let ns = ns_clone.clone();
            let locator = Arc::clone(&locator);
            let handle = tokio::spawn(khive_storage::inherit_request_read_context(async move {
                let kind = Self::probe_endpoint_kind(&runtime, &ns, id).await?;
                locator.insert(id, backend_id.clone());
                Some(LocatedEndpoint { backend_id, kind })
            }));
            handles.push(handle);
        }

        let results: Vec<Result<Option<LocatedEndpoint>, JoinError>> =
            futures_util::future::join_all(handles).await;
        for result in results {
            if let Ok(Some(located)) = result {
                return Some(located);
            }
        }
        None
    }

    /// Probe a single backend for `id`'s substrate kind, authorizing for
    /// `namespace` first.
    ///
    /// ADR-007 Rev 3: presence on this backend is sufficient — the stored
    /// record namespace is NOT compared to the caller namespace. Mirrors the
    /// by-ID resolution order `get` uses: entity/note/event first
    /// (`resolve_edge_endpoint`), then edge (`get_edge`).
    async fn probe_endpoint_kind(
        runtime: &Arc<KhiveRuntime>,
        namespace: &Namespace,
        id: Uuid,
    ) -> Option<EdgeEndpointKind> {
        let token = match runtime.authorize(namespace.clone()) {
            Ok(t) => t,
            Err(e) => {
                tracing::warn!(error = %e, "locate_endpoint: authorization denied for namespace");
                return None;
            }
        };
        match runtime.resolve_edge_endpoint(&token, id).await {
            Ok(Some(Resolved::Entity(_))) => return Some(EdgeEndpointKind::Entity),
            Ok(Some(Resolved::Note(_))) => return Some(EdgeEndpointKind::Note),
            Ok(Some(Resolved::Event(_))) => return Some(EdgeEndpointKind::Event),
            Ok(Some(Resolved::PackRecord { .. })) | Ok(None) => {}
            Err(e) => {
                tracing::warn!(error = %e, "locate_endpoint: resolve_edge_endpoint failed");
                return None;
            }
        }
        match runtime.get_edge(&token, id).await {
            Ok(Some(_)) => Some(EdgeEndpointKind::Edge),
            Ok(None) => None,
            Err(e) => {
                tracing::warn!(error = %e, "locate_endpoint: get_edge failed");
                None
            }
        }
    }

    /// Search requires an owner read to distinguish absence from a failed probe.
    /// Generic by-ID lookup retains its existing optional-result contract.
    pub(super) async fn locate_for_search(
        &self,
        id: Uuid,
        namespace: &Namespace,
        substrate: khive_runtime::error::SearchReadSubstrate,
    ) -> khive_runtime::RuntimeResult<Option<BackendId>> {
        if let Some(backend_id) = self.locator.get(id) {
            let Some(entry) = self.registry.get(&backend_id) else {
                return Ok(None);
            };
            return Self::probe_search_owner(&entry.runtime, namespace, id)
                .await
                .map(|found| found.then_some(backend_id.clone()))
                .map_err(|error| error.with_search_read_context(backend_id, substrate));
        }

        let mut handles = Vec::with_capacity(self.registry.len());
        for entry in self.registry.iter() {
            let backend_id = entry.id.clone();
            let runtime = Arc::clone(&entry.runtime);
            let namespace = namespace.clone();
            let locator = Arc::clone(&self.locator);
            let task_backend = backend_id.clone();
            let handle = tokio::spawn(khive_storage::inherit_request_read_context(async move {
                let found = Self::probe_search_owner(&runtime, &namespace, id).await?;
                if found {
                    locator.insert(id, task_backend);
                }
                Ok::<_, RuntimeError>(found)
            }));
            handles.push((backend_id, handle));
        }
        // Settle every probe, preserving registry order rather than task finish
        // order. A healthy owner wins over an unrelated failed candidate.
        let mut owner = None;
        let mut first_error = None;
        for (backend_id, handle) in handles {
            let result = match handle.await {
                Ok(result) => result,
                Err(_) => Err(RuntimeError::Internal(
                    "search owner probe task failed".into(),
                )),
            };
            match result {
                Ok(true) if owner.is_none() => owner = Some(backend_id),
                Err(error) if first_error.is_none() => {
                    first_error = Some(error.with_search_read_context(backend_id, substrate));
                }
                _ => {}
            }
        }
        match (owner, first_error) {
            (Some(owner), _) => Ok(Some(owner)),
            (None, Some(error)) => Err(error),
            (None, None) => Ok(None),
        }
    }

    async fn probe_search_owner(
        runtime: &Arc<KhiveRuntime>,
        namespace: &Namespace,
        id: Uuid,
    ) -> khive_runtime::RuntimeResult<bool> {
        let token = runtime.authorize(namespace.clone())?;
        match runtime.resolve_edge_endpoint(&token, id).await? {
            Some(Resolved::Entity(_) | Resolved::Note(_) | Resolved::Event(_)) => return Ok(true),
            Some(Resolved::PackRecord { .. }) | None => {}
        }
        Ok(runtime.get_edge(&token, id).await?.is_some())
    }

    /// Prewarm the locator cache after a successful create.
    ///
    /// Called by the `SubstrateCoordinatorService` so that the first `locate()`
    /// for a newly-created record is a cache hit rather than a backend scan.
    pub fn record_created(&self, id: Uuid, backend_id: BackendId) {
        self.locator.insert(id, backend_id);
    }

    /// Invalidate the locator cache entry for `id`.
    pub fn invalidate(&self, id: Uuid) {
        self.locator.remove(id);
    }

    // ---- D3: Cross-backend link ----

    /// Create an edge whose endpoints may be on different backends (ADR-029 D3).
    ///
    /// Locates both `source_id` and `target_id`. When they are on different backends,
    /// the edge is written on the source backend with `target_backend` stamped to the
    /// target backend id. Endpoints on the same backend have no `target_backend`
    /// stamp and retain the runtime's local metadata inference.
    ///
    /// The coordinator validates endpoints via `validate_link_endpoints` on the source
    /// backend's runtime before writing the edge.
    pub async fn link_cross_backend(
        &self,
        namespace: &Namespace,
        source_id: Uuid,
        target_id: Uuid,
        relation: EdgeRelation,
        weight: f64,
        metadata: Option<serde_json::Value>,
    ) -> Result<khive_storage::Edge, String> {
        self.link_cross_backend_observed(
            namespace, source_id, target_id, relation, weight, metadata, false,
        )
        .await
        .map(|row| row.edge)
    }

    /// Observable, policy-aware form of [`Self::link_cross_backend`].
    #[allow(clippy::too_many_arguments)]
    pub async fn link_cross_backend_observed(
        &self,
        namespace: &Namespace,
        source_id: Uuid,
        target_id: Uuid,
        relation: EdgeRelation,
        weight: f64,
        metadata: Option<serde_json::Value>,
        resurrect: bool,
    ) -> Result<khive_storage::EdgeUpsertResult, String> {
        let src_located = self
            .locate_endpoint(source_id, namespace)
            .await
            .ok_or_else(|| format!("node {source_id} not found on any backend"))?;
        let tgt_located = self
            .locate_endpoint(target_id, namespace)
            .await
            .ok_or_else(|| format!("node {target_id} not found on any backend"))?;

        let src_backend = src_located.backend_id.clone();
        let tgt_backend = tgt_located.backend_id.clone();

        let src_runtime = self
            .registry
            .get(&src_backend)
            .map(|e| Arc::clone(&e.runtime))
            .ok_or_else(|| format!("backend {src_backend} not registered"))?;

        let token = src_runtime
            .authorize(namespace.clone())
            .map_err(|e: khive_runtime::RuntimeError| e.to_string())?;

        let cross_backend = src_backend.as_str() != tgt_backend.as_str();

        let metadata = if !cross_backend {
            // Same-backend: full endpoint validation including existence and kind checks.
            src_runtime
                .validate_link_endpoints(&token, source_id, target_id, relation)
                .await
                .map_err(|e| e.to_string())?;
            metadata
        } else if relation == EdgeRelation::Annotates {
            // Cross-backend annotates: `locate_endpoint` already resolved each
            // endpoint's substrate kind using the same by-ID order `get` uses
            // (ADR-002 rule 1 parity, #674), including edge-substrate targets
            // that `resolve_primary`/`Resolved` cannot express — no extra
            // cross-backend DB lookup is needed.
            src_runtime
                .validate_annotates_endpoint_kinds(
                    source_id,
                    target_id,
                    Some(src_located.kind),
                    Some(tgt_located.kind),
                )
                .map_err(|e| e.to_string())?;
            metadata
        } else {
            // Cross-backend, non-annotates: the target entity lives on a different backend so the source
            // runtime cannot resolve it via its own DB. Fetch each endpoint from its
            // respective backend and validate the ADR-002 kind-pairing rules using the
            // pre-fetched records (no cross-backend DB lookup required).
            let tgt_runtime = self
                .registry
                .get(&tgt_backend)
                .map(|e| Arc::clone(&e.runtime))
                .ok_or_else(|| format!("backend {tgt_backend} not registered"))?;
            let tgt_token = tgt_runtime
                .authorize(namespace.clone())
                .map_err(|e: khive_runtime::RuntimeError| e.to_string())?;
            let src_resolved = src_runtime
                .resolve_primary(&token, source_id)
                .await
                .map_err(|e| e.to_string())?;
            let tgt_resolved = tgt_runtime
                .resolve_primary(&tgt_token, target_id)
                .await
                .map_err(|e| e.to_string())?;
            src_runtime
                .validate_link_endpoints_by_resolved(
                    source_id,
                    target_id,
                    relation,
                    src_resolved.as_ref(),
                    tgt_resolved.as_ref(),
                )
                .map_err(|e| e.to_string())?;
            let source_entity_kind = match src_resolved.as_ref() {
                Some(Resolved::Entity(entity)) => Some(entity.kind.as_str()),
                _ => None,
            };
            let target_entity_kind = match tgt_resolved.as_ref() {
                Some(Resolved::Entity(entity)) => Some(entity.kind.as_str()),
                _ => None,
            };
            KhiveRuntime::prepare_link_metadata(
                relation,
                source_entity_kind,
                target_entity_kind,
                metadata,
            )
        };
        let target_backend_stamp = if cross_backend {
            Some(tgt_backend.as_str().to_string())
        } else {
            None
        };

        let edge = src_runtime
            .link_with_target_backend_observed(
                &token,
                source_id,
                target_id,
                src_located.kind,
                tgt_located.kind,
                relation,
                weight,
                metadata,
                target_backend_stamp,
                resurrect,
            )
            .await
            .map_err(|e| e.to_string())?;

        Ok(edge)
    }

    // ---- D4: Fan-out search ----

    /// Broadcast a validated KG search request to all registered backends in
    /// parallel. One selected backend passes its ranking evidence through;
    /// multiple selected backends use outer RRF (shared default k). Every filter in the
    /// request reaches the matching runtime search method on every backend.
    ///
    /// Per-backend errors are captured in [`BackendSearchResult::error`] — a single
    /// failing backend does NOT abort the fan-out.
    /// A stopped caller request returns its typed error instead of a partial page.
    ///
    /// Authorizes each backend token against `namespace` alone (visible set
    /// `[namespace]`) — see [`Self::fan_out_search_with_visibility`] for the
    /// caller-widened-visibility variant the MCP coordinator boundary uses.
    pub async fn fan_out_search(
        &self,
        request: &ValidatedSearchRequest,
        namespace: &Namespace,
    ) -> RuntimeResult<(Vec<SearchHit>, Vec<NoteSearchHit>, Vec<BackendSearchResult>)> {
        self.fan_out_search_with_visibility(request, namespace, &[])
            .await
    }

    /// Same as [`Self::fan_out_search`], but authorizes each backend token
    /// with an explicit extra read-visibility set.
    ///
    /// `extra_visible` mirrors the normal registry dispatch path's
    /// `['local'] ∪ visible_namespaces` widening
    /// (`khive_runtime::pack::VerbRegistry::dispatch_with_identity`) — pass
    /// `&[]` (equivalent to [`Self::fan_out_search`]) to authorize against
    /// `namespace` alone, or the caller's resolved extra-visible set to widen
    /// read visibility the same way the single-backend registry path does.
    /// An explicit `namespace=` request parameter intentionally narrows
    /// visibility and must be passed as `&[]` by the caller — this method
    /// does not itself distinguish explicit from default namespace
    /// resolution.
    pub async fn fan_out_search_with_visibility(
        &self,
        request: &ValidatedSearchRequest,
        namespace: &Namespace,
        extra_visible: &[Namespace],
    ) -> RuntimeResult<(Vec<SearchHit>, Vec<NoteSearchHit>, Vec<BackendSearchResult>)> {
        ensure_search_active()?;
        self.validate_rerank_spaces(request)?;
        let started = search_profile::start();
        let (mut entity_hits, mut note_hits, per_backend) = self
            .fan_out_search_candidates_with_visibility(request, namespace, extra_visible, None)
            .await;
        ensure_search_active()?;
        search_profile::fanout(started, &entity_hits, &note_hits, &per_backend);
        self.rerank_search_hits(request, namespace, extra_visible, &mut entity_hits)
            .await?;
        let started = search_profile::start();
        self.finalize_search_hits(&mut entity_hits, &mut note_hits, request, namespace)
            .await?;
        search_profile::stage("finalize", started, &[]);
        Ok((entity_hits, note_hits, per_backend))
    }

    /// Coordinated search keeps the sealed actor and read scope from dispatch
    /// across each backend, rather than using the backend's configured actor.
    pub async fn fan_out_search_with_token(
        &self,
        request: &ValidatedSearchRequest,
        token: &NamespaceToken,
        args: &serde_json::Value,
        extra_visible: &[Namespace],
    ) -> RuntimeResult<(Vec<SearchHit>, Vec<NoteSearchHit>, Vec<BackendSearchResult>)> {
        ensure_search_active()?;
        if request.substrate() == SearchSubstrate::Entity {
            return self
                .fan_out_search_with_visibility(request, token.gate_namespace(), extra_visible)
                .await;
        }
        let started = search_profile::start();
        let (mut entity_hits, mut note_hits, per_backend) = self
            .fan_out_search_candidates_with_visibility(
                request,
                token.namespace(),
                extra_visible,
                Some((token, args)),
            )
            .await;
        ensure_search_active()?;
        search_profile::fanout(started, &entity_hits, &note_hits, &per_backend);
        let started = search_profile::start();
        self.finalize_search_hits(&mut entity_hits, &mut note_hits, request, token.namespace())
            .await?;
        search_profile::stage("finalize", started, &[]);
        Ok((entity_hits, note_hits, per_backend))
    }

    async fn fan_out_search_candidates_with_visibility(
        &self,
        request: &ValidatedSearchRequest,
        namespace: &Namespace,
        extra_visible: &[Namespace],
        caller: Option<(&NamespaceToken, &serde_json::Value)>,
    ) -> (Vec<SearchHit>, Vec<NoteSearchHit>, Vec<BackendSearchResult>) {
        let (entities, notes, backends, _) = self
            .fan_out_search_candidates_with_count(request, namespace, extra_visible, caller)
            .await;
        (entities, notes, backends)
    }

    /// Keep status counts only from successful backend legs accepted before the
    /// shared deadline. The result and backend DTOs retain their existing shape.
    pub async fn fan_out_search_with_token_and_count(
        &self,
        request: &ValidatedSearchRequest,
        token: &NamespaceToken,
        args: &serde_json::Value,
        extra_visible: &[Namespace],
    ) -> RuntimeResult<(
        Vec<SearchHit>,
        Vec<NoteSearchHit>,
        Vec<BackendSearchResult>,
        u64,
    )> {
        ensure_search_active()?;
        if request.substrate() == SearchSubstrate::Entity {
            let (entities, notes, backends) = self
                .fan_out_search_with_visibility(request, token.gate_namespace(), extra_visible)
                .await?;
            return Ok((entities, notes, backends, 0));
        }
        let started = search_profile::start();
        let (mut entity_hits, mut note_hits, per_backend, dropped) = self
            .fan_out_search_candidates_with_count(
                request,
                token.namespace(),
                extra_visible,
                Some((token, args)),
            )
            .await;
        ensure_search_active()?;
        search_profile::fanout(started, &entity_hits, &note_hits, &per_backend);
        let started = search_profile::start();
        self.finalize_search_hits(&mut entity_hits, &mut note_hits, request, token.namespace())
            .await?;
        search_profile::stage("finalize", started, &[]);
        Ok((entity_hits, note_hits, per_backend, dropped))
    }

    async fn fan_out_search_candidates_with_count(
        &self,
        request: &ValidatedSearchRequest,
        namespace: &Namespace,
        extra_visible: &[Namespace],
        caller: Option<(&NamespaceToken, &serde_json::Value)>,
    ) -> (
        Vec<SearchHit>,
        Vec<NoteSearchHit>,
        Vec<BackendSearchResult>,
        u64,
    ) {
        let search_notes = request.substrate() == SearchSubstrate::Note;
        let note_status = request.note_status();
        let requested_substrate = if search_notes {
            SubstrateKind::Note
        } else {
            SubstrateKind::Entity
        };
        let search_limit = rrf_fanout_search_limit(request);
        let props_filter_owned = request.properties().cloned();
        let tags_owned = request.tags().to_vec();
        let kind_filter_owned = request.kind_filter().map(str::to_string);
        let requested_kind = kind_filter_owned.clone().unwrap_or_else(|| {
            if search_notes {
                "note".to_string()
            } else {
                "entity".to_string()
            }
        });
        let entity_type_owned = request.entity_type().map(str::to_string);
        let include_superseded = request.include_superseded();

        let entries: Vec<(BackendId, Arc<KhiveRuntime>)> = self
            .registry
            .iter()
            .filter(|entry| entry.serves(requested_substrate))
            .map(|e| (e.id.clone(), Arc::clone(&e.runtime)))
            .collect();

        if entries.is_empty() {
            return (vec![], vec![], vec![], 0);
        }

        let timeout_ms = backend_search_timeout_ms();
        let timeout_dur = Duration::from_millis(timeout_ms);
        let request_deadline = khive_storage::effective_request_read_deadline(
            khive_storage::RequestReadDeadline::after(timeout_dur),
        );

        if entries.len() == 1 {
            let (backend_id, runtime) = &entries[0];
            let phase_trace = khive_storage::request_context::SearchPhaseTrace::new();
            let token_result = khive_storage::request_context::scope_search_phase_trace(
                phase_trace.clone(),
                async { search_token(runtime, namespace, extra_visible, caller, search_notes) },
            )
            .await;
            let (token, mailbox) = match token_result {
                Ok(t) => t,
                Err(e) => {
                    tracing::warn!(
                        error = %bounded_backend_cause_for_log(&e.to_string()),
                        "fan_out_search: authorization denied for namespace"
                    );
                    let backend_result = BackendSearchResult {
                        backend_id: backend_id.clone(),
                        hits: vec![],
                        note_hits: vec![],
                        error: Some(BackendSearchFailure::from_runtime_error(e)),
                        vector_error: None,
                    };
                    return (vec![], vec![], vec![backend_result], 0);
                }
            };
            // The single-backend early return has no
            // spawned task to bound with the fan-out timeout loop below, so
            // both awaits are wrapped directly in the same
            // `backend_search_timeout_ms()` budget — an unbounded await here
            // would leave a hung single-backend deployment's search
            // unbounded even though the multi-backend path is bounded.
            #[cfg(test)]
            let should_hang = self
                .hang_backend_ids
                .iter()
                .any(|id| id == backend_id.as_str());
            #[cfg(not(test))]
            let should_hang = false;
            #[cfg(test)]
            let phase_deadline_error = self
                .phase_deadline_error_backend
                .as_ref()
                .and_then(|(id, phase)| (id == backend_id.as_str()).then_some(*phase));
            #[cfg(not(test))]
            let phase_deadline_error: Option<
                khive_storage::request_context::SearchPhase,
            > = None;
            if search_notes {
                let search_fut = async {
                    if should_hang {
                        std::future::pending::<()>().await;
                        unreachable!("a pending future never resolves");
                    }
                    if let Some(phase) = phase_deadline_error {
                        let _phase = khive_storage::request_context::enter_search_phase(phase);
                        khive_storage::request_context::wait_for_request_read_cancellation().await;
                        return Err(RuntimeError::Storage(
                            khive_storage::StorageError::Timeout {
                                operation: "held search phase".into(),
                            },
                        ));
                    }
                    runtime
                        .backend()
                        .pool_arc()
                        .record_search_dispatch(backend_id.as_str(), &requested_kind);
                    let (mut outcome, dropped) = runtime
                        .search_notes_outcome_with_text_mode_and_status(
                            &token,
                            request.query(),
                            search_limit,
                            request.kind_filter(),
                            include_superseded,
                            &tags_owned,
                            props_filter_owned.as_ref(),
                            request.text_mode(),
                            note_status.expect("validated note search has a status selector"),
                            mailbox.as_ref(),
                        )
                        .await?;
                    if let Some(view) = &mailbox {
                        scope_note_search_hits(runtime, &token, view, &mut outcome.hits).await?;
                    }
                    Ok::<_, RuntimeError>((outcome, dropped))
                };
                let search_fut = khive_storage::request_context::scope_search_phase_trace(
                    phase_trace.clone(),
                    search_fut,
                );
                let deadline_snapshot_store = std::sync::OnceLock::new();
                let search_fut = search_with_deadline_snapshot(
                    Box::pin(search_fut),
                    phase_trace.clone(),
                    request_deadline.async_at(),
                    &deadline_snapshot_store,
                );
                let search_fut =
                    khive_storage::scope_request_read_deadline_at(request_deadline, search_fut);
                tokio::pin!(search_fut);
                match tokio::time::timeout_at(request_deadline.async_at(), &mut search_fut).await {
                    Ok((Ok((outcome, dropped)), None)) => {
                        let filtered_note_hits: Vec<NoteSearchHit> = outcome
                            .hits
                            .iter()
                            .filter(|hit| {
                                request
                                    .source()
                                    .is_none_or(|expected| hit.source == expected)
                            })
                            .cloned()
                            .collect();
                        let backend_result = BackendSearchResult {
                            backend_id: backend_id.clone(),
                            hits: vec![],
                            note_hits: outcome.hits,
                            error: None,
                            vector_error: outcome.vector_error,
                        };
                        return (vec![], filtered_note_hits, vec![backend_result], dropped);
                    }
                    Ok((Err(e), None)) => {
                        let backend_result = BackendSearchResult {
                            backend_id: backend_id.clone(),
                            hits: vec![],
                            note_hits: vec![],
                            error: Some(BackendSearchFailure::from_runtime_error(e)),
                            vector_error: None,
                        };
                        return (vec![], vec![], vec![backend_result], 0);
                    }
                    Ok((_late, Some(phase_snapshot))) => {
                        search_profile::backend_deadline(
                            backend_id.as_str(),
                            "completed_after_deadline",
                            "deadline_capture",
                            &phase_snapshot,
                        );
                        tracing::warn!(
                            backend = %bounded_backend_id_for_log(backend_id.as_str()),
                            timeout_ms,
                            in_flight_phase = %phase_snapshot.in_flight_phase,
                            phase_elapsed_ms = phase_snapshot.phase_elapsed_ms,
                            active_phases = %phase_snapshot.active_phases,
                            completed_phases = %phase_snapshot.completed_phases,
                            "backend search task completed after the shared request deadline"
                        );
                        let backend_result = BackendSearchResult {
                            backend_id: backend_id.clone(),
                            hits: vec![],
                            note_hits: vec![],
                            error: Some(BackendSearchFailure::timeout(timeout_ms)),
                            vector_error: None,
                        };
                        return (vec![], vec![], vec![backend_result], 0);
                    }
                    Err(_elapsed) => {
                        let (phase_snapshot, snapshot_origin) = deadline_snapshot_with_origin(
                            deadline_snapshot_store.get().cloned(),
                            &phase_trace,
                        );
                        let _ = tokio::time::timeout(
                            khive_db::sqlite_interrupt_grace_from_env(),
                            &mut search_fut,
                        )
                        .await;
                        search_profile::backend_deadline(
                            backend_id.as_str(),
                            "timed_out",
                            snapshot_origin,
                            &phase_snapshot,
                        );
                        tracing::warn!(
                            backend = %bounded_backend_id_for_log(backend_id.as_str()),
                            timeout_ms,
                            in_flight_phase = %phase_snapshot.in_flight_phase,
                            phase_elapsed_ms = phase_snapshot.phase_elapsed_ms,
                            active_phases = %phase_snapshot.active_phases,
                            completed_phases = %phase_snapshot.completed_phases,
                            "backend search task timed out"
                        );
                        let backend_result = BackendSearchResult {
                            backend_id: backend_id.clone(),
                            hits: vec![],
                            note_hits: vec![],
                            error: Some(BackendSearchFailure::timeout(timeout_ms)),
                            vector_error: None,
                        };
                        return (vec![], vec![], vec![backend_result], 0);
                    }
                }
            } else {
                let search_fut = async {
                    if should_hang {
                        std::future::pending::<()>().await;
                        unreachable!("a pending future never resolves");
                    }
                    if let Some(phase) = phase_deadline_error {
                        let _phase = khive_storage::request_context::enter_search_phase(phase);
                        khive_storage::request_context::wait_for_request_read_cancellation().await;
                        return Err(RuntimeError::Storage(
                            khive_storage::StorageError::Timeout {
                                operation: "held search phase".into(),
                            },
                        ));
                    }
                    runtime
                        .backend()
                        .pool_arc()
                        .record_search_dispatch(backend_id.as_str(), &requested_kind);
                    runtime
                        .hybrid_search_outcome_with_text_mode(
                            &token,
                            request.query(),
                            search_limit,
                            request.kind_filter(),
                            request.entity_type(),
                            &tags_owned,
                            props_filter_owned.as_ref(),
                            request.text_mode(),
                        )
                        .await
                };
                let search_fut = khive_storage::request_context::scope_search_phase_trace(
                    phase_trace.clone(),
                    search_fut,
                );
                let deadline_snapshot_store = std::sync::OnceLock::new();
                let search_fut = search_with_deadline_snapshot(
                    Box::pin(search_fut),
                    phase_trace.clone(),
                    request_deadline.async_at(),
                    &deadline_snapshot_store,
                );
                let search_fut =
                    khive_storage::scope_request_read_deadline_at(request_deadline, search_fut);
                tokio::pin!(search_fut);
                match tokio::time::timeout_at(request_deadline.async_at(), &mut search_fut).await {
                    Ok((Ok(outcome), None)) => {
                        let filtered_hits: Vec<SearchHit> = outcome
                            .hits
                            .iter()
                            .filter(|hit| {
                                request
                                    .source()
                                    .is_none_or(|expected| hit.source == expected)
                            })
                            .cloned()
                            .collect();
                        let backend_result = BackendSearchResult {
                            backend_id: backend_id.clone(),
                            hits: outcome.hits,
                            note_hits: vec![],
                            error: None,
                            vector_error: outcome.vector_error,
                        };
                        return (filtered_hits, vec![], vec![backend_result], 0);
                    }
                    Ok((Err(e), None)) => {
                        let backend_result = BackendSearchResult {
                            backend_id: backend_id.clone(),
                            hits: vec![],
                            note_hits: vec![],
                            error: Some(BackendSearchFailure::from_runtime_error(e)),
                            vector_error: None,
                        };
                        return (vec![], vec![], vec![backend_result], 0);
                    }
                    Ok((_late, Some(phase_snapshot))) => {
                        search_profile::backend_deadline(
                            backend_id.as_str(),
                            "completed_after_deadline",
                            "deadline_capture",
                            &phase_snapshot,
                        );
                        tracing::warn!(
                            backend = %bounded_backend_id_for_log(backend_id.as_str()),
                            timeout_ms,
                            in_flight_phase = %phase_snapshot.in_flight_phase,
                            phase_elapsed_ms = phase_snapshot.phase_elapsed_ms,
                            active_phases = %phase_snapshot.active_phases,
                            completed_phases = %phase_snapshot.completed_phases,
                            "backend search task completed after the shared request deadline"
                        );
                        let backend_result = BackendSearchResult {
                            backend_id: backend_id.clone(),
                            hits: vec![],
                            note_hits: vec![],
                            error: Some(BackendSearchFailure::timeout(timeout_ms)),
                            vector_error: None,
                        };
                        return (vec![], vec![], vec![backend_result], 0);
                    }
                    Err(_elapsed) => {
                        let (phase_snapshot, snapshot_origin) = deadline_snapshot_with_origin(
                            deadline_snapshot_store.get().cloned(),
                            &phase_trace,
                        );
                        let _ = tokio::time::timeout(
                            khive_db::sqlite_interrupt_grace_from_env(),
                            &mut search_fut,
                        )
                        .await;
                        search_profile::backend_deadline(
                            backend_id.as_str(),
                            "timed_out",
                            snapshot_origin,
                            &phase_snapshot,
                        );
                        tracing::warn!(
                            backend = %bounded_backend_id_for_log(backend_id.as_str()),
                            timeout_ms,
                            in_flight_phase = %phase_snapshot.in_flight_phase,
                            phase_elapsed_ms = phase_snapshot.phase_elapsed_ms,
                            active_phases = %phase_snapshot.active_phases,
                            completed_phases = %phase_snapshot.completed_phases,
                            "backend search task timed out"
                        );
                        let backend_result = BackendSearchResult {
                            backend_id: backend_id.clone(),
                            hits: vec![],
                            note_hits: vec![],
                            error: Some(BackendSearchFailure::timeout(timeout_ms)),
                            vector_error: None,
                        };
                        return (vec![], vec![], vec![backend_result], 0);
                    }
                }
            }
        }

        let query = request.query().to_string();
        let ns = namespace.clone();
        let extra_visible_owned = extra_visible.to_vec();
        let caller_owned = caller.map(|(token, args)| (token.clone(), args.clone()));

        #[cfg(test)]
        let fail_id: Option<String> = self.fail_backend_id.clone();
        #[cfg(not(test))]
        let fail_id: Option<String> = None;
        #[cfg(test)]
        let panic_id: Option<String> = self.panic_backend_id.clone();
        #[cfg(not(test))]
        let panic_id: Option<String> = None;
        #[cfg(test)]
        let hang_ids: Vec<String> = self.hang_backend_ids.clone();
        #[cfg(not(test))]
        let hang_ids: Vec<String> = Vec::new();
        #[cfg(test)]
        let delay_backend = self.delay_backend.clone();
        #[cfg(not(test))]
        let delay_backend: Option<(String, Duration)> = None;
        #[cfg(test)]
        let phase_hold_backend = self.phase_hold_backend.clone();
        #[cfg(not(test))]
        let phase_hold_backend: Option<(
            String,
            khive_storage::request_context::SearchPhase,
        )> = None;

        let fan_out_started = search_profile::start();
        let mut handles = Vec::with_capacity(entries.len());
        for (backend_id, runtime) in entries {
            let q = query.clone();
            let ns = ns.clone();
            let extra_visible_task = extra_visible_owned.clone();
            let kf = kind_filter_owned.clone();
            let requested_kind = requested_kind.clone();
            let et = entity_type_owned.clone();
            let pf = props_filter_owned.clone();
            let tg = tags_owned.clone();
            let sl = search_limit;
            let text_mode = request.text_mode();
            let caller = caller_owned.clone();
            let should_fail = fail_id
                .as_deref()
                .map(|id| id == backend_id.as_str())
                .unwrap_or(false);
            let should_panic = panic_id
                .as_deref()
                .map(|id| id == backend_id.as_str())
                .unwrap_or(false);
            let should_hang = hang_ids.iter().any(|id| id == backend_id.as_str());
            let delay = delay_backend
                .as_ref()
                .and_then(|(id, delay)| (id == backend_id.as_str()).then_some(*delay));
            let phase_hold = phase_hold_backend
                .as_ref()
                .and_then(|(id, phase)| (id == backend_id.as_str()).then_some(*phase));
            #[cfg(test)]
            let entity_override: Option<Vec<SearchHit>> = self
                .entity_hits_override
                .as_ref()
                .and_then(|m| m.get(backend_id.as_str()))
                .cloned();
            #[cfg(not(test))]
            let entity_override: Option<Vec<SearchHit>> = None;
            #[cfg(test)]
            let note_override: Option<Vec<NoteSearchHit>> = self
                .note_hits_override
                .as_ref()
                .and_then(|m| m.get(backend_id.as_str()))
                .cloned();
            #[cfg(not(test))]
            let note_override: Option<Vec<NoteSearchHit>> = None;
            let joined_backend_id = backend_id.clone();
            let phase_trace = khive_storage::request_context::SearchPhaseTrace::new();
            let task_trace = phase_trace.clone();
            let search = async move {
                if should_panic {
                    panic!("injected backend search panic");
                }
                if should_hang {
                    // Never resolves — exercises the fan-out timeout.
                    std::future::pending::<()>().await;
                    unreachable!("a pending future never resolves");
                }
                if let Some(delay) = delay {
                    tokio::time::sleep(delay).await;
                }
                if should_fail {
                    return (
                        backend_id,
                        Err(khive_runtime::RuntimeError::Internal(
                            "injected failure".to_string(),
                        )),
                        None::<Vec<NoteSearchHit>>,
                        None,
                        0,
                    );
                }
                if search_notes && caller.is_none() {
                    if let Some(hits) = note_override.as_ref() {
                        return (backend_id, Ok(vec![]), Some(hits.clone()), None, 0);
                    }
                }
                if !search_notes {
                    if let Some(hits) = entity_override {
                        return (backend_id, Ok(hits), None, None, 0);
                    }
                }
                let (token, mailbox) = match search_token(
                    &runtime,
                    &ns,
                    &extra_visible_task,
                    caller.as_ref().map(|(token, args)| (token, args)),
                    search_notes,
                ) {
                    Ok(t) => t,
                    Err(e) => {
                        tracing::warn!(
                            error = %bounded_backend_cause_for_log(&e.to_string()),
                            "fan_out_search: authorization denied for namespace"
                        );
                        return (backend_id, Err(e), None, None, 0);
                    }
                };
                if let Some(phase) = phase_hold {
                    let _phase = task_trace.enter(phase);
                    std::future::pending::<()>().await;
                    unreachable!("a held search phase never resolves");
                }
                if search_notes {
                    if let Some(mut hits) = note_override {
                        if let Some(view) = &mailbox {
                            if let Err(error) =
                                scope_note_search_hits(&runtime, &token, view, &mut hits).await
                            {
                                return (backend_id, Err(error), None, None, 0);
                            }
                        }
                        return (backend_id, Ok(vec![]), Some(hits), None, 0);
                    }
                }
                runtime
                    .backend()
                    .pool_arc()
                    .record_search_dispatch(backend_id.as_str(), &requested_kind);
                if search_notes {
                    let result = runtime
                        .search_notes_outcome_with_text_mode_and_status(
                            &token,
                            &q,
                            sl,
                            kf.as_deref(),
                            include_superseded,
                            &tg,
                            pf.as_ref(),
                            text_mode,
                            note_status.expect("validated note search has a status selector"),
                            mailbox.as_ref(),
                        )
                        .await;
                    match result {
                        // Full search_limit-bounded window is retained here —
                        // truncating to the caller's limit per backend
                        // would remove candidates the RRF merge needs to fairly
                        // rank a hit that only places #2+ on any single backend.
                        // Finalization applies the floor and requested order
                        // before imposing the caller's limit.
                        Ok((mut outcome, dropped)) => {
                            if let Some(view) = &mailbox {
                                if let Err(error) = scope_note_search_hits(
                                    &runtime,
                                    &token,
                                    view,
                                    &mut outcome.hits,
                                )
                                .await
                                {
                                    return (backend_id, Err(error), None, None, 0);
                                }
                            }
                            (
                                backend_id,
                                Ok(vec![]),
                                Some(outcome.hits),
                                outcome.vector_error,
                                dropped,
                            )
                        }
                        Err(e) => (backend_id, Err(e), None, None, 0),
                    }
                } else {
                    let result = runtime
                        .hybrid_search_outcome_with_text_mode(
                            &token,
                            &q,
                            sl,
                            kf.as_deref(),
                            et.as_deref(),
                            &tg,
                            pf.as_ref(),
                            text_mode,
                        )
                        .await;
                    match result {
                        // See the note-substrate arm above: no per-backend
                        // truncation before RRF merge.
                        Ok(outcome) => {
                            (backend_id, Ok(outcome.hits), None, outcome.vector_error, 0)
                        }
                        Err(e) => (backend_id, Err(e), None, None, 0),
                    }
                }
            };
            let scope_trace = phase_trace.clone();
            let deadline_trace = phase_trace.clone();
            let deadline_snapshot_store = Arc::new(std::sync::OnceLock::new());
            let worker_deadline_snapshot_store = Arc::clone(&deadline_snapshot_store);
            let phase_deadline = request_deadline.async_at();
            let search = async move {
                let search =
                    khive_storage::request_context::scope_search_phase_trace(scope_trace, search);
                tokio::pin!(search);
                let deadline_snapshot = tokio::select! {
                    biased;
                    _ = tokio::time::sleep_until(phase_deadline) => {
                        let snapshot = deadline_trace.snapshot();
                        let _ = worker_deadline_snapshot_store.set(snapshot.clone());
                        Some(snapshot)
                    }
                    result = &mut search => {
                        return (result, tokio::time::Instant::now(), None);
                    }
                };
                let result = search.await;
                (result, tokio::time::Instant::now(), deadline_snapshot)
            };
            let handle = tokio::spawn(KhiveRuntime::search_profile_inherit(
                khive_runtime::search_audit::inherit(khive_storage::inherit_request_read_context(
                    khive_storage::scope_request_read_deadline_at(request_deadline, search),
                )),
            ));
            handles.push((
                joined_backend_id,
                phase_trace,
                deadline_snapshot_store,
                handle,
            ));
        }

        let mut per_backend: Vec<BackendSearchResult> = Vec::new();
        let mut dropped_total = 0_u64;
        let mut entity_ranked_lists: Vec<Vec<SearchHit>> = Vec::new();
        let mut note_ranked_lists: Vec<Vec<NoteSearchHit>> = Vec::new();
        let interrupt_settlement_deadline =
            request_deadline.async_at() + khive_db::sqlite_interrupt_grace_from_env();
        for (joined_backend_id, phase_trace, deadline_snapshot_store, mut handle) in handles {
            let mut deadline_snapshot = None;
            let joined = if handle.is_finished() {
                Ok((&mut handle).await)
            } else {
                match tokio::time::timeout_at(request_deadline.async_at(), &mut handle).await {
                    Ok(result) => Ok(result),
                    Err(elapsed) => {
                        deadline_snapshot = Some(deadline_snapshot_with_origin(
                            deadline_snapshot_store.get().cloned(),
                            &phase_trace,
                        ));
                        let settled =
                            tokio::time::timeout_at(interrupt_settlement_deadline, &mut handle)
                                .await;
                        if settled.is_err() {
                            handle.abort();
                            let _ = (&mut handle).await;
                        }
                        // The grace window exists only to let SQLite tear down
                        // an interrupted statement and return its permit.  It
                        // must not extend the advertised request deadline.
                        Err(elapsed)
                    }
                }
            };
            let finished_at = fan_out_started.map(|_| match &joined {
                Ok(Ok((_, completed_at, _))) => *completed_at,
                _ => tokio::time::Instant::now(),
            });
            match joined {
                Ok(Ok((
                    (backend_id, Ok(hits), note_hits_opt, vector_error, dropped),
                    completed_at,
                    _,
                ))) if completed_at <= request_deadline.async_at() => {
                    let Some(total) = dropped_total.checked_add(dropped) else {
                        per_backend.push(BackendSearchResult {
                            backend_id,
                            hits: vec![],
                            note_hits: vec![],
                            error: Some(BackendSearchFailure::from_runtime_error(
                                RuntimeError::Internal(
                                    "note search status count exceeds u64".into(),
                                ),
                            )),
                            vector_error: None,
                        });
                        continue;
                    };
                    dropped_total = total;
                    let note_hits = note_hits_opt.unwrap_or_default();
                    if !hits.is_empty() {
                        entity_ranked_lists.push(hits.clone());
                    }
                    if !note_hits.is_empty() {
                        note_ranked_lists.push(note_hits.clone());
                    }
                    per_backend.push(BackendSearchResult {
                        backend_id,
                        hits,
                        note_hits,
                        error: None,
                        vector_error,
                    });
                }
                Ok(Ok(((backend_id, Err(e), _, _, _), completed_at, _)))
                    if completed_at <= request_deadline.async_at() =>
                {
                    per_backend.push(BackendSearchResult {
                        backend_id,
                        hits: vec![],
                        note_hits: vec![],
                        error: Some(BackendSearchFailure::from_runtime_error(e)),
                        vector_error: None,
                    });
                }
                Ok(Err(join_err)) => {
                    let error = khive_runtime::RuntimeError::Internal(format!(
                        "backend search task join failed: {join_err}"
                    ));
                    tracing::warn!(
                        backend = %bounded_backend_id_for_log(joined_backend_id.as_str()),
                        error = %bounded_backend_cause_for_log(&error.to_string()),
                        "backend search task failed"
                    );
                    per_backend.push(BackendSearchResult {
                        backend_id: joined_backend_id,
                        hits: vec![],
                        note_hits: vec![],
                        error: Some(BackendSearchFailure::from_runtime_error(error)),
                        vector_error: None,
                    });
                }
                Ok(Ok((_late_result, _completed_at, worker_deadline_snapshot))) => {
                    let (phase_snapshot, snapshot_origin) = worker_deadline_snapshot
                        .or_else(|| deadline_snapshot_store.get().cloned())
                        .map(|snapshot| (snapshot, "deadline_capture"))
                        .or(deadline_snapshot)
                        .unwrap_or_else(|| deadline_snapshot_with_origin(None, &phase_trace));
                    search_profile::backend_deadline(
                        joined_backend_id.as_str(),
                        "completed_after_deadline",
                        snapshot_origin,
                        &phase_snapshot,
                    );
                    tracing::warn!(
                        backend = %bounded_backend_id_for_log(joined_backend_id.as_str()),
                        timeout_ms,
                        in_flight_phase = %phase_snapshot.in_flight_phase,
                        phase_elapsed_ms = phase_snapshot.phase_elapsed_ms,
                        active_phases = %phase_snapshot.active_phases,
                        completed_phases = %phase_snapshot.completed_phases,
                        "backend search task completed after the shared request deadline"
                    );
                    per_backend.push(BackendSearchResult {
                        backend_id: joined_backend_id,
                        hits: vec![],
                        note_hits: vec![],
                        error: Some(BackendSearchFailure::timeout(timeout_ms)),
                        vector_error: None,
                    });
                }
                Err(_elapsed) => {
                    let (phase_snapshot, snapshot_origin) = deadline_snapshot
                        .or_else(|| {
                            deadline_snapshot_store
                                .get()
                                .cloned()
                                .map(|snapshot| (snapshot, "deadline_capture"))
                        })
                        .unwrap_or_else(|| deadline_snapshot_with_origin(None, &phase_trace));
                    search_profile::backend_deadline(
                        joined_backend_id.as_str(),
                        "timed_out",
                        snapshot_origin,
                        &phase_snapshot,
                    );
                    tracing::warn!(
                        backend = %bounded_backend_id_for_log(joined_backend_id.as_str()),
                        timeout_ms,
                        in_flight_phase = %phase_snapshot.in_flight_phase,
                        phase_elapsed_ms = phase_snapshot.phase_elapsed_ms,
                        active_phases = %phase_snapshot.active_phases,
                        completed_phases = %phase_snapshot.completed_phases,
                        "backend search task timed out"
                    );
                    per_backend.push(BackendSearchResult {
                        backend_id: joined_backend_id,
                        hits: vec![],
                        note_hits: vec![],
                        error: Some(BackendSearchFailure::timeout(timeout_ms)),
                        vector_error: None,
                    });
                }
            }
            if let (Some(started), Some(finished_at), Some(result)) =
                (fan_out_started, finished_at, per_backend.last())
            {
                search_profile::backend(result, finished_at.duration_since(started));
            }
        }

        let started = search_profile::start();
        let merged_entities =
            rrf_merge_entity_hits_filtered(entity_ranked_lists, usize::MAX, request.source());
        let merged_notes =
            rrf_merge_note_hits_filtered(note_ranked_lists, usize::MAX, request.source());
        search_profile::stage("merge", started, &[]);
        (merged_entities, merged_notes, per_backend, dropped_total)
    }
}

/// Retain whether the existing warning selected a timer capture or a fallback
/// observation. A fallback remains a fallback even if cleanup later fills the store.
fn deadline_snapshot_with_origin(
    captured: Option<khive_storage::request_context::SearchPhaseSnapshot>,
    trace: &khive_storage::request_context::SearchPhaseTrace,
) -> (
    khive_storage::request_context::SearchPhaseSnapshot,
    &'static str,
) {
    match captured {
        Some(snapshot) => (snapshot, "deadline_capture"),
        None => (trace.snapshot(), "fallback_observation"),
    }
}

/// Race one single-backend search against the request deadline instant, as the fan-out
/// worker does, so a search still in flight at the deadline is reported with the phase it
/// was in even when it then resolves: a deadline-aware wait (reader admission, checkout)
/// returns an error at the deadline instead of outliving the outer timeout. The snapshot is
/// also left in `store` for the arm that sees the outer timeout elapse first. Callers pass
/// the search boxed so its state lives on the heap: held inline, it made the caller's
/// future large enough to overflow a 2 MiB test thread stack in an unoptimized build.
async fn search_with_deadline_snapshot<F: std::future::Future>(
    search: F,
    trace: khive_storage::request_context::SearchPhaseTrace,
    deadline: tokio::time::Instant,
    store: &std::sync::OnceLock<khive_storage::request_context::SearchPhaseSnapshot>,
) -> (
    F::Output,
    Option<khive_storage::request_context::SearchPhaseSnapshot>,
) {
    tokio::pin!(search);
    let snapshot = tokio::select! {
        biased;
        _ = tokio::time::sleep_until(deadline) => trace.snapshot(),
        result = &mut search => return (result, None),
    };
    let _ = store.set(snapshot.clone());
    (search.await, Some(snapshot))
}

/// Per-backend fan-out search timeout: bounds how long a single
/// backend's search task may run before the coordinator gives up on it and
/// reports a timeout-specific error for that backend, so one hung backend
/// cannot block the whole fan-out from returning healthy siblings' results.
const DEFAULT_BACKEND_SEARCH_TIMEOUT_MS: u64 = 5_000;

/// Return the cached per-backend fan-out search timeout in milliseconds.
/// See `KHIVE_COORDINATOR_SEARCH_TIMEOUT_MS` in
/// `crates/kkernel/docs/api/configuration.md`.
fn backend_search_timeout_ms() -> u64 {
    static TIMEOUT_MS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *TIMEOUT_MS.get_or_init(|| {
        let ms = std::env::var("KHIVE_COORDINATOR_SEARCH_TIMEOUT_MS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(DEFAULT_BACKEND_SEARCH_TIMEOUT_MS);
        tracing::info!(
            target: "khive::config_lock",
            name = "KHIVE_COORDINATOR_SEARCH_TIMEOUT_MS",
            value = ms,
        );
        ms
    })
}

#[cfg(test)]
mod search_phase_trace_tests {
    use std::io::Write;
    use std::sync::{Arc, Mutex};

    use khive_pack_kg::handlers::ValidatedSearchRequest;
    use khive_runtime::{KhiveRuntime, PackRegistry, VerbRegistryBuilder};
    use khive_storage::request_context::SearchPhase;
    use khive_types::namespace::Namespace;

    use super::{search_profile, BackendRegistry, SubstrateCoordinator};

    #[derive(Clone, Default)]
    struct LogCapture(Arc<Mutex<Vec<u8>>>);

    impl Write for LogCapture {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    struct MakeLogCapture(LogCapture);

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for MakeLogCapture {
        type Writer = LogCapture;

        fn make_writer(&'a self) -> Self::Writer {
            self.0.clone()
        }
    }

    impl LogCapture {
        fn contents(&self) -> String {
            String::from_utf8(self.0.lock().unwrap().clone()).expect("captured logs are UTF-8")
        }
    }

    fn runtime() -> Arc<KhiveRuntime> {
        Arc::new(KhiveRuntime::memory().expect("memory runtime"))
    }

    fn search_request(query: &str) -> ValidatedSearchRequest {
        search_request_of_kind("entity", query)
    }

    fn search_request_of_kind(kind: &str, query: &str) -> ValidatedSearchRequest {
        let runtime = runtime();
        let mut builder = VerbRegistryBuilder::new();
        builder.with_gate(runtime.config().gate.clone());
        builder.with_default_namespace(runtime.config().default_namespace.as_str());
        builder.with_actor_id(runtime.config().actor_id.clone());
        PackRegistry::register_packs(&["kg".to_string()], (*runtime).clone(), &mut builder)
            .expect("register KG pack");
        let registry = builder.build().expect("build KG registry");
        runtime.install_edge_rules(registry.all_edge_rules());
        ValidatedSearchRequest::from_value(
            serde_json::json!({"kind": kind, "query": query, "limit": 10}),
            &registry,
        )
        .expect("valid search request")
    }

    fn subscriber(capture: LogCapture) -> impl tracing::Subscriber + Send + Sync + 'static {
        tracing_subscriber::fmt()
            .with_writer(MakeLogCapture(capture))
            .with_ansi(false)
            .without_time()
            .finish()
    }

    fn multi_backend_coordinator(held_phase: Option<SearchPhase>) -> SubstrateCoordinator {
        let mut registry = BackendRegistry::new();
        registry.register(
            khive_runtime::BackendId::parse("held").expect("backend id"),
            runtime(),
        );
        registry.register(
            khive_runtime::BackendId::parse("healthy").expect("backend id"),
            runtime(),
        );
        let coordinator = SubstrateCoordinator::new(registry);
        match held_phase {
            Some(phase) => coordinator.with_phase_hold_backend("held", phase),
            None => coordinator.with_hanging_backend("held"),
        }
    }

    fn profile_records(lines: &[String]) -> Vec<serde_json::Value> {
        lines
            .iter()
            .map(|line| serde_json::from_str(line).expect("profile JSON"))
            .collect()
    }

    fn assert_deadline_correlation(records: &[serde_json::Value], backend: &str) {
        let deadline = records
            .iter()
            .find(|record| record["s"] == "backend_deadline" && record["b"] == backend)
            .expect("backend deadline record");
        let backend_record = records
            .iter()
            .find(|record| record["s"] == "backend" && record["b"] == backend)
            .expect("backend timing record");
        let search = records
            .iter()
            .find(|record| record["s"] == "search")
            .expect("search timing record");
        assert!(deadline["c"].as_u64().is_some_and(|id| id > 0));
        assert_eq!(deadline["c"], backend_record["c"]);
        assert_eq!(deadline["c"], search["c"]);
        assert_eq!(deadline["o"], "timeout");
        assert_eq!(backend_record["o"], "timeout");
        assert!(deadline.get("us").is_none());
    }

    #[tokio::test(start_paused = true)]
    #[serial_test::serial(config_ledger)]
    async fn timeout_profile_correlates_the_held_backend_and_preserves_its_sibling() {
        let coordinator = multi_backend_coordinator(Some(SearchPhase::VectorEmbedding));
        let request = search_request("profile held embedding");
        let (result, lines) = search_profile::capture(search_profile::profiled(
            coordinator.fan_out_search(&request, &Namespace::local()),
        ))
        .await;
        let (_, _, per_backend) = result.expect("backend timeout preserves active parent search");
        assert!(khive_storage::ensure_request_read_active("search").is_ok());
        let records = profile_records(&lines);
        assert_deadline_correlation(&records, "held");
        let deadlines: Vec<_> = records
            .iter()
            .filter(|record| record["s"] == "backend_deadline")
            .collect();
        assert_eq!(deadlines.len(), 1, "{records:?}");
        assert_eq!(deadlines[0]["observation"], "timed_out");
        assert_eq!(deadlines[0]["in_flight_phase"], "vector_embedding");
        assert!(deadlines[0]["active_phases"]
            .as_str()
            .expect("active phases")
            .contains("vector_embedding="));
        assert_eq!(per_backend.len(), 2);
        let healthy = per_backend
            .iter()
            .find(|result| result.backend_id.as_str() == "healthy")
            .expect("healthy sibling retained");
        assert!(healthy.error.is_none());
        let held = per_backend
            .iter()
            .find(|result| result.backend_id.as_str() == "held")
            .expect("held backend retained");
        assert_eq!(
            held.error.as_ref().expect("timeout").kind,
            super::BackendSearchFailureKind::Timeout
        );
        assert!(held.hits.is_empty() && held.note_hits.is_empty());
    }

    #[tokio::test(start_paused = true)]
    #[serial_test::serial(config_ledger)]
    async fn single_backend_late_profiles_cover_entities_and_notes() {
        for (kind, phase, expected) in [
            (
                "entity",
                SearchPhase::EntityReaderAdmission,
                "entity_reader_admission",
            ),
            (
                "note",
                SearchPhase::NoteReaderAdmission,
                "note_reader_admission",
            ),
        ] {
            let coordinator = SubstrateCoordinator::single(runtime())
                .with_phase_deadline_error_backend("main", phase);
            let request = search_request_of_kind(kind, "profile late admission");
            let (result, lines) = search_profile::capture(search_profile::profiled(
                coordinator.fan_out_search(&request, &Namespace::local()),
            ))
            .await;
            let (hits, notes, per_backend) =
                result.expect("backend deadline remains a partial result");
            assert!(khive_storage::ensure_request_read_active("search").is_ok());
            let records = profile_records(&lines);
            assert_deadline_correlation(&records, "main");
            let deadlines: Vec<_> = records
                .iter()
                .filter(|record| record["s"] == "backend_deadline")
                .collect();
            assert_eq!(deadlines.len(), 1, "{kind}: {records:?}");
            assert_eq!(deadlines[0]["observation"], "completed_after_deadline");
            assert_eq!(deadlines[0]["snapshot_origin"], "deadline_capture");
            assert_eq!(deadlines[0]["in_flight_phase"], expected);
            assert!(hits.is_empty() && notes.is_empty());
            assert_eq!(per_backend.len(), 1);
            assert!(per_backend[0].hits.is_empty() && per_backend[0].note_hits.is_empty());
        }
    }

    #[tokio::test(start_paused = true)]
    #[serial_test::serial(config_ledger)]
    async fn single_backend_timeout_profiles_cover_entities_and_notes() {
        for kind in ["entity", "note"] {
            let coordinator = SubstrateCoordinator::single(runtime()).with_hanging_backend("main");
            let request = search_request_of_kind(kind, "profile unentered timeout");
            let (result, lines) = search_profile::capture(search_profile::profiled(
                coordinator.fan_out_search(&request, &Namespace::local()),
            ))
            .await;
            result.expect("backend timeout remains a partial result");
            assert!(khive_storage::ensure_request_read_active("search").is_ok());
            let records = profile_records(&lines);
            assert_deadline_correlation(&records, "main");
            let deadline = records
                .iter()
                .find(|record| record["s"] == "backend_deadline")
                .expect("single backend timeout profile");
            assert_eq!(deadline["observation"], "timed_out");
            assert_eq!(deadline["active_phases"], "none");
        }
    }

    #[tokio::test(start_paused = true)]
    #[serial_test::serial(config_ledger)]
    async fn fanout_late_completion_keeps_its_deadline_profile() {
        let mut registry = BackendRegistry::new();
        for name in ["first", "second"] {
            registry.register(
                khive_runtime::BackendId::parse(name).expect("backend id"),
                runtime(),
            );
        }
        let mut coordinator = SubstrateCoordinator::new(registry);
        // Derive collection order from the registry itself. The first task holds
        // settlement open while the second finishes after the result deadline.
        let ids: Vec<_> = coordinator
            .registry
            .iter()
            .map(|entry| entry.id.as_str().to_string())
            .collect();
        let first = &ids[0];
        let late = &ids[1];
        let delay = std::time::Duration::from_millis(super::backend_search_timeout_ms())
            + khive_db::sqlite_interrupt_grace_from_env() / 2;
        coordinator = coordinator
            .with_hanging_backend(first)
            .with_delayed_backend(late, delay);
        coordinator.entity_hits_override = Some(std::collections::HashMap::from([(
            late.clone(),
            Vec::new(),
        )]));
        let request = search_request("profile late fanout");
        let (result, lines) = search_profile::capture(search_profile::profiled(
            coordinator.fan_out_search(&request, &Namespace::local()),
        ))
        .await;
        let (hits, notes, per_backend) =
            result.expect("late backends preserve active parent search");
        assert!(khive_storage::ensure_request_read_active("search").is_ok());
        let records = profile_records(&lines);
        assert_deadline_correlation(&records, late);
        let deadline = records
            .iter()
            .find(|record| record["s"] == "backend_deadline" && record["b"] == late.as_str())
            .expect("late fanout deadline record");
        assert_eq!(deadline["observation"], "completed_after_deadline");
        assert_eq!(deadline["snapshot_origin"], "deadline_capture");
        assert_eq!(deadline["in_flight_phase"], "not_entered");
        assert!(hits.is_empty() && notes.is_empty());
        assert_eq!(per_backend.len(), 2);
        assert!(per_backend.iter().all(|result| {
            result
                .error
                .as_ref()
                .is_some_and(|error| error.kind == super::BackendSearchFailureKind::Timeout)
                && result.hits.is_empty()
                && result.note_hits.is_empty()
        }));
    }

    #[tokio::test]
    #[serial_test::serial(config_ledger)]
    async fn deadline_profile_preserves_frozen_phases_and_labels_fallbacks() {
        let trace = khive_storage::request_context::SearchPhaseTrace::new();
        let held = trace.enter(SearchPhase::VectorEmbedding);
        let frozen = trace.snapshot();
        drop(held);
        let (captured, captured_origin) =
            super::deadline_snapshot_with_origin(Some(frozen), &trace);
        let (fallback, fallback_origin) = super::deadline_snapshot_with_origin(None, &trace);
        let ((), lines) = search_profile::capture(search_profile::profiled(async {
            search_profile::backend_deadline("held", "timed_out", captured_origin, &captured);
            search_profile::backend_deadline("held", "timed_out", fallback_origin, &fallback);
        }))
        .await;
        let records = profile_records(&lines);
        assert_eq!(records[0]["snapshot_origin"], "deadline_capture");
        assert_eq!(records[0]["in_flight_phase"], "vector_embedding");
        assert!(records[0]["active_phases"]
            .as_str()
            .unwrap()
            .contains("vector_embedding="));
        assert_eq!(records[1]["snapshot_origin"], "fallback_observation");
        assert_eq!(records[1]["in_flight_phase"], "between_phases");
        assert_eq!(records[1]["active_phases"], "none");
        assert!(records[1]["completed_phases"]
            .as_str()
            .unwrap()
            .contains("vector_embedding="));
    }

    #[tokio::test(start_paused = true)]
    #[serial_test::serial(config_ledger)]
    async fn timeout_reports_the_held_search_phase() {
        for (phase, expected) in [
            (SearchPhase::TextSearch, "text_search"),
            (SearchPhase::VectorSearch, "vector_search"),
        ] {
            let capture = LogCapture::default();
            let guard = tracing::subscriber::set_default(subscriber(capture.clone()));
            let coordinator = multi_backend_coordinator(Some(phase));
            let request = search_request("phase trace timeout");
            let _ = coordinator
                .fan_out_search(&request, &Namespace::local())
                .await
                .expect("active search succeeds");
            drop(guard);
            let logs = capture.contents();

            assert!(
                logs.contains(&format!("in_flight_phase={expected}")),
                "timeout did not name {expected}: {logs}"
            );
            assert!(logs.contains("completed_phases=authorization="), "{logs}");
        }
    }

    #[tokio::test(start_paused = true)]
    #[serial_test::serial(config_ledger)]
    async fn timeout_before_any_phase_says_not_entered() {
        let capture = LogCapture::default();
        let guard = tracing::subscriber::set_default(subscriber(capture.clone()));
        let coordinator = multi_backend_coordinator(None);
        let request = search_request("no search phase entered");
        let _ = coordinator
            .fan_out_search(&request, &Namespace::local())
            .await
            .expect("active search succeeds");
        drop(guard);
        let logs = capture.contents();

        assert!(logs.contains("in_flight_phase=not_entered"), "{logs}");
        assert!(logs.contains("active_phases=none"), "{logs}");
        assert!(logs.contains("completed_phases=none"), "{logs}");
    }

    // The default deployment has one backend and no fan-out worker. A deadline-aware wait
    // there (reader admission) fails at the deadline rather than hanging, so the search
    // resolves with an error inside the outer timeout; the warning must still name the
    // phase that was in flight at the deadline.
    #[tokio::test(start_paused = true)]
    #[serial_test::serial(config_ledger)]
    async fn single_backend_deadline_error_names_the_held_search_phase() {
        for (kind, phase, expected) in [
            (
                "entity",
                SearchPhase::EntityReaderAdmission,
                "entity_reader_admission",
            ),
            (
                "note",
                SearchPhase::NoteReaderAdmission,
                "note_reader_admission",
            ),
        ] {
            let capture = LogCapture::default();
            let guard = tracing::subscriber::set_default(subscriber(capture.clone()));
            let coordinator = SubstrateCoordinator::single(runtime())
                .with_phase_deadline_error_backend("main", phase);
            let request = search_request_of_kind(kind, "single backend deadline");
            let _ = coordinator
                .fan_out_search(&request, &Namespace::local())
                .await
                .expect("active search succeeds");
            drop(guard);
            let logs = capture.contents();

            assert!(
                logs.contains(&format!("in_flight_phase={expected}")),
                "{kind} search deadline did not name {expected}: {logs}"
            );
            assert!(
                logs.contains("completed after the shared request deadline"),
                "{kind}: {logs}"
            );
            assert!(
                logs.contains("completed_phases=authorization="),
                "{kind}: {logs}"
            );
        }
    }

    #[tokio::test]
    #[serial_test::serial(config_ledger)]
    async fn completed_search_has_no_timeout_and_keeps_its_results() {
        let runtime = runtime();
        let namespace = Namespace::local();
        let token = runtime
            .authorize(namespace.clone())
            .expect("authorize search");
        runtime
            .create_entity_with_embedding_report(
                &token,
                "concept",
                None,
                "SearchPhaseTraceResult",
                Some("search phase result probe"),
                None,
                vec![],
            )
            .await
            .expect("create search result");
        let request = search_request("SearchPhaseTraceResult");
        let expected = runtime
            .hybrid_search_outcome_with_text_mode(
                &token,
                request.query(),
                super::rrf_fanout_search_limit(&request),
                request.kind_filter(),
                request.entity_type(),
                request.tags(),
                request.properties(),
                request.text_mode(),
            )
            .await
            .expect("direct backend search");

        let capture = LogCapture::default();
        let guard = tracing::subscriber::set_default(subscriber(capture.clone()));
        let mut registry = BackendRegistry::new();
        registry.register(
            khive_runtime::BackendId::parse("seeded").expect("backend id"),
            Arc::clone(&runtime),
        );
        registry.register(
            khive_runtime::BackendId::parse("empty").expect("backend id"),
            self::runtime(),
        );
        let coordinator = SubstrateCoordinator::new(registry);
        let (hits, _, per_backend) = coordinator
            .fan_out_search(&request, &namespace)
            .await
            .expect("active search succeeds");
        drop(guard);
        let logs = capture.contents();

        assert!(!logs.contains("backend search task timed out"), "{logs}");
        assert!(
            !logs.contains("backend search task completed after the shared request deadline"),
            "{logs}"
        );
        assert_eq!(per_backend.len(), 2);
        assert!(
            per_backend.iter().all(|backend| backend.error.is_none()),
            "a backend that finished in time reported an error"
        );
        assert!(!expected.hits.is_empty(), "control search found no result");
        let seeded = per_backend
            .iter()
            .find(|backend| backend.backend_id.as_str() == "seeded")
            .expect("seeded backend result");
        let hit_key = |hit: &khive_runtime::SearchHit| {
            (
                hit.entity_id,
                hit.score,
                hit.source,
                hit.title.clone(),
                hit.snippet.clone(),
            )
        };
        assert_eq!(
            seeded.hits.iter().map(hit_key).collect::<Vec<_>>(),
            expected.hits.iter().map(hit_key).collect::<Vec<_>>()
        );
        assert_eq!(
            hits.iter().map(|hit| hit.entity_id).collect::<Vec<_>>(),
            expected
                .hits
                .iter()
                .map(|hit| hit.entity_id)
                .collect::<Vec<_>>()
        );
    }

    #[tokio::test]
    #[serial_test::serial(config_ledger)]
    async fn a_traced_search_records_the_phases_it_ran() {
        let runtime = runtime();
        let token = runtime
            .authorize(Namespace::local())
            .expect("authorize search");
        runtime
            .create_entity_with_embedding_report(
                &token,
                "concept",
                None,
                "SearchPhaseBoundaryProbe",
                Some("search phase boundary probe"),
                None,
                vec![],
            )
            .await
            .expect("create search result");
        let request = search_request("SearchPhaseBoundaryProbe");
        let trace = khive_storage::request_context::SearchPhaseTrace::new();
        let outcome = khive_storage::request_context::scope_search_phase_trace(
            trace.clone(),
            runtime.hybrid_search_outcome_with_text_mode(
                &token,
                request.query(),
                super::rrf_fanout_search_limit(&request),
                request.kind_filter(),
                request.entity_type(),
                request.tags(),
                request.properties(),
                request.text_mode(),
            ),
        )
        .await
        .expect("traced search");
        assert!(!outcome.hits.is_empty(), "control search found no result");

        let snapshot = trace.snapshot();
        for phase in [
            "text_search=",
            "vector_search=",
            "fusion=",
            "entity_hydration=",
        ] {
            assert!(
                snapshot.completed_phases.contains(phase),
                "{phase} missing from {}",
                snapshot.completed_phases
            );
        }
        assert_eq!(snapshot.in_flight_phase, "between_phases");
        assert_eq!(snapshot.active_phases, "none");
    }
}

/// Per-backend fan-out over-fetch bound for RRF merge fairness.
///
/// Each backend must contribute more than just the caller's `limit` worth of
/// ranked candidates, or a candidate that ranks #2+ on multiple backends can
/// never out-fuse a rank-1 singleton that only one backend saw — truncating
/// to `limit` per backend removes it before the merge ever sees it.
/// `request.candidate_limit()` already widens the per-backend fetch for
/// request-filter recall; this widens further (bounded) so unfiltered
/// fan-out searches get the same fairness. The caller's `limit` is applied
/// exactly once in `finalize_search_hits`, after fusion, the score floor and
/// the requested ordering.
const RRF_FANOUT_MULTIPLIER: u32 = 10;
/// Same cap shape as `FILTERED_SCAN_CAP` in khive-pack-kg's search handler,
/// applied to the fan-out-wide candidate window.
const RRF_FANOUT_CAP: u32 = 500;

fn rrf_fanout_search_limit(request: &ValidatedSearchRequest) -> u32 {
    request
        .candidate_limit()
        .max(request.limit().saturating_mul(RRF_FANOUT_MULTIPLIER))
        .min(RRF_FANOUT_CAP)
}

// ---- RRF merge ----

/// Fuse ranked lists with RRF (shared default k), keep hits whose fused source passes
/// `source_filter`, then cut the filtered order to `limit`.
///
/// Each list is one arm and each hit carries its position in its own list. Later copies of an id
/// widen the source and fill a missing title or snippet, and the signals come from the
/// best-ranked appearance, with the earlier list winning a tie.
fn merge_labelled(
    arms: Vec<Vec<(Uuid, HitLabel)>>,
    limit: usize,
    source_filter: Option<SearchSource>,
) -> Vec<(Uuid, DeterministicScore, HitLabel)> {
    let mut fused = fuse_labelled(arms, DEFAULT_RRF_K, combine_best_ranked_evidence);
    fused.retain(|(_, _, label)| source_filter.is_none_or(|want| label.source == want));
    fused.truncate(limit);
    fused
}

/// Merge ranked entity hit lists via Reciprocal Rank Fusion with the shared default k.
#[cfg(test)]
pub(super) fn rrf_merge_entity_hits(lists: Vec<Vec<SearchHit>>, limit: usize) -> Vec<SearchHit> {
    rrf_merge_entity_hits_filtered(lists, limit, None)
}

pub(super) fn rrf_merge_entity_hits_filtered(
    lists: Vec<Vec<SearchHit>>,
    limit: usize,
    source_filter: Option<SearchSource>,
) -> Vec<SearchHit> {
    let mut arms = Vec::with_capacity(lists.len());
    for list in lists {
        let mut arm = Vec::with_capacity(list.len());
        for (rank, hit) in list.into_iter().enumerate() {
            let label = HitLabel {
                rank,
                signals: hit.signals,
                source: hit.source,
                title: hit.title,
                snippet: hit.snippet,
            };
            arm.push((hit.entity_id, label));
        }
        arms.push(arm);
    }

    let fused = merge_labelled(arms, limit, source_filter);
    let mut merged = Vec::with_capacity(fused.len());
    for (entity_id, score, label) in fused {
        merged.push(SearchHit {
            entity_id,
            score,
            rank_score_kind: khive_runtime::RankScoreKind::Rrf,
            signals: label.signals,
            source: label.source,
            title: label.title,
            snippet: label.snippet,
        });
    }
    merged
}

/// Merge ranked note hit lists via Reciprocal Rank Fusion with the shared default k.
#[cfg(test)]
pub(super) fn rrf_merge_note_hits(
    lists: Vec<Vec<NoteSearchHit>>,
    limit: usize,
) -> Vec<NoteSearchHit> {
    rrf_merge_note_hits_filtered(lists, limit, None)
}

pub(super) fn rrf_merge_note_hits_filtered(
    lists: Vec<Vec<NoteSearchHit>>,
    limit: usize,
    source_filter: Option<SearchSource>,
) -> Vec<NoteSearchHit> {
    let mut arms = Vec::with_capacity(lists.len());
    for list in lists {
        let mut arm = Vec::with_capacity(list.len());
        for (rank, hit) in list.into_iter().enumerate() {
            let label = HitLabel {
                rank,
                signals: hit.signals,
                source: hit.source,
                title: hit.title,
                snippet: hit.snippet,
            };
            arm.push((hit.note_id, label));
        }
        arms.push(arm);
    }

    let fused = merge_labelled(arms, limit, source_filter);
    let mut merged = Vec::with_capacity(fused.len());
    for (note_id, score, label) in fused {
        merged.push(NoteSearchHit {
            note_id,
            score,
            rank_score_kind: khive_runtime::RankScoreKind::Rrf,
            signals: label.signals,
            source: label.source,
            title: label.title,
            snippet: label.snippet,
        });
    }
    merged
}

// ---- futures_util shim ----
//
// `khive-runtime` pulls in `futures` transitively. We use `futures::future::join_all`
// through this local shim to avoid adding a direct `futures` dep on kkernel.
mod futures_util {
    pub mod future {
        pub async fn join_all<F: std::future::Future>(
            futs: Vec<F>,
        ) -> Vec<<F as std::future::Future>::Output> {
            let mut results = Vec::with_capacity(futs.len());
            for fut in futs {
                results.push(fut.await);
            }
            results
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Mirrors khive-mcp's
    // backend_error_message_drops_a_url_credential_whose_terminator_crosses_the_window:
    // the credential's terminating `@` lands past the shared masking window,
    // so a masker restricted to the window can never recognize the span. The
    // whole straddling token — having no internal whitespace — is dropped
    // rather than partially echoed, so no fragment of it survives even
    // though it is never marked as masked.

    #[test]
    fn backend_cause_for_log_drops_a_url_credential_whose_terminator_crosses_the_window() {
        let marker = "CoordinatorCauseMarkerXYZ789";
        let padding = "z".repeat(khive_runtime::secret_gate::MASK_WINDOW_CHARS + 200);
        let password = format!("{marker}{padding}");
        let url = format!("postgres://svc:{password}@internal-host.example.com/db");
        let message = format!("backend probe failed: {url}");

        let at_offset = message.find('@').expect("test fixture must contain '@'");
        assert!(at_offset > khive_runtime::secret_gate::MASK_WINDOW_CHARS);

        let bounded = bounded_backend_cause_for_log(&message);
        assert!(
            !bounded.contains(marker),
            "no fragment of the credential may survive: {bounded}"
        );
        assert!(
            !bounded.contains("postgres://"),
            "the straddling token must be dropped whole, not partially echoed: {bounded}"
        );
        assert!(bounded.starts_with("backend probe failed:"));
        assert!(bounded.ends_with('…'));
    }

    #[test]
    fn backend_id_for_log_drops_a_url_credential_whose_terminator_crosses_the_window() {
        let marker = "CoordinatorIdMarkerXYZ789";
        let padding = "z".repeat(khive_runtime::secret_gate::MASK_WINDOW_CHARS + 200);
        let password = format!("{marker}{padding}");
        let backend_id = format!("postgres://svc:{password}@internal-host.example.com/db");

        let at_offset = backend_id.find('@').expect("test fixture must contain '@'");
        assert!(at_offset > khive_runtime::secret_gate::MASK_WINDOW_CHARS);

        let bounded = bounded_backend_id_for_log(&backend_id);
        assert!(
            !bounded.contains(marker),
            "no fragment of the credential may survive: {bounded}"
        );
    }
}
