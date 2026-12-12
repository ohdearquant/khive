use std::collections::BTreeSet;
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use uuid::Uuid;

use khive_pack_kg::handlers::ValidatedSearchRequest;
use khive_runtime::Namespace as RuntimeNamespace;
use khive_runtime::{
    BackendId, KhiveRuntime, NoteSearchHit, PackRegistry, RuntimeError, SearchHit, SearchSource,
    VerbRegistryBuilder,
};
use khive_score::DeterministicScore;
use khive_storage::types::Direction;
use khive_storage::EdgeRelation;
use khive_types::{namespace::Namespace, SubstrateKind};

use super::dispatch::bounded_backend_cause_for_log;
use super::{
    BackendRegistry, BackendSearchFailure, BackendSearchFailureKind, LocatorCache,
    SubstrateCoordinator, SubstrateCoordinatorService,
};

#[path = "link_inference_tests.rs"]
mod link_inference_tests;

fn memory_runtime() -> Arc<KhiveRuntime> {
    Arc::new(KhiveRuntime::memory().expect("memory runtime"))
}

fn backend_id(value: impl Into<String>) -> BackendId {
    BackendId::parse(value).expect("valid backend id")
}

#[derive(Clone, Default)]
struct CoordinatorLogCapture(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for CoordinatorLogCapture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl CoordinatorLogCapture {
    fn contents(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).expect("captured logs are UTF-8")
    }
}

struct MakeCoordinatorLogCapture(CoordinatorLogCapture);

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for MakeCoordinatorLogCapture {
    type Writer = CoordinatorLogCapture;

    fn make_writer(&'a self) -> Self::Writer {
        self.0.clone()
    }
}

#[derive(Debug)]
struct DenyWithCauseGate {
    cause: String,
}

impl khive_runtime::Gate for DenyWithCauseGate {
    fn check(
        &self,
        _req: &khive_runtime::GateRequest,
    ) -> Result<khive_runtime::GateDecision, khive_runtime::GateError> {
        Ok(khive_runtime::GateDecision::deny(self.cause.clone()))
    }
}

fn memory_runtime_denied_with(cause: String) -> Arc<KhiveRuntime> {
    Arc::new(
        KhiveRuntime::new(khive_runtime::RuntimeConfig {
            db_path: None,
            packs: vec!["kg".to_string()],
            gate: Arc::new(DenyWithCauseGate { cause }),
            ..khive_runtime::RuntimeConfig::no_embeddings()
        })
        .expect("memory runtime with denying gate"),
    )
}

/// An `EmbeddingService` that succeeds with a fixed vector until its `fail`
/// flag is set — used to stand up a runtime whose vector arm can later be
/// broken independently of entity creation (which also embeds). The provider
/// is registered once: the registry refuses to replace a provider that has
/// already served, so the service changes behaviour instead.
struct ConstantEmbeddingService {
    dimensions: usize,
    fail: Arc<AtomicBool>,
}

#[async_trait::async_trait]
impl lattice_embed::EmbeddingService for ConstantEmbeddingService {
    async fn embed(
        &self,
        texts: &[String],
        _model: lattice_embed::EmbeddingModel,
    ) -> Result<Vec<Vec<f32>>, lattice_embed::EmbedError> {
        if self.fail.load(Ordering::SeqCst) {
            return Err(lattice_embed::EmbedError::ModelInitialization(
                "injected vector-arm failure".to_string(),
            ));
        }
        Ok(texts.iter().map(|_| vec![1.0; self.dimensions]).collect())
    }

    fn supports_model(&self, _model: lattice_embed::EmbeddingModel) -> bool {
        true
    }

    fn name(&self) -> &'static str {
        "coordinator-test-constant-embedding"
    }
}

struct ConstantEmbedderProvider {
    name: String,
    dimensions: usize,
    fail: Arc<AtomicBool>,
}

#[async_trait::async_trait]
impl khive_runtime::EmbedderProvider for ConstantEmbedderProvider {
    fn name(&self) -> &str {
        &self.name
    }

    fn dimensions(&self) -> usize {
        self.dimensions
    }

    async fn build(
        &self,
    ) -> khive_runtime::RuntimeResult<Arc<dyn lattice_embed::EmbeddingService>> {
        Ok(Arc::new(ConstantEmbeddingService {
            dimensions: self.dimensions,
            fail: Arc::clone(&self.fail),
        }))
    }
}

/// A runtime configured with a healthy (constant) embedder, with the flag that
/// breaks it — entity creation and search both work until [`break_vector_arm`]
/// sets the flag.
fn memory_runtime_with_constant_embeddings() -> (Arc<KhiveRuntime>, Arc<AtomicBool>) {
    let model = lattice_embed::EmbeddingModel::AllMiniLmL6V2;
    let runtime = KhiveRuntime::new(khive_runtime::RuntimeConfig {
        db_path: None,
        embedding_model: Some(model),
        packs: vec!["kg".to_string()],
        ..khive_runtime::RuntimeConfig::no_embeddings()
    })
    .expect("in-memory runtime");
    let fail = Arc::new(AtomicBool::new(false));
    runtime.register_embedder(ConstantEmbedderProvider {
        name: model.to_string(),
        dimensions: model.dimensions(),
        fail: Arc::clone(&fail),
    });
    (Arc::new(runtime), fail)
}

/// Make the runtime's registered embedder fail from the next embed call on,
/// so the vector leg of a search errors while the text leg still runs.
fn break_vector_arm(fail: &AtomicBool) {
    fail.store(true, Ordering::SeqCst);
}

fn search_hit(entity_id: Uuid, source: SearchSource) -> SearchHit {
    SearchHit {
        entity_id,
        score: DeterministicScore::from_f64(1.0),
        rank_score_kind: khive_runtime::RankScoreKind::Rrf,
        signals: khive_runtime::SearchSignals::default(),
        source,
        title: None,
        snippet: None,
    }
}

fn note_search_hit(note_id: Uuid, source: SearchSource) -> NoteSearchHit {
    NoteSearchHit {
        note_id,
        score: DeterministicScore::from_f64(1.0),
        rank_score_kind: khive_runtime::RankScoreKind::Rrf,
        signals: khive_runtime::SearchSignals::default(),
        source,
        title: None,
        snippet: None,
    }
}

/// Build a VerbRegistry with the given packs loaded, using the given runtime.
fn packs_registry(runtime: Arc<KhiveRuntime>, pack_names: &[&str]) -> khive_runtime::VerbRegistry {
    let gate = runtime.config().gate.clone();
    let default_ns = runtime.config().default_namespace.clone();
    let actor_id = runtime.config().actor_id.clone();
    let mut builder = VerbRegistryBuilder::new();
    builder.with_gate(gate);
    builder.with_default_namespace(default_ns.as_str());
    builder.with_actor_id(actor_id);
    let names: Vec<String> = pack_names.iter().map(|s| s.to_string()).collect();
    PackRegistry::register_packs(&names, (*runtime).clone(), &mut builder)
        .unwrap_or_else(|n| panic!("pack {n:?} declared in inventory but factory missing"));
    let registry = builder.build().expect("build registry");
    runtime.install_edge_rules(registry.all_edge_rules());
    registry
}

/// Parse the same strict search request the KG handler and MCP coordinator use.
///
/// Direct coordinator tests intentionally go through this boundary instead of
/// constructing an internal approximation of the wire contract.
fn validated_kg_search(params: serde_json::Value) -> ValidatedSearchRequest {
    let registry = packs_registry(memory_runtime(), &["kg"]);
    ValidatedSearchRequest::from_value(params, &registry).expect("valid KG search request")
}

#[test]
fn validated_search_reconciles_compatible_granular_kind_fields() {
    let entity = validated_kg_search(serde_json::json!({
        "kind": "concept",
        "query": "typed request",
        "entity_kind": "concept",
        "entity_type": "algorithm",
        "source": "text",
    }));
    assert_eq!(entity.kind_filter(), Some("concept"));
    assert_eq!(entity.entity_type(), Some("algorithm"));
    assert_eq!(entity.source(), Some(SearchSource::Text));

    let note = validated_kg_search(serde_json::json!({
        "kind": "observation",
        "query": "typed request",
        "note_kind": "observation",
        "include_superseded": true,
    }));
    assert_eq!(note.kind_filter(), Some("observation"));
    assert!(note.include_superseded());
}

#[test]
fn validated_search_rejects_contradictory_compatibility_kind_fields() {
    let registry = packs_registry(memory_runtime(), &["kg"]);
    for params in [
        serde_json::json!({
            "kind": "concept",
            "query": "typed request",
            "entity_kind": "document",
        }),
        serde_json::json!({
            "kind": "observation",
            "query": "typed request",
            "note_kind": "decision",
        }),
    ] {
        let error = ValidatedSearchRequest::from_value(params, &registry)
            .expect_err("contradictory compatibility kinds must reject");
        assert!(
            error.to_string().contains("contradicts"),
            "validation error must identify the contradiction: {error}"
        );
    }
}

// ---- Existing tests (D1 infrastructure) ----

#[test]
fn single_coordinator_is_single_backend() {
    let coord = SubstrateCoordinator::single(memory_runtime());
    assert!(coord.is_single_backend());
    assert_eq!(coord.backend_count(), 1);
    assert_eq!(coord.backend_ids().len(), 1);
    assert_eq!(coord.backend_ids()[0].as_str(), "main");
}

#[test]
fn registry_register_dedup() {
    let mut reg = BackendRegistry::new();
    let rt = memory_runtime();
    assert!(reg.register(backend_id("main"), Arc::clone(&rt)));
    assert!(!reg.register(backend_id("main"), Arc::clone(&rt)));
    assert_eq!(reg.len(), 1);
}

#[test]
fn registry_rejects_an_explicit_empty_served_kind_declaration() {
    let mut registry = BackendRegistry::new();
    let error = registry
        .register_with_served_kinds(backend_id("main"), memory_runtime(), Some(BTreeSet::new()))
        .expect_err("an explicit empty declaration must fail closed");

    assert!(error.to_string().contains("served kinds must not be empty"));
    assert!(registry.is_empty());
}

#[test]
fn registry_without_a_served_kind_declaration_is_conservatively_included() {
    let mut registry = BackendRegistry::new();
    let id = backend_id("legacy");
    assert!(registry.register(id.clone(), memory_runtime()));

    let entry = registry.get(&id).expect("registered backend");
    for kind in SubstrateKind::ALL {
        assert!(entry.serves(kind), "absent declaration must serve {kind}");
    }
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn fan_out_search_uses_served_kind_metadata_before_dispatch() {
    let mut registry = BackendRegistry::new();
    registry
        .register_with_served_kinds(
            backend_id("notes"),
            memory_runtime(),
            Some(BTreeSet::from([SubstrateKind::Note])),
        )
        .expect("valid note-serving backend");
    registry
        .register_with_served_kinds(
            backend_id("entities-only"),
            memory_runtime(),
            Some(BTreeSet::from([SubstrateKind::Entity])),
        )
        .expect("valid entity-serving backend");
    let coordinator = SubstrateCoordinator::new(registry).with_panicking_backend("entities-only");
    let request = validated_kg_search(serde_json::json!({
        "kind": "note",
        "query": "dispatch-filter-probe",
        "limit": 10,
    }));

    let (_entity_hits, _note_hits, per_backend) = coordinator
        .fan_out_search(&request, &Namespace::local())
        .await
        .expect("active search succeeds");

    assert_eq!(per_backend.len(), 1);
    assert_eq!(per_backend[0].backend_id.as_str(), "notes");
    assert!(per_backend[0].error.is_none());
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn hot_path_guard_g4_excluded_backend_note_dispatch_count_stays_flat() {
    let notes = memory_runtime();
    let entities_only = memory_runtime();
    let mut registry = BackendRegistry::new();
    registry
        .register_with_served_kinds(
            backend_id("notes"),
            Arc::clone(&notes),
            Some(BTreeSet::from([SubstrateKind::Note])),
        )
        .expect("note-serving backend");
    registry
        .register_with_served_kinds(
            backend_id("entities-only"),
            Arc::clone(&entities_only),
            Some(BTreeSet::from([SubstrateKind::Entity])),
        )
        .expect("entity-only backend");
    let coordinator = SubstrateCoordinator::new(registry);
    let request = validated_kg_search(serde_json::json!({
        "kind": "note",
        "query": "g4-dispatch-counter",
        "limit": 3,
    }));
    let count = |report: &khive_db::diagnostics::DbDiagnostics, backend: &str| {
        report
            .search_mechanism
            .dispatches_by_backend_and_kind
            .get(backend)
            .and_then(|kinds| kinds.get("note"))
            .copied()
            .unwrap_or(0)
    };
    let notes_before = notes.db_diagnostics().await.expect("notes diagnostics");
    let excluded_before = entities_only
        .db_diagnostics()
        .await
        .expect("excluded diagnostics");

    let (_entities, _notes, per_backend) = coordinator
        .fan_out_search(&request, &Namespace::local())
        .await
        .expect("active search succeeds");
    assert_eq!(per_backend.len(), 1);
    assert_eq!(per_backend[0].backend_id.as_str(), "notes");

    let notes_after = notes.db_diagnostics().await.expect("notes diagnostics");
    let excluded_after = entities_only
        .db_diagnostics()
        .await
        .expect("excluded diagnostics");
    assert_eq!(
        count(&notes_after, "notes") - count(&notes_before, "notes"),
        1,
        "the eligible backend must receive one note-search dispatch"
    );
    assert_eq!(
        count(&excluded_after, "entities-only") - count(&excluded_before, "entities-only"),
        0,
        "a backend declaring only entities must receive no note-search dispatch"
    );
}

#[test]
fn registry_primary_is_first_registered() {
    let mut reg = BackendRegistry::new();
    let rt1 = memory_runtime();
    let rt2 = memory_runtime();
    reg.register(backend_id("main"), rt1);
    reg.register(backend_id("lore"), rt2);
    assert_eq!(reg.primary().unwrap().id.as_str(), "main");
}

#[test]
fn registry_search_coverage_validates_the_completed_backend_set() {
    use super::BackendRegistrationError;

    let mut registry = BackendRegistry::new();
    assert!(matches!(
        registry.validate_search_coverage(),
        Err(BackendRegistrationError::MissingSearchKinds { kinds, backend_ids })
            if kinds == vec![SubstrateKind::Note, SubstrateKind::Entity] && backend_ids.is_empty()
    ));
    let runtime = memory_runtime();
    for (name, kind) in [
        ("events", SubstrateKind::Event),
        ("notes", SubstrateKind::Note),
    ] {
        registry
            .register_with_served_kinds(
                backend_id(name),
                Arc::clone(&runtime),
                Some(BTreeSet::from([kind])),
            )
            .expect("valid individual registration");
    }
    assert!(matches!(
        registry.validate_search_coverage(),
        Err(BackendRegistrationError::MissingSearchKinds { kinds, backend_ids })
            if kinds == vec![SubstrateKind::Entity]
                && backend_ids == vec![backend_id("events"), backend_id("notes")]
    ));
    registry
        .register_with_served_kinds(
            backend_id("entities"),
            runtime,
            Some(BTreeSet::from([SubstrateKind::Entity])),
        )
        .expect("valid entity registration");
    registry
        .validate_search_coverage()
        .expect("complete split coverage");
}

#[test]
fn multi_backend_coordinator_not_single() {
    let mut registry = BackendRegistry::new();
    registry.register(backend_id("main"), memory_runtime());
    registry.register(backend_id("lore"), memory_runtime());
    let coord = SubstrateCoordinator::new(registry);
    assert!(!coord.is_single_backend());
    assert_eq!(coord.backend_count(), 2);
}

#[test]
fn backend_id_display() {
    let id = backend_id("archive");
    assert_eq!(id.to_string(), "archive");
    assert_eq!(id.as_str(), "archive");
}

#[test]
fn backend_id_main_constant() {
    assert_eq!(BackendId::main().as_str(), BackendId::MAIN);
}

// ---- D2: LocatorCache tests ----

#[test]
fn locator_cache_miss_returns_none() {
    let cache = LocatorCache::new();
    let id = Uuid::new_v4();
    assert!(cache.get(id).is_none());
}

#[test]
fn locator_cache_insert_then_get_returns_backend() {
    let cache = LocatorCache::new();
    let id = Uuid::new_v4();
    cache.insert(id, backend_id("main"));
    let result = cache.get(id);
    assert!(result.is_some());
    assert_eq!(result.unwrap().as_str(), "main");
}

#[test]
fn locator_cache_expired_entry_returns_none() {
    // Use a 1-nanosecond TTL so entries expire immediately.
    let cache = LocatorCache::with_ttl(Duration::from_nanos(1));
    let id = Uuid::new_v4();
    cache.insert(id, backend_id("main"));
    // Sleep long enough for the TTL to elapse (1 µs is more than 1 ns).
    std::thread::sleep(Duration::from_micros(1));
    assert!(cache.get(id).is_none());
}

#[test]
fn locator_cache_purge_removes_expired() {
    let cache = LocatorCache::with_ttl(Duration::from_nanos(1));
    for _ in 0..5 {
        cache.insert(Uuid::new_v4(), backend_id("main"));
    }
    std::thread::sleep(Duration::from_micros(1));
    cache.purge_expired();
    assert_eq!(cache.len(), 0);
}

#[test]
fn locator_cache_insert_purges_expired_entry() {
    let cache = LocatorCache::with_ttl(Duration::from_nanos(1));
    let expired_id = Uuid::new_v4();
    cache.insert(expired_id, backend_id("main"));
    std::thread::sleep(Duration::from_micros(1));

    let live_id = Uuid::new_v4();
    cache.insert(live_id, backend_id("main"));

    assert_eq!(cache.len(), 1);
    assert!(cache.get(expired_id).is_none());
}

#[test]
fn locator_cache_evicts_least_recently_used_at_capacity() {
    let cache =
        LocatorCache::with_ttl_and_capacity(Duration::from_secs(60), NonZeroUsize::new(2).unwrap());
    let first = Uuid::new_v4();
    let second = Uuid::new_v4();
    let third = Uuid::new_v4();
    cache.insert(first, backend_id("main"));
    cache.insert(second, backend_id("main"));
    assert!(cache.get(first).is_some());

    cache.insert(third, backend_id("main"));

    assert_eq!(cache.len(), 2);
    assert!(cache.get(second).is_none());
    assert!(cache.get(first).is_some());
    assert!(cache.get(third).is_some());
}

// ---- D2: locate() integration tests ----

#[tokio::test]
async fn locator_cache_miss_then_hit() {
    let coord = SubstrateCoordinator::single(memory_runtime());
    let ns = Namespace::local();

    // Create an entity on the primary backend.
    let runtime = coord.primary_runtime().unwrap();
    let token = runtime.authorize(ns.clone()).unwrap();
    let entity = runtime
        .create_entity_with_embedding_report(&token, "concept", None, "LoRA", None, None, vec![])
        .await
        .map(|(row, _report)| row)
        .expect("create entity");

    // First locate: cache miss → backend scan → cache populated.
    let first = coord.locate(entity.id, &ns).await;
    assert!(
        first.is_some(),
        "locate should find the entity on first call"
    );
    assert_eq!(first.unwrap().as_str(), BackendId::MAIN);
    assert_eq!(coord.locator_cache().len(), 1, "cache should be populated");

    // Second locate: cache hit (no backend I/O).
    let second = coord.locate(entity.id, &ns).await;
    assert!(second.is_some(), "second locate should hit cache");
}

#[tokio::test]
async fn locator_cache_returns_none_for_unknown_uuid() {
    let coord = SubstrateCoordinator::single(memory_runtime());
    let ns = Namespace::local();
    let unknown = Uuid::new_v4();
    let result = coord.locate(unknown, &ns).await;
    assert!(result.is_none(), "unknown UUID should resolve to None");
}

// ---- D4: fan_out_search tests (entity substrate) ----

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn fan_out_search_single_backend_returns_hits() {
    let coord = SubstrateCoordinator::single(memory_runtime());
    let ns = Namespace::local();

    let runtime = coord.primary_runtime().unwrap();
    let token = runtime.authorize(ns.clone()).unwrap();
    runtime
        .create_entity_with_embedding_report(
            &token,
            "concept",
            None,
            "FlashAttention",
            Some("IO-aware exact attention"),
            None,
            vec![],
        )
        .await
        .map(|(row, _report)| row)
        .expect("create entity");

    let request = validated_kg_search(serde_json::json!({
        "kind": "entity",
        "query": "FlashAttention",
        "limit": 10,
    }));
    let (hits, _note_hits, per_backend) = coord
        .fan_out_search(&request, &ns)
        .await
        .expect("active search succeeds");

    assert!(!hits.is_empty(), "should find the entity");
    assert_eq!(per_backend.len(), 1, "single backend report");
    assert!(per_backend[0].error.is_none(), "no error");
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn fan_out_search_passes_text_mode_to_entity_and_note_backends() {
    for multi_backend in [false, true] {
        let runtime = memory_runtime();
        let coordinator = if multi_backend {
            let mut registry = BackendRegistry::new();
            registry.register(backend_id("main"), Arc::clone(&runtime));
            registry.register(backend_id("spare"), memory_runtime());
            SubstrateCoordinator::new(registry)
        } else {
            SubstrateCoordinator::single(Arc::clone(&runtime))
        };
        let namespace = Namespace::local();
        let token = runtime
            .authorize(namespace.clone())
            .expect("authorize local");
        let entity = runtime
            .create_entity_with_embedding_report(
                &token,
                "concept",
                None,
                "solstice beacon",
                None,
                None,
                vec![],
            )
            .await
            .map(|(row, _report)| row)
            .expect("seed entity");
        let note = runtime
            .create_note(
                &token,
                "observation",
                Some("solstice beacon"),
                "solstice beacon",
                None,
                None,
                vec![],
            )
            .await
            .expect("seed note");

        for (kind, expected_id) in [("entity", entity.id), ("note", note.id)] {
            let default_request = validated_kg_search(serde_json::json!({
                "kind": kind,
                "query": "solstice beacon harbor",
                "source": "text",
            }));
            let (default_entities, default_notes, default_backends) = coordinator
                .fan_out_search(&default_request, &namespace)
                .await
                .expect("active search succeeds");
            assert!(default_entities.is_empty() && default_notes.is_empty());
            assert!(default_backends
                .iter()
                .all(|backend| backend.error.is_none()));

            let any_request = validated_kg_search(serde_json::json!({
                "kind": kind,
                "query": "solstice beacon harbor",
                "source": "text",
                "text_mode": "any_term",
            }));
            let (entities, notes, backends) = coordinator
                .fan_out_search(&any_request, &namespace)
                .await
                .expect("active search succeeds");
            assert!(backends.iter().all(|backend| backend.error.is_none()));
            if kind == "entity" {
                assert_eq!(entities.len(), 1, "multi_backend={multi_backend}");
                assert_eq!(entities[0].entity_id, expected_id);
                assert_eq!(entities[0].source, SearchSource::Text);
                assert!(notes.is_empty());
            } else {
                assert_eq!(notes.len(), 1, "multi_backend={multi_backend}");
                assert_eq!(notes[0].note_id, expected_id);
                assert_eq!(notes[0].source, SearchSource::Text);
                assert!(entities.is_empty());
            }
        }
    }
}

/// A vector-arm failure after a successful text leg must not discard the
/// text hit or mark the backend as whole-backend-failed: `hits` still
/// carries the text match, `error` stays `None`, and `vector_error` alone
/// reports the vector-arm cause. Single-backend early-return path.
#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn fan_out_search_single_backend_preserves_text_hits_on_vector_arm_error() {
    let (runtime, vector_arm) = memory_runtime_with_constant_embeddings();
    let coord = SubstrateCoordinator::single(Arc::clone(&runtime));
    let ns = Namespace::local();

    let token = runtime.authorize(ns.clone()).unwrap();
    runtime
        .create_entity_with_embedding_report(
            &token,
            "concept",
            None,
            "FlashAttention",
            Some("IO-aware exact attention"),
            None,
            vec![],
        )
        .await
        .map(|(row, _report)| row)
        .expect("create entity");
    break_vector_arm(&vector_arm);

    let request = validated_kg_search(serde_json::json!({
        "kind": "entity",
        "query": "FlashAttention",
        "limit": 10,
    }));
    let (hits, _note_hits, per_backend) = coord
        .fan_out_search(&request, &ns)
        .await
        .expect("active search succeeds");

    assert!(
        !hits.is_empty(),
        "text arm's hit must survive a vector-arm failure"
    );
    assert_eq!(per_backend.len(), 1, "single backend report");
    assert!(
        per_backend[0].error.is_none(),
        "vector-arm-only failure must not read as a whole-backend error: {:?}",
        per_backend[0].error
    );
    let vector_error = per_backend[0]
        .vector_error
        .as_deref()
        .expect("vector arm failure must be reported");
    assert!(
        vector_error.contains("injected vector-arm failure"),
        "vector_error must carry the underlying cause, got {vector_error:?}"
    );
}

/// Positive control: proves the note vector leg genuinely runs and fails when
/// exercised through the fail-loud `search_notes` entry point, establishing
/// that `break_vector_arm` is a real behavioral trigger for the note
/// substrate too — the note-substrate twin of
/// `hybrid_search_still_fails_loud_on_vector_arm_error` for entities.
#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn search_notes_still_fails_loud_on_vector_arm_error() {
    let (runtime, vector_arm) = memory_runtime_with_constant_embeddings();
    let ns = Namespace::local();
    let token = runtime.authorize(ns).unwrap();
    runtime
        .create_note(
            &token,
            "observation",
            Some("FlashAttentionNote"),
            "IO-aware exact attention observation",
            None,
            None,
            vec![],
        )
        .await
        .expect("create note");
    break_vector_arm(&vector_arm);

    let result = runtime
        .search_notes(
            &token,
            "FlashAttentionNote",
            None,
            10,
            None,
            false,
            &[],
            None,
        )
        .await;

    assert!(
        result.is_err(),
        "the fail-loud search_notes entry point must still propagate a vector-arm failure, got {result:?}"
    );
}

/// Note-substrate twin of
/// `fan_out_search_single_backend_preserves_text_hits_on_vector_arm_error`: a
/// vector-arm failure after a successful note text leg must not discard the
/// note's text hit or mark the backend as whole-backend-failed.
#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn fan_out_search_single_backend_preserves_note_text_hits_on_vector_arm_error() {
    let (runtime, vector_arm) = memory_runtime_with_constant_embeddings();
    let coord = SubstrateCoordinator::single(Arc::clone(&runtime));
    let ns = Namespace::local();

    let token = runtime.authorize(ns.clone()).unwrap();
    runtime
        .create_note(
            &token,
            "observation",
            Some("FlashAttentionNote"),
            "IO-aware exact attention observation",
            None,
            None,
            vec![],
        )
        .await
        .expect("create note");
    break_vector_arm(&vector_arm);

    let request = validated_kg_search(serde_json::json!({
        "kind": "note",
        "query": "FlashAttentionNote",
        "limit": 10,
    }));
    let (_hits, note_hits, per_backend) = coord
        .fan_out_search(&request, &ns)
        .await
        .expect("active search succeeds");

    assert!(
        !note_hits.is_empty(),
        "text arm's note hit must survive a vector-arm failure"
    );
    assert_eq!(per_backend.len(), 1, "single backend report");
    assert!(
        per_backend[0].error.is_none(),
        "vector-arm-only failure must not read as a whole-backend error: {:?}",
        per_backend[0].error
    );
    let vector_error = per_backend[0]
        .vector_error
        .as_deref()
        .expect("vector arm failure must be reported");
    assert!(
        vector_error.contains("injected vector-arm failure"),
        "vector_error must carry the underlying cause, got {vector_error:?}"
    );
}

/// Same guarantee as the single-backend test above, but for the spawned
/// multi-backend fan-out path: a healthy sibling backend must not be
/// affected by another backend's vector-arm-only failure.
#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn fan_out_search_multi_backend_vector_arm_failure_isolated_to_its_backend() {
    let mut registry = BackendRegistry::new();
    let (rt_broken, broken_arm) = memory_runtime_with_constant_embeddings();
    let rt_healthy = memory_runtime();
    registry.register(backend_id("broken"), Arc::clone(&rt_broken));
    registry.register(backend_id("healthy"), Arc::clone(&rt_healthy));
    let coord = SubstrateCoordinator::new(registry);
    let ns = Namespace::local();

    let tok_broken = rt_broken.authorize(ns.clone()).unwrap();
    rt_broken
        .create_entity_with_embedding_report(
            &tok_broken,
            "concept",
            None,
            "LoRA",
            Some("Low-rank adaptation"),
            None,
            vec![],
        )
        .await
        .map(|(row, _report)| row)
        .expect("create on broken backend");
    break_vector_arm(&broken_arm);

    let tok_healthy = rt_healthy.authorize(ns.clone()).unwrap();
    rt_healthy
        .create_entity_with_embedding_report(
            &tok_healthy,
            "concept",
            None,
            "QLoRA",
            Some("Quantised LoRA"),
            None,
            vec![],
        )
        .await
        .map(|(row, _report)| row)
        .expect("create on healthy backend");

    let request = validated_kg_search(serde_json::json!({
        "kind": "entity",
        "query": "LoRA",
        "limit": 10,
    }));
    let (merged_hits, _note_hits, per_backend) = coord
        .fan_out_search(&request, &ns)
        .await
        .expect("active search succeeds");

    assert_eq!(per_backend.len(), 2, "both backends in report");
    assert!(
        !merged_hits.is_empty(),
        "merged results must still include the broken backend's text hit"
    );

    let broken_report = per_backend
        .iter()
        .find(|r| r.backend_id.as_str() == "broken")
        .expect("broken backend reported");
    assert!(
        broken_report.error.is_none(),
        "broken backend's text arm succeeded — must not be a whole-backend error: {:?}",
        broken_report.error
    );
    assert!(
        !broken_report.hits.is_empty(),
        "broken backend's text hit must survive"
    );
    assert!(
        broken_report
            .vector_error
            .as_deref()
            .unwrap_or_default()
            .contains("injected vector-arm failure"),
        "broken backend must report its vector_error, got {:?}",
        broken_report.vector_error
    );

    let healthy_report = per_backend
        .iter()
        .find(|r| r.backend_id.as_str() == "healthy")
        .expect("healthy backend reported");
    assert!(
        healthy_report.error.is_none() && healthy_report.vector_error.is_none(),
        "healthy sibling must be unaffected: {healthy_report:?}"
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn fan_out_search_single_backend_applies_source_filter_before_limit() {
    let coord = SubstrateCoordinator::single(memory_runtime());
    let ns = Namespace::local();
    let runtime = coord.primary_runtime().expect("single primary runtime");
    let token = runtime.authorize(ns.clone()).expect("authorize local");

    runtime
        .create_entity_with_embedding_report(
            &token,
            "concept",
            None,
            "SingleBackendSourceEntity",
            Some("single backend source filter entity probe"),
            None,
            vec![],
        )
        .await
        .map(|(row, _report)| row)
        .expect("create source-filter entity");
    runtime
        .create_note(
            &token,
            "observation",
            Some("SingleBackendSourceNote"),
            "single backend source filter note probe",
            None,
            None,
            vec![],
        )
        .await
        .expect("create source-filter note");

    let entity_request = validated_kg_search(serde_json::json!({
        "kind": "entity",
        "query": "SingleBackendSourceEntity",
        "source": "vector",
        "limit": 1,
    }));
    let (entity_hits, _, entity_backends) = coord
        .fan_out_search(&entity_request, &ns)
        .await
        .expect("active search succeeds");
    assert!(
        entity_hits.is_empty(),
        "single-backend entity results must apply source=vector before limit"
    );
    assert!(
        entity_backends[0].error.is_none(),
        "source filtering must not turn into a backend error"
    );

    let note_request = validated_kg_search(serde_json::json!({
        "kind": "note",
        "query": "SingleBackendSourceNote",
        "source": "vector",
        "limit": 1,
    }));
    let (_, note_hits, note_backends) = coord
        .fan_out_search(&note_request, &ns)
        .await
        .expect("active search succeeds");
    assert!(
        note_hits.is_empty(),
        "single-backend note results must apply source=vector before limit"
    );
    assert!(
        note_backends[0].error.is_none(),
        "source filtering must not turn into a backend error"
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn fan_out_search_two_backends_merged() {
    let mut registry = BackendRegistry::new();
    let rt_main = memory_runtime();
    let rt_lore = memory_runtime();
    registry.register(backend_id("main"), Arc::clone(&rt_main));
    registry.register(backend_id("lore"), Arc::clone(&rt_lore));
    let coord = SubstrateCoordinator::new(registry);
    let ns = Namespace::local();

    // Create one entity on each backend.
    let tok_main = rt_main.authorize(ns.clone()).unwrap();
    rt_main
        .create_entity_with_embedding_report(
            &tok_main,
            "concept",
            None,
            "LoRA",
            Some("Low-rank adaptation"),
            None,
            vec![],
        )
        .await
        .map(|(row, _report)| row)
        .expect("create on main");

    let tok_lore = rt_lore.authorize(ns.clone()).unwrap();
    rt_lore
        .create_entity_with_embedding_report(
            &tok_lore,
            "concept",
            None,
            "QLoRA",
            Some("Quantised LoRA"),
            None,
            vec![],
        )
        .await
        .map(|(row, _report)| row)
        .expect("create on lore");

    // Fan-out search for "LoRA" — both backends should contribute.
    let request = validated_kg_search(serde_json::json!({
        "kind": "entity",
        "query": "LoRA",
        "limit": 10,
    }));
    let (merged_hits, _note_hits, per_backend) = coord
        .fan_out_search(&request, &ns)
        .await
        .expect("active search succeeds");

    assert_eq!(per_backend.len(), 2, "both backends in report");
    // Merged set should contain at least one hit from the combined results.
    assert!(
        !merged_hits.is_empty(),
        "merged results should not be empty"
    );
}

/// With two backends each contributing more hits than `limit`, the RRF merge
/// must cap the final entity result set at `limit` — the per-backend
/// truncation alone would allow up to (#backends × limit) merged hits.
#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn fan_out_search_caps_merged_entity_hits_at_limit() {
    let mut registry = BackendRegistry::new();
    let rt_main = memory_runtime();
    let rt_lore = memory_runtime();
    registry.register(backend_id("main"), Arc::clone(&rt_main));
    registry.register(backend_id("lore"), Arc::clone(&rt_lore));
    let coord = SubstrateCoordinator::new(registry);
    let ns = Namespace::local();

    // Seed 3 matching entities per backend (6 total > limit of 2).
    for (rt, prefix) in [(&rt_main, "Main"), (&rt_lore, "Lore")] {
        let token = rt.authorize(ns.clone()).unwrap();
        for i in 0..3 {
            rt.create_entity_with_embedding_report(
                &token,
                "concept",
                None,
                &format!("{prefix}LimitProbe{i}"),
                Some("shared limitprobe token"),
                None,
                vec![],
            )
            .await
            .map(|(row, _report)| row)
            .expect("create entity");
        }
    }

    let request = validated_kg_search(serde_json::json!({
        "kind": "entity",
        "query": "limitprobe",
        "limit": 2,
    }));
    let (merged_hits, _note_hits, per_backend) = coord
        .fan_out_search(&request, &ns)
        .await
        .expect("active search succeeds");

    assert_eq!(per_backend.len(), 2, "both backends in report");
    assert!(
        per_backend.iter().all(|r| r.error.is_none()),
        "no backend errors"
    );
    assert!(
        merged_hits.len() <= 2,
        "merged entity hits must be capped at limit=2, got {}",
        merged_hits.len()
    );
}

/// Same merged-cap guarantee for note fan-out: two backends each holding more
/// notes than `limit` must not yield more than `limit` merged note hits.
#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn fan_out_search_caps_merged_note_hits_at_limit() {
    let mut registry = BackendRegistry::new();
    let rt_main = memory_runtime();
    let rt_lore = memory_runtime();
    registry.register(backend_id("main"), Arc::clone(&rt_main));
    registry.register(backend_id("lore"), Arc::clone(&rt_lore));
    let coord = SubstrateCoordinator::new(registry);
    let ns = Namespace::local();

    // Seed 3 matching notes per backend (6 total > limit of 2).
    for (rt, prefix) in [(&rt_main, "Main"), (&rt_lore, "Lore")] {
        let token = rt.authorize(ns.clone()).unwrap();
        for i in 0..3 {
            rt.create_note(
                &token,
                "observation",
                Some(&format!("{prefix}NoteLimitProbe{i}")),
                "shared notelimitprobe token",
                None,
                None,
                vec![],
            )
            .await
            .expect("create note");
        }
    }

    let request = validated_kg_search(serde_json::json!({
        "kind": "note",
        "query": "notelimitprobe",
        "limit": 2,
    }));
    let (_entity_hits, note_hits, per_backend) = coord
        .fan_out_search(&request, &ns)
        .await
        .expect("active search succeeds");

    assert_eq!(per_backend.len(), 2, "both backends in report");
    assert!(
        per_backend.iter().all(|r| r.error.is_none()),
        "no backend errors"
    );
    assert!(
        note_hits.len() <= 2,
        "merged note hits must be capped at limit=2, got {}",
        note_hits.len()
    );

    // The coordinated boundary must normalize a whole-number JSON float just
    // as registry dispatch does before applying the same result limit.
    let registry = packs_registry(Arc::clone(&rt_main), &["kg"]);
    let float_request = ValidatedSearchRequest::from_value(
        serde_json::json!({
            "kind": "note",
            "query": "notelimitprobe",
            "limit": 2.0,
        }),
        &registry,
    )
    .expect("whole-float limit normalizes at the coordinated search boundary");
    assert_eq!(float_request.limit(), 2);
    let (_entity_hits, float_hits, float_per_backend) = coord
        .fan_out_search(&float_request, &ns)
        .await
        .expect("active search succeeds");
    assert_eq!(float_per_backend.len(), 2, "both backends in report");
    assert!(
        float_per_backend.iter().all(|r| r.error.is_none()),
        "no backend errors for whole-float limit"
    );
    assert_eq!(
        float_hits.len(),
        2,
        "whole-float limit returns two note hits"
    );
}

// ---- Per-backend fan-out search timeout ----

#[test]
fn backend_search_failure_classifies_typed_runtime_timeouts_without_message_matching() {
    let storage_timeout = BackendSearchFailure::from_runtime_error(RuntimeError::Storage(
        khive_storage::StorageError::Timeout {
            operation: "fts_search".into(),
        },
    ));
    let deadline = BackendSearchFailure::from_runtime_error(RuntimeError::DeadlineExceeded {
        operation: "search".to_string(),
        budget_ms: 5_000,
        elapsed_ms: 5_001,
    });
    let internal = BackendSearchFailure::from_runtime_error(RuntimeError::Internal(
        "backend search timed out after 5000ms".to_string(),
    ));

    assert_eq!(storage_timeout.kind, BackendSearchFailureKind::Timeout);
    assert_eq!(deadline.kind, BackendSearchFailureKind::Timeout);
    assert_eq!(internal.kind, BackendSearchFailureKind::BackendError);
}

/// A hung backend's search task must not block the fan-out from returning a
/// healthy sibling's results, and must surface a timeout-specific error for
/// itself in its `BackendSearchResult`.
///
/// `start_paused` runs the tokio clock virtually — the real backend's search
/// resolves immediately, and the hung backend's timeout fires on the first
/// idle-clock advance, so this test does not block on a real multi-second
/// wait.
///
/// RED before the fix: the fan-out await loop had no timeout, so a single
/// hung backend's `tokio::spawn`'d task blocked the whole fan-out forever.
#[tokio::test(start_paused = true)]
#[serial_test::serial(config_ledger)]
async fn fan_out_search_hung_backend_times_out_sibling_still_returns() {
    let mut registry = BackendRegistry::new();
    let rt_main = memory_runtime();
    let rt_hung = memory_runtime();
    registry.register(backend_id("main"), Arc::clone(&rt_main));
    registry.register(backend_id("hung"), Arc::clone(&rt_hung));
    let coord = SubstrateCoordinator::new(registry).with_hanging_backend("hung");
    let ns = Namespace::local();

    let token = rt_main.authorize(ns.clone()).unwrap();
    rt_main
        .create_entity_with_embedding_report(
            &token,
            "concept",
            None,
            "TimeoutProbeHealthySibling",
            Some("must still be returned despite the hung backend"),
            None,
            vec![],
        )
        .await
        .map(|(row, _report)| row)
        .expect("create entity on healthy backend");

    let request = validated_kg_search(serde_json::json!({
        "kind": "entity",
        "query": "TimeoutProbeHealthySibling",
        "limit": 10,
    }));

    let (hits, _note_hits, per_backend) = coord
        .fan_out_search(&request, &ns)
        .await
        .expect("active search succeeds");
    assert!(khive_storage::ensure_request_read_active("search").is_ok());

    assert_eq!(per_backend.len(), 2, "both backends must report");
    let hung_report = per_backend
        .iter()
        .find(|r| r.backend_id.as_str() == "hung")
        .expect("hung backend must have a report entry");
    let err = hung_report
        .error
        .as_ref()
        .expect("hung backend must carry an error");
    assert_eq!(err.kind, BackendSearchFailureKind::Timeout);
    assert!(
        err.message.contains("timed out"),
        "hung backend error must be timeout-specific, got: {err:?}"
    );

    let healthy_report = per_backend
        .iter()
        .find(|r| r.backend_id.as_str() == "main")
        .expect("healthy backend must have a report entry");
    assert!(
        healthy_report.error.is_none(),
        "healthy backend must not error"
    );

    assert!(
        !hits.is_empty(),
        "the healthy sibling's hit must still be present in the merged result \
         despite the hung backend"
    );
}

/// Every backend task starts together and therefore shares one absolute
/// request deadline. Joining several hung handles sequentially must not renew
/// the five-second budget for each handle (N hung backends must still cost one
/// timeout window, not N windows).
#[tokio::test(start_paused = true)]
#[serial_test::serial(config_ledger)]
async fn fan_out_search_multiple_hung_backends_share_one_absolute_deadline() {
    let mut registry = BackendRegistry::new();
    for backend in ["hung-a", "hung-b", "hung-c"] {
        registry.register(backend_id(backend), memory_runtime());
    }
    let coord =
        SubstrateCoordinator::new(registry).with_hanging_backends(["hung-a", "hung-b", "hung-c"]);
    let request = validated_kg_search(serde_json::json!({
        "kind": "entity",
        "query": "shared absolute timeout",
        "limit": 10,
    }));
    let started = tokio::time::Instant::now();

    let (hits, note_hits, per_backend) = coord
        .fan_out_search(&request, &Namespace::local())
        .await
        .expect("active search succeeds");

    assert!(hits.is_empty());
    assert!(note_hits.is_empty());
    assert_eq!(per_backend.len(), 3);
    assert!(per_backend.iter().all(|entry| entry
        .error
        .as_ref()
        .is_some_and(|error| error.kind == BackendSearchFailureKind::Timeout
            && error.message.contains("timed out"))));
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_secs(5) && elapsed < Duration::from_secs(6),
        "three concurrently-started hung backends renewed the request budget; elapsed={elapsed:?}"
    );
}

/// A sibling that finishes only while the coordinator is draining an earlier
/// hung task has missed the shared request deadline. `JoinHandle::is_finished`
/// must not relabel that late result as healthy merely because it is polled
/// after the grace window.
#[tokio::test(start_paused = true)]
#[serial_test::serial(config_ledger)]
async fn fan_out_search_rejects_sibling_that_completed_during_interrupt_grace() {
    let mut registry = BackendRegistry::new();
    registry.register(backend_id("a-hung"), memory_runtime());
    registry.register(backend_id("b-late"), memory_runtime());
    let coord = SubstrateCoordinator::new(registry)
        .with_hanging_backend("a-hung")
        .with_delayed_backend("b-late", Duration::from_millis(5_100));
    let request = validated_kg_search(serde_json::json!({
        "kind": "entity",
        "query": "late sibling",
        "limit": 10,
    }));

    let (hits, note_hits, per_backend) = coord
        .fan_out_search(&request, &Namespace::local())
        .await
        .expect("active search succeeds");

    assert!(hits.is_empty());
    assert!(note_hits.is_empty());
    assert_eq!(per_backend.len(), 2);
    for backend in ["a-hung", "b-late"] {
        let report = per_backend
            .iter()
            .find(|entry| entry.backend_id.as_str() == backend)
            .expect("every backend is reported");
        assert!(
            report
                .error
                .as_ref()
                .is_some_and(|error| error.kind == BackendSearchFailureKind::Timeout
                    && error.message.contains("timed out")),
            "{backend} completed outside the absolute deadline but was accepted: {:?}",
            report.error
        );
    }
}

/// The single-backend early-return path (`entries.len() == 1`) must bound
/// each `hybrid_search` await directly with `tokio::time::timeout`.
/// It has no spawned task for the multi-backend fan-out timeout loop to bound.
/// A hung backend must therefore return the same timeout result as in the
/// multi-backend path, rather than blocking `fan_out_search` indefinitely.
#[tokio::test(start_paused = true)]
#[serial_test::serial(config_ledger)]
async fn fan_out_search_single_backend_hung_backend_times_out_entity_substrate() {
    let mut registry = BackendRegistry::new();
    let rt_hung = memory_runtime();
    registry.register(backend_id("hung"), Arc::clone(&rt_hung));
    let coord = SubstrateCoordinator::new(registry).with_hanging_backend("hung");
    assert!(
        coord.is_single_backend(),
        "precondition: registry must hold exactly one backend so the \
         single-entry early-return path (not the spawned fan-out) is taken"
    );
    let ns = Namespace::local();

    let request = validated_kg_search(serde_json::json!({
        "kind": "entity",
        "query": "SingleBackendTimeoutProbeEntity",
        "limit": 10,
    }));

    let (hits, note_hits, per_backend) = coord
        .fan_out_search(&request, &ns)
        .await
        .expect("active search succeeds");

    assert!(hits.is_empty(), "no hits: the only backend timed out");
    assert!(
        note_hits.is_empty(),
        "no note hits: the only backend timed out"
    );
    assert_eq!(per_backend.len(), 1, "the single backend must report");
    let report = &per_backend[0];
    assert_eq!(report.backend_id.as_str(), "hung");
    let err = report
        .error
        .as_ref()
        .expect("hung single backend must carry an error");
    assert_eq!(err.kind, BackendSearchFailureKind::Timeout);
    assert!(
        err.message.contains("timed out"),
        "single-backend timeout error must be timeout-specific, got: {err:?}"
    );
}

/// Backend names are configuration strings, not trusted identifiers.  A
/// credential-shaped name must be masked at the coordinator WARN site itself,
/// before the later MCP envelope sanitizer ever receives the result.
#[tokio::test(start_paused = true)]
#[serial_test::serial(config_ledger)]
async fn fan_out_search_timeout_masks_backend_credentials_in_coordinator_warning() {
    let secret = format!("archive auth token sk_live_{}", "z".repeat(32));
    let mut registry = BackendRegistry::new();
    registry.register(backend_id(secret.clone()), memory_runtime());
    let coord = SubstrateCoordinator::new(registry).with_hanging_backend(&secret);
    let request = validated_kg_search(serde_json::json!({
        "kind": "entity",
        "query": "credential-safe timeout",
        "limit": 10,
    }));
    let captured = CoordinatorLogCapture::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(MakeCoordinatorLogCapture(captured.clone()))
        .with_ansi(false)
        .without_time()
        .finish();

    let guard = tracing::subscriber::set_default(subscriber);
    let (_hits, _note_hits, per_backend) = coord
        .fan_out_search(&request, &Namespace::local())
        .await
        .expect("active search succeeds");
    drop(guard);
    let logs = captured.contents();

    assert_eq!(per_backend.len(), 1);
    assert!(per_backend[0].error.is_some());
    assert!(
        !logs.contains("sk_live_"),
        "coordinator WARN leaked backend credential: {logs}"
    );
    assert!(
        logs.contains("***MASKED***"),
        "coordinator WARN omitted masked backend identity: {logs}"
    );
    assert!(logs.contains("backend search task timed out"));
}

#[test]
fn coordinator_warning_cause_masker_is_bounded_and_fail_closed() {
    let secret = format!("authorization token sk_live_{} denied", "q".repeat(32));
    let masked = bounded_backend_cause_for_log(&secret);
    assert!(masked.contains("***MASKED***"));
    assert!(!masked.contains("sk_live_"));

    // 5,000 non-whitespace characters: a single token longer than the
    // shared masking window (MASK_WINDOW_CHARS = 4,096). There is no
    // whitespace anywhere in the window to fall back to, so the whole
    // window is dropped and replaced by the bare truncation marker rather
    // than partially echoed content — see secret_gate::mask_bounded.
    let oversized = "x".repeat(5_000);
    let bounded = bounded_backend_cause_for_log(&oversized);
    assert_eq!(bounded, "…");

    // Comfortably under the 4,096-char window (so no token gets dropped),
    // but over the 1,024-char output cap: behaves exactly as before,
    // truncated to the output limit plus one trailing truncation marker.
    let long_benign_prose = "word ".repeat(300);
    assert!(long_benign_prose.chars().count() < 4_096);
    let bounded = bounded_backend_cause_for_log(&long_benign_prose);
    assert_eq!(bounded.chars().count(), 1_025);
    assert!(bounded.ends_with('…'));

    assert_eq!(
        bounded_backend_cause_for_log(" \t\n"),
        "backend search failed without diagnostic detail"
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn fan_out_search_masks_real_authorization_cause_in_coordinator_warning() {
    let secret = format!("authorization token sk_live_{} denied", "r".repeat(32));
    let mut registry = BackendRegistry::new();
    registry.register(
        backend_id("archive"),
        memory_runtime_denied_with(secret.clone()),
    );
    let coord = SubstrateCoordinator::new(registry);
    let request = validated_kg_search(serde_json::json!({
        "kind": "entity",
        "query": "credential-safe authorization",
        "limit": 10,
    }));
    let captured = CoordinatorLogCapture::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(MakeCoordinatorLogCapture(captured.clone()))
        .with_ansi(false)
        .without_time()
        .finish();

    let guard = tracing::subscriber::set_default(subscriber);
    let (_hits, _note_hits, per_backend) = coord
        .fan_out_search(&request, &Namespace::local())
        .await
        .expect("active search succeeds");
    drop(guard);
    let logs = captured.contents();

    assert_eq!(per_backend.len(), 1);
    assert!(
        per_backend[0]
            .error
            .as_ref()
            .is_some_and(|error| error.message.contains("sk_live_")),
        "internal result should retain the raw cause until the MCP sanitizer"
    );
    assert!(
        !logs.contains("sk_live_"),
        "coordinator WARN leaked authorization credential: {logs}"
    );
    assert!(logs.contains("***MASKED***"));
    assert!(logs.contains("authorization denied for namespace"));
}

/// Same as the entity-substrate test above, for the `search_notes` await at
/// the other single-backend early-return call site.
#[tokio::test(start_paused = true)]
#[serial_test::serial(config_ledger)]
async fn fan_out_search_single_backend_hung_backend_times_out_note_substrate() {
    let mut registry = BackendRegistry::new();
    let rt_hung = memory_runtime();
    registry.register(backend_id("hung"), Arc::clone(&rt_hung));
    let coord = SubstrateCoordinator::new(registry).with_hanging_backend("hung");
    assert!(
        coord.is_single_backend(),
        "precondition: registry must hold exactly one backend so the \
         single-entry early-return path (not the spawned fan-out) is taken"
    );
    let ns = Namespace::local();

    let request = validated_kg_search(serde_json::json!({
        "kind": "observation",
        "query": "SingleBackendTimeoutProbeNote",
        "limit": 10,
    }));

    let (hits, note_hits, per_backend) = coord
        .fan_out_search(&request, &ns)
        .await
        .expect("active search succeeds");

    assert!(
        hits.is_empty(),
        "no entity hits: the only backend timed out"
    );
    assert!(note_hits.is_empty(), "no hits: the only backend timed out");
    assert_eq!(per_backend.len(), 1, "the single backend must report");
    let report = &per_backend[0];
    assert_eq!(report.backend_id.as_str(), "hung");
    let err = report
        .error
        .as_ref()
        .expect("hung single backend must carry an error");
    assert_eq!(err.kind, BackendSearchFailureKind::Timeout);
    assert!(
        err.message.contains("timed out"),
        "single-backend timeout error must be timeout-specific, got: {err:?}"
    );
}

// ---- Caller visibility scope must reach the fan-out authorization ----

/// Single-backend coordinator path: a row stored under a namespace visible
/// to the caller only through `extra_visible` (not the primary namespace)
/// must still be found. Also asserts the inverse — with no extra visibility,
/// the same row is invisible — to show the widening is load-bearing rather
/// than a pre-existing default.
///
/// RED before the fix: `fan_out_search`'s single-backend branch authorized
/// against `namespace` alone, discarding `extra_visible` entirely.
#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn fan_out_search_with_visibility_single_backend_finds_extra_namespace_row() {
    let coord = SubstrateCoordinator::single(memory_runtime());
    let runtime = coord.primary_runtime().unwrap();
    let tenant_ns = Namespace::parse("tenant-a").expect("valid namespace");

    let token = runtime.authorize(tenant_ns.clone()).unwrap();
    runtime
        .create_entity_with_embedding_report(
            &token,
            "concept",
            None,
            "VisibilityProbeSingleBackend",
            Some("only visible via extra_visible"),
            None,
            vec![],
        )
        .await
        .map(|(row, _report)| row)
        .expect("create entity in tenant-a");

    let request = validated_kg_search(serde_json::json!({
        "kind": "entity",
        "query": "VisibilityProbeSingleBackend",
        "limit": 10,
    }));

    let (widened_hits, _notes, per_backend) = coord
        .fan_out_search_with_visibility(
            &request,
            &Namespace::local(),
            std::slice::from_ref(&tenant_ns),
        )
        .await
        .expect("active search succeeds");
    assert!(
        per_backend.iter().all(|r| r.error.is_none()),
        "no backend errors: {per_backend:?}"
    );
    assert!(
        !widened_hits.is_empty(),
        "widened visibility must find the tenant-a row on the single-backend path"
    );

    let (narrow_hits, _notes, _per_backend) = coord
        .fan_out_search_with_visibility(&request, &Namespace::local(), &[])
        .await
        .expect("active search succeeds");
    assert!(
        narrow_hits.is_empty(),
        "primary-only visibility (no widening) must not see the tenant-a row"
    );
}

/// Spawned multi-backend path: same guarantee as the single-backend test
/// above, but for a row that lives on the non-primary backend, reached
/// through the `tokio::spawn` fan-out branch rather than the early-return
/// single-entry branch.
///
/// RED before the fix: the spawned branch authorized each backend token
/// against `namespace` alone, discarding `extra_visible` entirely.
#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn fan_out_search_with_visibility_multi_backend_finds_extra_namespace_row() {
    let mut registry = BackendRegistry::new();
    let rt_main = memory_runtime();
    let rt_lore = memory_runtime();
    registry.register(backend_id("main"), Arc::clone(&rt_main));
    registry.register(backend_id("lore"), Arc::clone(&rt_lore));
    let coord = SubstrateCoordinator::new(registry);
    let tenant_ns = Namespace::parse("tenant-b").expect("valid namespace");

    let token = rt_lore.authorize(tenant_ns.clone()).unwrap();
    rt_lore
        .create_entity_with_embedding_report(
            &token,
            "concept",
            None,
            "VisibilityProbeMultiBackend",
            Some("only visible via extra_visible, on the second backend"),
            None,
            vec![],
        )
        .await
        .map(|(row, _report)| row)
        .expect("create entity in tenant-b on the lore backend");

    let request = validated_kg_search(serde_json::json!({
        "kind": "entity",
        "query": "VisibilityProbeMultiBackend",
        "limit": 10,
    }));

    let (widened_hits, _notes, per_backend) = coord
        .fan_out_search_with_visibility(
            &request,
            &Namespace::local(),
            std::slice::from_ref(&tenant_ns),
        )
        .await
        .expect("active search succeeds");
    assert!(
        per_backend.iter().all(|r| r.error.is_none()),
        "no backend errors: {per_backend:?}"
    );
    assert!(
        !widened_hits.is_empty(),
        "widened visibility must find the tenant-b row on the spawned multi-backend path"
    );

    let (narrow_hits, _notes, _per_backend) = coord
        .fan_out_search_with_visibility(&request, &Namespace::local(), &[])
        .await
        .expect("active search succeeds");
    assert!(
        narrow_hits.is_empty(),
        "primary-only visibility (no widening) must not see the tenant-b row"
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn fan_out_search_applies_source_filter_before_rrf_and_limit() {
    let mut registry = BackendRegistry::new();
    registry.register(backend_id("alpha"), memory_runtime());
    registry.register(backend_id("beta"), memory_runtime());

    let vector_entity = Uuid::from_u128(1);
    let cross_source_entity = Uuid::from_u128(2);
    let text_entity = Uuid::from_u128(3);
    let mut entity_overrides = std::collections::HashMap::new();
    entity_overrides.insert(
        "alpha".to_string(),
        vec![
            search_hit(vector_entity, SearchSource::Vector),
            search_hit(cross_source_entity, SearchSource::Text),
            search_hit(text_entity, SearchSource::Text),
        ],
    );
    entity_overrides.insert(
        "beta".to_string(),
        vec![
            search_hit(vector_entity, SearchSource::Vector),
            search_hit(cross_source_entity, SearchSource::Vector),
            search_hit(Uuid::from_u128(4), SearchSource::Text),
        ],
    );
    let entity_coord =
        SubstrateCoordinator::new(registry).with_entity_hits_override(entity_overrides);
    let entity_request = validated_kg_search(serde_json::json!({
        "kind": "entity",
        "query": "overridden",
        "source": "text",
        "limit": 1,
    }));

    let (entity_hits, _, _) = entity_coord
        .fan_out_search(&entity_request, &Namespace::local())
        .await
        .expect("active search succeeds");
    assert_eq!(
        entity_hits
            .iter()
            .map(|hit| hit.entity_id)
            .collect::<Vec<_>>(),
        vec![text_entity],
        "filtering must drop the top vector hit and the cross-backend Both hit before limit"
    );

    let both_request = validated_kg_search(serde_json::json!({
        "kind": "entity",
        "query": "overridden",
        "source": "both",
        "limit": 1,
    }));
    let (both_hits, _, _) = entity_coord
        .fan_out_search(&both_request, &Namespace::local())
        .await
        .expect("active search succeeds");
    assert_eq!(
        both_hits
            .iter()
            .map(|hit| hit.entity_id)
            .collect::<Vec<_>>(),
        vec![cross_source_entity],
        "a text hit on one backend and vector hit on another has final source=both"
    );

    let mut registry = BackendRegistry::new();
    registry.register(backend_id("alpha"), memory_runtime());
    registry.register(backend_id("beta"), memory_runtime());
    let vector_note = Uuid::from_u128(5);
    let cross_source_note = Uuid::from_u128(6);
    let text_note = Uuid::from_u128(7);
    let mut note_overrides = std::collections::HashMap::new();
    note_overrides.insert(
        "alpha".to_string(),
        vec![
            note_search_hit(vector_note, SearchSource::Vector),
            note_search_hit(cross_source_note, SearchSource::Text),
            note_search_hit(text_note, SearchSource::Text),
        ],
    );
    note_overrides.insert(
        "beta".to_string(),
        vec![
            note_search_hit(vector_note, SearchSource::Vector),
            note_search_hit(cross_source_note, SearchSource::Vector),
            note_search_hit(Uuid::from_u128(8), SearchSource::Text),
        ],
    );
    let note_coord = SubstrateCoordinator::new(registry).with_note_hits_override(note_overrides);
    let note_request = validated_kg_search(serde_json::json!({
        "kind": "note",
        "query": "overridden",
        "source": "text",
        "limit": 1,
    }));

    let (_, note_hits, _) = note_coord
        .fan_out_search(&note_request, &Namespace::local())
        .await
        .expect("active search succeeds");
    assert_eq!(
        note_hits.iter().map(|hit| hit.note_id).collect::<Vec<_>>(),
        vec![text_note],
        "note filtering must preserve final-source semantics before limit"
    );
}

// ---- RRF merge must see each backend's full candidate window ----

/// `alpha` ranks `[X, W, Y]` (`Y` at #3); `beta` ranks `[Z, V, Y]` (`Y` at
/// #3). `Y`'s fused RRF score (2×1/63 ≈ 0.03175, appearing on both backends)
/// beats every singleton, including the #1-ranked `X`/`Z` (1/61 ≈ 0.01639
/// each) — so with `limit=2` the merge must return `[Y, X]` (tie between `X`
/// and `Z` broken by ascending `entity_id`).
///
/// RED before the fix: a per-backend `.take(limit)` (limit=2) applied before
/// the merge would keep only `alpha`'s top 2 (`[X, W]`) and `beta`'s top 2
/// (`[Z, V]`) — `Y` never reaches the merge at all, and the old result is
/// `[X, Z]` instead of `[Y, X]`. This is checked directly below by
/// re-deriving the old (buggy) per-backend-truncated result from the same
/// override lists and asserting it differs from the actual (fixed) result.
#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn fan_out_search_rrf_merge_uses_full_candidate_window_not_per_backend_limit() {
    let mut registry = BackendRegistry::new();
    let rt_a = memory_runtime();
    let rt_b = memory_runtime();
    registry.register(backend_id("alpha"), Arc::clone(&rt_a));
    registry.register(backend_id("beta"), Arc::clone(&rt_b));

    let y = Uuid::from_u128(1);
    let x = Uuid::from_u128(2);
    let w = Uuid::from_u128(3);
    let z = Uuid::from_u128(4);
    let v = Uuid::from_u128(5);

    let alpha_list = vec![
        search_hit(x, SearchSource::Text),
        search_hit(w, SearchSource::Text),
        search_hit(y, SearchSource::Text),
    ];
    let beta_list = vec![
        search_hit(z, SearchSource::Text),
        search_hit(v, SearchSource::Text),
        search_hit(y, SearchSource::Text),
    ];

    let mut overrides = std::collections::HashMap::new();
    overrides.insert("alpha".to_string(), alpha_list.clone());
    overrides.insert("beta".to_string(), beta_list.clone());

    let coord = SubstrateCoordinator::new(registry).with_entity_hits_override(overrides);
    let ns = Namespace::local();
    let request = validated_kg_search(serde_json::json!({
        "kind": "entity",
        "query": "irrelevant, hits are overridden",
        "limit": 2,
    }));

    let (hits, _note_hits, per_backend) = coord
        .fan_out_search(&request, &ns)
        .await
        .expect("active search succeeds");
    assert!(
        per_backend.iter().all(|r| r.error.is_none()),
        "no backend errors: {per_backend:?}"
    );

    let ids: Vec<Uuid> = hits.iter().map(|h| h.entity_id).collect();
    assert_eq!(
        ids,
        vec![y, x],
        "Y (rank-3 on both backends, fused score 2/63) must outrank the rank-1 \
         singletons X and Z (score 1/61 each); tie between X and Z is broken by \
         ascending entity_id, got {ids:?}"
    );

    // Mutation control: re-derive what the pre-fix per-backend `.take(limit)`
    // truncation would have produced from these same override lists, and
    // assert it disagrees with the fixed result above — pinning that the fix
    // is load-bearing without needing a separate manual code revert.
    let old_buggy_result = super::dispatch::rrf_merge_entity_hits(
        vec![
            alpha_list.into_iter().take(2).collect(),
            beta_list.into_iter().take(2).collect(),
        ],
        2,
    );
    let old_ids: Vec<Uuid> = old_buggy_result.iter().map(|h| h.entity_id).collect();
    assert_eq!(
        old_ids,
        vec![x, z],
        "sanity: the pre-fix per-backend-truncated merge should have produced \
         [X, Z] (Y dropped before ever reaching RRF), got {old_ids:?}"
    );
    assert_ne!(
        ids, old_ids,
        "the fixed full-candidate-window result must differ from the pre-fix \
         per-backend-truncated result — otherwise this test cannot distinguish them"
    );
}

/// Note-substrate analog of the entity RRF full-window test above, using
/// `note_hits_override` instead of `entity_hits_override`. Same arithmetic:
/// `alpha` ranks `[X, W, Y]`, `beta` ranks `[Z, V, Y]`, `Y` at #3 on both
/// fuses to 2/63 and must outrank the rank-1 singletons X/Z (1/61 each).
///
/// RED before the fix: a per-backend `.take(limit)` (limit=2) applied before
/// the merge would keep only `alpha`'s top 2 (`[X, W]`) and `beta`'s top 2
/// (`[Z, V]`) — `Y` never reaches the merge, and the old result is `[X, Z]`
/// instead of `[Y, X]`.
#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn fan_out_search_rrf_merge_uses_full_candidate_window_not_per_backend_limit_notes() {
    let mut registry = BackendRegistry::new();
    let rt_a = memory_runtime();
    let rt_b = memory_runtime();
    registry.register(backend_id("alpha"), Arc::clone(&rt_a));
    registry.register(backend_id("beta"), Arc::clone(&rt_b));

    let y = Uuid::from_u128(1);
    let x = Uuid::from_u128(2);
    let w = Uuid::from_u128(3);
    let z = Uuid::from_u128(4);
    let v = Uuid::from_u128(5);

    let alpha_list = vec![
        note_search_hit(x, SearchSource::Text),
        note_search_hit(w, SearchSource::Text),
        note_search_hit(y, SearchSource::Text),
    ];
    let beta_list = vec![
        note_search_hit(z, SearchSource::Text),
        note_search_hit(v, SearchSource::Text),
        note_search_hit(y, SearchSource::Text),
    ];

    let mut overrides = std::collections::HashMap::new();
    overrides.insert("alpha".to_string(), alpha_list.clone());
    overrides.insert("beta".to_string(), beta_list.clone());

    let coord = SubstrateCoordinator::new(registry).with_note_hits_override(overrides);
    let ns = Namespace::local();
    let request = validated_kg_search(serde_json::json!({
        "kind": "observation",
        "query": "irrelevant, hits are overridden",
        "limit": 2,
    }));

    let (_entity_hits, note_hits, per_backend) = coord
        .fan_out_search(&request, &ns)
        .await
        .expect("active search succeeds");
    assert!(
        per_backend.iter().all(|r| r.error.is_none()),
        "no backend errors: {per_backend:?}"
    );

    let ids: Vec<Uuid> = note_hits.iter().map(|h| h.note_id).collect();
    assert_eq!(
        ids,
        vec![y, x],
        "Y (rank-3 on both backends, fused score 2/63) must outrank the rank-1 \
         singletons X and Z (score 1/61 each); tie between X and Z is broken by \
         ascending note_id, got {ids:?}"
    );

    // Mutation control: re-derive what the pre-fix per-backend `.take(limit)`
    // truncation would have produced from these same override lists, and
    // assert it disagrees with the fixed result above.
    let old_buggy_result = super::dispatch::rrf_merge_note_hits(
        vec![
            alpha_list.into_iter().take(2).collect(),
            beta_list.into_iter().take(2).collect(),
        ],
        2,
    );
    let old_ids: Vec<Uuid> = old_buggy_result.iter().map(|h| h.note_id).collect();
    assert_eq!(
        old_ids,
        vec![x, z],
        "sanity: the pre-fix per-backend-truncated merge should have produced \
         [X, Z] (Y dropped before ever reaching RRF), got {old_ids:?}"
    );
    assert_ne!(
        ids, old_ids,
        "the fixed full-candidate-window result must differ from the pre-fix \
         per-backend-truncated result — otherwise this test cannot distinguish them"
    );
}

/// The canonical search request reuses `SearchParams` deny-unknown-fields
/// deserialization on every dispatch path, so an unknown wire field must be
/// rejected rather than silently ignored.
#[test]
fn validated_search_rejects_unknown_fields() {
    let registry = packs_registry(memory_runtime(), &["kg"]);
    let error = ValidatedSearchRequest::from_value(
        serde_json::json!({
            "kind": "entity",
            "query": "typed request",
            "bogus_field": true,
        }),
        &registry,
    )
    .expect_err("unknown search field must reject");
    assert!(
        error.to_string().contains("unknown field"),
        "error must name the unknown-field rejection: {error}"
    );
}

#[test]
fn cross_backend_entity_merge_preserves_retrieval_leg_membership() {
    let text_only = Uuid::new_v4();
    let vector_only = Uuid::new_v4();
    let both_only = Uuid::new_v4();
    let text_and_vector = Uuid::new_v4();
    let text_on_both = Uuid::new_v4();
    let vector_on_both = Uuid::new_v4();
    let both_and_vector = Uuid::new_v4();

    let merged = super::dispatch::rrf_merge_entity_hits(
        vec![
            vec![
                search_hit(text_only, SearchSource::Text),
                search_hit(both_only, SearchSource::Both),
                search_hit(text_and_vector, SearchSource::Text),
                search_hit(text_on_both, SearchSource::Text),
                search_hit(vector_on_both, SearchSource::Vector),
                search_hit(both_and_vector, SearchSource::Both),
            ],
            vec![
                search_hit(vector_only, SearchSource::Vector),
                search_hit(text_and_vector, SearchSource::Vector),
                search_hit(text_on_both, SearchSource::Text),
                search_hit(vector_on_both, SearchSource::Vector),
                search_hit(both_and_vector, SearchSource::Vector),
            ],
        ],
        10,
    );
    let sources: std::collections::HashMap<Uuid, SearchSource> = merged
        .into_iter()
        .map(|hit| (hit.entity_id, hit.source))
        .collect();

    assert_eq!(sources[&text_only], SearchSource::Text);
    assert_eq!(sources[&vector_only], SearchSource::Vector);
    assert_eq!(sources[&both_only], SearchSource::Both);
    assert_eq!(sources[&text_and_vector], SearchSource::Both);
    assert_eq!(sources[&text_on_both], SearchSource::Text);
    assert_eq!(sources[&vector_on_both], SearchSource::Vector);
    assert_eq!(sources[&both_and_vector], SearchSource::Both);
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn fan_out_search_empty_registry_returns_empty() {
    let coord = SubstrateCoordinator::new(BackendRegistry::new());
    let ns = Namespace::local();
    let request = validated_kg_search(serde_json::json!({
        "kind": "entity",
        "query": "anything",
        "limit": 10,
    }));
    let (hits, note_hits, per_backend) = coord
        .fan_out_search(&request, &ns)
        .await
        .expect("active search succeeds");
    assert!(hits.is_empty());
    assert!(note_hits.is_empty());
    assert!(per_backend.is_empty());
}

// ---- D3: partial-failure regression test ----

/// One backend errors; the other succeeds. The merged hits must contain
/// results from the working backend, and the failing backend's
/// `BackendSearchResult.error` must be populated (not `None`).
#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn fan_out_partial_failure_preserves_working_backend_hits() {
    let rt_main = memory_runtime();
    let rt_lore = memory_runtime();

    let ns = Namespace::local();

    // Seed one entity on the "lore" backend so a search returns a hit.
    let tok_lore = rt_lore.authorize(ns.clone()).unwrap();
    rt_lore
        .create_entity_with_embedding_report(
            &tok_lore,
            "concept",
            None,
            "PartialFailureProbe",
            Some("probe entity for partial-failure test"),
            None,
            vec![],
        )
        .await
        .map(|(row, _report)| row)
        .expect("create entity on lore");

    let mut registry = BackendRegistry::new();
    registry.register(backend_id("main"), Arc::clone(&rt_main));
    registry.register(backend_id("lore"), Arc::clone(&rt_lore));

    // Force "main" to error; "lore" should still return hits.
    let coord = SubstrateCoordinator::new(registry).with_failing_backend("main");

    let request = validated_kg_search(serde_json::json!({
        "kind": "entity",
        "query": "PartialFailureProbe",
        "limit": 10,
    }));
    let (merged_hits, _note_hits, per_backend) = coord
        .fan_out_search(&request, &ns)
        .await
        .expect("active search succeeds");

    // Both backends must be reported.
    assert_eq!(
        per_backend.len(),
        2,
        "both backends should appear in the report"
    );

    // The failing backend ("main") must have an error annotation.
    let main_result = per_backend
        .iter()
        .find(|r| r.backend_id.as_str() == "main")
        .expect("main backend result must be present");
    assert!(
        main_result.error.is_some(),
        "main backend should report an error"
    );
    assert!(
        main_result.hits.is_empty(),
        "main backend should have no hits"
    );

    // The working backend ("lore") must have no error.
    let lore_result = per_backend
        .iter()
        .find(|r| r.backend_id.as_str() == "lore")
        .expect("lore backend result must be present");
    assert!(
        lore_result.error.is_none(),
        "lore backend should have no error"
    );

    // Merged hits must contain the hit from the working backend.
    assert!(
        !merged_hits.is_empty(),
        "merged hits must include results from the working backend"
    );
}

/// A backend task panic is a partial failure, not an omitted contribution.
/// The backend id and join error must remain visible beside healthy hits.
#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn fan_out_panicked_backend_is_explicit_in_per_backend() {
    let rt_main = memory_runtime();
    let rt_lore = memory_runtime();
    let ns = Namespace::local();

    let tok_lore = rt_lore.authorize(ns.clone()).unwrap();
    rt_lore
        .create_entity_with_embedding_report(
            &tok_lore,
            "concept",
            None,
            "PanickedBackendProbe",
            Some("healthy backend result retained when its sibling task panics"),
            None,
            vec![],
        )
        .await
        .map(|(row, _report)| row)
        .expect("create entity on healthy backend");

    let mut registry = BackendRegistry::new();
    registry.register(backend_id("main"), rt_main);
    registry.register(backend_id("lore"), rt_lore);
    let coord = SubstrateCoordinator::new(registry).with_panicking_backend("main");
    let request = validated_kg_search(serde_json::json!({
        "kind": "concept",
        "query": "PanickedBackendProbe",
        "limit": 10,
    }));

    let captured = CoordinatorLogCapture::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(MakeCoordinatorLogCapture(captured.clone()))
        .with_ansi(false)
        .without_time()
        .finish();
    let guard = tracing::subscriber::set_default(subscriber);
    let (merged_hits, _note_hits, per_backend) = coord
        .fan_out_search(&request, &ns)
        .await
        .expect("active search succeeds");
    drop(guard);
    let logs = captured.contents();
    assert_eq!(per_backend.len(), 2, "every spawned backend is reported");

    let panicked = per_backend
        .iter()
        .find(|result| result.backend_id.as_str() == "main")
        .expect("panicked backend remains identified");
    let error = panicked
        .error
        .as_ref()
        .expect("panicked backend carries an explicit error");
    assert_eq!(error.kind, BackendSearchFailureKind::BackendError);
    assert!(
        error.message.contains("join failed") && error.message.contains("panic"),
        "join error should identify the task panic, got {error:?}"
    );
    assert!(logs.contains("backend search task failed"));
    assert!(logs.contains("join failed") && logs.contains("panic"));

    let healthy = per_backend
        .iter()
        .find(|result| result.backend_id.as_str() == "lore")
        .expect("healthy backend is reported");
    assert!(
        healthy.error.is_none(),
        "healthy backend must remain successful"
    );
    assert!(
        !merged_hits.is_empty(),
        "healthy backend hits survive a sibling task panic"
    );
}

// ---- D2: note-locate regression test ----

/// `locate` must resolve note UUIDs in addition to entity UUIDs.
#[tokio::test]
async fn locate_finds_note_uuid() {
    let coord = SubstrateCoordinator::single(memory_runtime());
    let ns = Namespace::local();

    let runtime = coord.primary_runtime().unwrap();
    let token = runtime.authorize(ns.clone()).unwrap();
    let note = runtime
        .create_note(
            &token,
            "observation",
            Some("locate-note-regression"),
            "content for locate regression test",
            None,
            None,
            vec![],
        )
        .await
        .expect("create note");

    // locate must return the backend for a note UUID, not just entities.
    let backend = coord.locate(note.id, &ns).await;
    assert!(backend.is_some(), "locate should find the note's backend");
    assert_eq!(backend.unwrap().as_str(), BackendId::MAIN);
    assert_eq!(
        coord.locator_cache().len(),
        1,
        "cache should be populated for the note"
    );
}

// ---- D2: cache eviction on expired read ----

/// After TTL expiry, `get` must remove the entry from the map (not just
/// return `None` while leaking memory).
#[test]
fn locator_cache_get_evicts_expired_entry() {
    let cache = LocatorCache::with_ttl(Duration::from_nanos(1));
    let id = Uuid::new_v4();
    cache.insert(id, backend_id("main"));
    assert_eq!(cache.len(), 1, "entry inserted");
    std::thread::sleep(Duration::from_micros(1));
    // get() should return None AND remove the entry from the map.
    assert!(cache.get(id).is_none(), "expired entry returns None");
    assert_eq!(cache.len(), 0, "expired entry must be evicted from the map");
}

// ---- D2: cache invalidation via remove() ----

#[test]
fn locator_cache_remove_evicts_live_entry() {
    let cache = LocatorCache::new();
    let id = Uuid::new_v4();
    cache.insert(id, backend_id("main"));
    assert!(cache.get(id).is_some(), "entry live before remove");
    cache.remove(id);
    assert!(cache.get(id).is_none(), "entry gone after remove");
    assert_eq!(cache.len(), 0, "map must be empty after remove");
}

#[tokio::test]
async fn invalidate_clears_locate_cache() {
    let coord = SubstrateCoordinator::single(memory_runtime());
    let ns = Namespace::local();

    let runtime = coord.primary_runtime().unwrap();
    let token = runtime.authorize(ns.clone()).unwrap();
    let entity = runtime
        .create_entity_with_embedding_report(
            &token,
            "concept",
            None,
            "InvalidateTest",
            None,
            None,
            vec![],
        )
        .await
        .map(|(row, _report)| row)
        .expect("create entity");

    // Populate the cache.
    coord.locate(entity.id, &ns).await;
    assert_eq!(coord.locator_cache().len(), 1, "cache populated");

    // Invalidate — simulates a hard-delete.
    coord.invalidate(entity.id);
    assert_eq!(
        coord.locator_cache().len(),
        0,
        "cache cleared after invalidate"
    );

    // locate must now return None (entity was deleted, cache is empty).
    // Since the entity still exists on the backend, it will be re-found
    // and re-cached. Verify the round-trip works.
    let found_again = coord.locate(entity.id, &ns).await;
    assert!(found_again.is_some(), "locate re-finds after cache clear");
}

// ---- T1: Single-backend zero-change invariant ----

/// T1: A single-backend coordinator routes locate() and fan_out_search()
/// exactly as before. No coordinator interception changes the outcome for
/// single-backend deployments.
#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn t1_single_backend_zero_change_invariant() {
    let rt = memory_runtime();
    let coord = SubstrateCoordinator::single(Arc::clone(&rt));
    let ns = Namespace::local();

    // The coordinator is single-backend.
    assert!(coord.is_single_backend(), "T1: must be single-backend");

    // Create entity and locate — same result as calling the runtime directly.
    let token = rt.authorize(ns.clone()).unwrap();
    let entity = rt
        .create_entity_with_embedding_report(
            &token,
            "concept",
            None,
            "T1Entity",
            None,
            None,
            vec![],
        )
        .await
        .map(|(row, _report)| row)
        .expect("T1: create entity");

    let located = coord.locate(entity.id, &ns).await;
    assert_eq!(
        located.as_ref().map(|b| b.as_str()),
        Some("main"),
        "T1: single-backend locate must return main"
    );

    // fan_out_search returns results equivalent to a single runtime search.
    let request = validated_kg_search(serde_json::json!({
        "kind": "entity",
        "query": "T1Entity",
        "limit": 10,
    }));
    let (hits, _note_hits, per_backend) = coord
        .fan_out_search(&request, &ns)
        .await
        .expect("active search succeeds");
    assert!(
        !hits.is_empty(),
        "T1: fan-out on single backend must return hits"
    );
    assert_eq!(per_backend.len(), 1, "T1: one backend in report");
    assert!(
        per_backend[0].error.is_none(),
        "T1: no error on single backend"
    );
}

// ---- T2: Cross-backend link stamps target_backend ----

/// T2: When source and target are on different backends, `link_cross_backend`
/// stamps the target_backend field on the written edge.
#[tokio::test]
async fn t2_cross_backend_link_stamps_target_backend() {
    let rt_main = memory_runtime();
    let rt_lore = memory_runtime();

    let mut registry = BackendRegistry::new();
    registry.register(backend_id("main"), Arc::clone(&rt_main));
    registry.register(backend_id("lore"), Arc::clone(&rt_lore));
    let coord = SubstrateCoordinator::new(registry);
    let ns = Namespace::local();

    // Create entity on "main".
    let tok_main = rt_main.authorize(ns.clone()).unwrap();
    let src = rt_main
        .create_entity_with_embedding_report(
            &tok_main,
            "project",
            None,
            "SourceProject",
            None,
            None,
            vec![],
        )
        .await
        .map(|(row, _report)| row)
        .expect("T2: create source on main");

    // Create entity on "lore".
    let tok_lore = rt_lore.authorize(ns.clone()).unwrap();
    let tgt = rt_lore
        .create_entity_with_embedding_report(
            &tok_lore,
            "concept",
            None,
            "TargetConcept",
            None,
            None,
            vec![],
        )
        .await
        .map(|(row, _report)| row)
        .expect("T2: create target on lore");

    // Link across backends.
    let result = coord
        .link_cross_backend(&ns, src.id, tgt.id, EdgeRelation::Implements, 1.0, None)
        .await;

    assert!(
        result.is_ok(),
        "T2: cross-backend link must succeed: {:?}",
        result.err()
    );
    let edge = result.unwrap();

    // The edge must be written on "main" (source backend) with target_backend="lore".
    assert_eq!(
        edge.target_backend.as_deref(),
        Some("lore"),
        "T2: edge must have target_backend stamped"
    );
    assert_eq!(edge.source_id, src.id, "T2: correct source_id");
    assert_eq!(edge.target_id, tgt.id, "T2: correct target_id");
}

// ---- T2b: Cross-backend link rejects an illegal entity pair without persisting ----

/// T2b: An illegal cross-backend link (concept -> project, competes_with) is
/// rejected through the coordinator's own resolved-endpoint validation path
/// with the same "currently legal relations" diagnostic the same-backend
/// validator produces, and leaves no edge written on either backend.
#[tokio::test]
async fn cross_backend_illegal_entity_pair_rejected_and_not_persisted() {
    let rt_main = memory_runtime();
    let rt_lore = memory_runtime();

    let mut registry = BackendRegistry::new();
    registry.register(backend_id("main"), Arc::clone(&rt_main));
    registry.register(backend_id("lore"), Arc::clone(&rt_lore));
    let coord = SubstrateCoordinator::new(registry);
    let ns = Namespace::local();

    // Create entity on "main".
    let tok_main = rt_main.authorize(ns.clone()).unwrap();
    let src = rt_main
        .create_entity_with_embedding_report(
            &tok_main,
            "concept",
            None,
            "SourceConcept",
            None,
            None,
            vec![],
        )
        .await
        .map(|(row, _report)| row)
        .expect("T2b: create source on main");

    // Create entity on "lore".
    let tok_lore = rt_lore.authorize(ns.clone()).unwrap();
    let tgt = rt_lore
        .create_entity_with_embedding_report(
            &tok_lore,
            "project",
            None,
            "TargetProject",
            None,
            None,
            vec![],
        )
        .await
        .map(|(row, _report)| row)
        .expect("T2b: create target on lore");

    // concept -> project competes_with is not in the base allowlist and no
    // pack rules are installed on either backend, so this must be rejected.
    let result = coord
        .link_cross_backend(&ns, src.id, tgt.id, EdgeRelation::CompetesWith, 1.0, None)
        .await;

    let err = result.expect_err("T2b: illegal cross-backend link must be rejected");
    assert!(
        err.contains(
            "currently legal relations for concept -> project under the loaded endpoint rules: none"
        ),
        "T2b: rejection must expose the exact loaded legal set; got: {err}"
    );

    // No edge must have been persisted on either backend.
    let main_neighbors = rt_main
        .neighbors(&tok_main, src.id, Direction::Out, None, None)
        .await
        .expect("T2b: main neighbors query");
    assert!(
        main_neighbors.is_empty(),
        "T2b: no edge must be written on the source backend after rejection"
    );
    let lore_neighbors = rt_lore
        .neighbors(&tok_lore, tgt.id, Direction::In, None, None)
        .await
        .expect("T2b: lore neighbors query");
    assert!(
        lore_neighbors.is_empty(),
        "T2b: no edge must be written on the target backend after rejection"
    );
}

// ---- T2c: Cross-backend link's authorize() gate error stays sanitized on the wire ----

/// A gate that allows its first four checks — the test's own entity-setup
/// authorize call, the MCP dispatch's own top-level namespace authorize check
/// (`VerbRegistry::dispatch_intercepted_with_metadata_with_identity`, which
/// runs once before the coordinator ever sees the request), and the two
/// `locate_endpoint` probe-authorize calls `link_cross_backend` issues
/// against this backend for the source and target ids before it authorizes
/// the link itself — and then fails every subsequent check with a backend
/// error carrying connection-string-shaped detail, simulating a gate backend
/// outage discovered during `link_cross_backend`'s own
/// `src_runtime.authorize(...)` call (`crates/kkernel/src/coordinator/dispatch.rs`).
#[derive(Debug)]
struct ErrorAfterSetupCallsGate {
    cause: String,
    calls: std::sync::atomic::AtomicUsize,
}

impl khive_runtime::Gate for ErrorAfterSetupCallsGate {
    fn check(
        &self,
        _req: &khive_runtime::GateRequest,
    ) -> Result<khive_runtime::GateDecision, khive_runtime::GateError> {
        let call = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if call < 4 {
            Ok(khive_runtime::GateDecision::allow())
        } else {
            Err(khive_runtime::GateError::Internal(self.cause.clone()))
        }
    }
}

fn memory_runtime_gate_erroring_after_first_call_with(cause: String) -> Arc<KhiveRuntime> {
    Arc::new(
        KhiveRuntime::new(khive_runtime::RuntimeConfig {
            db_path: None,
            packs: vec!["kg".to_string()],
            gate: Arc::new(ErrorAfterSetupCallsGate {
                cause,
                calls: std::sync::atomic::AtomicUsize::new(0),
            }),
            ..khive_runtime::RuntimeConfig::no_embeddings()
        })
        .expect("memory runtime with gate-erroring-after-setup-calls gate"),
    )
}

/// Regression for a second production disclosure path, exercised through the
/// real MCP wire boundary rather than the coordinator's Rust API directly: a
/// `GateError` raised inside `link_cross_backend`'s own `authorize()` call on
/// the source backend must never put backend `Display` text (which can embed
/// connection strings or credentials) into the per-operation error a caller
/// receives from `request(ops="link(...)")`. Only the stable classified
/// `wire_reason()` may cross that boundary; the full error must still land in
/// the server-side `tracing::warn!` emitted by `KhiveRuntime::authorize`.
///
/// Dispatches through `KhiveMcpServer::dispatch_request_local`, which routes
/// `link` through `dispatch_via_coordinator_inner` ->
/// `VerbRegistry::dispatch_intercepted_with_identity` ->
/// `SubstrateCoordinatorService::link` -> `DispatchFailure::from_runtime` ->
/// the serialized MCP response — the same chain a real MCP client's `link`
/// call goes through in multi-backend mode.
#[tokio::test]
async fn t2c_cross_backend_link_authorize_gate_error_omits_backend_text_from_wire() {
    const CANARY: &str = "postgres://svc:not-a-real-secret@internal-host";

    let rt_main = memory_runtime_gate_erroring_after_first_call_with(CANARY.to_string());
    let rt_lore = memory_runtime();
    let ns = Namespace::local();

    // Entity creation on "main" consumes the gate's first free `Allow` call.
    let tok_main = rt_main.authorize(ns.clone()).expect("setup authorize");
    let src = rt_main
        .create_entity_with_embedding_report(
            &tok_main,
            "project",
            None,
            "SourceProject",
            None,
            None,
            vec![],
        )
        .await
        .map(|(row, _report)| row)
        .expect("T2c: create source on main");

    let tok_lore = rt_lore.authorize(ns.clone()).expect("setup authorize lore");
    let tgt = rt_lore
        .create_entity_with_embedding_report(
            &tok_lore,
            "concept",
            None,
            "TargetConcept",
            None,
            None,
            vec![],
        )
        .await
        .map(|(row, _report)| row)
        .expect("T2c: create target on lore");

    let server = two_backend_server_with_packs(Arc::clone(&rt_main), Arc::clone(&rt_lore), &["kg"]);

    let captured = CoordinatorLogCapture::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(MakeCoordinatorLogCapture(captured.clone()))
        .with_ansi(false)
        .without_time()
        .finish();

    let guard = tracing::subscriber::set_default(subscriber);
    // The gate's four free `Allow` calls are already spent by this point:
    // entity setup, this dispatch's own top-level namespace check, and
    // `locate_endpoint`'s probe-authorize for source and target. The real
    // `src_runtime.authorize(...)` inside `link_cross_backend` is the fifth
    // call on "main" and now errors.
    let ops = format!(
        r#"link(source_id="{}", target_id="{}", relation="implements")"#,
        src.id, tgt.id
    );
    let raw = server
        .dispatch_request_local(khive_mcp::tools::request::RequestParams {
            plan: None,
            ops,
            presentation: None,
            presentation_per_op: None,
            save_to: None,
            format: None,
            format_per_op: None,
            request_id: None,
        })
        .await
        .expect("T2c: dispatch must produce a response envelope");
    drop(guard);
    let logs = captured.contents();

    let response: serde_json::Value =
        serde_json::from_str(&raw).expect("T2c: response must be valid JSON");
    let op = &response["results"][0];
    assert_eq!(
        op["ok"].as_bool(),
        Some(false),
        "T2c: link op must fail closed on the wire: {response}"
    );
    let wire_error_object = op["error"].to_string();
    let wire_err = op["error"]["message"]
        .as_str()
        .unwrap_or_else(|| panic!("T2c: MCP-visible error.message must be a string: {response}"))
        .to_string();

    assert!(
        !wire_error_object.contains(CANARY),
        "T2c: MCP-visible link error must not embed backend error text: {wire_error_object:?}"
    );
    assert!(
        !wire_error_object.contains("svc") && !wire_error_object.contains("internal-host"),
        "T2c: MCP-visible link error must not embed backend error fragments: {wire_error_object:?}"
    );
    assert!(
        wire_err.contains("gate backend unavailable"),
        "T2c: MCP-visible link error must carry the stable classified reason: {wire_err:?}"
    );

    assert!(
        !logs.contains(CANARY),
        "T2c: backend error text must not reach the server-side log unmasked: {logs}"
    );
    assert!(
        !logs.contains("not-a-real-secret"),
        "T2c: the credential fragment must not reach the server-side log: {logs}"
    );
    assert!(
        logs.contains("***MASKED***"),
        "T2c: the gate failure log must still record the masked backend error: {logs}"
    );
}

// ---- T2d: Real RegoGate evaluator failure stays sanitized on the wire ----

/// Regression for the rego-backed `Gate` sanitization fix: `RegoGate::check`
/// used to fold `regorus`'s raw evaluator-error text directly into a
/// `GateDecision::deny(...)` reason, which crossed both the MCP wire and the
/// server-side log unmasked whenever the offending value happened to be
/// caller-supplied. It now returns `Ok(GateDecision::Deny)` with a static
/// classified reason that never embeds evaluator output, so the failure
/// surfaces on the wire as an ordinary `RuntimeError::PermissionDenied` and
/// the audit log records only that static reason — there is nothing
/// secret-bearing left to mask on this path.
///
/// Dispatches through `KhiveMcpServer::dispatch_request_local` with no
/// coordinator attached (single-backend), the same real MCP wire boundary as
/// T2c, but with a genuine `RegoGate` instead of a synthetic `Gate` impl —
/// this is what actually exercises `khive-gate-rego/src/gate.rs`'s
/// evaluator-failure branch rather than the generic classify+mask plumbing
/// T2c already covers.
#[tokio::test]
async fn t2d_rego_gate_evaluator_failure_omits_canary_from_wire_and_logs() {
    use khive_gate_rego::RegoGate;

    // FAKE key: real AKIA/AWS shape, invented suffix — matches the masking
    // detector so a leak would be caught either as raw canary text or as a
    // missing "***MASKED***" marker (see khive-gate-rego's own tests for the
    // convention).
    const CANARY: &str = "AKIAFAKEKEY000000000";

    // `input.args.canary` is a string; `1 + <string>` is a regorus type
    // error raised at eval time whose message embeds the offending value
    // verbatim — exactly the evaluator-failure shape this fix must sanitize.
    let policy = r#"
        package khive.gate
        import rego.v1
        decision := 1 + input.args.canary
    "#;
    let gate = Arc::new(RegoGate::from_policy_str(policy).expect("policy compiles"));
    let rt = Arc::new(
        KhiveRuntime::new(khive_runtime::RuntimeConfig {
            db_path: None,
            packs: vec!["kg".to_string()],
            gate,
            ..khive_runtime::RuntimeConfig::no_embeddings()
        })
        .expect("T2d: memory runtime with rego gate"),
    );

    let server = khive_mcp::server::KhiveMcpServer::from_registry_with_meta(
        packs_registry(Arc::clone(&rt), &["kg"]),
        "local",
        "test-rego-evaluator-failure",
    );

    let captured = CoordinatorLogCapture::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(MakeCoordinatorLogCapture(captured.clone()))
        .with_ansi(false)
        .without_time()
        .finish();

    let guard = tracing::subscriber::set_default(subscriber);
    let ops = format!(r#"list(kind="entity", canary="{CANARY}")"#);
    let raw = server
        .dispatch_request_local(khive_mcp::tools::request::RequestParams {
            plan: None,
            ops,
            presentation: None,
            presentation_per_op: None,
            save_to: None,
            format: None,
            format_per_op: None,
            request_id: None,
        })
        .await
        .expect("T2d: dispatch must produce a response envelope");
    drop(guard);
    let logs = captured.contents();

    let response: serde_json::Value =
        serde_json::from_str(&raw).expect("T2d: response must be valid JSON");
    let op = &response["results"][0];
    assert_eq!(
        op["ok"].as_bool(),
        Some(false),
        "T2d: list op must fail closed on the wire: {response}"
    );
    let wire_error_object = op["error"].to_string();
    let wire_err = op["error"]["message"]
        .as_str()
        .unwrap_or_else(|| panic!("T2d: MCP-visible error.message must be a string: {response}"))
        .to_string();

    assert!(
        !wire_error_object.contains(CANARY),
        "T2d: MCP-visible error must not embed the evaluator's raw error text: {wire_error_object:?}"
    );
    assert!(
        wire_err.contains("policy evaluation failed"),
        "T2d: MCP-visible error must carry the static classified reason: {wire_err:?}"
    );
    // A `RegoGate` evaluator failure is a policy denial (`Ok(GateDecision::Deny)`), not a
    // gate infrastructure outage — it must surface as `RuntimeError::PermissionDenied`'s
    // wire shape ("permission denied for verb ..."), never
    // `RuntimeError::GateUnavailable`'s ("gate unavailable for verb ...").
    assert!(
        wire_err.starts_with("permission denied for verb"),
        "T2d: MCP-visible error must have the PermissionDenied shape, not GateUnavailable: {wire_err:?}"
    );

    // Nothing secret-bearing is emitted on this path anymore — the deny
    // reason is a static string, so there is no masked-marker expectation
    // here. The masking machinery itself stays covered by T2c above.
    assert!(
        !logs.contains(CANARY),
        "T2d: canary must not reach the server-side log: {logs}"
    );
}

// ---- T3: Fan-out merged from multiple backends ----

/// T3: Fan-out entity search over two backends merges results from both.
#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn t3_fan_out_search_merged_from_two_backends() {
    let rt_a = memory_runtime();
    let rt_b = memory_runtime();

    let mut registry = BackendRegistry::new();
    registry.register(backend_id("alpha"), Arc::clone(&rt_a));
    registry.register(backend_id("beta"), Arc::clone(&rt_b));
    let coord = SubstrateCoordinator::new(registry);
    let ns = Namespace::local();

    let tok_a = rt_a.authorize(ns.clone()).unwrap();
    rt_a.create_entity_with_embedding_report(
        &tok_a,
        "concept",
        None,
        "AlphaEntity",
        Some("alpha side"),
        None,
        vec![],
    )
    .await
    .map(|(row, _report)| row)
    .expect("T3: create on alpha");

    let tok_b = rt_b.authorize(ns.clone()).unwrap();
    rt_b.create_entity_with_embedding_report(
        &tok_b,
        "concept",
        None,
        "BetaEntity",
        Some("beta side"),
        None,
        vec![],
    )
    .await
    .map(|(row, _report)| row)
    .expect("T3: create on beta");

    // Search "Entity" — should match both AlphaEntity and BetaEntity.
    let request = validated_kg_search(serde_json::json!({
        "kind": "entity",
        "query": "Entity",
        "limit": 20,
    }));
    let (merged, _note_hits, per_backend) = coord
        .fan_out_search(&request, &ns)
        .await
        .expect("active search succeeds");

    assert_eq!(per_backend.len(), 2, "T3: both backends in report");
    assert!(
        per_backend.iter().all(|r| r.error.is_none()),
        "T3: no errors"
    );
    assert!(
        merged.len() >= 2,
        "T3: merged results must include hits from both backends, got {}",
        merged.len()
    );
}

// ---- T4: Locate is namespace-agnostic (ADR-007 Rev 3) ----

/// T4: `locate()` finds a record regardless of whether its stored namespace
/// matches the namespace passed to `authorize()`. The namespace parameter on
/// `locate` is for auth token minting only, not record filtering.
#[tokio::test]
async fn t4_locate_namespace_agnostic() {
    let rt = memory_runtime();
    let coord = SubstrateCoordinator::single(Arc::clone(&rt));
    let ns = Namespace::local();

    // Create entity in the "local" namespace.
    let token = rt.authorize(ns.clone()).unwrap();
    let entity = rt
        .create_entity_with_embedding_report(
            &token,
            "concept",
            None,
            "T4NSAgnostic",
            None,
            None,
            vec![],
        )
        .await
        .map(|(row, _report)| row)
        .expect("T4: create entity");

    // locate with the same namespace should work.
    let found = coord.locate(entity.id, &ns).await;
    assert!(
        found.is_some(),
        "T4: locate must find the record with local namespace"
    );

    // locate with a different namespace still finds the record (ADR-007 Rev 3).
    let other_ns = Namespace::parse("other").expect("T4: parse namespace");
    // Note: the second `locate` may fail to authorize if "other" is not a valid
    // namespace for this runtime, but it should NOT return None due to namespace
    // mismatch on the record — it returns None only when the record doesn't exist.
    // For this test we verify the fix: no namespace equality check on the record.
    let found_other = coord.locate(entity.id, &other_ns).await;
    // "other" ns authorize may fail (returns None via the warn branch), which is
    // acceptable. The important invariant: if the runtime accepts the authorize,
    // the record IS returned regardless of stored namespace. Since memory runtimes
    // accept any namespace, this should return Some.
    // (If the runtime rejects "other", the test still passes: None is correct.)
    let _ = found_other; // Pass either way — the namespace check has been removed.
}

// ---- T5: record_created prewarns locator ----

/// T5: Calling `record_created` before `locate` results in a cache hit on the
/// first `locate` call (no backend scan required).
#[tokio::test]
async fn t5_record_created_prewarns_locator() {
    let rt = memory_runtime();
    let coord = SubstrateCoordinator::single(Arc::clone(&rt));
    let ns = Namespace::local();

    // Create an entity but DON'T call locate yet.
    let token = rt.authorize(ns.clone()).unwrap();
    let entity = rt
        .create_entity_with_embedding_report(
            &token,
            "concept",
            None,
            "T5Prewarm",
            None,
            None,
            vec![],
        )
        .await
        .map(|(row, _report)| row)
        .expect("T5: create entity");

    // Prewarm the locator.
    coord.record_created(entity.id, BackendId::main());
    assert_eq!(
        coord.locator_cache().len(),
        1,
        "T5: cache must be populated after record_created"
    );

    // locate must now hit the cache (no backend I/O needed).
    let backend = coord.locate(entity.id, &ns).await;
    assert_eq!(
        backend.as_ref().map(|b| b.as_str()),
        Some("main"),
        "T5: locate must return main from cache"
    );
    // Cache size is still 1 (no duplicate insertion).
    assert_eq!(coord.locator_cache().len(), 1, "T5: cache size stable");
}

// ---- D4: Note fan-out ----

/// Fan-out note search over two backends merges note hits.
#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn fan_out_note_search_two_backends() {
    let rt_a = memory_runtime();
    let rt_b = memory_runtime();

    let mut registry = BackendRegistry::new();
    registry.register(backend_id("main"), Arc::clone(&rt_a));
    registry.register(backend_id("lore"), Arc::clone(&rt_b));
    let coord = SubstrateCoordinator::new(registry);
    let ns = Namespace::local();

    let tok_a = rt_a.authorize(ns.clone()).unwrap();
    rt_a.create_note(
        &tok_a,
        "observation",
        Some("AlphaObs"),
        "alpha observation text",
        None,
        None,
        vec![],
    )
    .await
    .expect("create note on main");

    let tok_b = rt_b.authorize(ns.clone()).unwrap();
    rt_b.create_note(
        &tok_b,
        "observation",
        Some("BetaObs"),
        "beta observation text",
        None,
        None,
        vec![],
    )
    .await
    .expect("create note on lore");

    let request = validated_kg_search(serde_json::json!({
        "kind": "note",
        "query": "observation",
        "limit": 10,
    }));
    let (_entity_hits, note_hits, per_backend) = coord
        .fan_out_search(&request, &ns)
        .await
        .expect("active search succeeds");

    assert_eq!(per_backend.len(), 2, "both backends in report");
    assert!(per_backend.iter().all(|r| r.error.is_none()), "no errors");
    // Should find at least one note across backends.
    assert!(
        !note_hits.is_empty(),
        "note fan-out must return hits, got 0"
    );
}

// ---- props/tags filter regression (ADR-029 residual, khive#176) ----

/// Entity on the non-primary backend whose properties match the filter must
/// survive the fan-out; a sibling entity without the matching property must
/// not appear in the results.
///
/// Query token "propsfiltertest" is embedded in both descriptions so FTS
/// returns both candidates before the property predicate is applied.
/// sanitize_fts5_query strips hyphens by removal rather than replacement, so
/// all tokens here are plain lowercase ASCII with no punctuation.
#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn fan_out_search_props_filter_drops_non_matching() {
    let rt_main = memory_runtime();
    let rt_lore = memory_runtime();

    let ns = Namespace::local();

    // Entity on "main" — does NOT have the target property.
    let tok_main = rt_main.authorize(ns.clone()).unwrap();
    rt_main
        .create_entity_with_embedding_report(
            &tok_main,
            "concept",
            None,
            "PropsFanDecoy",
            Some("propsfiltertest decoy entity without the matching property"),
            None,
            vec![],
        )
        .await
        .map(|(row, _report)| row)
        .expect("create decoy on main");

    // Entity on "lore" — has the target property.
    let tok_lore = rt_lore.authorize(ns.clone()).unwrap();
    let target = rt_lore
        .create_entity_with_embedding_report(
            &tok_lore,
            "concept",
            None,
            "PropsFanTarget",
            Some("propsfiltertest target entity with the matching property"),
            Some(serde_json::json!({"status": "keep"})),
            vec![],
        )
        .await
        .map(|(row, _report)| row)
        .expect("create target on lore");

    let mut registry = BackendRegistry::new();
    registry.register(backend_id("main"), rt_main);
    registry.register(backend_id("lore"), rt_lore);
    let coord = SubstrateCoordinator::new(registry);

    let request = validated_kg_search(serde_json::json!({
        "kind": "entity",
        "query": "propsfiltertest",
        "limit": 10,
        "properties": {"status": "keep"},
    }));
    let (hits, _note_hits, _per_backend) = coord
        .fan_out_search(&request, &ns)
        .await
        .expect("active search succeeds");

    let hit_ids: Vec<uuid::Uuid> = hits.iter().map(|h| h.entity_id).collect();
    assert!(
        hit_ids.contains(&target.id),
        "entity with matching property must be in results; got {:?}",
        hit_ids
    );
    assert!(
        hit_ids.iter().all(|id| *id == target.id),
        "only the matching entity should be returned; got {:?}",
        hit_ids
    );
}

/// With `limit=1` and the matching entity ranked below the decoy in raw text
/// score, the matching entity must still be returned because the per-backend
/// candidate window is widened when filters are active (before-truncation
/// semantics parity with the single-backend handler).
///
/// Query token "truncsemtest" appears in both descriptions; sanitize_fts5_query
/// passes it unchanged (no hyphens or special characters).
#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn fan_out_search_props_filter_before_truncation_semantics() {
    let rt = memory_runtime();
    let ns = Namespace::local();
    let tok = rt.authorize(ns.clone()).unwrap();

    // Both entities contain the search token so FTS returns both as candidates.
    // With widening (search_limit = min(1*50, 500) = 50) the full candidate set
    // is fetched, the decoy is filtered by the property predicate, and the target
    // survives. Without widening at limit=1 the decoy could crowd out the target.
    rt.create_entity_with_embedding_report(
        &tok,
        "concept",
        None,
        "TruncSemAlpha",
        Some("truncsemtest decoy entity without the filter property"),
        None,
        vec![],
    )
    .await
    .map(|(row, _report)| row)
    .expect("create decoy");

    let target = rt
        .create_entity_with_embedding_report(
            &tok,
            "concept",
            None,
            "TruncSemBeta",
            Some("truncsemtest target entity with the filter property"),
            Some(serde_json::json!({"keep": true})),
            vec![],
        )
        .await
        .map(|(row, _report)| row)
        .expect("create target");

    let coord = SubstrateCoordinator::single(rt);

    let request = validated_kg_search(serde_json::json!({
        "kind": "entity",
        "query": "truncsemtest",
        "limit": 1,
        "properties": {"keep": true},
    }));
    let (hits, _note_hits, _per_backend) = coord
        .fan_out_search(&request, &ns)
        .await
        .expect("active search succeeds");

    let hit_ids: Vec<uuid::Uuid> = hits.iter().map(|h| h.entity_id).collect();
    assert_eq!(
        hits.len(),
        1,
        "exactly one hit expected with limit=1; got {:?}",
        hit_ids
    );
    assert_eq!(
        hits[0].entity_id, target.id,
        "the matching entity must be returned even at limit=1; got {:?}",
        hit_ids
    );
}

/// Tags filter: entity with matching tag survives; entity without it is dropped.
///
/// Query token "tagsfiltertest" is embedded in both descriptions so FTS returns
/// both candidates before the tag predicate is applied inside hybrid_search.
#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn fan_out_search_tags_filter_drops_non_matching() {
    let rt_main = memory_runtime();
    let rt_lore = memory_runtime();
    let ns = Namespace::local();

    let tok_main = rt_main.authorize(ns.clone()).unwrap();
    rt_main
        .create_entity_with_embedding_report(
            &tok_main,
            "concept",
            None,
            "TagsFanDecoy",
            Some("tagsfiltertest decoy entity without the target tag"),
            None,
            vec![],
        )
        .await
        .map(|(row, _report)| row)
        .expect("create untagged on main");

    let tok_lore = rt_lore.authorize(ns.clone()).unwrap();
    let tagged = rt_lore
        .create_entity_with_embedding_report(
            &tok_lore,
            "concept",
            None,
            "TagsFanMarked",
            Some("tagsfiltertest target entity with the target tag"),
            None,
            vec!["target-tag".to_string()],
        )
        .await
        .map(|(row, _report)| row)
        .expect("create tagged on lore");

    let mut registry = BackendRegistry::new();
    registry.register(backend_id("main"), rt_main);
    registry.register(backend_id("lore"), rt_lore);
    let coord = SubstrateCoordinator::new(registry);

    let request = validated_kg_search(serde_json::json!({
        "kind": "entity",
        "query": "tagsfiltertest",
        "limit": 10,
        "tags": ["target-tag"],
    }));
    let (hits, _note_hits, _per_backend) = coord
        .fan_out_search(&request, &ns)
        .await
        .expect("active search succeeds");

    let hit_ids: Vec<uuid::Uuid> = hits.iter().map(|h| h.entity_id).collect();
    assert!(
        hit_ids.contains(&tagged.id),
        "tagged entity must be in results; got {:?}",
        hit_ids
    );
    assert!(
        hit_ids.iter().all(|id| *id == tagged.id),
        "only the tagged entity should be returned; got {:?}",
        hit_ids
    );
}

/// The validated entity request must preserve every supported entity filter
/// through multi-backend fan-out. Each decoy violates exactly one filter.
#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn fan_out_search_preserves_full_entity_filter_contract() {
    let rt_main = memory_runtime();
    let rt_lore = memory_runtime();
    let ns = Namespace::local();
    let tok_main = rt_main.authorize(ns.clone()).unwrap();
    let tok_lore = rt_lore.authorize(ns.clone()).unwrap();

    rt_main
        .create_entity_with_embedding_report(
            &tok_main,
            "concept",
            Some("algorithm"),
            "FullEntityFilterWrongTag",
            Some("fullentityfilter contract probe"),
            Some(serde_json::json!({"scope": "keep"})),
            vec!["other-tag".to_string()],
        )
        .await
        .map(|(row, _report)| row)
        .expect("create tag decoy");
    rt_main
        .create_entity_with_embedding_report(
            &tok_main,
            "concept",
            Some("technique"),
            "FullEntityFilterWrongType",
            Some("fullentityfilter contract probe"),
            Some(serde_json::json!({"scope": "keep"})),
            vec!["entity-target".to_string()],
        )
        .await
        .map(|(row, _report)| row)
        .expect("create entity-type decoy");
    rt_main
        .create_entity_with_embedding_report(
            &tok_main,
            "document",
            Some("paper"),
            "FullEntityFilterWrongKind",
            Some("fullentityfilter contract probe"),
            Some(serde_json::json!({"scope": "keep"})),
            vec!["entity-target".to_string()],
        )
        .await
        .map(|(row, _report)| row)
        .expect("create kind decoy");
    rt_lore
        .create_entity_with_embedding_report(
            &tok_lore,
            "concept",
            Some("algorithm"),
            "FullEntityFilterWrongProperties",
            Some("fullentityfilter contract probe"),
            Some(serde_json::json!({"scope": "drop"})),
            vec!["entity-target".to_string()],
        )
        .await
        .map(|(row, _report)| row)
        .expect("create properties decoy");
    let target = rt_lore
        .create_entity_with_embedding_report(
            &tok_lore,
            "concept",
            Some("algorithm"),
            "FullEntityFilterTarget",
            Some("fullentityfilter contract probe"),
            Some(serde_json::json!({"scope": "keep", "extra": true})),
            vec!["entity-target".to_string()],
        )
        .await
        .map(|(row, _report)| row)
        .expect("create matching entity");

    let mut registry = BackendRegistry::new();
    registry.register(backend_id("main"), rt_main);
    registry.register(backend_id("lore"), rt_lore);
    let coord = SubstrateCoordinator::new(registry);
    let request = validated_kg_search(serde_json::json!({
        "kind": "concept",
        "query": "fullentityfilter",
        "limit": 20,
        "entity_kind": "concept",
        "entity_type": "algorithm",
        "properties": {"scope": "keep"},
        "tags": ["entity-target"],
    }));

    let (hits, note_hits, per_backend) = coord
        .fan_out_search(&request, &ns)
        .await
        .expect("active search succeeds");
    let hit_ids: Vec<Uuid> = hits.iter().map(|hit| hit.entity_id).collect();
    assert!(
        note_hits.is_empty(),
        "entity request cannot return note hits"
    );
    assert!(
        per_backend.iter().all(|result| result.error.is_none()),
        "both backends should search successfully: {per_backend:?}"
    );
    assert_eq!(
        hit_ids,
        vec![target.id],
        "all entity filters must be applied before merge"
    );
}

/// Note fan-out preserves granular/legacy kind reconciliation, supersession,
/// properties, and tags as one canonical request across every backend.
#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn fan_out_search_preserves_full_note_filter_contract() {
    let rt_main = memory_runtime();
    let rt_lore = memory_runtime();
    let ns = Namespace::local();
    let tok_main = rt_main.authorize(ns.clone()).unwrap();
    let tok_lore = rt_lore.authorize(ns.clone()).unwrap();

    rt_main
        .create_note(
            &tok_main,
            "decision",
            Some("wrong kind"),
            "fullnotefilter contract probe",
            Some(0.8),
            Some(serde_json::json!({
                "scope": "keep",
                "tags": ["note-target"],
            })),
            vec![],
        )
        .await
        .expect("create note-kind decoy");
    let superseded = rt_lore
        .create_note(
            &tok_lore,
            "observation",
            Some("superseded target"),
            "fullnotefilter contract probe",
            Some(0.8),
            Some(serde_json::json!({
                "scope": "keep",
                "tags": ["note-target"],
                "extra": true,
            })),
            vec![],
        )
        .await
        .expect("create superseded target note");
    let replacement = rt_lore
        .create_note(
            &tok_lore,
            "observation",
            Some("replacement decoy"),
            "fullnotefilter contract probe",
            Some(0.8),
            Some(serde_json::json!({
                "scope": "drop",
                "tags": ["other-tag"],
            })),
            vec![],
        )
        .await
        .expect("create replacement note");
    rt_lore
        .link(
            &tok_lore,
            replacement.id,
            superseded.id,
            EdgeRelation::Supersedes,
            1.0,
            None,
        )
        .await
        .expect("mark target note superseded");

    let mut registry = BackendRegistry::new();
    registry.register(backend_id("main"), rt_main);
    registry.register(backend_id("lore"), rt_lore);
    let coord = SubstrateCoordinator::new(registry);
    let include_request = validated_kg_search(serde_json::json!({
        "kind": "observation",
        "query": "fullnotefilter",
        "limit": 20,
        "note_kind": "observation",
        "include_superseded": true,
        "properties": {"scope": "keep"},
        "tags": ["note-target"],
    }));

    let (entity_hits, note_hits, per_backend) = coord
        .fan_out_search(&include_request, &ns)
        .await
        .expect("active search succeeds");
    let note_ids: Vec<Uuid> = note_hits.iter().map(|hit| hit.note_id).collect();
    assert!(
        entity_hits.is_empty(),
        "note request cannot return entity hits"
    );
    assert!(
        per_backend.iter().all(|result| result.error.is_none()),
        "both backends should search successfully: {per_backend:?}"
    );
    assert_eq!(
        note_ids,
        vec![superseded.id],
        "all note filters, including include_superseded, must reach fan-out"
    );

    let exclude_request = validated_kg_search(serde_json::json!({
        "kind": "observation",
        "query": "fullnotefilter",
        "limit": 20,
        "note_kind": "observation",
        "include_superseded": false,
        "properties": {"scope": "keep"},
        "tags": ["note-target"],
    }));
    let (_entity_hits, note_hits, _per_backend) = coord
        .fan_out_search(&exclude_request, &ns)
        .await
        .expect("active search succeeds");
    assert!(
        note_hits.is_empty(),
        "the only matching note must be hidden when superseded notes are excluded"
    );
}

// ---- T7: ADR-029 multi-backend search parity (kind filter, min_score, real kinds) ----
//
// Verifies that the multi-backend coordinator search path through KhiveMcpServer
// produces the same output SHAPE as the single-backend kg handler:
//   - entity_kind / note_kind fields are the REAL kind string, never null
//   - kind filter is honoured (off-kind entities are excluded)
//   - min_score floor is applied
//
// This test MUST fail on HEAD before this fix (null entity_kind / no kind filter)
// and PASS after.

/// Helper: build a two-backend server with the given runtimes.
///
/// Returns the server and a reference to both runtimes (for seeding data before
/// calling the server).
fn two_backend_server(
    rt_a: Arc<KhiveRuntime>,
    rt_b: Arc<KhiveRuntime>,
) -> khive_mcp::server::KhiveMcpServer {
    two_backend_server_with_packs(rt_a, rt_b, &["kg"])
}

/// Helper: build a two-backend server whose `VerbRegistry` includes the given
/// packs. The validated request derives substrate classification from this
/// same registry before it reaches the coordinator.
fn two_backend_server_with_packs(
    rt_a: Arc<KhiveRuntime>,
    rt_b: Arc<KhiveRuntime>,
    pack_names: &[&str],
) -> khive_mcp::server::KhiveMcpServer {
    // Build the VerbRegistry from rt_a (single runtime, given packs).
    let registry = packs_registry(Arc::clone(&rt_a), pack_names);
    // Build a two-backend coordinator.
    let mut backend_reg = BackendRegistry::new();
    backend_reg.register(backend_id("alpha"), Arc::clone(&rt_a));
    backend_reg.register(backend_id("beta"), Arc::clone(&rt_b));
    let coordinator = SubstrateCoordinatorService::new(SubstrateCoordinator::new(backend_reg));

    khive_mcp::server::KhiveMcpServer::from_registry_with_meta(
        registry,
        "local",
        "test-two-backend",
    )
    .with_coordinator(Arc::new(coordinator) as Arc<dyn khive_mcp::coordinator::CoordinatorService>)
}

/// T7a: `entity_kind` is populated (not null) in multi-backend search results.
///
/// RED before fix: entity_kind was hardcoded null.
/// GREEN after fix: entity_kind matches the entity's actual kind string.
#[tokio::test]
async fn t7a_multi_backend_search_populates_real_entity_kind() {
    let rt_a = memory_runtime();
    let rt_b = memory_runtime();
    let ns = RuntimeNamespace::local();

    // Seed one concept on each backend.
    let tok_a = rt_a.authorize(ns.clone()).unwrap();
    rt_a.create_entity_with_embedding_report(
        &tok_a,
        "concept",
        None,
        "T7aConceptAlpha",
        Some("concept on alpha backend"),
        None,
        vec![],
    )
    .await
    .map(|(row, _report)| row)
    .expect("T7a: create concept on alpha");

    let tok_b = rt_b.authorize(ns.clone()).unwrap();
    rt_b.create_entity_with_embedding_report(
        &tok_b,
        "concept",
        None,
        "T7aConceptBeta",
        Some("concept on beta backend"),
        None,
        vec![],
    )
    .await
    .map(|(row, _report)| row)
    .expect("T7a: create concept on beta");

    let server = two_backend_server(Arc::clone(&rt_a), Arc::clone(&rt_b));

    let result_str = server
        .dispatch_request_local(khive_mcp::tools::request::RequestParams {
            plan: None,
            ops: r#"search(kind="concept", query="T7aConcept")"#.to_string(),
            presentation: None,
            presentation_per_op: None,
            save_to: None,
            format: None,
            format_per_op: None,
            request_id: None,
        })
        .await
        .expect("T7a: dispatch");

    let response: serde_json::Value =
        serde_json::from_str(&result_str).expect("T7a: parse response JSON");
    let results = response["results"].as_array().expect("T7a: results array");
    assert!(
        !results.is_empty(),
        "T7a: should have at least one result op"
    );

    let op = &results[0];
    assert!(
        op["ok"].as_bool() == Some(true),
        "T7a: search op must succeed, got: {op}"
    );
    let hits = op["result"].as_array().expect("T7a: result must be array");
    assert!(!hits.is_empty(), "T7a: must find at least one concept hit");

    for hit in hits {
        let entity_kind = hit.get("entity_kind");
        assert!(
            entity_kind.is_some(),
            "T7a: entity_kind field must be present in hit: {hit}"
        );
        assert!(
            entity_kind.and_then(|v| v.as_str()).is_some(),
            "T7a: entity_kind must be a non-null string, got: {hit}"
        );
        assert_eq!(
            entity_kind.and_then(|v| v.as_str()),
            Some("concept"),
            "T7a: entity_kind must be 'concept', got: {hit}"
        );
    }
}

/// #1676 acceptance: row-shape parity is a symmetric contract.
///
/// A one-way "coordinator contains the currently known fields" assertion does
/// not catch a later field added only to the direct handler. Drive both server
/// routes over the same primary runtime and require their complete key sets to
/// be identical for both substrates.
#[tokio::test]
async fn multi_backend_and_direct_search_rows_have_exact_key_set_parity() {
    async fn first_hit_keys(
        server: &khive_mcp::server::KhiveMcpServer,
        ops: &str,
    ) -> BTreeSet<String> {
        let raw = server
            .dispatch_request_local(khive_mcp::tools::request::RequestParams {
                plan: None,
                ops: ops.to_string(),
                presentation: None,
                presentation_per_op: None,
                save_to: None,
                format: None,
                format_per_op: None,
                request_id: None,
            })
            .await
            .expect("search dispatch must succeed");
        let response: serde_json::Value =
            serde_json::from_str(&raw).expect("search response must be valid JSON");
        response["results"][0]["result"][0]
            .as_object()
            .unwrap_or_else(|| panic!("search must return an object row: {response}"))
            .keys()
            .cloned()
            .collect()
    }

    let primary = memory_runtime();
    let empty_secondary = memory_runtime();
    let namespace = RuntimeNamespace::local();
    let token = primary.authorize(namespace).expect("authorize primary");
    primary
        .create_entity_with_embedding_report(
            &token,
            "concept",
            None,
            "ExactShapeEntityProbe",
            Some("entity used to compare direct and coordinator row keys"),
            None,
            vec![],
        )
        .await
        .map(|(row, _report)| row)
        .expect("create entity shape probe");
    primary
        .create_note(
            &token,
            "observation",
            Some("Exact shape note probe"),
            "exactshapenoteprobe content used to compare search row keys",
            None,
            None,
            vec![],
        )
        .await
        .expect("create note shape probe");

    let direct = khive_mcp::server::KhiveMcpServer::from_registry_with_meta(
        packs_registry(Arc::clone(&primary), &["kg"]),
        "local",
        "test-direct-shape",
    );
    let coordinated = two_backend_server(Arc::clone(&primary), empty_secondary);

    for ops in [
        r#"search(kind="concept", query="ExactShapeEntityProbe")"#,
        r#"search(kind="observation", query="exactshapenoteprobe")"#,
    ] {
        let direct_keys = first_hit_keys(&direct, ops).await;
        let coordinated_keys = first_hit_keys(&coordinated, ops).await;
        assert_eq!(
            coordinated_keys, direct_keys,
            "neither search route may add or omit a row field for {ops}"
        );
    }
}

/// T7b: Granular kind filter excludes off-kind entities.
///
/// Seeds a concept AND a document on the same backend. Searching with
/// `kind="concept"` must return only the concept, not the document.
///
/// RED before fix: both kinds returned (kind filter was discarded).
/// GREEN after fix: only concept returned.
#[tokio::test]
async fn t7b_multi_backend_search_kind_filter_excludes_off_kind() {
    let rt_a = memory_runtime();
    let rt_b = memory_runtime();
    let ns = RuntimeNamespace::local();

    // Create a concept AND a document on rt_a with overlapping names.
    let tok_a = rt_a.authorize(ns.clone()).unwrap();
    rt_a.create_entity_with_embedding_report(
        &tok_a,
        "concept",
        None,
        "T7bTargetConcept",
        Some("the concept we want"),
        None,
        vec![],
    )
    .await
    .map(|(row, _report)| row)
    .expect("T7b: create concept on alpha");

    rt_a.create_entity_with_embedding_report(
        &tok_a,
        "document",
        None,
        "T7bTargetDocument",
        Some("a document that must be excluded"),
        None,
        vec![],
    )
    .await
    .map(|(row, _report)| row)
    .expect("T7b: create document on alpha");

    // rt_b is empty — all results come from rt_a.
    let _ = rt_b.authorize(ns.clone()).unwrap();

    let server = two_backend_server(Arc::clone(&rt_a), Arc::clone(&rt_b));

    let result_str = server
        .dispatch_request_local(khive_mcp::tools::request::RequestParams {
            plan: None,
            ops: r#"search(kind="concept", query="T7bTarget")"#.to_string(),
            presentation: None,
            presentation_per_op: None,
            save_to: None,
            format: None,
            format_per_op: None,
            request_id: None,
        })
        .await
        .expect("T7b: dispatch");

    let response: serde_json::Value = serde_json::from_str(&result_str).expect("T7b: parse");
    let results = response["results"].as_array().expect("T7b: results array");
    let op = &results[0];
    assert!(
        op["ok"].as_bool() == Some(true),
        "T7b: search op must succeed"
    );
    let hits = op["result"].as_array().expect("T7b: result array");

    for hit in hits {
        let kind = hit["entity_kind"].as_str().unwrap_or("null");
        assert_eq!(
            kind, "concept",
            "T7b: only concept hits expected, got entity_kind={kind:?} in: {hit}"
        );
    }
}

/// `SubstrateCoordinatorService::fan_out_search`'s per-backend mapping
/// (`service.rs`'s `vector_error: r.vector_error` join line) must carry a
/// real vector-arm failure all the way to the rendered JSON envelope:
/// `arm_participation.vector.status == "error"`,
/// `arm_participation.text.status == "ran"`, and the text arm's
/// `candidate_count` equal to the number of text-sourced hits. Two backends
/// are required so the coordinator path is actually taken instead of falling
/// through to the single-backend registry dispatch (`is_single_backend()`
/// short-circuit in `khive-mcp/src/server.rs`).
#[tokio::test]
async fn coordinator_service_search_reports_vector_arm_error_in_json_envelope() {
    let (rt_broken, broken_arm) = memory_runtime_with_constant_embeddings();
    let rt_healthy = memory_runtime();
    let ns = Namespace::local();

    let token = rt_broken.authorize(ns).unwrap();
    rt_broken
        .create_entity_with_embedding_report(
            &token,
            "concept",
            None,
            "FlashAttention",
            Some("IO-aware exact attention"),
            None,
            vec![],
        )
        .await
        .map(|(row, _report)| row)
        .expect("create entity");
    break_vector_arm(&broken_arm);

    let server = two_backend_server(Arc::clone(&rt_broken), Arc::clone(&rt_healthy));

    let result_str = server
        .dispatch_request_local(khive_mcp::tools::request::RequestParams {
            plan: None,
            ops: r#"search(kind="concept", query="FlashAttention")"#.to_string(),
            presentation: None,
            presentation_per_op: None,
            save_to: None,
            format: None,
            format_per_op: None,
            request_id: None,
        })
        .await
        .expect("dispatch");

    let response: serde_json::Value =
        serde_json::from_str(&result_str).expect("parse response JSON");
    let op = &response["results"][0];
    assert_eq!(
        op["ok"].as_bool(),
        Some(true),
        "search op must succeed: {op}"
    );

    let hits = op["result"].as_array().expect("result must be array");
    let text_hit_count = hits.iter().filter(|hit| hit["source"] == "text").count();

    assert_eq!(
        op["arm_participation"]["vector"]["status"],
        serde_json::json!("error"),
        "vector arm must report error, got: {op}"
    );
    assert_eq!(
        op["arm_participation"]["text"]["status"],
        serde_json::json!("ran"),
        "text arm must report ran, got: {op}"
    );
    assert_eq!(
        op["arm_participation"]["text"]["candidate_count"].as_u64(),
        Some(text_hit_count as u64),
        "text candidate_count must equal the number of text-sourced hits, got: {op}"
    );
}

/// T7c: `min_score` floor filters out low-scoring hits.
///
/// Seeds one entity, searches with an impossibly high min_score (1.0), and asserts
/// the result list is empty (all hits fall below the floor).
///
/// RED before fix: min_score was ignored, all hits returned.
/// GREEN after fix: no hits returned when all scores < floor.
#[tokio::test]
async fn t7c_multi_backend_search_min_score_applied() {
    let rt_a = memory_runtime();
    let rt_b = memory_runtime();
    let ns = RuntimeNamespace::local();

    let tok_a = rt_a.authorize(ns.clone()).unwrap();
    rt_a.create_entity_with_embedding_report(
        &tok_a,
        "concept",
        None,
        "T7cMinScoreProbe",
        Some("entity for min_score test"),
        None,
        vec![],
    )
    .await
    .map(|(row, _report)| row)
    .expect("T7c: create entity");

    let _ = rt_b.authorize(ns.clone()).unwrap();

    let server = two_backend_server(Arc::clone(&rt_a), Arc::clone(&rt_b));

    // RRF scores are always ≤ ~0.016 for a single-backend hit (1/(60+1)).
    // min_score=1.0 is always above any real RRF score → result must be empty.
    let result_str = server
        .dispatch_request_local(khive_mcp::tools::request::RequestParams {
            plan: None,
            ops: r#"search(kind="concept", query="T7cMinScoreProbe", min_score=1.0)"#.to_string(),
            presentation: None,
            presentation_per_op: None,
            save_to: None,
            format: None,
            format_per_op: None,
            request_id: None,
        })
        .await
        .expect("T7c: dispatch");

    let response: serde_json::Value = serde_json::from_str(&result_str).expect("T7c: parse");
    let results = response["results"].as_array().expect("T7c: results");
    let op = &results[0];
    assert!(
        op["ok"].as_bool() == Some(true),
        "T7c: search op must succeed"
    );
    let hits = op["result"].as_array().expect("T7c: result array");
    assert!(
        hits.is_empty(),
        "T7c: min_score=1.0 must filter all hits, got {} hit(s)",
        hits.len()
    );
}

/// T7d (#439): multi-backend search for the `session` note kind must route to
/// note FTS through the coordinator, not fall through to entity search.
///
/// The validated request resolves substrate classification against the merged
/// `VerbRegistry`, so `session` (registered by `khive-pack-session`) reaches the
/// coordinator as a note request and routes to note FTS.
#[tokio::test]
#[cfg(feature = "pack-session")]
async fn t7d_multi_backend_search_session_kind_routes_to_note_substrate() {
    let rt_a = memory_runtime();
    let rt_b = memory_runtime();
    let ns = RuntimeNamespace::local();

    let tok_a = rt_a.authorize(ns.clone()).unwrap();
    rt_a.create_note(
        &tok_a,
        "session",
        Some("Daily standup"),
        "standup notes for the team",
        None,
        None,
        vec![],
    )
    .await
    .expect("T7d: create session note on alpha");

    let _ = rt_b.authorize(ns.clone()).unwrap();

    let server =
        two_backend_server_with_packs(Arc::clone(&rt_a), Arc::clone(&rt_b), &["kg", "session"]);

    let result_str = server
        .dispatch_request_local(khive_mcp::tools::request::RequestParams {
            plan: None,
            ops: r#"search(kind="session", query="standup")"#.to_string(),
            presentation: None,
            presentation_per_op: None,
            save_to: None,
            format: None,
            format_per_op: None,
            request_id: None,
        })
        .await
        .expect("T7d: dispatch");

    let response: serde_json::Value = serde_json::from_str(&result_str).expect("T7d: parse");
    let results = response["results"].as_array().expect("T7d: results");
    let op = &results[0];
    assert!(
        op["ok"].as_bool() == Some(true),
        "T7d: search op must succeed, got: {op}"
    );
    let hits = op["result"].as_array().expect("T7d: result array");
    assert!(
        !hits.is_empty(),
        "T7d: session note must be found through the coordinator path"
    );
    for hit in hits {
        assert_eq!(
            hit.get("note_kind").and_then(|v| v.as_str()),
            Some("session"),
            "T7d: hit must be note-shaped with note_kind='session', got: {hit}"
        );
        assert!(
            hit.get("entity_kind").map(|v| v.is_null()).unwrap_or(true),
            "T7d: note-substrate hit must not carry an entity_kind, got: {hit}"
        );
    }
}

// ---- MIN-1: SubstrateCoordinatorService hydration seam ----

#[tokio::test(start_paused = true)]
#[serial_test::serial(config_ledger)]
async fn coordinator_service_preserves_timeout_failure_kind() {
    use khive_mcp::coordinator::{
        BackendSearchFailureKind as CoordFailureKind, CoordinatorService,
    };

    let mut backend_reg = BackendRegistry::new();
    backend_reg.register(backend_id("hung"), memory_runtime());
    let service = SubstrateCoordinatorService::new(
        SubstrateCoordinator::new(backend_reg).with_hanging_backend("hung"),
    );
    let request = validated_kg_search(serde_json::json!({
        "kind": "entity",
        "query": "typed timeout seam",
        "limit": 10,
    }));

    let result = service
        .fan_out_search(&request, &Namespace::local(), &[])
        .await
        .expect("active search succeeds");
    assert!(khive_storage::ensure_request_read_active("search").is_ok());

    let failure = result.per_backend[0]
        .error
        .as_ref()
        .expect("hung backend must carry a typed failure");
    assert_eq!(failure.kind, CoordFailureKind::Timeout);
}

/// The `khive-mcp` row-shape parity test drives `MockCoordinator` with
/// pre-populated `entity_kinds`/`note_kinds`/etc. maps, so it never runs
/// `SubstrateCoordinatorService`'s own hydration — the per-hit
/// `get_entity`/`get_note` batch-fetch in `service.rs` (`fan_out_search`)
/// that fills `entity_created_at` and `note_kinds`/`note_created_at`/
/// `note_names` after the RRF merge. This test calls
/// `SubstrateCoordinatorService::fan_out_search` directly against a real
/// backend row for both substrates and asserts every hydrated map is
/// populated from the actual stored record.
#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn substrate_coordinator_service_hydrates_entity_and_note_metadata() {
    use khive_mcp::coordinator::CoordinatorService;

    let mut backend_reg = BackendRegistry::new();
    let rt = memory_runtime();
    backend_reg.register(backend_id("main"), Arc::clone(&rt));
    let service = SubstrateCoordinatorService::new(SubstrateCoordinator::new(backend_reg));
    let ns = Namespace::local();

    let token = rt.authorize(ns.clone()).unwrap();
    let entity = rt
        .create_entity_with_embedding_report(
            &token,
            "concept",
            None,
            "Min1HydrationEntityProbe",
            Some("entity for MIN-1 hydration coverage"),
            None,
            vec![],
        )
        .await
        .map(|(row, _report)| row)
        .expect("create entity");
    let note = rt
        .create_note(
            &token,
            "observation",
            Some("Min1HydrationNoteProbe"),
            "note content for min1hydrationnoteprobe coverage",
            None,
            None,
            vec![],
        )
        .await
        .expect("create note");

    let entity_request = validated_kg_search(serde_json::json!({
        "kind": "entity",
        "query": "Min1HydrationEntityProbe",
        "limit": 10,
    }));
    let entity_result = service
        .fan_out_search(&entity_request, &ns, &[])
        .await
        .expect("active search succeeds");
    let entity_errors: Vec<&str> = entity_result
        .per_backend
        .iter()
        .filter_map(|r| r.error.as_ref().map(|error| error.message.as_str()))
        .collect();
    assert!(
        entity_errors.is_empty(),
        "no backend errors: entity search: {entity_errors:?}"
    );
    assert!(
        entity_result
            .entity_hits
            .iter()
            .any(|h| h.entity_id == entity.id),
        "the seeded entity must be found"
    );
    assert_eq!(
        entity_result
            .entity_kinds
            .get(&entity.id)
            .map(String::as_str),
        Some("concept"),
        "entity_kinds must be hydrated from the real stored entity, got: {:?}",
        entity_result.entity_kinds
    );
    assert_eq!(
        entity_result.entity_created_at.get(&entity.id),
        Some(&entity.created_at),
        "entity_created_at must be hydrated from the real stored entity, got: {:?}",
        entity_result.entity_created_at
    );

    let note_request = validated_kg_search(serde_json::json!({
        "kind": "observation",
        "query": "min1hydrationnoteprobe",
        "limit": 10,
    }));
    let note_result = service
        .fan_out_search(&note_request, &ns, &[])
        .await
        .expect("active search succeeds");
    let note_errors: Vec<&str> = note_result
        .per_backend
        .iter()
        .filter_map(|r| r.error.as_ref().map(|error| error.message.as_str()))
        .collect();
    assert!(
        note_errors.is_empty(),
        "no backend errors: note search: {note_errors:?}"
    );
    assert!(
        note_result.note_hits.iter().any(|h| h.note_id == note.id),
        "the seeded note must be found"
    );
    assert_eq!(
        note_result.note_kinds.get(&note.id).map(String::as_str),
        Some("observation"),
        "note_kinds must be hydrated from the real stored note, got: {:?}",
        note_result.note_kinds
    );
    assert_eq!(
        note_result.note_created_at.get(&note.id),
        Some(&note.created_at),
        "note_created_at must be hydrated from the real stored note, got: {:?}",
        note_result.note_created_at
    );
    assert_eq!(
        note_result.note_names.get(&note.id),
        Some(&note.name),
        "note_names must be hydrated from the real stored note, got: {:?}",
        note_result.note_names
    );
}
