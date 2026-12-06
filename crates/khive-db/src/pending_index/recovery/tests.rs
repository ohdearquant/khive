use super::*;
use crate::pending_index::{self, read, PendingIndexTarget, PendingIndexTargetKind};
use khive_storage::{BoxFuture, SqlAccess, StorageError};
use std::any::Any;

type Unit<T> =
    Box<dyn for<'w> FnOnce(&'w mut dyn SqlWriter) -> BoxFuture<'w, StorageResult<T>> + Send>;

async fn unit<T: Send + 'static>(bridge: &crate::SqlBridge, work: Unit<T>) -> StorageResult<T> {
    let value = bridge
        .atomic_unit(Box::new(move |writer| {
            Box::pin(async move { Ok(Box::new(work(writer).await?) as Box<dyn Any + Send>) })
        }))
        .await?;
    Ok(*value.downcast::<T>().expect("fixture result"))
}

fn fixture() -> crate::SqlBridge {
    let backend = crate::StorageBackend::memory().unwrap();
    backend.prepare_core_schema().unwrap();
    crate::SqlBridge::new(backend.pool_arc(), false)
}

fn record(id: u128, first: i64, due: i64) -> PendingEntityIndex {
    PendingEntityIndex {
        entity_id: Uuid::from_u128(id),
        namespace: "local".into(),
        source_version: 1,
        generation: Uuid::from_u128(id + 1000),
        first_pending_at: first,
        targets: vec![PendingIndexTarget {
            kind: PendingIndexTargetKind::Fts,
            done: false,
            attempts: 3,
            last_error: Some("write_failed".into()),
            next_eligible_at: due,
        }],
    }
}

async fn insert(bridge: &crate::SqlBridge, record: PendingEntityIndex) {
    unit(bridge, Box::new(move |writer| Box::pin(async move {
        writer.execute(SqlStatement::new(
            "INSERT INTO entities(id,namespace,kind,name,created_at,updated_at) VALUES (?1,?2,'concept','fixture',1,1)",
            vec![SqlValue::Text(record.entity_id.to_string()), SqlValue::Text(record.namespace.clone())],
        )).await?;
        writer.execute(SqlStatement::new(super::super::INSERT, super::super::values(&record)?)).await?;
        Ok(())
    }))).await.unwrap();
}

async fn page(
    bridge: &crate::SqlBridge,
    at: i64,
    after: Option<&PendingIndexCursor>,
    rows: usize,
    bytes: usize,
) -> PendingIndexPage {
    due_page(
        &mut *bridge.reader().await.unwrap(),
        at,
        after,
        PendingIndexPageLimits {
            max_examined: rows,
            max_bytes: bytes,
        },
    )
    .await
    .unwrap()
}

async fn stored_bytes(bridge: &crate::SqlBridge, id: Uuid) -> usize {
    let row = bridge.reader().await.unwrap().query_row(SqlStatement::new(
        "SELECT octet_length(entity_id)+octet_length(namespace)+octet_length(generation)+octet_length(targets_json)+16 AS bytes FROM pending_entity_indexes WHERE entity_id=?1",
        vec![SqlValue::Text(id.to_string())],
    )).await.unwrap().unwrap();
    usize::try_from(row.i64("bytes").unwrap()).unwrap()
}

fn ids(page: &PendingIndexPage) -> Vec<Uuid> {
    page.records.iter().map(|record| record.entity_id).collect()
}

#[tokio::test]
async fn due_order_is_first_pending_then_id_with_exact_retry_and_domain_scope() {
    let bridge = fixture();
    let mut late_id = record(9, 10, 50);
    late_id.namespace = "moved-recorded-namespace".into();
    let earlier_id = record(3, 10, 50);
    let before = record(8, 5, 50);
    let deferred = record(1, 1, 51);
    let mut completed = record(2, 2, 0);
    completed.targets[0].done = true;
    let mut blocked = record(7, 4, 90);
    blocked.targets.push(PendingIndexTarget {
        kind: PendingIndexTargetKind::Vector {
            model: "conflict".into(),
            dimensions: vec![2, 3],
        },
        done: false,
        attempts: 4,
        last_error: Some("model_blocked".into()),
        next_eligible_at: 50,
    });
    for record in [late_id, earlier_id, before, deferred, completed, blocked] {
        insert(&bridge, record).await;
    }
    assert!(page(&bridge, 49, None, 20, 100_000)
        .await
        .records
        .is_empty());
    let got = page(&bridge, 50, None, 20, 100_000).await;
    assert_eq!(ids(&got), [7, 8, 3, 9].map(Uuid::from_u128));
    assert_eq!(got.examined, 6);
    assert_eq!(got.next, None);
    assert_eq!(
        got.records.last().unwrap().namespace,
        "moved-recorded-namespace"
    );
    assert!(got.records[0].targets[1].kind.is_blocked());
    assert_eq!(
        ids(&page(&bridge, 51, None, 20, 100_000).await),
        [1, 7, 8, 3, 9].map(Uuid::from_u128)
    );
    assert!(
        page(&fixture(), 100, None, 20, 100_000)
            .await
            .records
            .is_empty(),
        "backend isolation"
    );
}

#[tokio::test]
async fn bounded_empty_pages_continue_past_older_backoff_without_starvation() {
    let bridge = fixture();
    for id in 1..=130 {
        insert(&bridge, record(id, i64::try_from(id).unwrap(), 1000)).await;
    }
    insert(&bridge, record(200, 200, 50)).await;
    let mut cursor = None;
    let mut examined = 0;
    let mut found = Vec::new();
    let mut empty_continuations = 0;
    for _ in 0..20 {
        let got = page(&bridge, 50, cursor.as_ref(), 17, 100_000).await;
        assert!(got.examined <= 17);
        assert!(got.bytes <= 100_000);
        if got.records.is_empty() && got.next.is_some() {
            empty_continuations += 1;
        }
        examined += got.examined;
        found.extend(ids(&got));
        cursor = got.next;
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(found, vec![Uuid::from_u128(200)]);
    assert_eq!(examined, 131);
    assert_eq!(empty_continuations, 7);
    assert_eq!(cursor, None);
}

#[tokio::test]
async fn byte_pages_use_storage_bytes_and_oversized_rows_do_not_hide_later_work() {
    let bridge = fixture();
    let mut first = record(1, 1, 0);
    first.namespace = "é🦀".into();
    let first_id = first.entity_id;
    insert(&bridge, first.clone()).await;
    let exact = stored_bytes(&bridge, first_id).await;
    assert_eq!(
        exact,
        first.entity_id.to_string().len()
            + first.namespace.len()
            + first.generation.to_string().len()
            + serde_json::to_string(&first.targets).unwrap().len()
            + 16
    );
    let exact_page = page(&bridge, 0, None, 10, exact).await;
    assert_eq!(ids(&exact_page), vec![first_id]);
    assert_eq!(exact_page.bytes, exact);
    let oversized = page(&bridge, 0, None, 10, exact - 1).await;
    assert!(oversized.records.is_empty());
    assert_eq!(
        oversized.oversized,
        vec![PendingIndexOversized {
            cursor: PendingIndexCursor {
                first_pending_at: 1,
                entity_id: first_id
            },
            generation: first.generation,
            bytes: exact,
        }]
    );
    assert_eq!(oversized.bytes, 0);
    insert(&bridge, record(2, 2, 0)).await;
    let later = page(&bridge, 0, None, 10, exact - 1).await;
    assert_eq!(ids(&later), vec![Uuid::from_u128(2)]);
    assert_eq!(later.oversized.len(), 1);
    let first_page = page(&bridge, 0, None, 10, exact).await;
    assert_eq!(ids(&first_page), vec![first_id]);
    assert_eq!(
        first_page.next,
        Some(PendingIndexCursor {
            first_pending_at: 1,
            entity_id: first_id
        })
    );
    let second_page = page(&bridge, 0, first_page.next.as_ref(), 10, exact).await;
    assert_eq!(ids(&second_page), vec![Uuid::from_u128(2)]);
    assert!(second_page.next.is_none());
    assert_eq!(
        pending_index::read(&mut *bridge.reader().await.unwrap(), first_id)
            .await
            .unwrap(),
        Some(first)
    );
}

#[tokio::test]
async fn due_point_read_guards_generation_size_and_sql_eligibility_before_hydration() {
    let bridge = fixture();
    let row = record(1, 1, 100);
    insert(&bridge, row.clone()).await;
    let bytes = stored_bytes(&bridge, row.entity_id).await;
    let mut reader = bridge.reader().await.unwrap();
    for (generation, size, at, found) in [
        (row.generation, bytes, 99, false),
        (Uuid::from_u128(7000), bytes, 100, false),
        (row.generation, bytes - 1, 100, false),
        (row.generation, bytes, 100, true),
    ] {
        let got = reader
            .query_row(SqlStatement::new(
                DUE,
                vec![
                    SqlValue::Text(row.entity_id.to_string()),
                    SqlValue::Text(generation.to_string()),
                    SqlValue::Integer(i64::try_from(size).unwrap()),
                    SqlValue::Integer(at),
                ],
            ))
            .await
            .unwrap();
        assert_eq!(got.is_some(), found);
    }
    drop(reader);
    // JSON valid under V63, but not a typed target. The size guard must prevent
    // json_each's nested JSON access and typed hydration for an oversized body.
    bridge
        .writer()
        .await
        .unwrap()
        .execute(SqlStatement::new(
            "UPDATE pending_entity_indexes SET targets_json=?1 WHERE entity_id=?2",
            vec![
                SqlValue::Text(serde_json::to_string(&vec!["x".repeat(4096)]).unwrap()),
                SqlValue::Text(row.entity_id.to_string()),
            ],
        ))
        .await
        .unwrap();
    let got = page(&bridge, 100, None, 10, 1000).await;
    assert_eq!(got.oversized.len(), 1);
    assert!(got.records.is_empty());
}

#[tokio::test]
async fn refresh_preserves_latest_retries_and_targets_but_resets_completion() {
    let bridge = fixture();
    let mut observed = record(1, 10, 80);
    observed.targets.push(PendingIndexTarget {
        kind: PendingIndexTargetKind::Vector {
            model: "old".into(),
            dimensions: vec![3],
        },
        done: true,
        attempts: 7,
        last_error: Some("previous_failure".into()),
        next_eligible_at: 100,
    });
    insert(&bridge, observed.clone()).await;
    let copy = observed.clone();
    let got = unit(
        &bridge,
        Box::new(move |writer| {
            Box::pin(async move {
                let current = read_live(writer, copy.entity_id).await?.unwrap();
                assert_eq!(
                    refresh(writer, &copy, &current, Uuid::from_u128(9999), 10_000).await?,
                    PendingIndexRefresh::Current(copy.clone())
                );
                writer
                    .execute(SqlStatement::new(
                        "UPDATE entities SET namespace='destination',version=2 WHERE id=?1",
                        vec![SqlValue::Text(copy.entity_id.to_string())],
                    ))
                    .await?;
                let live = read_live(writer, copy.entity_id).await?.unwrap();
                assert_eq!(
                    refresh(writer, &copy, &current, Uuid::from_u128(9999), 10_000).await?,
                    PendingIndexRefresh::Superseded
                );
                assert!(
                    pending_index::record_failure(
                        writer,
                        copy.entity_id,
                        copy.generation,
                        &PendingIndexTargetKind::Fts,
                        "fresh_failure",
                        120
                    )
                    .await?
                );
                refresh(writer, &copy, &live, Uuid::from_u128(9999), 10_000).await
            })
        }),
    )
    .await
    .unwrap();
    let PendingIndexRefresh::Refreshed(refreshed) = got else {
        panic!("must refresh")
    };
    assert_eq!(refreshed.entity_id, observed.entity_id);
    assert_eq!(refreshed.first_pending_at, 10);
    assert_eq!(refreshed.namespace, "destination");
    assert_eq!(refreshed.source_version, 2);
    assert_eq!(refreshed.generation, Uuid::from_u128(9999));
    assert_eq!(refreshed.targets.len(), 2);
    assert!(refreshed.targets.iter().all(|target| !target.done));
    assert_eq!(refreshed.targets[0].attempts, 4);
    assert_eq!(refreshed.targets[0].next_eligible_at, 120);
    assert_eq!(
        refreshed.targets[0].last_error.as_deref(),
        Some("fresh_failure")
    );
    assert_eq!(refreshed.targets[1].attempts, 7);
    assert_eq!(refreshed.targets[1].next_eligible_at, 100);
    assert!(page(&bridge, 99, None, 10, 10_000).await.records.is_empty());
    assert_eq!(
        ids(&page(&bridge, 100, None, 10, 10_000).await),
        vec![observed.entity_id]
    );
    let stale = observed.clone();
    assert_eq!(
        unit(
            &bridge,
            Box::new(move |writer| Box::pin(async move {
                let live = read_live(writer, stale.entity_id).await?.unwrap();
                refresh(writer, &stale, &live, Uuid::from_u128(8888), 10_000).await
            }))
        )
        .await
        .unwrap(),
        PendingIndexRefresh::Superseded
    );
}

#[tokio::test]
async fn retire_rechecks_inactive_source_and_generation_without_following_merge() {
    let bridge = fixture();
    let observed = record(1, 1, 0);
    insert(&bridge, observed.clone()).await;
    let merged = record(3, 3, 0);
    let survivor = record(4, 4, 0);
    insert(&bridge, merged.clone()).await;
    insert(&bridge, survivor.clone()).await;
    unit(
        &bridge,
        Box::new(move |writer| {
            Box::pin(async move {
                let live = read_live(writer, observed.entity_id).await?.unwrap();
                assert!(!retire_inactive(writer, &observed, None).await?);
                assert!(!retire_inactive(writer, &observed, Some(&live)).await?);
                writer
                    .execute(SqlStatement::new(
                        "UPDATE entities SET deleted_at=2, version=version+1 WHERE id=?1",
                        vec![SqlValue::Text(observed.entity_id.to_string())],
                    ))
                    .await?;
                let inactive = read_live(writer, observed.entity_id).await?.unwrap();
                assert!(inactive.inactive);
                assert_eq!(inactive.source_version, live.source_version + 1);
                writer
                    .execute(SqlStatement::new(
                        "UPDATE entities SET deleted_at=NULL, version=version+1 WHERE id=?1",
                        vec![SqlValue::Text(observed.entity_id.to_string())],
                    ))
                    .await?;
                assert!(!retire_inactive(writer, &observed, Some(&inactive)).await?);
                writer
                    .execute(SqlStatement::new(
                        "UPDATE entities SET deleted_at=2, version=version+1 WHERE id=?1",
                        vec![SqlValue::Text(observed.entity_id.to_string())],
                    ))
                    .await?;
                let inactive_again = read_live(writer, observed.entity_id).await?.unwrap();
                assert!(inactive_again.inactive);
                assert_eq!(inactive_again.source_version, inactive.source_version + 2);
                assert!(!retire_inactive(writer, &observed, Some(&inactive)).await?);
                let mut stale = observed.clone();
                stale.generation = Uuid::from_u128(8888);
                assert!(!retire_inactive(writer, &stale, Some(&inactive_again)).await?);
                assert!(retire_inactive(writer, &observed, Some(&inactive_again)).await?);
                assert!(read(writer, observed.entity_id).await?.is_none());
                // A distinct absent id can have legacy pending work; no entity is recreated.
                let absent = record(2, 2, 0);
                writer
                    .execute(SqlStatement::new(
                        super::super::INSERT,
                        super::super::values(&absent)?,
                    ))
                    .await?;
                assert!(retire_inactive(writer, &absent, None).await?);
                writer
                    .execute(SqlStatement::new(
                        "UPDATE entities SET merged_into=?1, version=version+1 WHERE id=?2",
                        vec![
                            SqlValue::Text(survivor.entity_id.to_string()),
                            SqlValue::Text(merged.entity_id.to_string()),
                        ],
                    ))
                    .await?;
                let inactive_merge = read_live(writer, merged.entity_id).await?.unwrap();
                assert!(inactive_merge.inactive);
                assert_eq!(inactive_merge.source_version, merged.source_version + 1);
                assert!(retire_inactive(writer, &merged, Some(&inactive_merge)).await?);
                assert_eq!(read(writer, survivor.entity_id).await?, Some(survivor));
                Ok(())
            })
        }),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn invalid_limits_and_expired_request_return_errors_without_partial_pages() {
    let bridge = fixture();
    insert(&bridge, record(1, 1, 0)).await;
    for limits in [
        PendingIndexPageLimits {
            max_examined: 0,
            max_bytes: 1000,
        },
        PendingIndexPageLimits {
            max_examined: 1,
            max_bytes: 0,
        },
    ] {
        assert!(
            due_page(&mut *bridge.reader().await.unwrap(), 0, None, limits)
                .await
                .is_err()
        );
    }
    let mut reader = bridge.reader().await.unwrap();
    let error = khive_storage::scope_request_read_deadline(
        std::time::Duration::ZERO,
        due_page(
            &mut *reader,
            0,
            None,
            PendingIndexPageLimits {
                max_examined: 1,
                max_bytes: 1000,
            },
        ),
    )
    .await
    .unwrap_err();
    assert!(matches!(error, StorageError::Timeout { .. }), "{error:?}");
    assert_eq!(
        ids(&page(&bridge, 0, None, 1, 1000).await),
        vec![Uuid::from_u128(1)]
    );
}

#[tokio::test]
async fn observed_read_checks_generation_before_body_and_bounds_retry_growth() {
    let bridge = fixture();
    let observed = record(1, 1, 0);
    insert(&bridge, observed.clone()).await;
    let bytes = stored_bytes(&bridge, observed.entity_id).await;
    let copy = observed.clone();
    unit(&bridge,Box::new(move|writer|Box::pin(async move {
        assert!(pending_index::record_failure(writer,copy.entity_id,copy.generation,&PendingIndexTargetKind::Fts,&"x".repeat(64),100).await?);
        assert!(matches!(read_observed(writer,&copy,bytes).await?,PendingIndexRead::Oversized{bytes: required} if required > bytes));
        let live=read_live(writer,copy.entity_id).await?.unwrap();
        assert!(matches!(refresh(writer,&copy,&live,Uuid::from_u128(9999),bytes).await?,PendingIndexRefresh::Oversized{..}));
        let PendingIndexRead::Current(current)=read_observed(writer,&copy,10_000).await? else {panic!("fits larger budget")};
        assert_eq!(current.targets[0].attempts,4);
        let mut replacement=current.clone();replacement.generation=Uuid::from_u128(9999);
        replacement.targets.push(PendingIndexTarget {kind:PendingIndexTargetKind::Vector {model:"large".repeat(500),dimensions:vec![3]},done:false,attempts:0,last_error:None,next_eligible_at:0});
        assert!(pending_index::replace(writer,current.generation,&replacement).await?);
        assert_eq!(read_observed(writer,&copy,bytes).await?,PendingIndexRead::Superseded);
        assert_eq!(refresh(writer,&copy,&live,Uuid::from_u128(8888),bytes).await?,PendingIndexRefresh::Superseded);
        assert!(matches!(read_observed(writer,&replacement,bytes).await?,PendingIndexRead::Oversized{..}));
        Ok(())
    }))).await.unwrap();
}
