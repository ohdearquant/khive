use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use khive_db::pending_index::{self, PendingEntityIndex};
use khive_storage::{Entity, SqlStatement, SqlValue};
use khive_types::Namespace;
use serde_json::{json, Value};
use uuid::Uuid;

use super::{
    EntityIndexAuthorityDecision, EntityIndexMaintenanceAuthority, EntityIndexRecoveryLimits,
    EntityIndexRecoveryReport, EntityIndexStoreIdentity,
};
use crate::{KhiveRuntime, NamespaceToken, RuntimeConfig, RuntimeResult};

pub(super) const MODEL: &str = "recovery-fixture-vector";
pub(super) const NAMESPACE: &str = "recovery-fixture";

#[derive(Default)]
pub(super) struct ProviderState {
    pub calls: AtomicUsize,
    pub maintenance_allowed: AtomicBool,
    pub revoke_on_embed: AtomicBool,
    pub pause: std::sync::Mutex<Option<Arc<EmbeddingPause>>>,
}

pub(super) struct EmbeddingPause {
    pub entered: tokio::sync::Semaphore,
    pub release: tokio::sync::Semaphore,
    pub active: AtomicUsize,
}

impl EmbeddingPause {
    pub fn new() -> Self {
        Self {
            entered: tokio::sync::Semaphore::new(0),
            release: tokio::sync::Semaphore::new(0),
            active: AtomicUsize::new(0),
        }
    }
}

struct ActiveEmbedding(Arc<EmbeddingPause>);

impl Drop for ActiveEmbedding {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::SeqCst);
    }
}

struct Provider(Arc<ProviderState>);
struct Service(Arc<ProviderState>);

#[async_trait::async_trait]
impl crate::embedder_registry::EmbedderProvider for Provider {
    fn name(&self) -> &str {
        MODEL
    }

    fn dimensions(&self) -> usize {
        4
    }

    async fn build(&self) -> RuntimeResult<Arc<dyn lattice_embed::EmbeddingService>> {
        Ok(Arc::new(Service(self.0.clone())))
    }
}

#[async_trait::async_trait]
impl lattice_embed::EmbeddingService for Service {
    async fn embed(
        &self,
        texts: &[String],
        _: lattice_embed::EmbeddingModel,
    ) -> Result<Vec<Vec<f32>>, lattice_embed::EmbedError> {
        self.0.calls.fetch_add(texts.len(), Ordering::SeqCst);
        let pause = self.0.pause.lock().unwrap().clone();
        let _active = pause.as_ref().map(|pause| {
            pause.active.fetch_add(1, Ordering::SeqCst);
            ActiveEmbedding(pause.clone())
        });
        if let Some(pause) = pause {
            pause.entered.add_permits(1);
            pause.release.acquire().await.unwrap().forget();
        }
        if self.0.revoke_on_embed.load(Ordering::SeqCst) {
            self.0.maintenance_allowed.store(false, Ordering::SeqCst);
        }
        Ok(texts
            .iter()
            .map(|text| vec![text.len() as f32; 4])
            .collect())
    }

    fn supports_model(&self, _: lattice_embed::EmbeddingModel) -> bool {
        true
    }

    fn name(&self) -> &'static str {
        MODEL
    }
}

pub(super) async fn open(path: &Path, state: &Arc<ProviderState>) -> KhiveRuntime {
    let rt = open_unresolved(path, state);
    // Model setup, including its one-shot init event, precedes recovery snapshots.
    rt.embedder(MODEL).await.unwrap();
    rt
}

pub(super) fn open_unresolved(path: &Path, state: &Arc<ProviderState>) -> KhiveRuntime {
    let rt = KhiveRuntime::new_for_test(RuntimeConfig {
        db_path: Some(path.to_owned()),
        actor_id: Some("original-update-caller".into()),
        embedding_model: None,
        additional_embedding_models: vec![],
        ..RuntimeConfig::default()
    })
    .unwrap();
    rt.backend().prepare_serving_store_schemas().unwrap();
    rt.register_embedder(Provider(state.clone()));
    rt
}

pub(super) fn token(rt: &KhiveRuntime) -> NamespaceToken {
    rt.authorize(Namespace::parse(NAMESPACE).unwrap()).unwrap()
}

pub(super) fn schema(rt: &KhiveRuntime, sql: &str) {
    rt.backend()
        .pool_arc()
        .writer()
        .unwrap()
        .autocommit(|connection| Ok(connection.execute_batch(sql)?))
        .unwrap();
}

pub(super) async fn pending(rt: &KhiveRuntime, id: Uuid) -> Option<PendingEntityIndex> {
    pending_index::read(rt.sql().reader().await.unwrap().as_mut(), id)
        .await
        .unwrap()
}

pub(super) async fn vector(rt: &KhiveRuntime, id: Uuid) -> Vec<u8> {
    let value = rt
        .sql()
        .reader()
        .await
        .unwrap()
        .query_scalar(SqlStatement::new(
            "SELECT embedding FROM vec_recovery_fixture_vector WHERE subject_id=?1",
            vec![SqlValue::Text(id.to_string())],
        ))
        .await
        .unwrap()
        .unwrap();
    match value {
        SqlValue::Blob(bytes) => bytes,
        other => panic!("expected stored vector BLOB, got {other:?}"),
    }
}

pub(super) async fn domain(rt: &KhiveRuntime) -> Value {
    let mut reader = rt.sql().reader().await.unwrap();
    let mut result = serde_json::Map::new();
    for (name, query) in [
        ("entities", "SELECT * FROM entities ORDER BY id"),
        ("notes", "SELECT * FROM notes ORDER BY id"),
        ("edges", "SELECT * FROM graph_edges ORDER BY id"),
        (
            "events",
            "SELECT * FROM events WHERE kind <> 'embedder_initialized' ORDER BY id",
        ),
    ] {
        result.insert(
            name.into(),
            json!(reader
                .query_all(SqlStatement::new(query, vec![]))
                .await
                .unwrap()),
        );
    }
    Value::Object(result)
}

pub(super) async fn fail_update(rt: &KhiveRuntime) -> (Entity, Vec<u8>) {
    let token = token(rt);
    let before = Entity::new(NAMESPACE, "concept", "old body");
    rt.entities(&token)
        .unwrap()
        .upsert_entity(before.clone())
        .await
        .unwrap();
    rt.reindex_entity(&token, &before).await.unwrap();
    // Keep nonempty unrelated notes/edges in the no-domain-mutation oracle.
    rt.create_note(
        &token,
        "observation",
        None,
        "Unchanged recovery fixture annotation",
        None,
        None,
        vec![before.id],
    )
    .await
    .unwrap();
    let old_vector = vector(rt, before.id).await;
    schema(
        rt,
        "CREATE TRIGGER fail_recovery_vector BEFORE INSERT ON ann_write_log \
         WHEN NEW.embedding_model='recovery-fixture-vector' AND NEW.op='upsert' \
         BEGIN SELECT RAISE(ABORT, 'forced recovery vector publication failure'); END",
    );
    let (entity, report) = rt
        .update_entity_with_index_report(
            &token,
            before.id,
            crate::curation::EntityPatch {
                name: Some("A substantially longer current entity body".into()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(entity.version, before.version + 1);
    assert_eq!(report.indexing.status, "unfinished");
    assert_eq!(report.indexing.unfinished.len(), 1);
    assert_eq!(report.indexing.unfinished[0].stage, "index_publish");
    let record = pending(rt, entity.id).await.unwrap();
    assert_eq!(record.source_version, entity.version);
    assert_eq!(record.namespace, NAMESPACE);
    assert_eq!(record.targets.len(), 2);
    assert!(record.targets[0].done);
    assert!(!record.targets[1].done);
    assert_eq!(record.targets[1].attempts, 1);
    assert_eq!(vector(rt, entity.id).await, old_vector);
    let document = rt
        .text(&token)
        .unwrap()
        .get_document(NAMESPACE, entity.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(document.title.as_deref(), Some(entity.name.as_str()));
    assert_eq!(
        document.body,
        crate::curation::entity_fts_document(&entity).body
    );
    (entity, old_vector)
}

pub(super) struct Authority {
    pub store: EntityIndexStoreIdentity,
    pub state: Arc<ProviderState>,
    pub gate_error: AtomicBool,
    pub checks: std::sync::Mutex<Vec<String>>,
}

impl Authority {
    pub fn new(runtime: &KhiveRuntime, state: &Arc<ProviderState>) -> Arc<Self> {
        state.maintenance_allowed.store(true, Ordering::SeqCst);
        Arc::new(Self {
            store: runtime.entity_index_store_identity(),
            state: state.clone(),
            gate_error: AtomicBool::new(false),
            checks: std::sync::Mutex::new(Vec::new()),
        })
    }
}

impl EntityIndexMaintenanceAuthority for Authority {
    fn check(
        &self,
        store: &EntityIndexStoreIdentity,
        live_namespace: &Namespace,
    ) -> EntityIndexAuthorityDecision {
        self.checks.lock().unwrap().push(live_namespace.to_string());
        if store != &self.store {
            return EntityIndexAuthorityDecision::MissingBinding;
        }
        if self.gate_error.load(Ordering::SeqCst) {
            return EntityIndexAuthorityDecision::GateError;
        }
        if live_namespace.as_str() != NAMESPACE
            || !self.state.maintenance_allowed.load(Ordering::SeqCst)
        {
            return EntityIndexAuthorityDecision::Denied;
        }
        EntityIndexAuthorityDecision::Allowed
    }
}

pub(super) fn limits() -> EntityIndexRecoveryLimits {
    EntityIndexRecoveryLimits {
        max_examined: 8,
        max_target_attempts: 8,
        max_prepared_bytes: 1024 * 1024,
        max_elapsed: Duration::from_secs(10),
        retry_initial: Duration::from_secs(2),
        retry_max: Duration::from_secs(16),
    }
}

pub(super) async fn run(
    rt: &KhiveRuntime,
    authority: &Arc<Authority>,
    now: i64,
) -> EntityIndexRecoveryReport {
    let (_keep_sender, cancellation) = tokio::sync::watch::channel(false);
    rt.recover_entity_indexes(
        Some(authority.clone()),
        limits(),
        None,
        cancellation,
        &move || now,
    )
    .await
    .unwrap()
}

pub(super) async fn close(rt: KhiveRuntime) {
    let pool = rt.backend().pool_arc();
    let weak = Arc::downgrade(&pool);
    let writer = pool.take_writer_task_join();
    drop(pool);
    drop(rt);
    if let Some(writer) = writer {
        tokio::time::timeout(Duration::from_secs(10), writer)
            .await
            .expect("fixture writer settles before reopen")
            .expect("fixture writer exits normally");
    }
    assert!(
        weak.upgrade().is_none(),
        "old pool must be released before reopen"
    );
}
