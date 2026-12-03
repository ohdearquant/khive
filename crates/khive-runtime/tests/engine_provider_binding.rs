//! Provider metadata binding is separate from service construction and storage.
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

use async_trait::async_trait;
use khive_runtime::{
    runtime_config_from_khive_config, EmbedderProvider, EngineConfig, IngestAuditStore,
    KhiveConfig, KhiveRuntime, Namespace, NamespaceToken, PackFactory, PackRegistration,
    PackRegistry, PackRuntime, RuntimeConfig, RuntimeError, RuntimeResult, VerbRegistry,
    VerbRegistryBuilder,
};
use khive_storage::SqlStatement;
use khive_types::{HandlerDef, Pack, VerbCategory, Visibility};
use lattice_embed::{EmbedError, EmbeddingModel, EmbeddingService};
use serde_json::{json, Value};

const CUSTOM: &str = "binding-custom";
const BUILTIN: &str = "all-minilm-l6-v2";
const GEMMA: &str = "embeddinggemma-2";
const GEMMA_256: &str = "embeddinggemma-2@256";
const GEMMA_KEY: &str = "embeddinggemma_2";
const GEMMA_256_KEY: &str = "embeddinggemma_2_256";

#[derive(Default)]
struct Calls {
    builds: AtomicUsize,
    queries: AtomicUsize,
    hooks: AtomicUsize,
}
struct Provider {
    name: String,
    dims: usize,
    calls: Arc<Calls>,
}
struct Service {
    dims: usize,
    calls: Arc<Calls>,
}
#[async_trait]
impl EmbedderProvider for Provider {
    fn name(&self) -> &str {
        &self.name
    }
    fn dimensions(&self) -> usize {
        self.dims
    }
    async fn build(&self) -> RuntimeResult<Arc<dyn EmbeddingService>> {
        self.calls.builds.fetch_add(1, Ordering::SeqCst);
        Ok(Arc::new(Service {
            dims: self.dims,
            calls: Arc::clone(&self.calls),
        }))
    }
}
#[async_trait]
impl EmbeddingService for Service {
    async fn embed(
        &self,
        texts: &[String],
        _: EmbeddingModel,
    ) -> Result<Vec<Vec<f32>>, EmbedError> {
        Ok(texts.iter().map(|_| vec![1.0; self.dims]).collect())
    }
    async fn embed_query(
        &self,
        texts: &[String],
        model: EmbeddingModel,
    ) -> Result<Vec<Vec<f32>>, EmbedError> {
        self.calls.queries.fetch_add(texts.len(), Ordering::SeqCst);
        self.embed(texts, model).await
    }
    fn supports_model(&self, _: EmbeddingModel) -> bool {
        true
    }
    fn name(&self) -> &'static str {
        "engine-binding-test"
    }
}
fn peer(name: &str, dims: Option<i64>) -> EngineConfig {
    EngineConfig {
        name: name.into(),
        weight: 1.0,
        dims,
    }
}
fn config(peers: Vec<EngineConfig>) -> RuntimeConfig {
    RuntimeConfig {
        db_path: None,
        default_namespace: Namespace::local(),
        visible_namespaces: vec![],
        allowed_outbound_namespaces: vec![],
        engines: Some(peers),
        embedding_model: None,
        additional_embedding_models: vec![],
        wal_ceiling_bytes: 0,
        wal_ceiling_configured_bytes: 0,
        wal_ceiling_source: Default::default(),
        wal_ceiling_env_raw: None,
        disk_guard_environment: Default::default(),
        disk_guard_config: None,
        volume_lock_dir: None,
        credentials: vec![],
        visibility_receipts: None,
        packs: vec![],
        actor_id: None,
        brain_profile: None,
        brain: Default::default(),
        blob: Default::default(),
        mounts: vec![],
        events_split: None,
        ..RuntimeConfig::no_embeddings()
    }
}
fn make_runtime(peers: Vec<EngineConfig>) -> KhiveRuntime {
    let runtime = KhiveRuntime::new(config(peers)).unwrap();
    assert!(!runtime.backend().is_file_backed());
    runtime
}
fn register(runtime: &KhiveRuntime, name: &str, dims: usize, calls: &Arc<Calls>) {
    runtime
        .try_register_embedder(Provider {
            name: name.into(),
            dims,
            calls: Arc::clone(calls),
        })
        .unwrap();
}
fn invalid(error: RuntimeError, contains: &[&str]) {
    assert!(matches!(&error, RuntimeError::InvalidInput(_)), "{error:?}");
    let message = error.to_string();
    for part in contains {
        assert!(message.contains(part), "{message:?} lacks {part:?}");
    }
}
async fn schema(runtime: &KhiveRuntime) -> Value {
    let rows = runtime
        .sql()
        .reader()
        .await
        .unwrap()
        .query_all(SqlStatement {
            sql: "SELECT type,name,tbl_name,sql FROM sqlite_schema ORDER BY type,name".into(),
            params: vec![],
            label: Some("test_binding_schema_snapshot".into()),
        })
        .await
        .unwrap();
    serde_json::to_value(rows).unwrap()
}

fn gemma_file_config(dir: &tempfile::TempDir, peers: Vec<EngineConfig>) -> RuntimeConfig {
    let mut config = config(peers);
    config.db_path = Some(dir.path().join("khive.db"));
    config.volume_lock_dir = Some(dir.path().join("volume-locks"));
    config
}

#[tokio::test]
async fn native_gemma_storage_survives_width_selection_and_reordering() {
    use khive_types::SubstrateKind;
    use uuid::Uuid;

    let dir = tempfile::tempdir().unwrap();
    let native_id = Uuid::new_v4();
    let reduced_id = Uuid::new_v4();
    let native_vector = vec![1.0; 768];
    let reduced_vector = vec![1.0; 256];
    let native = peer(GEMMA, None);
    let native_explicit = peer(GEMMA, Some(768));
    let reduced = peer(GEMMA, Some(256));
    let token_namespace = Namespace::local();

    {
        let runtime = KhiveRuntime::new(gemma_file_config(&dir, vec![native])).unwrap();
        let token = runtime.authorize(token_namespace.clone()).unwrap();
        runtime
            .vectors_for_model(&token, GEMMA)
            .unwrap()
            .insert(
                native_id,
                SubstrateKind::Entity,
                "local",
                "body",
                vec![native_vector.clone()],
            )
            .await
            .unwrap();
    }
    for (peers, expected_names, add_reduced) in [
        (vec![native_explicit.clone()], vec![GEMMA], false),
        (
            vec![native_explicit.clone(), reduced.clone()],
            vec![GEMMA, GEMMA_256],
            true,
        ),
        (
            vec![reduced.clone(), native_explicit],
            vec![GEMMA_256, GEMMA],
            false,
        ),
    ] {
        let runtime = KhiveRuntime::new(gemma_file_config(&dir, peers)).unwrap();
        runtime.finalize_embedding_engines().unwrap();
        assert_eq!(
            runtime.bound_embedding_engine_names().unwrap(),
            expected_names
        );
        let token = runtime.authorize(token_namespace.clone()).unwrap();
        assert_eq!(runtime.embedder_dimensions(GEMMA), Some(768));
        let native_store = runtime.vectors_for_model(&token, GEMMA).unwrap();
        let native_rows = native_store
            .get_vectors(&[native_id, reduced_id], "local", "body")
            .await
            .unwrap();
        assert_eq!(native_rows.get(&native_id), Some(&native_vector));
        assert!(!native_rows.contains_key(&reduced_id));

        if expected_names.contains(&GEMMA_256) {
            assert_eq!(runtime.embedder_dimensions(GEMMA_256), Some(256));
            let store = runtime.vectors_for_model(&token, GEMMA_256).unwrap();
            if add_reduced {
                store
                    .insert(
                        reduced_id,
                        SubstrateKind::Entity,
                        "local",
                        "body",
                        vec![reduced_vector.clone()],
                    )
                    .await
                    .unwrap();
            }
            let rows = store
                .get_vectors(&[native_id, reduced_id], "local", "body")
                .await
                .unwrap();
            assert_eq!(rows.get(&reduced_id), Some(&reduced_vector));
            assert!(!rows.contains_key(&native_id));
            for (name, vector, expected) in [
                (GEMMA, reduced_vector.clone(), "expected 768"),
                (GEMMA_256, native_vector.clone(), "expected 256"),
            ] {
                let error = runtime.knn_in(&token, name, vector, 1).await.unwrap_err();
                assert!(error.to_string().contains(expected), "{error}");
            }
        }
    }
}

#[tokio::test]
async fn incompatible_existing_reduced_index_is_preserved_and_refused() {
    use khive_types::SubstrateKind;
    use uuid::Uuid;

    for (stored_model, stored_width, refusal) in [
        (GEMMA_256, 768, "incompatible dimensions"),
        ("previous-custom", 256, "lacks an active binding"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let id = Uuid::new_v4();
        let original = vec![1.0; stored_width];
        {
            let runtime = KhiveRuntime::new(gemma_file_config(&dir, vec![])).unwrap();
            let store = runtime
                .backend()
                .vectors(GEMMA_256_KEY, stored_model, stored_width)
                .unwrap();
            store
                .insert(
                    id,
                    SubstrateKind::Entity,
                    "local",
                    "body",
                    vec![original.clone()],
                )
                .await
                .unwrap();
        }
        let error = KhiveRuntime::new(gemma_file_config(&dir, vec![peer(GEMMA, Some(256))]))
            .err()
            .expect("binding must refuse an incompatible preexisting table");
        assert!(error.to_string().contains(GEMMA_256), "{error}");
        assert!(error.to_string().contains(refusal), "{error}");
        let runtime = KhiveRuntime::new(gemma_file_config(&dir, vec![])).unwrap();
        let rows = runtime
            .backend()
            .vectors(GEMMA_256_KEY, stored_model, stored_width)
            .unwrap()
            .get_vectors(&[id], "local", "body")
            .await
            .unwrap();
        assert_eq!(rows.get(&id), Some(&original));
    }
}

#[tokio::test]
async fn legacy_custom_provider_index_without_active_binding_is_preserved() {
    use khive_types::SubstrateKind;
    use uuid::Uuid;

    let dir = tempfile::tempdir().unwrap();
    let legacy_name = "embeddinggemma-2-256";
    let config = gemma_file_config(&dir, vec![peer(legacy_name, Some(256))]);
    let id = Uuid::new_v4();
    let vector = vec![1.0; 256];
    let calls = Arc::new(Calls::default());
    {
        let runtime = KhiveRuntime::new(config.clone()).unwrap();
        register(&runtime, legacy_name, 256, &calls);
        let token = runtime.authorize(Namespace::local()).unwrap();
        runtime
            .vectors_for_model(&token, legacy_name)
            .unwrap()
            .insert(
                id,
                SubstrateKind::Entity,
                "local",
                "body",
                vec![vector.clone()],
            )
            .await
            .unwrap();
        assert!(runtime
            .list_embedding_models(None)
            .await
            .unwrap()
            .is_empty());
    }

    let error = KhiveRuntime::new(gemma_file_config(&dir, vec![peer(GEMMA, Some(256))]))
        .err()
        .expect("an unbound legacy index must not be taken over as a reduced peer");
    let message = error.to_string();
    for fragment in ["lacks an active binding", GEMMA_256_KEY, GEMMA_256] {
        assert!(message.contains(fragment), "{message}");
    }

    let runtime = KhiveRuntime::new(config).unwrap();
    register(&runtime, legacy_name, 256, &calls);
    let token = runtime.authorize(Namespace::local()).unwrap();
    let rows = runtime
        .vectors_for_model(&token, legacy_name)
        .unwrap()
        .get_vectors(&[id], "local", "body")
        .await
        .unwrap();
    assert_eq!(rows.get(&id), Some(&vector));
    assert!(runtime
        .list_embedding_models(None)
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn reduced_startup_checks_metadata_and_vector_reads_exclude_other_tags() {
    use khive_types::SubstrateKind;
    use uuid::Uuid;

    let dir = tempfile::tempdir().unwrap();
    let config = gemma_file_config(&dir, vec![peer(GEMMA, Some(256))]);
    let own_id = Uuid::new_v4();
    let other_id = Uuid::new_v4();
    let vector = vec![1.0; 256];
    {
        let runtime = KhiveRuntime::new(config.clone()).unwrap();
        let token = runtime.authorize(Namespace::local()).unwrap();
        let own_store = runtime.vectors_for_model(&token, GEMMA_256).unwrap();
        let other_store = runtime
            .backend()
            .vectors(GEMMA_256_KEY, "other-tag", 256)
            .unwrap();
        for (store, id) in [(own_store, own_id), (other_store, other_id)] {
            store
                .insert(
                    id,
                    SubstrateKind::Entity,
                    "local",
                    "body",
                    vec![vector.clone()],
                )
                .await
                .unwrap();
        }
    }
    let runtime = KhiveRuntime::new(config).unwrap();
    let token = runtime.authorize(Namespace::local()).unwrap();
    let own_rows = runtime
        .vectors_for_model(&token, GEMMA_256)
        .unwrap()
        .get_vectors(&[own_id, other_id], "local", "body")
        .await
        .unwrap();
    assert_eq!(own_rows.get(&own_id), Some(&vector));
    assert!(!own_rows.contains_key(&other_id));
    let hits = runtime
        .knn_in(&token, GEMMA_256, vector.clone(), 2)
        .await
        .unwrap();
    assert_eq!(
        hits.iter().map(|hit| hit.subject_id).collect::<Vec<_>>(),
        [own_id]
    );
    let other_rows = runtime
        .backend()
        .vectors(GEMMA_256_KEY, "other-tag", 256)
        .unwrap()
        .get_vectors(&[other_id], "local", "body")
        .await
        .unwrap();
    assert_eq!(other_rows.get(&other_id), Some(&vector));
}

#[test]
fn registered_storage_identity_is_checked_even_for_an_empty_reduced_index() {
    let model = EmbeddingModel::EmbeddingGemma2;
    for other_name in [GEMMA_256_KEY, "EmbeddingGemma-2-256"] {
        let dir = tempfile::tempdir().unwrap();
        {
            let runtime = KhiveRuntime::new(gemma_file_config(&dir, vec![])).unwrap();
            runtime
                .backend()
                .vectors(GEMMA_256_KEY, other_name, 256)
                .unwrap();
            runtime
                .backend()
                .register_embedding_model(other_name, "custom", "v1", 256)
                .unwrap();
            runtime
                .backend()
                .register_embedding_model(GEMMA_256, model.model_id(), model.key_version(), 256)
                .unwrap();
        }
        let error = KhiveRuntime::new(gemma_file_config(&dir, vec![peer(GEMMA, Some(256))]))
            .err()
            .expect("another active identity reserves the physical key even without rows");
        let message = error.to_string();
        for fragment in ["incompatible active binding", GEMMA_256, other_name] {
            assert!(message.contains(fragment), "{message}");
        }
    }
}

#[test]
fn matching_native_provider_and_reduced_peer_bind_independently() {
    let runtime = make_runtime(vec![peer(GEMMA, Some(256)), peer(GEMMA, None)]);
    let calls = Arc::new(Calls::default());
    register(&runtime, GEMMA, 768, &calls);
    for name in [GEMMA_256, GEMMA_256_KEY] {
        let error = runtime
            .try_register_embedder(Provider {
                name: name.into(),
                dims: 256,
                calls: Arc::clone(&calls),
            })
            .unwrap_err();
        assert!(error.to_string().contains(name), "{error}");
    }
    runtime.finalize_embedding_engines().unwrap();
    assert_eq!(
        runtime.bound_embedding_engine_names().unwrap(),
        [GEMMA_256, GEMMA]
    );
    assert_eq!(calls.builds.load(Ordering::SeqCst), 0);
}

#[tokio::test]
#[ignore = "requires already provisioned EmbeddingGemma 2; set LATTICE_EMBEDDINGGEMMA2_MODEL_DIR"]
async fn real_gemma_reduced_query_and_document_prefixes_match_and_persist() {
    use khive_types::SubstrateKind;
    use uuid::Uuid;

    let weights = std::path::PathBuf::from(
        std::env::var_os("LATTICE_EMBEDDINGGEMMA2_MODEL_DIR")
            .expect("point to already provisioned EmbeddingGemma 2 files"),
    );
    for required in ["config.json", "model.safetensors", "tokenizer.json"] {
        assert!(weights.join(required).is_file(), "missing local {required}");
    }
    let runtime = make_runtime(vec![peer(GEMMA, None), peer(GEMMA, Some(256))]);
    runtime.finalize_embedding_engines().unwrap();
    let token = runtime.authorize(Namespace::local()).unwrap();
    let text = "A small observatory records winter star fields on a clear night.";

    for (field, order) in [
        ("query", [GEMMA_256, GEMMA]),
        ("document", [GEMMA, GEMMA_256]),
    ] {
        let mut first_pass = std::collections::BTreeMap::new();
        for engine in order.into_iter().chain(order.into_iter().rev()) {
            let vector = if field == "query" {
                runtime.embed_query_with_model(engine, text).await.unwrap()
            } else {
                runtime
                    .embed_document_with_model_outcome(engine, text)
                    .await
                    .unwrap()
                    .vector
            };
            if let Some(previous) = first_pass.get(engine) {
                assert_eq!(&vector, previous, "{field} cache hit in {engine}");
            } else {
                first_pass.insert(engine, vector);
            }
        }
        let native = &first_pass[GEMMA];
        let reduced = &first_pass[GEMMA_256];
        assert_eq!(native.len(), 768);
        assert_eq!(reduced.len(), 256);
        let norm = native[..256]
            .iter()
            .map(|value| f64::from(*value).powi(2))
            .sum::<f64>()
            .sqrt();
        for (short, long) in reduced.iter().zip(native) {
            assert!(
                (f64::from(*short) - f64::from(*long) / norm).abs() <= 1e-5,
                "{field}"
            );
        }

        for (name, key) in [(GEMMA, GEMMA_KEY), (GEMMA_256, GEMMA_256_KEY)] {
            let id = Uuid::new_v4();
            let vector = &first_pass[name];
            let store = runtime.vectors_for_model(&token, name).unwrap();
            store
                .insert(
                    id,
                    SubstrateKind::Entity,
                    "local",
                    field,
                    vec![vector.clone()],
                )
                .await
                .unwrap();
            let persisted = runtime.backend().vectors(key, name, vector.len()).unwrap();
            let rows = persisted.get_vectors(&[id], "local", field).await.unwrap();
            assert_eq!(rows.get(&id), Some(vector));
            let found = runtime
                .knn_in(&token, name, vector.clone(), 5)
                .await
                .unwrap();
            assert!(
                found.iter().any(|hit| hit.subject_id == id),
                "{name}/{field}: {found:?}"
            );
        }
    }
}

#[tokio::test]
async fn toml_custom_first_binds_in_order_without_build_or_schema_change() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("khive.toml");
    std::fs::write(&path, format!("[[engines]]\nname = {CUSTOM:?}\ndims = 12\n[[engines]]\nname = {BUILTIN:?}\ndims = 384\n")).unwrap();
    let parsed = KhiveConfig::load(Some(&path)).unwrap().unwrap();
    let runtime =
        KhiveRuntime::new(runtime_config_from_khive_config(&parsed, config(vec![]))).unwrap();
    assert_eq!(runtime.default_embedder_name(), CUSTOM);
    assert_eq!(
        runtime.config().embedding_model,
        None,
        "legacy enum must not promote the second engine"
    );
    assert!(matches!(
        runtime.bound_embedding_engine_names(),
        Err(RuntimeError::Unconfigured(_))
    ));
    let custom = Arc::new(Calls::default());
    let builtin = Arc::new(Calls::default());
    register(&runtime, CUSTOM, 12, &custom);
    register(&runtime, BUILTIN, 384, &builtin);
    let before = schema(&runtime).await;
    runtime.finalize_embedding_engines().unwrap();
    assert_eq!(
        runtime.bound_embedding_engine_names().unwrap(),
        [CUSTOM, BUILTIN]
    );
    assert_eq!(schema(&runtime).await, before);
    assert_eq!(custom.builds.load(Ordering::SeqCst), 0);
    assert_eq!(builtin.builds.load(Ordering::SeqCst), 0);
    assert_eq!(
        runtime.embed_query("custom default").await.unwrap().len(),
        12
    );
    assert_eq!(
        runtime
            .embed_query_with_model(BUILTIN, "named built-in")
            .await
            .unwrap()
            .len(),
        384
    );
    assert_eq!(custom.builds.load(Ordering::SeqCst), 1);
    assert_eq!(builtin.builds.load(Ordering::SeqCst), 1);
    let token = runtime.authorize(Namespace::local()).unwrap();
    runtime
        .vectors(&token)
        .expect("custom default has a named vector store");
}

#[test]
fn missing_later_peer_does_not_publish_partial_binding_and_retry_is_idempotent() {
    let runtime = make_runtime(vec![peer(CUSTOM, Some(12)), peer("missing-later", Some(8))]);
    let calls = Arc::new(Calls::default());
    register(&runtime, CUSTOM, 12, &calls);
    invalid(
        runtime.finalize_embedding_engines().unwrap_err(),
        &["missing-later", "not registered"],
    );
    assert!(matches!(
        runtime.bound_embedding_engine_names(),
        Err(RuntimeError::Unconfigured(_))
    ));
    register(&runtime, "missing-later", 8, &calls);
    runtime.finalize_embedding_engines().unwrap();
    runtime.finalize_embedding_engines().unwrap();
    assert_eq!(
        runtime.bound_embedding_engine_names().unwrap(),
        [CUSTOM, "missing-later"]
    );
    assert_eq!(calls.builds.load(Ordering::SeqCst), 0);
    invalid(
        runtime
            .try_register_embedder(Provider {
                name: CUSTOM.into(),
                dims: 12,
                calls,
            })
            .unwrap_err(),
        &[CUSTOM, "already bound"],
    );
}

#[test]
fn built_in_and_custom_dimensions_refuse_before_loading_models() {
    invalid(
        KhiveRuntime::new(config(vec![peer(BUILTIN, Some(385))]))
            .err()
            .expect("unsupported built-in width must refuse during configuration"),
        &[BUILTIN, "385", "384"],
    );
    let calls = Arc::new(Calls::default());
    let custom = make_runtime(vec![peer(CUSTOM, Some(12))]);
    invalid(
        custom
            .try_register_embedder(Provider {
                name: CUSTOM.into(),
                dims: 13,
                calls: Arc::clone(&calls),
            })
            .unwrap_err(),
        &[CUSTOM, "12", "13"],
    );
    let mut invalid_dimensions = vec![0];
    if usize::BITS > 32 {
        invalid_dimensions.push(usize::MAX);
    }
    for dims in invalid_dimensions {
        let runtime = make_runtime(vec![peer(CUSTOM, None)]);
        register(&runtime, CUSTOM, dims, &calls);
        invalid(
            runtime.finalize_embedding_engines().unwrap_err(),
            &[CUSTOM, "dimensions"],
        );
        assert!(runtime.bound_embedding_engine_names().is_err());
    }
    let manual = make_runtime(vec![]);
    invalid(
        manual
            .try_register_embedder(Provider {
                name: BUILTIN.into(),
                dims: 12,
                calls: Arc::clone(&calls),
            })
            .unwrap_err(),
        &[BUILTIN, "384"],
    );
    assert_eq!(calls.builds.load(Ordering::SeqCst), 0);
}

#[test]
fn configured_order_is_not_an_enum_limit_or_registered_name_enumeration() {
    let names: Vec<String> = (0..16).map(|i| format!("custom-engine-{i:02}")).collect();
    let runtime = make_runtime(names.iter().map(|name| peer(name, Some(4))).collect());
    let calls = Arc::new(Calls::default());
    register(&runtime, "unused-provider", 7, &calls);
    for name in names.iter().rev() {
        register(&runtime, name, 4, &calls);
    }
    runtime.finalize_embedding_engines().unwrap();
    assert_eq!(runtime.bound_embedding_engine_names().unwrap(), names);
    assert_eq!(runtime.default_embedder_name(), "custom-engine-00");
    assert_eq!(runtime.registered_embedding_model_names().len(), 17);
    assert_eq!(
        runtime.registered_embedding_model_names()[0],
        "unused-provider"
    );
    assert_eq!(calls.builds.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn explicit_empty_keeps_manual_named_access_without_configured_participation() {
    let runtime = make_runtime(vec![]);
    let calls = Arc::new(Calls::default());
    register(&runtime, CUSTOM, 12, &calls);
    runtime.finalize_embedding_engines().unwrap();
    assert!(runtime.bound_embedding_engine_names().unwrap().is_empty());
    assert_eq!(runtime.default_embedder_name(), "");
    assert_eq!(runtime.registered_embedding_model_names(), [CUSTOM]);
    assert!(matches!(
        runtime.embed_query("no default").await,
        Err(RuntimeError::Unconfigured(_))
    ));
    assert_eq!(
        runtime
            .embed_query_with_model(CUSTOM, "explicit manual")
            .await
            .unwrap()
            .len(),
        12
    );
    assert_eq!(calls.builds.load(Ordering::SeqCst), 1);
}

static HANDLERS: [HandlerDef; 1] = [HandlerDef {
    name: "binding_fixture.status",
    description: "Configured binding test",
    visibility: Visibility::Verb,
    category: VerbCategory::Assertive,
    params: &[],
}];
struct BindingPack {
    runtime: KhiveRuntime,
    calls: Arc<Calls>,
}
impl Pack for BindingPack {
    const NAME: &'static str = "binding_fixture";
    const NOTE_KINDS: &'static [&'static str] = &[];
    const ENTITY_KINDS: &'static [&'static str] = &[];
    const HANDLERS: &'static [HandlerDef] = &HANDLERS;
}
#[async_trait]
impl PackRuntime for BindingPack {
    fn name(&self) -> &str {
        "binding_fixture"
    }
    fn note_kinds(&self) -> &'static [&'static str] {
        &[]
    }
    fn entity_kinds(&self) -> &'static [&'static str] {
        &[]
    }
    fn handlers(&self) -> &'static [HandlerDef] {
        &HANDLERS
    }
    fn register_embedders(&self, runtime: &KhiveRuntime) {
        self.calls.hooks.fetch_add(1, Ordering::SeqCst);
        register(runtime, CUSTOM, 12, &self.calls);
    }
    async fn dispatch(
        &self,
        _: &str,
        _: Value,
        _: &VerbRegistry,
        _: &NamespaceToken,
    ) -> RuntimeResult<Value> {
        Ok(
            json!({ "engines": self.runtime.bound_embedding_engine_names()?, "hooks": self.calls.hooks.load(Ordering::SeqCst) }),
        )
    }
}
struct Factory;
impl PackFactory for Factory {
    fn name(&self) -> &'static str {
        "binding_fixture"
    }
    fn create(&self, runtime: KhiveRuntime) -> Box<dyn PackRuntime> {
        Box::new(BindingPack {
            runtime,
            calls: Arc::new(Calls::default()),
        })
    }
}
static FACTORY: Factory = Factory;
inventory::submit! { PackRegistration(&FACTORY) }

#[tokio::test]
async fn actual_ingest_registry_runs_provider_hooks_before_return() {
    let mut cfg = config(vec![peer(CUSTOM, Some(12))]);
    cfg.packs = vec!["binding_fixture".into()];
    let runtime = KhiveRuntime::new(cfg).unwrap();
    let registry = PackRegistry::build_ingest_registry(&runtime, IngestAuditStore::Detach).unwrap();
    assert_eq!(
        registry
            .dispatch("binding_fixture.status", json!({}))
            .await
            .unwrap(),
        json!({"engines": [CUSTOM], "hooks": 1})
    );
    assert_eq!(
        runtime.embed_query("ingest default").await.unwrap().len(),
        12
    );
    let missing = make_runtime(vec![peer("not-linked", None)]);
    assert!(
        matches!(PackRegistry::build_ingest_registry(&missing, IngestAuditStore::Detach), Err(RuntimeError::InvalidInput(message)) if message.contains("not-linked"))
    );
}

#[test]
fn cloned_and_core_registries_run_hooks_once_while_empty_pack_stays_empty() {
    let main = make_runtime(vec![peer(CUSTOM, Some(12))]);
    let pack = make_runtime(vec![]).with_core_embedders_from(&main);
    let core = pack.core();
    let clone = main.clone();
    let calls = Arc::new(Calls::default());
    let mut builder = VerbRegistryBuilder::new();
    builder.register(BindingPack {
        runtime: main.clone(),
        calls: Arc::clone(&calls),
    });
    let registry = builder.build().unwrap();
    registry
        .initialize_embedding_engines(&[&main, &clone, &core, &pack])
        .unwrap();
    registry
        .initialize_embedding_engines(&[&core, &main, &pack])
        .unwrap();
    assert_eq!(calls.hooks.load(Ordering::SeqCst), 1);
    assert_eq!(core.bound_embedding_engine_names().unwrap(), [CUSTOM]);
    assert_eq!(core.default_embedder_name(), CUSTOM);
    assert!(pack.bound_embedding_engine_names().unwrap().is_empty());
    assert!(pack.registered_embedding_model_names().is_empty());
    assert_eq!(calls.builds.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn custom_query_role_is_used_for_single_and_batch_requests() {
    let runtime = make_runtime(vec![peer(CUSTOM, Some(12))]);
    let calls = Arc::new(Calls::default());
    register(&runtime, CUSTOM, 12, &calls);
    runtime.finalize_embedding_engines().unwrap();

    assert_eq!(
        runtime
            .embed_query_with_model(CUSTOM, "single")
            .await
            .unwrap(),
        vec![1.0; 12]
    );
    assert_eq!(
        runtime
            .embed_query_batch_with_model(CUSTOM, &["first".into(), "second".into()])
            .await
            .unwrap(),
        vec![vec![1.0; 12]; 2]
    );
    assert_eq!(calls.queries.load(Ordering::SeqCst), 3);
    assert_eq!(calls.builds.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn custom_default_text_hybrid_reaches_vector_only_candidate() {
    let runtime = make_runtime(vec![peer(CUSTOM, Some(12))]);
    let calls = Arc::new(Calls::default());
    register(&runtime, CUSTOM, 12, &calls);
    runtime.finalize_embedding_engines().unwrap();
    assert!(runtime.config().embedding_model.is_none());
    let token = runtime.authorize(Namespace::local()).unwrap();
    let entity = khive_storage::Entity::new("local", "concept", "vector only candidate");
    runtime
        .entities(&token)
        .unwrap()
        .upsert_entity(entity.clone())
        .await
        .unwrap();
    runtime
        .vectors(&token)
        .unwrap()
        .insert(
            entity.id,
            khive_types::SubstrateKind::Entity,
            "local",
            "vector only candidate",
            vec![vec![1.0; 12]],
        )
        .await
        .unwrap();
    // No FTS document exists. Only the custom default vector stage can return this ID.
    let hits = runtime
        .hybrid_search(&token, "unrelatedquery", None, 5, None, None, &[], None)
        .await
        .unwrap();
    assert_eq!(
        hits.iter().map(|hit| hit.entity_id).collect::<Vec<_>>(),
        [entity.id]
    );
    assert_eq!(calls.queries.load(Ordering::SeqCst), 1);
    let raw = runtime
        .hybrid_search(
            &token,
            "unrelatedquery",
            Some(vec![1.0; 12]),
            5,
            None,
            None,
            &[],
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        raw.iter().map(|hit| hit.entity_id).collect::<Vec<_>>(),
        [entity.id]
    );
    assert_eq!(
        calls.queries.load(Ordering::SeqCst),
        1,
        "raw vector must not build a second query"
    );
    let empty = make_runtime(vec![]);
    let token = empty.authorize(Namespace::local()).unwrap();
    assert!(empty
        .hybrid_search(&token, "unrelatedquery", None, 5, None, None, &[], None)
        .await
        .unwrap()
        .is_empty());
    assert!(matches!(
        empty
            .hybrid_search(
                &token,
                "unrelatedquery",
                Some(vec![1.0; 12]),
                5,
                None,
                None,
                &[],
                None
            )
            .await,
        Err(RuntimeError::Unconfigured(_))
    ));
}

#[tokio::test]
async fn finalization_preserves_existing_vector_spaces_and_metadata() {
    let runtime = make_runtime(vec![peer(CUSTOM, Some(12))]);
    let calls = Arc::new(Calls::default());
    register(&runtime, CUSTOM, 12, &calls);
    register(&runtime, "historical-provider", 8, &calls);
    let token = runtime.authorize(Namespace::local()).unwrap();
    let id = uuid::Uuid::from_u128(73);
    let historical = runtime
        .vectors_for_model(&token, "historical-provider")
        .unwrap();
    historical
        .insert(
            id,
            khive_types::SubstrateKind::Entity,
            "local",
            "content",
            vec![vec![1.0; 8]],
        )
        .await
        .unwrap();
    let before_schema = schema(&runtime).await;
    let before_models =
        serde_json::to_value(runtime.list_embedding_models(None).await.unwrap()).unwrap();
    runtime.finalize_embedding_engines().unwrap();
    assert_eq!(schema(&runtime).await, before_schema);
    assert_eq!(
        serde_json::to_value(runtime.list_embedding_models(None).await.unwrap()).unwrap(),
        before_models
    );
    assert_eq!(historical.count().await.unwrap(), 1);
    assert_eq!(
        runtime
            .rerank_in(&token, "historical-provider", &[1.0; 8], &[id], 1)
            .await
            .unwrap()[0]
            .subject_id,
        id
    );
    assert_eq!(calls.builds.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn strategy_and_note_search_use_custom_default_with_keyword_and_error_controls() {
    let runtime = make_runtime(vec![peer(CUSTOM, Some(12))]);
    let calls = Arc::new(Calls::default());
    register(&runtime, CUSTOM, 12, &calls);
    runtime.finalize_embedding_engines().unwrap();
    assert!(runtime.vector_arm_selected());
    let token = runtime.authorize(Namespace::local()).unwrap();
    let entity = khive_storage::Entity::new("local", "concept", "entity candidate");
    runtime
        .entities(&token)
        .unwrap()
        .upsert_entity(entity.clone())
        .await
        .unwrap();
    let note = khive_storage::Note::new("local", "observation", "note candidate");
    runtime
        .notes(&token)
        .unwrap()
        .upsert_note(note.clone())
        .await
        .unwrap();
    let vectors = runtime.vectors(&token).unwrap();
    for (id, kind) in [
        (entity.id, khive_types::SubstrateKind::Entity),
        (note.id, khive_types::SubstrateKind::Note),
    ] {
        vectors
            .insert(id, kind, "local", "content", vec![vec![1.0; 12]])
            .await
            .unwrap();
    }
    let strategy = runtime
        .hybrid_search_with_strategy(
            &token,
            "unrelatedquery",
            None,
            khive_runtime::FusionStrategy::VectorOnly,
            5,
        )
        .await
        .unwrap();
    assert_eq!(
        strategy.iter().map(|hit| hit.entity_id).collect::<Vec<_>>(),
        [entity.id]
    );
    let after_vector = calls.queries.load(Ordering::SeqCst);
    assert_eq!(after_vector, 1);
    let keyword = runtime
        .hybrid_search_with_strategy(
            &token,
            "unrelatedquery",
            None,
            khive_runtime::FusionStrategy::KeywordOnly,
            5,
        )
        .await
        .unwrap();
    assert!(keyword.is_empty());
    assert_eq!(calls.queries.load(Ordering::SeqCst), after_vector);
    let notes = runtime
        .search_notes(&token, "unrelatedquery", None, 5, None, true, &[], None)
        .await
        .unwrap();
    assert_eq!(
        notes.iter().map(|hit| hit.note_id).collect::<Vec<_>>(),
        [note.id]
    );
    assert_eq!(calls.queries.load(Ordering::SeqCst), 2);
    assert!(runtime
        .search_notes(
            &token,
            "unrelatedquery",
            Some(vec![1.0; 11]),
            5,
            None,
            true,
            &[],
            None
        )
        .await
        .is_err());
    let empty = make_runtime(vec![]);
    let empty_token = empty.authorize(Namespace::local()).unwrap();
    assert!(!empty.vector_arm_selected());
    assert!(empty
        .search_notes(
            &empty_token,
            "unrelatedquery",
            None,
            5,
            None,
            true,
            &[],
            None
        )
        .await
        .unwrap()
        .is_empty());
    assert!(matches!(
        empty
            .search_notes(
                &empty_token,
                "unrelatedquery",
                Some(vec![1.0; 12]),
                5,
                None,
                true,
                &[],
                None
            )
            .await,
        Err(RuntimeError::Unconfigured(_))
    ));
    assert!(matches!(
        empty
            .hybrid_search_with_strategy(
                &empty_token,
                "unrelatedquery",
                Some(vec![1.0; 12]),
                khive_runtime::FusionStrategy::VectorOnly,
                5
            )
            .await,
        Err(RuntimeError::Unconfigured(_))
    ));
}

#[tokio::test]
async fn bound_provider_test_replacement_requires_a_bound_idle_name_with_equal_dimensions() {
    let runtime = make_runtime(vec![peer(CUSTOM, Some(12))]);
    let calls = Arc::new(Calls::default());
    register(&runtime, CUSTOM, 12, &calls);
    let provider = |dims: usize, calls: &Arc<Calls>| Provider {
        name: CUSTOM.into(),
        dims,
        calls: Arc::clone(calls),
    };
    invalid(
        runtime
            .replace_bound_embedder_for_test(provider(12, &calls))
            .unwrap_err(),
        &[CUSTOM, "not bound"],
    );
    runtime.finalize_embedding_engines().unwrap();
    invalid(
        runtime
            .replace_bound_embedder_for_test(provider(8, &calls))
            .unwrap_err(),
        &[CUSTOM, "dimensions 8", "bound provider has 12"],
    );

    let replacement = Arc::new(Calls::default());
    runtime
        .replace_bound_embedder_for_test(provider(12, &replacement))
        .unwrap();
    assert_eq!(runtime.bound_embedding_engine_names().unwrap(), [CUSTOM]);
    runtime
        .embed_query_with_model(CUSTOM, "after replacement")
        .await
        .unwrap();
    assert_eq!(replacement.queries.load(Ordering::SeqCst), 1);
    assert_eq!(replacement.builds.load(Ordering::SeqCst), 1);
    assert_eq!(calls.builds.load(Ordering::SeqCst), 0);

    invalid(
        runtime
            .replace_bound_embedder_for_test(provider(12, &calls))
            .unwrap_err(),
        &[CUSTOM, "already serving"],
    );
}
