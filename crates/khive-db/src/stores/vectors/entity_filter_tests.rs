//! Stored-vector A7 controls. No lexical result can rescue these calls.
mod kernel;
mod support;

use std::future::Future;
use std::sync::atomic::Ordering;
use std::task::Poll;
use std::time::Duration;

use khive_storage::{
    PropertyFilter, PropertyOp, StorageCapability, StorageError, VectorMetadataFilter, VectorStore,
};
use khive_types::SubstrateKind;
use serde_json::json;
use uuid::Uuid;

use support::*;

fn unsupported(error: StorageError, expected: &str) {
    assert!(matches!(error, StorageError::Unsupported {
        capability: StorageCapability::Vectors, operation, message,
    } if operation == "vec_search" && message == expected));
}

#[tokio::test]
async fn rare_kind_and_type_are_selected_before_the_native_window_and_survive_reopen() {
    for reverse in [false, true] {
        let f = Fixture::new();
        let mut rows: Vec<_> = (1..=20)
            .map(|id| Row::new(id, "project", Some("memo"), [1.0, 0.0, 0.0]))
            .collect();
        rows.push(Row::new(100, "concept", Some("invoice"), [0.0, 1.0, 0.0]));
        rows.push(Row::new(101, "concept", Some("invoice"), [-1.0, 0.0, 0.0]));
        if reverse {
            rows.reverse();
        }
        f.seed(&rows);
        for filter in [kind(&["concept"]), types(&["invoice"])] {
            let req = request(1, Some(filter.clone()));
            let direct = f.store.search(req.clone()).await.unwrap();
            assert_eq!(ids(&direct), [100]);
            assert_eq!(
                direct[0].score,
                khive_score::DeterministicScore::from_f64(0.0)
            );
            assert_eq!(direct[0].rank, 1);
            assert_eq!(
                ids(&f
                    .store
                    .search_with_filter(&request(1, None), &filter)
                    .await
                    .unwrap()),
                [100]
            );
            let batch = f.store.search_batch(&[req]).await.unwrap();
            assert_eq!(ids(batch[0].as_ref().unwrap()), [100]);
        }
        assert_eq!(ids(&f.store.search(request(1, None)).await.unwrap()), [1]);
        let reopened = open(f.directory.path());
        assert_eq!(
            ids(&reopened
                .vectors(KEY, MODEL, 3)
                .unwrap()
                .search(request(1, Some(kind(&["concept"]))))
                .await
                .unwrap()),
            [100]
        );
    }
}

#[tokio::test]
async fn both_original_kind_and_type_sources_constrain_and_disjoint_is_empty() {
    let f = Fixture::new();
    f.seed(&[
        Row::new(1, "project", Some("memo"), [1.0, 0.0, 0.0]),
        Row::new(2, "service", Some("report"), [1.0, 0.0, 0.0]),
        Row::new(3, "concept", Some("invoice"), [0.0, 1.0, 0.0]),
    ]);
    for (left, right) in [
        (
            kind(&["concept", "project", "concept"]),
            kind(&["concept", "service"]),
        ),
        (
            types(&["invoice", "memo"]),
            types(&["invoice", "report", "invoice"]),
        ),
    ] {
        assert_eq!(
            ids(&f
                .store
                .search_with_filter(&request(1, Some(left.clone())), &right)
                .await
                .unwrap()),
            [3]
        );
        assert_eq!(
            ids(&f.store.search(request(1, Some(left))).await.unwrap()),
            [1]
        );
        assert_eq!(
            ids(&f
                .store
                .search_with_filter(&request(1, None), &right)
                .await
                .unwrap()),
            [2]
        );
    }
    for (left, right) in [
        (kind(&["project"]), kind(&["service"])),
        (types(&["memo"]), types(&["report"])),
    ] {
        assert!(f
            .store
            .search_with_filter(&request(1, Some(left)), &right)
            .await
            .unwrap()
            .is_empty());
    }
}

#[tokio::test]
async fn namespace_sources_intersect_without_widening_and_empty_is_identity() {
    let f = Fixture::new();
    f.seed(&[Row::new(1, "concept", None, [1.0, 0.0, 0.0])]);
    for left in [vec![], vec!["local"], vec!["other"]] {
        for right in [vec![], vec!["local"], vec!["other"]] {
            let allows = (left.is_empty() || left.contains(&"local"))
                && (right.is_empty() || right.contains(&"local"));
            let carried = VectorMetadataFilter {
                namespaces: left.iter().map(|name| (*name).into()).collect(),
                ..Default::default()
            };
            let explicit = VectorMetadataFilter {
                namespaces: right.iter().map(|name| (*name).into()).collect(),
                ..Default::default()
            };
            let result = f
                .store
                .search_with_filter(&request(1, Some(carried)), &explicit)
                .await
                .unwrap();
            assert_eq!(ids(&result), if allows { vec![1] } else { vec![] });
        }
    }
}

#[tokio::test]
async fn independent_entity_vector_namespace_model_field_liveness_and_null_type_predicates() {
    let f = Fixture::new();
    let mut rows: Vec<_> = (1..=12)
        .map(|id| Row::new(id, "concept", Some("invoice"), [1.0, 0.0, 0.0]))
        .collect();
    rows[0].embedding = Some([0.0, 1.0, 0.0]);
    rows[1].entity_namespace = "other";
    rows[2].vector_namespace = "other";
    rows[3].kind = "project";
    rows[4].entity_type = Some("memo");
    rows[5].entity_type = None;
    rows[5].legacy_type = true;
    rows[6].deleted = true;
    rows[7].orphan = true;
    rows[8].model = "wrong-model";
    rows[9].field = "knowledge.atom";
    rows[10].embedding = None;
    rows[11].substrate = "note";
    f.seed(&rows);
    // A real vector in another physical table must not enter native IN here.
    let other = f.backend.vectors("other_physical", MODEL, 3).unwrap();
    other
        .insert(
            Uuid::from_u128(11),
            SubstrateKind::Entity,
            "local",
            "entity.body",
            vec![vec![1.0, 0.0, 0.0]],
        )
        .await
        .unwrap();
    let filter = VectorMetadataFilter {
        entity_kinds: vec!["concept".into()],
        entity_types: vec!["invoice".into()],
        ..Default::default()
    };
    assert_eq!(
        ids(&f.store.search(request(1, Some(filter))).await.unwrap()),
        [1]
    );
    // Every control changes one selector or row dimension. Exact columns, not properties.type.
    assert_eq!(
        ids(&f
            .store
            .search(request(1, Some(types(&["memo"]))))
            .await
            .unwrap()),
        [5]
    );
    assert_eq!(
        ids(&f
            .store
            .search(request(1, Some(kind(&["project"]))))
            .await
            .unwrap()),
        [4]
    );
}

#[tokio::test]
async fn namespace_only_and_substrate_only_exclude_orphans_while_both_empty_preserve_them() {
    let f = Fixture::new();
    let mut orphan = Row::new(1, "concept", None, [1.0, 0.0, 0.0]);
    orphan.orphan = true;
    f.seed(&[orphan, Row::new(2, "concept", None, [0.0, 1.0, 0.0])]);
    for filter in [
        VectorMetadataFilter {
            namespaces: vec!["local".into()],
            ..Default::default()
        },
        VectorMetadataFilter {
            kinds: vec![SubstrateKind::Entity],
            ..Default::default()
        },
    ] {
        assert_eq!(
            ids(&f
                .store
                .search(request(1, Some(filter.clone())))
                .await
                .unwrap()),
            [2]
        );
        assert_eq!(
            ids(&f
                .store
                .search_with_filter(&request(1, None), &filter)
                .await
                .unwrap()),
            [2]
        );
    }
    for filter in [None, Some(VectorMetadataFilter::default())] {
        assert_eq!(
            ids(&f
                .store
                .search_with_filter(&request(1, filter), &VectorMetadataFilter::default())
                .await
                .unwrap()),
            [1]
        );
    }
}

#[tokio::test]
async fn original_unsupported_members_refuse_before_binding_even_when_the_other_source_is_empty_selection(
) {
    let f = Fixture::new();
    let unbound = f.unbound();
    let excludes = VectorMetadataFilter {
        namespaces: vec!["other".into()],
        ..Default::default()
    };
    for (invalid, message) in [
        (
            VectorMetadataFilter {
                kinds: vec![SubstrateKind::Entity, SubstrateKind::Note],
                ..Default::default()
            },
            "entity filtering does not support non-Entity substrate predicates",
        ),
        (
            VectorMetadataFilter {
                property_filters: vec![PropertyFilter {
                    key: "active".into(),
                    op: PropertyOp::Eq,
                    value: json!(true),
                }],
                ..Default::default()
            },
            "entity filtering does not support property predicates",
        ),
    ] {
        for swapped in [false, true] {
            let (carried, explicit) = if swapped {
                (excludes.clone(), invalid.clone())
            } else {
                (invalid.clone(), excludes.clone())
            };
            let mut req = request(1, Some(carried));
            req.query_vectors.clear();
            unsupported(
                unbound
                    .search_with_filter(&req, &explicit)
                    .await
                    .unwrap_err(),
                message,
            );
        }
    }
    for kind in [None, Some(SubstrateKind::Note)] {
        let mut req = request(1, Some(excludes.clone()));
        req.kind = kind;
        unsupported(
            f.store.search(req).await.unwrap_err(),
            "entity filtering requires an Entity search request",
        );
    }
}

#[tokio::test]
async fn backend_authority_is_instance_bound_and_never_inferred_from_an_entities_table() {
    let core = Fixture::new();
    let secondary = Fixture::new();
    core.seed(&[Row::new(1, "project", None, [1.0, 0.0, 0.0])]);
    secondary.seed(&[Row::new(1, "concept", None, [1.0, 0.0, 0.0])]);
    let req = request(1, Some(kind(&["concept"])));
    assert!(core.store.search(req.clone()).await.unwrap().is_empty());
    assert_eq!(
        ids(&secondary.store.search(req.clone()).await.unwrap()),
        [1]
    );
    let unbound = secondary.unbound();
    assert!(unbound.capabilities().supports_entity_filter);
    assert!(!unbound.capabilities().supports_filter);
    let before = secondary.backend.pool().reader_acquisition_snapshot();
    for query in [vec![], vec![vec![f32::NAN; 3]], vec![vec![f32::NAN; 2]]] {
        let mut invalid = req.clone();
        invalid.query_vectors = query;
        unsupported(
            unbound.search(invalid).await.unwrap_err(),
            "entity filtering requires the backend's same-pool entity-source binding",
        );
    }
    let after = secondary.backend.pool().reader_acquisition_snapshot();
    assert_eq!(
        before.completed_pooled_checkouts,
        after.completed_pooled_checkouts
    );
    assert_eq!(ids(&unbound.search(request(1, None)).await.unwrap()), [1]);
}

#[tokio::test]
async fn disjoint_bound_filters_keep_arity_finite_and_admitted_dimension_precedence() {
    let f = Fixture::new();
    let explicit = kind(&["project"]);
    let original = request(1, Some(kind(&["concept"])));
    let before = f
        .backend
        .pool()
        .reader_acquisition_snapshot()
        .completed_pooled_checkouts;
    let mut invalid = original.clone();
    invalid.query_vectors.clear();
    unsupported(
        f.store
            .search_with_filter(&invalid, &explicit)
            .await
            .unwrap_err(),
        "sqlite-vec supports exactly one query vector per search",
    );
    let mut invalid = original.clone();
    invalid.query_vectors = vec![vec![1.0, f32::NAN, 0.0]];
    assert!(matches!(
        f.store.search_with_filter(&invalid, &explicit).await,
        Err(StorageError::InvalidInput { .. })
    ));
    assert_eq!(
        f.backend
            .pool()
            .reader_acquisition_snapshot()
            .completed_pooled_checkouts,
        before
    );
    let mut invalid = original.clone();
    invalid.query_vectors = vec![vec![f32::NAN, 0.0]];
    let error = f
        .store
        .search_with_filter(&invalid, &explicit)
        .await
        .unwrap_err();
    assert!(
        matches!(error,StorageError::Driver{source,..} if matches!(source.downcast_ref::<rusqlite::Error>(),Some(rusqlite::Error::InvalidParameterCount(2,3))))
    );
    assert_eq!(
        f.backend
            .pool()
            .reader_acquisition_snapshot()
            .completed_pooled_checkouts,
        before + 1
    );
    assert!(f
        .store
        .search_with_filter(&original, &explicit)
        .await
        .unwrap()
        .is_empty());
    assert_eq!(
        f.backend
            .pool()
            .reader_acquisition_snapshot()
            .completed_pooled_checkouts,
        before + 2
    );
}

#[tokio::test]
async fn all_unbound_batch_still_acquires_once_and_blocked_admission_is_outer() {
    let f = Fixture::new();
    let store = f.unbound();
    let req = request(1, Some(kind(&["concept"])));
    let before = f
        .backend
        .pool()
        .reader_acquisition_snapshot()
        .completed_pooled_checkouts;
    let batch = store
        .search_batch(&[req.clone(), req.clone()])
        .await
        .unwrap();
    assert_eq!(batch.len(), 2);
    for result in batch {
        unsupported(
            result.unwrap_err(),
            "entity filtering requires the backend's same-pool entity-source binding",
        );
    }
    assert_eq!(
        f.backend
            .pool()
            .reader_acquisition_snapshot()
            .completed_pooled_checkouts,
        before + 1
    );
    let first = f
        .backend
        .pool()
        .acquire_reader_admission(StorageCapability::Vectors, "hold_filter_fixture")
        .await
        .unwrap();
    let second = f
        .backend
        .pool()
        .acquire_reader_admission(StorageCapability::Vectors, "hold_filter_fixture")
        .await
        .unwrap();
    assert!(store.search_batch(&[]).await.unwrap().is_empty());
    assert!(
        matches!(store.search_batch(&[req]).await,Err(StorageError::AdmissionTimeout{operation,..}) if operation=="vec_search_batch")
    );
    assert_eq!(
        f.backend
            .pool()
            .reader_acquisition_snapshot()
            .completed_pooled_checkouts,
        before + 1
    );
    drop((first, second));
    assert_eq!(
        f.backend
            .pool()
            .reader_acquisition_snapshot()
            .available_reader_admission_slots,
        2
    );
}

#[tokio::test]
async fn mixed_batch_keeps_literal_results_and_per_slot_preparation_failures() {
    let f = Fixture::new();
    f.seed(&[
        Row::new(1, "project", None, [1.0, 0.0, 0.0]),
        Row::new(2, "concept", None, [0.0, 1.0, 0.0]),
    ]);
    let unbound = f.unbound();
    let mut finite = request(1, None);
    finite.query_vectors = vec![vec![1.0, f32::NAN, 0.0]];
    let batch = unbound
        .search_batch(&[
            request(1, None),
            request(1, Some(kind(&["concept"]))),
            finite,
            request(2, None),
        ])
        .await
        .unwrap();
    let mut slots = batch.into_iter();
    assert_eq!(ids(&slots.next().unwrap().unwrap()), [1]);
    unsupported(
        slots.next().unwrap().unwrap_err(),
        "entity filtering requires the backend's same-pool entity-source binding",
    );
    assert!(matches!(
        slots.next().unwrap(),
        Err(StorageError::InvalidInput { .. })
    ));
    assert_eq!(ids(&slots.next().unwrap().unwrap()), [1, 2]);
    assert!(slots.next().is_none());
    let queries = [request(1, Some(kind(&["concept"]))), request(1, None)];
    let batch = f.store.search_batch(&queries).await.unwrap();
    for (index, query) in queries.into_iter().enumerate() {
        let individual = f.store.search(query).await.unwrap();
        assert_eq!(ids(batch[index].as_ref().unwrap()), ids(&individual));
    }
    assert_eq!(ids(batch[0].as_ref().unwrap()), [2]);
    assert_eq!(ids(batch[1].as_ref().unwrap()), [1]);
}

#[tokio::test(flavor = "current_thread")]
async fn filtered_batch_eligibility_uses_one_snapshot_and_next_read_sees_the_change() {
    let f = Fixture::new();
    f.seed(&[
        Row::new(1, "concept", None, [1.0, 0.0, 0.0]),
        Row::new(2, "project", None, [0.0, 1.0, 0.0]),
    ]);
    let gate = super::search_batch_tests::GateRegistration::new();
    let store = std::sync::Arc::clone(&f.store);
    let req = request(1, Some(kind(&["concept"])));
    let mut task = tokio::spawn(async move { store.search_batch(&[req.clone(), req]).await });
    let reached = tokio::time::timeout(Duration::from_secs(10), gate.0.reached.notified()).await;
    let write = if reached.is_ok() {
        Some(
            f.backend
                .pool()
                .writer()
                .unwrap()
                .autocommit_sqlite(|conn| {
                    let tx = rusqlite::Transaction::new_unchecked(
                        conn,
                        rusqlite::TransactionBehavior::Immediate,
                    )?;
                    tx.execute(
                        "UPDATE entities SET kind='project',version=version+1 WHERE id=?1",
                        [Uuid::from_u128(1).to_string()],
                    )?;
                    tx.execute(
                        "UPDATE entities SET kind='concept',version=version+1 WHERE id=?1",
                        [Uuid::from_u128(2).to_string()],
                    )?;
                    tx.commit()
                }),
        )
    } else {
        None
    };
    let in_transaction = gate.0.in_transaction.load(Ordering::SeqCst);
    gate.0.release();
    let joined = tokio::time::timeout(Duration::from_secs(10), &mut task).await;
    if joined.is_err() {
        task.abort();
    }
    reached.expect("first filtered query reached its held snapshot");
    write.unwrap().unwrap();
    assert!(in_transaction);
    for slot in joined.unwrap().unwrap().unwrap() {
        assert_eq!(ids(&slot.unwrap()), [1]);
    }
    assert_eq!(
        ids(&f
            .store
            .search(request(1, Some(kind(&["concept"]))))
            .await
            .unwrap()),
        [2]
    );
    assert_eq!(
        f.backend
            .pool()
            .reader_acquisition_snapshot()
            .active_pooled_checkouts,
        0
    );
}

#[tokio::test(flavor = "current_thread")]
async fn filtered_batch_cancellation_is_outer_and_returns_its_reader() {
    let f = Fixture::new();
    f.seed(&[Row::new(1, "concept", None, [1.0, 0.0, 0.0])]);
    let gate = super::search_batch_tests::GateRegistration::new();
    let (sender, receiver) = tokio::sync::watch::channel(false);
    let requests = [
        request(1, Some(kind(&["concept"]))),
        request(1, Some(kind(&["concept"]))),
    ];
    let mut batch = Box::pin(khive_storage::scope_request_read_cancellation(
        receiver,
        f.store.search_batch(&requests),
    ));
    let reached = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::select! {
            result=&mut batch=>panic!("batch completed before its gate: {result:?}"),
            ()=gate.0.reached.notified()=>{},
        }
    })
    .await;
    sender.send(true).unwrap();
    let polled = std::future::poll_fn(|cx| Poll::Ready(batch.as_mut().poll(cx))).await;
    gate.0.release();
    reached.expect("filtered batch reached first slot");
    assert!(polled.is_pending());
    assert!(
        matches!(tokio::time::timeout(Duration::from_secs(10),batch).await.unwrap(),Err(StorageError::Timeout{operation}) if operation=="vec_search_batch")
    );
    assert_eq!(
        ids(&f
            .store
            .search(request(1, Some(kind(&["concept"]))))
            .await
            .unwrap()),
        [1]
    );
    let after = f.backend.pool().reader_acquisition_snapshot();
    assert_eq!(after.active_pooled_checkouts, 0);
    assert_eq!(after.available_reader_admission_slots, 2);
}

#[tokio::test]
async fn vector_only_factory_and_unfiltered_search_do_not_initialize_entities() {
    let directory = tempfile::tempdir().unwrap();
    let backend = open(directory.path());
    let store = backend.vectors(KEY, MODEL, 3).unwrap();
    let before = backend.pool().writer_acquisition_snapshot();
    let warm = backend.vectors(KEY, MODEL, 3).unwrap();
    assert_eq!(backend.pool().writer_acquisition_snapshot(), before);
    assert!(store.search(request(1, None)).await.unwrap().is_empty());
    let has_entities = backend
        .pool()
        .reader()
        .unwrap()
        .conn()
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='entities')",
            [],
            |row| row.get::<_, bool>(0),
        )
        .unwrap();
    assert!(
        !has_entities,
        "generic vector acquisition must not initialize another capability"
    );
    assert!(
        matches!(
            warm.search(request(1, Some(kind(&["concept"])))).await,
            Err(StorageError::Driver { .. })
        ),
        "an absent authoritative schema is a real read error, not false empty eligibility"
    );
    assert_eq!(backend.pool().writer_acquisition_snapshot(), before);
    let _ = backend.entities().unwrap();
    assert!(warm
        .search(request(1, Some(kind(&["concept"]))))
        .await
        .unwrap()
        .is_empty());
}
