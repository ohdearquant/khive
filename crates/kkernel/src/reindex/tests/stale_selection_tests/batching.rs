use super::*;
use khive_storage::types::{IndexRebuildScope, VectorProvenance, VectorStoreInfo};
use khive_storage::{
    BatchWriteSummary, StorageCapability, StorageResult, VectorSearchHit, VectorSearchRequest,
};
use std::collections::HashMap;

pub(super) struct BatchReader {
    inner: Arc<dyn VectorStore>,
    supported: bool,
    batch_error: bool,
    point_unsupported: Option<Uuid>,
    calls: Mutex<(usize, Vec<Uuid>)>,
}

impl BatchReader {
    pub(super) fn supported(inner: Arc<dyn VectorStore>) -> Self {
        Self {
            inner,
            supported: true,
            batch_error: false,
            point_unsupported: None,
            calls: Mutex::new((0, Vec::new())),
        }
    }
    pub(super) fn unsupported(inner: Arc<dyn VectorStore>) -> Self {
        Self {
            supported: false,
            ..Self::supported(inner)
        }
    }
    pub(super) fn calls(&self) -> (usize, Vec<Uuid>) {
        self.calls.lock().unwrap().clone()
    }
}

fn unsupported() -> StorageError {
    StorageError::Unsupported {
        capability: StorageCapability::Vectors,
        operation: "test-provenance".into(),
        message: "unsupported test read".into(),
    }
}

#[async_trait]
impl VectorStore for BatchReader {
    async fn provenance(&self, id: Uuid) -> StorageResult<Option<VectorProvenance>> {
        self.calls.lock().unwrap().1.push(id);
        if self.point_unsupported == Some(id) {
            return Err(unsupported());
        }
        self.inner.provenance(id).await
    }
    async fn provenance_batch(
        &self,
        ids: &[Uuid],
    ) -> StorageResult<HashMap<Uuid, VectorProvenance>> {
        self.calls.lock().unwrap().0 += 1;
        if self.batch_error {
            return Err(StorageError::InvalidInput {
                capability: StorageCapability::Vectors,
                operation: "test-provenance-batch".into(),
                message: "synthetic provenance read failure".into(),
            });
        }
        if !self.supported {
            return Err(unsupported());
        }
        self.inner.provenance_batch(ids).await
    }
    async fn insert(
        &self,
        id: Uuid,
        kind: SubstrateKind,
        namespace: &str,
        field: &str,
        vectors: Vec<Vec<f32>>,
    ) -> StorageResult<()> {
        self.inner.insert(id, kind, namespace, field, vectors).await
    }
    async fn insert_batch(&self, records: Vec<VectorRecord>) -> StorageResult<BatchWriteSummary> {
        self.inner.insert_batch(records).await
    }
    async fn delete(&self, id: Uuid) -> StorageResult<bool> {
        self.inner.delete(id).await
    }
    async fn count(&self) -> StorageResult<u64> {
        self.inner.count().await
    }
    async fn search(&self, request: VectorSearchRequest) -> StorageResult<Vec<VectorSearchHit>> {
        self.inner.search(request).await
    }
    async fn info(&self) -> StorageResult<VectorStoreInfo> {
        self.inner.info().await
    }
    async fn rebuild(&self, scope: IndexRebuildScope) -> StorageResult<VectorStoreInfo> {
        self.inner.rebuild(scope).await
    }
}

#[tokio::test]
async fn unsupported_batch_preserves_per_record_current_unknown_and_missing_judgments() {
    let (runtime, token, _) = audited_runtime();
    let model = EmbeddingModel::MultilingualE5Small.to_string();
    let vectors = runtime.vectors_for_model(&token, &model).unwrap();
    let ids = [Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4()];
    let text = "prepared current text".to_string();
    let fingerprint = runtime
        .prepared_document_fingerprints(&model, std::slice::from_ref(&text))
        .await
        .unwrap()
        .unwrap()[0]
        .clone();
    vectors
        .insert_batch(vec![VectorRecord {
            subject_id: ids[0],
            kind: SubstrateKind::Note,
            namespace: "local".into(),
            field: "note.content".into(),
            embedding_model: Some(model.clone()),
            vectors: vec![vec![0.5; EmbeddingModel::MultilingualE5Small.dimensions()]],
            text_fingerprint: Some(fingerprint),
            updated_at: chrono::Utc::now(),
        }])
        .await
        .unwrap();
    let mut reader = BatchReader::unsupported(vectors);
    reader.point_unsupported = Some(ids[1]);
    let staged: Vec<_> = ids.iter().map(|id| (*id, text.clone())).collect();
    let (stale, counts) = filter_stale(&runtime, &reader, &model, &staged)
        .await
        .unwrap();
    assert_eq!(stale, HashSet::from([ids[1], ids[2]]));
    assert_eq!(
        counts,
        StaleSelectionReport {
            current: 1,
            missing: 1,
            unknown: 1,
            ..Default::default()
        }
    );
    assert_eq!(reader.calls(), (1, ids.to_vec()));
}

#[tokio::test]
async fn hard_batch_failure_is_not_retried_or_degraded_to_unknown() {
    let (runtime, token, _) = audited_runtime();
    let model = EmbeddingModel::MultilingualE5Small.to_string();
    let vectors = runtime.vectors_for_model(&token, &model).unwrap();
    let mut reader = BatchReader::supported(vectors);
    reader.batch_error = true;
    let error = filter_stale(
        &runtime,
        &reader,
        &model,
        &[(Uuid::new_v4(), "unchanged text".into())],
    )
    .await
    .unwrap_err();
    assert!(error
        .to_string()
        .contains("synthetic provenance read failure"));
    assert_eq!(
        reader.calls(),
        (1, Vec::new()),
        "hard failure must not trigger point fallback"
    );
}
