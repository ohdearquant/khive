//! Vector embedding storage and similarity search capability.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use uuid::Uuid;

use khive_types::SubstrateKind;

use crate::capability::StorageCapability;
use crate::error::StorageError;
use crate::types::{
    BatchWriteSummary, IndexRebuildScope, OrphanSweepConfig, OrphanSweepResult, StorageResult,
    VectorMetadataFilter, VectorProvenance, VectorRecord, VectorScanPage, VectorScanRequest,
    VectorSearchHit, VectorSearchRequest, VectorStoreCapabilities, VectorStoreInfo,
};

/// Opens a dense vector store for one model and namespace binding.
pub trait VectorStoreFactory: Send + Sync + 'static {
    fn open(
        &self,
        model_key: &str,
        embedding_model: &str,
        dimensions: usize,
        namespace: &str,
    ) -> StorageResult<Arc<dyn VectorStore>>;
}

/// Storage capability for dense vector embeddings and similarity search.
#[async_trait]
pub trait VectorStore: Send + Sync + 'static {
    // --- Required methods ---

    /// Store one or more dense vectors for a subject, identified by field name.
    async fn insert(
        &self,
        subject_id: Uuid,
        kind: SubstrateKind,
        namespace: &str,
        field: &str,
        vectors: Vec<Vec<f32>>,
    ) -> StorageResult<()>;
    /// Store one or more vectors in a permanently exact-only space.
    ///
    /// Unlike [`Self::insert`], a backend implementation of this seam must not
    /// emit ANN-consumer deltas. Callers may use it only for an identity whose
    /// contract excludes later approximate-index consumption. Backends that do
    /// not have a distinct exact-only write path reject the operation.
    async fn insert_exact_only(
        &self,
        subject_id: Uuid,
        kind: SubstrateKind,
        namespace: &str,
        field: &str,
        vectors: Vec<Vec<f32>>,
    ) -> StorageResult<()> {
        let _ = (subject_id, kind, namespace, field, vectors);
        Err(StorageError::Unsupported {
            capability: StorageCapability::Vectors,
            operation: "insert_exact_only".into(),
            message: "backend has no exact-only write seam".into(),
        })
    }
    /// Insert a batch of pre-assembled vector records in one call.
    async fn insert_batch(&self, records: Vec<VectorRecord>) -> StorageResult<BatchWriteSummary>;
    /// Read one persisted vector's provenance. `None` means no vector row;
    /// present rows can still have unknown fingerprint and write time when
    /// sidecar data is absent or does not match the live embedding.
    async fn provenance(&self, subject_id: Uuid) -> StorageResult<Option<VectorProvenance>> {
        let _ = subject_id;
        Err(StorageError::Unsupported {
            capability: StorageCapability::Vectors,
            operation: "provenance".into(),
            message: "backend has no vector provenance read seam".into(),
        })
    }
    /// Read provenance for unique subjects in this handle's existing model and
    /// namespace scope. Missing vectors are omitted; present vectors with unknown
    /// provenance remain present with their optional fields unset.
    ///
    /// The default visits each unique ID once in first-occurrence order through
    /// [`Self::provenance`]. It propagates the first error, including Unsupported,
    /// without returning partial results. It promises no shared snapshot. Empty
    /// input returns an empty map without calling the backend. Implementations
    /// may override this to share admission, a sidecar probe and prepared reads.
    async fn provenance_batch(
        &self,
        ids: &[Uuid],
    ) -> StorageResult<HashMap<Uuid, VectorProvenance>> {
        let mut seen = HashSet::with_capacity(ids.len());
        let mut found = HashMap::new();
        for id in ids {
            if !seen.insert(*id) {
                continue;
            }
            if let Some(provenance) = self.provenance(*id).await? {
                found.insert(*id, provenance);
            }
        }
        Ok(found)
    }
    /// Delete all vectors associated with the given subject ID.
    async fn delete(&self, subject_id: Uuid) -> StorageResult<bool>;
    /// Return the total number of vector entries in this store.
    async fn count(&self) -> StorageResult<u64>;
    /// Run approximate nearest-neighbor search and return ranked hits.
    ///
    /// Honor every nonempty supported `request.filter` or return typed
    /// [`StorageError::Unsupported`]; a backend must not silently ignore it.
    /// `None` and an all-default filter carry no predicates.
    async fn search(&self, request: VectorSearchRequest) -> StorageResult<Vec<VectorSearchHit>>;
    /// Return index metadata and health statistics for this backend.
    async fn info(&self) -> StorageResult<VectorStoreInfo>;
    /// Rebuild the ANN index, optionally scoped to a subset of entries.
    async fn rebuild(&self, scope: IndexRebuildScope) -> StorageResult<VectorStoreInfo>;

    // --- New methods (default impls; backends opt in by overriding) ---

    /// Score exactly the supplied candidates in this store's namespace and model.
    ///
    /// Return one hit per unique stored subject, omitting absent or out-of-scope
    /// IDs and applying `kind` when supplied. Preserve the backend's ordinary
    /// search scoring and field aggregation semantics; no field is selected here.
    /// Sort by descending score, then ascending subject ID, with one-based ranks.
    /// Candidates must not be cut by a namespace-wide top-k search first.
    ///
    /// The default refuses the operation. Backends opt in only when they can
    /// provide exact candidate scoring; callers must propagate unsupported errors
    /// rather than fall back to searching and intersecting the whole namespace.
    async fn score_candidates(
        &self,
        query_embedding: &[f32],
        candidate_ids: &[Uuid],
        kind: Option<SubstrateKind>,
    ) -> StorageResult<Vec<VectorSearchHit>> {
        let _ = (query_embedding, candidate_ids, kind);
        Err(StorageError::Unsupported {
            capability: StorageCapability::Vectors,
            operation: "score_candidates".into(),
            message: "backend does not support exact candidate scoring".into(),
        })
    }

    /// Declare what this backend supports (called at runtime policy construction).
    ///
    /// Default returns a conservative, backend-neutral baseline with all optional
    /// features disabled and no advertised dimension ceiling or index kind
    /// (STORAGE-AUD-001, ADR-044, ADR-071 Phase 1). Backends that support filter
    /// pushdown, batch search, quantization, in-place update, or that have a known
    /// dimension ceiling or index kind should override this and return their own
    /// `&'static VectorStoreCapabilities`.
    fn capabilities(&self) -> &'static VectorStoreCapabilities {
        static BASELINE: OnceLock<VectorStoreCapabilities> = OnceLock::new();
        BASELINE.get_or_init(|| VectorStoreCapabilities {
            supports_filter: false,
            supports_entity_filter: false,
            supports_batch_search: false,
            supports_quantization: false,
            supports_update: false,
            supports_orphan_sweep: false,
            supports_multi_field: false,
            supports_vector_read: false,
            // Backend-neutral baseline: unknown dimension ceiling and no
            // advertised index kind. Backends with a concrete limit (e.g.
            // SqliteVecStore) must override capabilities().
            max_dimensions: None,
            index_kinds: vec![],
        })
    }

    /// Search with metadata pre-filter.
    ///
    /// Default: delegates to [`Self::search`] only when both `request.filter`
    /// and the explicit filter carry no predicates; otherwise returns typed
    /// [`StorageError::Unsupported`]. Overrides combine both sources conjunctively
    /// and validate each original source before intersecting restrictions.
    ///
    /// Generic callers check `supports_filter`; authoritative entity-eligibility
    /// callers require `supports_entity_filter`, even for namespace-only or
    /// substrate-only predicates. Neither flag implies the other. Unsupported
    /// filtering must not become global top-K followed by filtering.
    ///
    /// Advertising either flag requires an override. The inherited method's
    /// `debug_assert` detects that contract violation on a filtered call.
    async fn search_with_filter(
        &self,
        request: &VectorSearchRequest,
        filter: &VectorMetadataFilter,
    ) -> StorageResult<Vec<VectorSearchHit>> {
        if filter.is_empty()
            && request
                .filter
                .as_ref()
                .is_none_or(VectorMetadataFilter::is_empty)
        {
            return self.search(request.clone()).await;
        }
        debug_assert!(
            !self.capabilities().supports_filter && !self.capabilities().supports_entity_filter,
            "backend advertises filtering but did not override search_with_filter"
        );
        Err(StorageError::Unsupported {
            capability: StorageCapability::Vectors,
            operation: "search_with_filter".into(),
            message: "filter pushdown not supported; advertise filtering only when overriding this method".into(),
        })
    }

    /// Search with N query vectors in one round-trip (HyDE fan-out, multi-query).
    ///
    /// Default: sequential calls to [`Self::search_with_filter`] with an empty
    /// explicit filter, retaining each request's predicates. Results keep input
    /// order and isolate per-query errors inside the successful outer result.
    /// This default is nontransactional. Backends with native batch search should
    /// override this and set `supports_batch_search = true`.
    async fn search_batch(
        &self,
        requests: &[VectorSearchRequest],
    ) -> StorageResult<Vec<StorageResult<Vec<VectorSearchHit>>>> {
        let empty = VectorMetadataFilter::default();
        let mut out = Vec::with_capacity(requests.len());
        for req in requests {
            out.push(self.search_with_filter(req, &empty).await);
        }
        Ok(out)
    }

    /// Re-embed an existing entry in place.
    ///
    /// Default: delete then insert. Backends that support atomic in-place update
    /// should override this and set `supports_update = true` in their
    /// [`VectorStoreCapabilities`].
    async fn update(
        &self,
        subject_id: Uuid,
        kind: SubstrateKind,
        namespace: &str,
        field: &str,
        vectors: Vec<Vec<f32>>,
    ) -> StorageResult<()> {
        self.delete(subject_id).await?;
        self.insert(subject_id, kind, namespace, field, vectors)
            .await
    }

    /// Remove vectors with no live subject (orphan sweep).
    ///
    /// Default returns [`StorageError::Unsupported`]. Backends that implement
    /// deletion must set `supports_orphan_sweep = true` and override this method.
    async fn orphan_sweep(&self, config: &OrphanSweepConfig) -> StorageResult<OrphanSweepResult> {
        let _ = config;
        Err(StorageError::Unsupported {
            capability: StorageCapability::Vectors,
            operation: "orphan_sweep".into(),
            message: "this backend does not support orphan sweep".into(),
        })
    }

    /// Check which of the given subject IDs already have embeddings in this store
    /// for the specified namespace.
    ///
    /// Returns a [`HashSet`] of IDs that are present. IDs not in the returned set
    /// have no embedding. Default returns [`StorageError::Unsupported`]; backends
    /// that support fast bulk existence checks should override this method.
    async fn batch_exists(&self, ids: &[Uuid], namespace: &str) -> StorageResult<HashSet<Uuid>> {
        let _ = (ids, namespace);
        Err(StorageError::Unsupported {
            capability: StorageCapability::Vectors,
            operation: "batch_exists".into(),
            message: "this backend does not support batch existence checks".into(),
        })
    }

    /// Read the stored embeddings of `ids` under `field` in `namespace`, for this
    /// store's embedding model. Absent IDs are absent from the map; the result
    /// has no ordering.
    async fn get_vectors(
        &self,
        ids: &[Uuid],
        namespace: &str,
        field: &str,
    ) -> StorageResult<HashMap<Uuid, Vec<f32>>> {
        let _ = (ids, namespace, field);
        Err(StorageError::Unsupported {
            capability: StorageCapability::Vectors,
            operation: "get_vectors".into(),
            message: "this backend does not support stored vector reads".into(),
        })
    }

    /// Enumerate persisted vectors by exact selectors and an exclusive UUID boundary.
    ///
    /// See [`VectorScanRequest`] and [`VectorScanPage`] for ordering, row budgets
    /// and concurrent-write semantics. Each call is one observation; following
    /// cursors does not hold a snapshot or an ANN-log watermark across calls.
    /// This read does not filter on subject liveness or require an ANN index.
    ///
    /// The default refuses with [`StorageError::Unsupported`], without falling
    /// back to search or returning an empty success. Existing capability flags,
    /// including `supports_vector_read`, do not advertise this separate method.
    async fn scan_vectors(&self, request: VectorScanRequest) -> StorageResult<VectorScanPage> {
        let _ = request;
        Err(StorageError::Unsupported {
            capability: StorageCapability::Vectors,
            operation: "scan_vectors".into(),
            message: "this backend does not support stored vector enumeration".into(),
        })
    }

    /// Delete all rows for the given subject IDs, regardless of their stored namespace.
    ///
    /// This is a namespace-agnostic sweep — it removes every vector row whose
    /// `subject_id` matches, no matter which namespace the row was written under.
    /// Required when the vec table's PRIMARY KEY is `subject_id` alone (not
    /// `(subject_id, namespace)`): a row from a prior namespace would collide on
    /// re-insert after a relabel, so the pre-insert drop must target by subject
    /// only. Returns the number of rows deleted across all chunks. The operation
    /// is atomic across the full input: an error must not leave a prefix of the
    /// requested subject IDs deleted.
    ///
    /// Default returns [`StorageError::Unsupported`]; backends that store vectors
    /// in a per-subject keyed table should override this method.
    async fn delete_subjects(&self, ids: &[Uuid]) -> StorageResult<u64> {
        let _ = ids;
        Err(StorageError::Unsupported {
            capability: StorageCapability::Vectors,
            operation: "delete_subjects".into(),
            message: "this backend does not support namespace-agnostic subject deletion".into(),
        })
    }
}
