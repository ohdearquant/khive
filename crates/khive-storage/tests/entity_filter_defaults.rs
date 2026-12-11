//! ADR-044 A7: conservative carrier and delegation contracts, without a DB backend.

use std::sync::{Arc, Mutex, OnceLock};

use async_trait::async_trait;
use khive_score::DeterministicScore;
use khive_storage::{
    BatchWriteSummary, IndexRebuildScope, PropertyFilter, PropertyOp, StorageCapability,
    StorageError, StorageResult, VectorIndexKind, VectorMetadataFilter, VectorRecord,
    VectorSearchHit, VectorSearchRequest, VectorStore, VectorStoreCapabilities, VectorStoreInfo,
};
use khive_types::SubstrateKind;
use serde_json::json;
use uuid::Uuid;

/// Deliberately ignores request predicates. This is a default-method tripwire,
/// not an example of a compliant required `search` implementation.
struct IgnoringSearch {
    calls: Mutex<Vec<u32>>,
    flags: (bool, bool),
}

impl IgnoringSearch {
    fn new(flags: (bool, bool)) -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            flags,
        }
    }
}

#[async_trait]
impl VectorStore for IgnoringSearch {
    async fn insert(
        &self,
        _: Uuid,
        _: SubstrateKind,
        _: &str,
        _: &str,
        _: Vec<Vec<f32>>,
    ) -> StorageResult<()> {
        Ok(())
    }

    async fn insert_batch(&self, _: Vec<VectorRecord>) -> StorageResult<BatchWriteSummary> {
        Ok(BatchWriteSummary::default())
    }

    async fn delete(&self, _: Uuid) -> StorageResult<bool> {
        Ok(false)
    }

    async fn count(&self) -> StorageResult<u64> {
        Ok(0)
    }

    async fn search(&self, request: VectorSearchRequest) -> StorageResult<Vec<VectorSearchHit>> {
        self.calls.lock().unwrap().push(request.top_k);
        if request.top_k == 13 {
            return Err(StorageError::InvalidInput {
                capability: StorageCapability::Vectors,
                operation: "search".into(),
                message: "independent search failure".into(),
            });
        }
        Ok(vec![VectorSearchHit {
            subject_id: Uuid::from_u128(u128::from(request.top_k)),
            score: DeterministicScore::from_f64(0.5),
            rank: 1,
        }])
    }

    async fn info(&self) -> StorageResult<VectorStoreInfo> {
        Ok(VectorStoreInfo {
            model_name: "default-method-tripwire".into(),
            dimensions: 2,
            index_kind: VectorIndexKind::Flat,
            entry_count: 0,
            needs_rebuild: false,
            last_rebuild_at: None,
        })
    }

    async fn rebuild(&self, _: IndexRebuildScope) -> StorageResult<VectorStoreInfo> {
        self.info().await
    }

    fn capabilities(&self) -> &'static VectorStoreCapabilities {
        static CAPS: OnceLock<[VectorStoreCapabilities; 4]> = OnceLock::new();
        let caps = CAPS.get_or_init(|| {
            std::array::from_fn(|index| VectorStoreCapabilities {
                supports_filter: index & 1 != 0,
                supports_entity_filter: index & 2 != 0,
                supports_batch_search: false,
                supports_quantization: false,
                supports_update: false,
                supports_orphan_sweep: false,
                supports_multi_field: false,
                supports_vector_read: false,
                max_dimensions: None,
                index_kinds: vec![],
            })
        });
        &caps[usize::from(self.flags.0) + 2 * usize::from(self.flags.1)]
    }
}

fn request(top_k: u32, filter: Option<VectorMetadataFilter>) -> VectorSearchRequest {
    VectorSearchRequest {
        query_vectors: vec![vec![1.0, 0.0]],
        top_k,
        namespace: Some("local".into()),
        kind: Some(SubstrateKind::Entity),
        embedding_model: None,
        filter,
        backend_hints: None,
    }
}

fn assert_unsupported(result: &StorageResult<Vec<VectorSearchHit>>) {
    assert!(
        matches!(result, Err(StorageError::Unsupported {
            capability: StorageCapability::Vectors, operation, ..
        }) if operation == "search_with_filter"),
        "expected the inherited typed filter refusal, got {result:?}"
    );
}

async fn assert_each_carrier_refuses(filter: VectorMetadataFilter) {
    assert!(!filter.is_empty());
    let store = IgnoringSearch::new((false, false));
    let empty = VectorMetadataFilter::default();
    assert_unsupported(&store.search_with_filter(&request(1, None), &filter).await);
    assert_unsupported(
        &store
            .search_with_filter(&request(2, Some(filter.clone())), &empty)
            .await,
    );
    let batch = store
        .search_batch(&[request(3, Some(filter))])
        .await
        .unwrap();
    assert_eq!(batch.len(), 1);
    assert_unsupported(&batch[0]);
    assert!(store.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn entity_kind_filters_refuse_before_search_in_each_carrier() {
    assert_each_carrier_refuses(VectorMetadataFilter {
        entity_kinds: vec!["concept".into()],
        ..Default::default()
    })
    .await;
}

#[tokio::test]
async fn entity_type_filters_refuse_before_search_in_each_carrier() {
    assert_each_carrier_refuses(VectorMetadataFilter {
        entity_types: vec!["invoice".into()],
        ..Default::default()
    })
    .await;
}

#[tokio::test]
async fn generic_filters_still_refuse_before_search_in_each_carrier() {
    for filter in [
        VectorMetadataFilter {
            namespaces: vec!["local".into()],
            ..Default::default()
        },
        VectorMetadataFilter {
            kinds: vec![SubstrateKind::Entity],
            ..Default::default()
        },
        VectorMetadataFilter {
            property_filters: vec![PropertyFilter {
                key: "active".into(),
                op: PropertyOp::Eq,
                value: json!(true),
            }],
            ..Default::default()
        },
    ] {
        assert_each_carrier_refuses(filter).await;
    }
}

#[tokio::test]
async fn both_empty_carriers_delegate_without_changing_the_request() {
    let store = IgnoringSearch::new((false, false));
    for (top_k, filter) in [(3, None), (5, Some(VectorMetadataFilter::default()))] {
        let hits = store
            .search_with_filter(&request(top_k, filter), &VectorMetadataFilter::default())
            .await
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].subject_id, Uuid::from_u128(u128::from(top_k)));
    }
    assert_eq!(*store.calls.lock().unwrap(), [3, 5]);
}

#[tokio::test]
async fn default_batch_keeps_filter_refusals_and_search_errors_in_input_order() {
    let store = IgnoringSearch::new((false, false));
    assert!(store.search_batch(&[]).await.unwrap().is_empty());
    assert!(store.calls.lock().unwrap().is_empty());
    let results = store
        .search_batch(&[
            request(1, None),
            request(
                2,
                Some(VectorMetadataFilter {
                    entity_kinds: vec!["concept".into()],
                    ..Default::default()
                }),
            ),
            request(13, None),
            request(
                4,
                Some(VectorMetadataFilter {
                    entity_types: vec!["invoice".into()],
                    ..Default::default()
                }),
            ),
            request(
                5,
                Some(VectorMetadataFilter {
                    namespaces: vec!["local".into()],
                    ..Default::default()
                }),
            ),
            request(6, Some(VectorMetadataFilter::default())),
            request(7, None),
        ])
        .await
        .expect("per-query errors remain inner results");
    assert_eq!(results.len(), 7);
    for (index, id) in [(0, 1), (5, 6), (6, 7)] {
        let hits = results[index].as_ref().unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].subject_id, Uuid::from_u128(id));
    }
    for index in [1, 3, 4] {
        assert_unsupported(&results[index]);
    }
    assert!(matches!(&results[2], Err(StorageError::InvalidInput {
        capability: StorageCapability::Vectors, operation, message,
    }) if operation == "search" && message == "independent search failure"));
    assert_eq!(*store.calls.lock().unwrap(), [1, 13, 6, 7]);
}

#[tokio::test]
async fn inherited_guard_detects_either_advertised_filter_capability() {
    for flags in [(true, false), (false, true), (true, true)] {
        for request_carrier in [false, true] {
            let store = Arc::new(IgnoringSearch::new(flags));
            let worker = Arc::clone(&store);
            let result = tokio::spawn(async move {
                let nonempty = VectorMetadataFilter {
                    namespaces: vec!["local".into()],
                    ..Default::default()
                };
                let (request_filter, explicit) = if request_carrier {
                    (Some(nonempty), VectorMetadataFilter::default())
                } else {
                    (None, nonempty)
                };
                worker
                    .search_with_filter(&request(1, request_filter), &explicit)
                    .await
            })
            .await;
            #[cfg(debug_assertions)]
            assert!(result
                .expect_err("missing override must trigger diagnostic")
                .is_panic());
            #[cfg(not(debug_assertions))]
            assert_unsupported(&result.expect("release builds return a typed refusal"));
            assert!(store.calls.lock().unwrap().is_empty());
        }
    }
}

#[test]
fn old_filter_json_stays_empty_and_existing_required_members_stay_required() {
    let old = json!({"namespaces": [], "kinds": [], "property_filters": []});
    let filter: VectorMetadataFilter = serde_json::from_value(old.clone()).unwrap();
    assert!(filter.is_empty());
    assert!(filter.entity_kinds.is_empty());
    assert!(filter.entity_types.is_empty());
    for member in ["namespaces", "kinds", "property_filters"] {
        let mut missing = old.clone();
        missing.as_object_mut().unwrap().remove(member);
        assert!(serde_json::from_value::<VectorMetadataFilter>(missing).is_err());
    }
    for member in ["entity_kinds", "entity_types"] {
        for invalid in [json!(null), json!("concept"), json!([7])] {
            let mut value = old.clone();
            value[member] = invalid;
            assert!(serde_json::from_value::<VectorMetadataFilter>(value).is_err());
        }
    }
}

#[test]
fn entity_filter_json_keeps_exact_names_and_does_not_normalize_lists() {
    for member in ["entity_kinds", "entity_types"] {
        let mut value = json!({"namespaces": [], "kinds": [], "property_filters": []});
        let names = json!([" concept ", "Concept", "concept", "concept", "請求"]);
        value[member] = names.clone();
        let filter: VectorMetadataFilter = serde_json::from_value(value).unwrap();
        assert!(!filter.is_empty());
        assert_eq!(serde_json::to_value(filter).unwrap()[member], names);
    }
}

#[test]
fn old_capability_json_defaults_entity_support_false_and_flags_are_independent() {
    let old = json!({
        "supports_filter": false, "supports_batch_search": false,
        "supports_quantization": false, "supports_update": false,
        "supports_orphan_sweep": false, "max_dimensions": null, "index_kinds": []
    });
    let caps: VectorStoreCapabilities = serde_json::from_value(old.clone()).unwrap();
    assert!(!caps.supports_filter);
    assert!(!caps.supports_entity_filter);
    for generic in [false, true] {
        for entity in [false, true] {
            let mut value = old.clone();
            value["supports_filter"] = json!(generic);
            value["supports_entity_filter"] = json!(entity);
            let caps: VectorStoreCapabilities = serde_json::from_value(value).unwrap();
            assert_eq!(caps.supports_filter, generic);
            assert_eq!(caps.supports_entity_filter, entity);
        }
    }
    let mut missing = old.clone();
    missing.as_object_mut().unwrap().remove("supports_filter");
    assert!(serde_json::from_value::<VectorStoreCapabilities>(missing).is_err());
    let mut invalid = old;
    invalid["supports_entity_filter"] = json!(null);
    assert!(serde_json::from_value::<VectorStoreCapabilities>(invalid).is_err());
}

#[test]
fn old_request_json_retains_filter_defaults_and_query_validation() {
    let old = json!({
        "query_vectors": [[1.0, 0.0]], "top_k": 1,
        "filter": {"namespaces": [], "kinds": [], "property_filters": []}
    });
    let parsed: VectorSearchRequest = serde_json::from_value(old.clone()).unwrap();
    assert!(parsed.filter.unwrap().is_empty());
    for (field, invalid) in [("top_k", json!(0)), ("query_vectors", json!([]))] {
        let mut value = old.clone();
        value[field] = invalid;
        assert!(serde_json::from_value::<VectorSearchRequest>(value).is_err());
    }
}
