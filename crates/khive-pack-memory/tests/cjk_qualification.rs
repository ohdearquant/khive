#[path = "../../khive-runtime/tests/support/receipt_credentials.rs"]
mod receipt_credentials;
use async_trait::async_trait;
use khive_pack_kg::KgPack;
use khive_pack_memory::MemoryPack;
use khive_runtime::{
    curation::note_fts_document, EmbedderProvider, KhiveRuntime, Namespace, RequestIdentity,
    RuntimeConfig, RuntimeError, VerbRegistry, VerbRegistryBuilder,
};
use khive_storage::Note;
use lattice_embed::{EmbedError, EmbeddingModel, EmbeddingService};
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use uuid::Uuid;

const ACTOR: &str = "cjk-recall-qualification";
const KIND: &str = "memory";
const ID_KEY: &str = "full_id";
struct QueryEmbeddings {
    dims: usize,
    calls: Arc<AtomicUsize>,
}
#[async_trait]
impl EmbeddingService for QueryEmbeddings {
    async fn embed(
        &self,
        texts: &[String],
        _model: EmbeddingModel,
    ) -> Result<Vec<Vec<f32>>, EmbedError> {
        self.calls.fetch_add(texts.len(), Ordering::SeqCst);
        Ok(texts.iter().map(|_| vec![1.0; self.dims]).collect())
    }
    fn supports_model(&self, _model: EmbeddingModel) -> bool {
        true
    }
    fn name(&self) -> &'static str {
        "cjk-recall-fixture"
    }
}
struct QueryProvider {
    name: String,
    dims: usize,
    calls: Arc<AtomicUsize>,
}
#[async_trait]
impl EmbedderProvider for QueryProvider {
    fn name(&self) -> &str {
        &self.name
    }
    fn dimensions(&self) -> usize {
        self.dims
    }
    async fn build(&self) -> Result<Arc<dyn EmbeddingService>, RuntimeError> {
        Ok(Arc::new(QueryEmbeddings {
            dims: self.dims,
            calls: Arc::clone(&self.calls),
        }))
    }
}
fn fixture() -> (KhiveRuntime, VerbRegistry) {
    let actor = ACTOR;
    let model = EmbeddingModel::AllMiniLmL6V2;
    let model_name = model.to_string();
    let dims = model.dimensions();
    let runtime = receipt_credentials::with_receipt_credentials(
        KhiveRuntime::new(RuntimeConfig {
            db_path: None,
            embedding_model: Some(model),
            additional_embedding_models: vec![],
            actor_id: Some(actor.into()),
            brain_profile: None,
            events_split: None,
            volume_lock_dir: None,
            wal_ceiling_bytes: 0,
            wal_ceiling_configured_bytes: 0,
            wal_ceiling_source: khive_runtime::WalCeilingSource::Default,
            wal_ceiling_env_raw: None,
            disk_guard_environment: Default::default(),
            disk_guard_config: None,
            credentials: vec![],
            visibility_receipts: None,
            mounts: vec![],
            packs: vec!["kg".into(), "memory".into()],
            ..RuntimeConfig::default()
        })
        .expect("in-memory runtime"),
    );
    assert!(runtime.backend_data_dir().is_none());
    assert!(runtime.backend_ann_root().is_none());
    runtime
        .try_register_embedder(QueryProvider {
            name: model_name,
            dims,
            calls: Arc::new(AtomicUsize::new(0)),
        })
        .expect("deterministic embedder");
    let mut builder = VerbRegistryBuilder::new();
    builder.with_actor_id(Some(actor.into()));
    builder.register(KgPack::new(runtime.clone()));
    builder.register(MemoryPack::new(runtime.clone()));
    (runtime, builder.build().unwrap())
}
async fn query(registry: &VerbRegistry, query: &str) -> Result<Value, RuntimeError> {
    registry
        .dispatch("memory.recall", json!({"query": query, "limit": 50}))
        .await
}

async fn query_identity_other(registry: &VerbRegistry, query: &str) -> Result<Value, RuntimeError> {
    registry
        .dispatch_with_identity(
            "memory.recall",
            json!({"query": query, "limit": 50}),
            Some(RequestIdentity {
                actor_id: Some(ACTOR.into()),
                namespace: "other".into(),
                ..Default::default()
            }),
        )
        .await
}

async fn query_explicit_other(registry: &VerbRegistry, query: &str) -> Result<Value, RuntimeError> {
    registry
        .dispatch_with_identity(
            "memory.recall",
            json!({"query": query, "limit": 50, "namespace": "other"}),
            Some(RequestIdentity {
                actor_id: Some(ACTOR.into()),
                namespace: "other".into(),
                ..Default::default()
            }),
        )
        .await
}

const A_BASE: u128 = 1;
const B_BASE: u128 = 2;
const A_REPEAT: u128 = 3;
const A_SINGLE: u128 = 4;
const B_REPEAT: u128 = 5;
// Seeded with U+F963, the CJK compatibility form of U+5317. It stays an escape in
// the strings below so that Unicode normalization cannot turn it into U+5317.
const A_COMPAT: u128 = 6;
const A_TRAD: u128 = 7;
const A_SIMPL: u128 = 8;

async fn seed(runtime: &KhiveRuntime, namespace: &str, id: u128, content: &str) {
    let token = runtime
        .authorize(Namespace::parse(namespace).unwrap())
        .unwrap();
    let mut note = Note::new(namespace, KIND, content);
    note.id = Uuid::from_u128(id);
    note.salience = Some(0.5);
    note.decay_factor = Some(0.005);
    note.properties = Some(json!({"memory_type": "semantic"}));
    runtime
        .notes(&token)
        .unwrap()
        .upsert_note(note.clone())
        .await
        .unwrap();
    runtime
        .text_for_notes(&token)
        .unwrap()
        .upsert_document(note_fts_document(&note))
        .await
        .unwrap();
    assert!(runtime
        .notes(&token)
        .unwrap()
        .get_note(note.id)
        .await
        .unwrap()
        .is_some());
}

async fn baseline(runtime: &KhiveRuntime, registry: &VerbRegistry) {
    seed(runtime, "local", A_BASE, "北京城").await;
    seed(runtime, "other", B_BASE, "北京城").await;
    let response = query(registry, "北京城")
        .await
        .expect("three-scalar baseline must dispatch");
    let rows = response.as_array().expect("baseline response array");
    assert!(
        contains(rows, A_BASE),
        "local positive baseline missing: {response}"
    );
    assert!(
        !contains(rows, B_BASE),
        "cross-namespace baseline leak: {response}"
    );
    let identity_response = query_identity_other(registry, "北京城")
        .await
        .expect("identity-only baseline must dispatch");
    let identity_rows = identity_response
        .as_array()
        .expect("identity-only baseline response array");
    assert!(
        contains(identity_rows, A_BASE),
        "identity-only local baseline missing: {identity_response}"
    );
    assert!(
        !contains(identity_rows, B_BASE),
        "identity-only other result unexpected: {identity_response}"
    );
    let other_response = query_explicit_other(registry, "北京城")
        .await
        .expect("other-namespace baseline must dispatch");
    let other_rows = other_response
        .as_array()
        .expect("other baseline response array");
    assert!(
        contains(other_rows, B_BASE),
        "other-namespace positive baseline missing: {other_response}"
    );
    assert!(
        !contains(other_rows, A_BASE),
        "reverse cross-namespace baseline leak: {other_response}"
    );
}

fn contains(rows: &[Value], id: u128) -> bool {
    let id = Uuid::from_u128(id).to_string();
    rows.iter()
        .any(|row| row[ID_KEY].as_str() == Some(id.as_str()))
}

async fn qualify(query_text: &str, wanted: &[u128], forbidden: &[u128]) {
    let (runtime, registry) = fixture();
    baseline(&runtime, &registry).await;
    for (namespace, id, content) in [
        ("local", A_REPEAT, "人人乐"),
        ("local", A_SINGLE, "京剧"),
        ("other", B_REPEAT, "人人乐"),
        ("local", A_COMPAT, "\u{F963}京城"),
        ("local", A_TRAD, "臺北"),
        ("local", A_SIMPL, "台北"),
    ] {
        seed(&runtime, namespace, id, content).await;
    }
    let response = query(&registry, query_text)
        .await
        .unwrap_or_else(|err| panic!("query rejected for {query_text:?}: {err}"));
    let rows = response.as_array().expect("qualification response array");
    for id in [B_BASE, B_REPEAT] {
        assert!(
            !contains(rows, id),
            "cross-namespace leak for {query_text:?}: {response}"
        );
    }
    for id in wanted {
        assert!(contains(rows, *id), "expected result missing for {query_text:?}, id {id}; final hits do not identify the cause: {response}");
    }
    for id in forbidden {
        assert!(
            !contains(rows, *id),
            "unexpected result for {query_text:?}, id {id}: {response}"
        );
    }
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn three_scalar_positive_baseline_and_namespace_isolation() {
    let (runtime, registry) = fixture();
    baseline(&runtime, &registry).await;
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn short_two_distinct() {
    qualify("北京", &[A_BASE], &[]).await;
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn short_single() {
    qualify("京", &[A_BASE, A_SINGLE], &[]).await;
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn short_repeated() {
    qualify("人人", &[A_REPEAT], &[]).await;
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn compatibility_forward() {
    qualify("北京城", &[A_BASE, A_COMPAT], &[]).await;
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn compatibility_reverse() {
    qualify("\u{F963}京城", &[A_BASE, A_COMPAT], &[]).await;
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn no_simplified_traditional_conversion() {
    qualify("台北", &[A_SIMPL], &[A_TRAD]).await;
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn no_traditional_simplified_conversion() {
    qualify("臺北", &[A_TRAD], &[A_SIMPL]).await;
}

const S_OLD: u128 = 20;
const S_NEW: u128 = 21;

async fn recall_with_short_bound(registry: &VerbRegistry, query: &str, rows: u32) -> Value {
    registry
        .dispatch(
            "memory.recall",
            json!({
                "query": query,
                "limit": 50,
                "config": {"fts_gather": {"short_term_scan_rows": rows}},
            }),
        )
        .await
        .unwrap_or_else(|err| panic!("recall rejected for {query:?} rows {rows}: {err}"))
}

/// A request config whose short-term scan bound is above the ceiling is
/// refused before the recall runs.
#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn short_scan_bound_above_the_ceiling_is_refused() {
    let (_runtime, registry) = fixture();
    let rows = khive_storage::types::MAX_SHORT_TERM_SCAN_ROWS + 1;
    let err = registry
        .dispatch(
            "memory.recall",
            json!({
                "query": "\u{4EAC}",
                "limit": 5,
                "config": {"fts_gather": {"short_term_scan_rows": rows}},
            }),
        )
        .await
        .expect_err("a bound above the ceiling is refused");
    assert!(err.to_string().contains("short_term_scan_rows"), "{err}");
}

/// A short query whose only match is older than the scan's row bound returns
/// no rows and says why; a bound that reaches the match finds it; 0 turns the
/// scan off and the response is a plain no-match. With a newer match inside
/// the bound, each returned row carries the stop.
#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn short_scan_bound_stop_is_reported_as_degraded() {
    let (runtime, registry) = fixture();
    seed(&runtime, "local", S_OLD, "京剧").await;
    for index in 0..4u128 {
        seed(
            &runtime,
            "local",
            100 + index,
            &format!("newer unrelated note {index}"),
        )
        .await;
    }

    let stopped = recall_with_short_bound(&registry, "京", 4).await;
    assert_eq!(stopped["results"], json!([]), "{stopped}");
    assert_eq!(stopped["degraded"], json!(true), "{stopped}");
    let reason = stopped["degraded_reason"].as_str().unwrap_or_default();
    assert!(reason.starts_with("short_term_scan_bound"), "{stopped}");

    let reached = recall_with_short_bound(&registry, "京", 5).await;
    let rows = reached
        .as_array()
        .unwrap_or_else(|| panic!("bare array expected: {reached}"));
    assert!(contains(rows, S_OLD), "{reached}");
    assert!(
        rows.iter().all(|row| row.get("degraded").is_none()),
        "{reached}"
    );

    let off = recall_with_short_bound(&registry, "京", 0).await;
    assert_eq!(off, json!([]), "{off}");

    seed(&runtime, "local", S_NEW, "京城").await;
    let partial = recall_with_short_bound(&registry, "京", 4).await;
    let rows = partial
        .as_array()
        .unwrap_or_else(|| panic!("bare array expected: {partial}"));
    assert!(contains(rows, S_NEW) && !contains(rows, S_OLD), "{partial}");
    for row in rows {
        assert_eq!(row["degraded"], json!("short_term_scan_bound"), "{partial}");
        assert!(
            row["degraded_reason"]
                .as_str()
                .unwrap_or_default()
                .starts_with("short_term_scan_bound"),
            "{partial}"
        );
    }
}
