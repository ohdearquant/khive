use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use khive_storage::{VectorMetadataFilter, VectorSearchHit, VectorSearchRequest, VectorStore};
use khive_types::SubstrateKind;
use serde_json::json;
use uuid::Uuid;

use super::super::SqliteVecStore;
use crate::pool::PoolConfig;
use crate::StorageBackend;

pub const MODEL: &str = "entity-filter-model";
pub const KEY: &str = "entity_filter";

pub struct Fixture {
    pub backend: StorageBackend,
    pub store: Arc<dyn VectorStore>,
    pub directory: tempfile::TempDir,
}

impl Fixture {
    pub fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let backend = open(directory.path());
        // This actual public backend factory must establish the authority.
        let store = backend.vectors(KEY, MODEL, 3).unwrap();
        let _ = backend.entities().unwrap();
        Self {
            backend,
            store,
            directory,
        }
    }

    pub fn unbound(&self) -> SqliteVecStore {
        SqliteVecStore::new(
            self.backend.pool_arc(),
            true,
            KEY.into(),
            MODEL.into(),
            3,
            "local".into(),
        )
        .unwrap()
    }

    pub fn seed(&self, rows: &[Row]) {
        self.backend.pool().writer().unwrap().autocommit_sqlite(|conn| {
            let transaction = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
            let mut entity = transaction.prepare(
                "INSERT INTO entities(id,namespace,kind,entity_type,name,properties,created_at,updated_at,deleted_at) VALUES(?1,?2,?3,?4,'synthetic entity',?5,1,1,?6)"
            )?;
            let mut vector = transaction.prepare(
                "INSERT INTO vec_entity_filter(subject_id,namespace,kind,field,embedding_model,embedding) VALUES(?1,?2,?3,?4,?5,?6)"
            )?;
            for row in rows {
                let id = Uuid::from_u128(row.id).to_string();
                if !row.orphan {
                    entity.execute(rusqlite::params![id,row.entity_namespace,row.kind,row.entity_type,
                        if row.legacy_type { Some("{\"type\":\"invoice\"}") } else { None },
                        row.deleted.then_some(2_i64)])?;
                }
                if let Some(embedding) = row.embedding {
                    vector.execute(rusqlite::params![id,row.vector_namespace,row.substrate,row.field,row.model,
                        khive_storage::encode_f32_native(&embedding)])?;
                }
            }
            drop((entity, vector));
            transaction.commit()
        }).unwrap();
    }
}

pub fn open(directory: &Path) -> StorageBackend {
    StorageBackend::sqlite_with_pool_config(
        directory.join("entities.db"),
        PoolConfig {
            write_queue_enabled: Some(false),
            write_routing_strict: false,
            checkout_timeout: Duration::from_millis(100),
            volume_lock_dir: Some(directory.join("locks")),
            disk_guard_config: Some(crate::disk_guard_config::EffectiveDiskGuardConfig {
                reserve_bytes: 0,
                ..Default::default()
            }),
            ..PoolConfig::for_test()
        },
        Some(2),
    )
    .unwrap()
}

pub struct Row {
    pub id: u128,
    pub kind: &'static str,
    pub entity_type: Option<&'static str>,
    pub entity_namespace: &'static str,
    pub vector_namespace: &'static str,
    pub model: &'static str,
    pub substrate: &'static str,
    pub field: &'static str,
    pub embedding: Option<[f32; 3]>,
    pub orphan: bool,
    pub deleted: bool,
    pub legacy_type: bool,
}

impl Row {
    pub fn new(
        id: u128,
        kind: &'static str,
        entity_type: Option<&'static str>,
        embedding: [f32; 3],
    ) -> Self {
        Self {
            id,
            kind,
            entity_type,
            entity_namespace: "local",
            vector_namespace: "local",
            model: MODEL,
            substrate: "entity",
            field: "entity.body",
            embedding: Some(embedding),
            orphan: false,
            deleted: false,
            legacy_type: false,
        }
    }
}

pub fn kind(names: &[&str]) -> VectorMetadataFilter {
    VectorMetadataFilter {
        entity_kinds: names.iter().map(|name| (*name).into()).collect(),
        ..Default::default()
    }
}

pub fn types(names: &[&str]) -> VectorMetadataFilter {
    VectorMetadataFilter {
        entity_types: names.iter().map(|name| (*name).into()).collect(),
        ..Default::default()
    }
}

pub fn request(top_k: u32, filter: Option<VectorMetadataFilter>) -> VectorSearchRequest {
    VectorSearchRequest {
        query_vectors: vec![vec![1.0, 0.0, 0.0]],
        top_k,
        namespace: Some("local".into()),
        kind: Some(SubstrateKind::Entity),
        embedding_model: None,
        filter,
        backend_hints: Some(json!({"exclude_knowledge_atoms": true})),
    }
}

pub fn ids(hits: &[VectorSearchHit]) -> Vec<u128> {
    hits.iter().map(|hit| hit.subject_id.as_u128()).collect()
}
