//! Additive batch default: same bound scope and errors as point provenance.
use std::sync::Mutex;

use async_trait::async_trait;
use khive_storage::types::VectorProvenance;
use khive_storage::{
    BatchWriteSummary, IndexRebuildScope, StorageCapability, StorageError, StorageResult,
    VectorRecord, VectorSearchHit, VectorSearchRequest, VectorStore, VectorStoreInfo,
};
use khive_types::SubstrateKind;
use uuid::Uuid;

#[derive(Default)]
struct PointStore(Mutex<Vec<Uuid>>);

fn id(value: u128) -> Uuid {
    Uuid::from_u128(value)
}

fn refusal(operation: &'static str) -> StorageError {
    StorageError::Unsupported {
        capability: StorageCapability::Vectors,
        operation: operation.into(),
        message: "point provenance unavailable".into(),
    }
}

#[async_trait]
impl VectorStore for PointStore {
    async fn provenance(&self, subject: Uuid) -> StorageResult<Option<VectorProvenance>> {
        self.0.lock().unwrap().push(subject);
        match subject.as_u128() {
            1 | 2 => Ok(Some(VectorProvenance {
                embedding_model: "bound-model".into(),
                field: "note.content".into(),
                text_fingerprint: (subject == id(1))
                    .then(|| VectorRecord::fingerprint_text("prepared text")),
                updated_at: None,
            })),
            3 => Ok(None),
            4 => Err(refusal("point-provenance")),
            _ => Err(StorageError::InvalidInput {
                capability: StorageCapability::Vectors,
                operation: "point-provenance".into(),
                message: "bad stored provenance".into(),
            }),
        }
    }
    async fn insert(
        &self,
        _: Uuid,
        _: SubstrateKind,
        _: &str,
        _: &str,
        _: Vec<Vec<f32>>,
    ) -> StorageResult<()> {
        Err(refusal("unused"))
    }
    async fn insert_batch(&self, _: Vec<VectorRecord>) -> StorageResult<BatchWriteSummary> {
        Err(refusal("unused"))
    }
    async fn delete(&self, _: Uuid) -> StorageResult<bool> {
        Err(refusal("unused"))
    }
    async fn count(&self) -> StorageResult<u64> {
        Err(refusal("unused"))
    }
    async fn search(&self, _: VectorSearchRequest) -> StorageResult<Vec<VectorSearchHit>> {
        Err(refusal("unused"))
    }
    async fn info(&self) -> StorageResult<VectorStoreInfo> {
        Err(refusal("unused"))
    }
    async fn rebuild(&self, _: IndexRebuildScope) -> StorageResult<VectorStoreInfo> {
        Err(refusal("unused"))
    }
}

#[tokio::test]
async fn batch_default_deduplicates_and_preserves_missing_versus_unknown() {
    let store = PointStore::default();
    let result = store
        .provenance_batch(&[id(2), id(1), id(3), id(1), id(2)])
        .await
        .unwrap();
    assert_eq!(*store.0.lock().unwrap(), [id(2), id(1), id(3)]);
    assert_eq!(result.len(), 2);
    assert!(!result.contains_key(&id(3)));
    assert_eq!(result[&id(1)].embedding_model, "bound-model");
    assert_eq!(result[&id(1)].field, "note.content");
    assert_eq!(
        result[&id(1)].text_fingerprint,
        Some(VectorRecord::fingerprint_text("prepared text"))
    );
    assert_eq!(result[&id(2)].text_fingerprint, None);
    assert_eq!(result[&id(2)].updated_at, None);
}

#[tokio::test]
async fn empty_batch_never_calls_point_provenance() {
    let store = PointStore::default();
    assert!(store.provenance_batch(&[]).await.unwrap().is_empty());
    assert!(store.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn batch_default_propagates_unsupported_without_partial_results() {
    let store = PointStore::default();
    assert!(matches!(store.provenance_batch(&[id(1),id(4),id(2)]).await,
        Err(StorageError::Unsupported{capability: StorageCapability::Vectors,operation,message})
        if operation=="point-provenance" && message=="point provenance unavailable"));
    assert_eq!(*store.0.lock().unwrap(), [id(1), id(4)]);
}

#[tokio::test]
async fn batch_default_propagates_hard_errors_without_partial_results() {
    let store = PointStore::default();
    assert!(matches!(store.provenance_batch(&[id(1),id(5),id(2)]).await,
        Err(StorageError::InvalidInput{capability: StorageCapability::Vectors,operation,message})
        if operation=="point-provenance" && message=="bad stored provenance"));
    assert_eq!(*store.0.lock().unwrap(), [id(1), id(5)]);
}
