//! Behaviour cases for [`GraphStore`].

use chrono::{DateTime, Utc};
use khive_storage::types::{
    EdgeUpsertDisposition, EdgeUpsertRefusal, EdgeUpsertRequest, GuardedEdgeUpsertOutcome,
};
use khive_storage::{
    DeleteMode, Direction, Edge, EdgeFilter, EdgeRelation, EdgeSortField, GraphStore, LinkId,
    NeighborQuery, PageRequest, SortDirection, SortOrder, StorageResult, TraversalExecutionBudget,
    TraversalOptions, TraversalRequest,
};
use serde_json::json;
use uuid::Uuid;

use super::{SeedData, TEST_NS};

fn ts(micros: i64) -> DateTime<Utc> {
    DateTime::from_timestamp_micros(micros).expect("valid microsecond timestamp")
}

fn make_edge(
    id: LinkId,
    source_id: Uuid,
    target_id: Uuid,
    relation: EdgeRelation,
    weight: f64,
    created_micros: i64,
) -> Edge {
    Edge {
        id,
        namespace: TEST_NS.to_owned(),
        source_id,
        target_id,
        relation,
        weight,
        created_at: ts(created_micros),
        updated_at: ts(created_micros),
        deleted_at: None,
        metadata: None,
        target_backend: None,
    }
}

/// Create, read, update, natural-key lookup, soft-delete, and hard-delete round trip.
pub async fn edge_create_get_update_delete(store: Box<dyn GraphStore>) -> StorageResult<()> {
    let source = Uuid::new_v4();
    let target = Uuid::new_v4();
    let edge_id = LinkId(Uuid::new_v4());
    let mut edge = make_edge(edge_id, source, target, EdgeRelation::Extends, 0.75, 1_000);
    edge.metadata = Some(json!({ "reason": "initial" }));

    store.upsert_edge(edge.clone()).await?;

    let fetched = store
        .get_edge(edge_id)
        .await?
        .expect("upserted edge must be readable");
    assert_eq!(fetched.id, edge_id);
    assert_eq!(fetched.namespace, TEST_NS);
    assert_eq!(fetched.source_id, source);
    assert_eq!(fetched.target_id, target);
    assert_eq!(fetched.relation, EdgeRelation::Extends);
    assert_eq!(fetched.weight, 0.75);
    assert_eq!(fetched.created_at, ts(1_000));
    assert_eq!(fetched.updated_at, ts(1_000));
    assert_eq!(fetched.metadata, Some(json!({ "reason": "initial" })));
    assert!(fetched.deleted_at.is_none());

    // Update via upsert changes weight, metadata, and updated_at.
    let mut updated = fetched.clone();
    updated.weight = 0.9;
    updated.metadata = Some(json!({ "reason": "strengthened" }));
    updated.updated_at = ts(2_000);
    store.upsert_edge(updated).await?;

    let reread = store
        .get_edge(edge_id)
        .await?
        .expect("updated edge must remain readable");
    assert_eq!(reread.weight, 0.9);
    assert_eq!(reread.metadata, Some(json!({ "reason": "strengthened" })));
    assert_eq!(reread.updated_at, ts(2_000));

    // Natural-key lookup finds live edge.
    let by_key = store
        .get_edge_by_natural_key_including_deleted(TEST_NS, source, target, EdgeRelation::Extends)
        .await?
        .expect("natural key must resolve live edge");
    assert_eq!(by_key.id, edge_id);

    // Soft-delete hides from get_edge, remains visible to including_deleted and natural-key lookup.
    assert!(store.delete_edge(edge_id, DeleteMode::Soft).await?);
    assert!(store.get_edge(edge_id).await?.is_none());
    let tombstoned = store
        .get_edge_including_deleted(edge_id)
        .await?
        .expect("soft-deleted edge must remain visible to get_edge_including_deleted");
    assert!(tombstoned.deleted_at.is_some());

    let tombstoned_by_key = store
        .get_edge_by_natural_key_including_deleted(TEST_NS, source, target, EdgeRelation::Extends)
        .await?
        .expect("natural-key lookup must still find tombstoned edge");
    assert_eq!(tombstoned_by_key.id, edge_id);
    assert!(tombstoned_by_key.deleted_at.is_some());

    // Hard-delete removes the row completely.
    assert!(store.delete_edge(edge_id, DeleteMode::Hard).await?);
    assert!(store.get_edge_including_deleted(edge_id).await?.is_none());
    assert!(store
        .get_edge_by_natural_key_including_deleted(TEST_NS, source, target, EdgeRelation::Extends)
        .await?
        .is_none());

    Ok(())
}

/// Edge filtering, sorting, offset pagination, relation counts, and `id ASC` keyset pagination.
pub async fn edge_queries_ordering_and_pagination(store: Box<dyn GraphStore>) -> StorageResult<()> {
    let n1 = Uuid::from_u128(0x0030_0000_0000_4000_8000_0000_0000_0001);
    let n2 = Uuid::from_u128(0x0030_0000_0000_4000_8000_0000_0000_0002);
    let n3 = Uuid::from_u128(0x0030_0000_0000_4000_8000_0000_0000_0003);
    let n4 = Uuid::from_u128(0x0030_0000_0000_4000_8000_0000_0000_0004);

    let e1 = LinkId(Uuid::from_u128(0x0031_0000_0000_4000_8000_0000_0000_0001));
    let e2 = LinkId(Uuid::from_u128(0x0031_0000_0000_4000_8000_0000_0000_0002));
    let e3 = LinkId(Uuid::from_u128(0x0031_0000_0000_4000_8000_0000_0000_0003));
    let e4 = LinkId(Uuid::from_u128(0x0031_0000_0000_4000_8000_0000_0000_0004));
    let e5 = LinkId(Uuid::from_u128(0x0031_0000_0000_4000_8000_0000_0000_0005));

    // e2 and e3 share created_at = 2_000 to verify default `created_at DESC, id DESC` (e3 before e2).
    let batch = vec![
        make_edge(e1, n1, n2, EdgeRelation::Extends, 0.2, 1_000),
        make_edge(e2, n1, n3, EdgeRelation::Supports, 0.9, 2_000),
        make_edge(e3, n2, n3, EdgeRelation::Extends, 0.5, 2_000),
        make_edge(e4, n2, n4, EdgeRelation::DependsOn, 0.8, 3_000),
        make_edge(e5, n3, n4, EdgeRelation::Supports, 0.4, 4_000),
    ];

    let summary = store.upsert_edges(batch).await?;
    assert_eq!(summary.attempted, 5);
    assert_eq!(summary.affected, 5);
    assert_eq!(summary.failed, 0);

    // Default sort: created_at DESC, id DESC; total is None on query_edges.
    let expected_default = vec![e5, e4, e3, e2, e1];
    let all = store
        .query_edges(
            EdgeFilter::default(),
            vec![],
            PageRequest {
                offset: 0,
                limit: 10,
            },
        )
        .await?;
    assert_eq!(all.total, None);
    assert_eq!(
        all.items.iter().map(|e| e.id).collect::<Vec<_>>(),
        expected_default
    );

    // Offset pagination walks the same order cleanly.
    let mut paged = Vec::new();
    for offset in [0_u64, 2, 4, 6] {
        let page = store
            .query_edges(
                EdgeFilter::default(),
                vec![],
                PageRequest { offset, limit: 2 },
            )
            .await?;
        paged.extend(page.items.into_iter().map(|e| e.id));
    }
    assert_eq!(paged, expected_default);

    // Custom sort: Weight DESC.
    let by_weight = store
        .query_edges(
            EdgeFilter::default(),
            vec![SortOrder {
                field: EdgeSortField::Weight,
                direction: SortDirection::Desc,
            }],
            PageRequest::default(),
        )
        .await?;
    assert_eq!(
        by_weight.items.iter().map(|e| e.id).collect::<Vec<_>>(),
        vec![e2, e4, e3, e5, e1]
    );

    // Filtered queries: source, relation, weight range.
    let filtered = store
        .query_edges(
            EdgeFilter {
                source_ids: vec![n1, n2],
                relations: vec![EdgeRelation::Extends],
                min_weight: Some(0.3),
                ..Default::default()
            },
            vec![],
            PageRequest::default(),
        )
        .await?;
    assert_eq!(
        filtered.items.iter().map(|e| e.id).collect::<Vec<_>>(),
        vec![e3]
    );

    // Counts: total, filtered, and grouped by relation.
    assert_eq!(store.count_edges(EdgeFilter::default()).await?, 5);
    assert_eq!(
        store
            .count_edges(EdgeFilter {
                relations: vec![EdgeRelation::Supports],
                ..Default::default()
            })
            .await?,
        2
    );

    let mut by_relation = store.count_edges_by_relation().await?;
    by_relation.sort_by_key(|a| a.0.to_string());
    assert_eq!(
        by_relation,
        vec![
            (EdgeRelation::DependsOn, 1),
            (EdgeRelation::Extends, 2),
            (EdgeRelation::Supports, 2),
        ]
    );

    // Keyset seek pagination ordered by id ASC.
    let mut seek_ids = Vec::new();
    let mut after = None;
    loop {
        let page = store
            .query_edges_after(EdgeFilter::default(), after, 2)
            .await?;
        seek_ids.extend(page.items.iter().map(|e| e.id));
        match page.next_after {
            Some(next) => after = Some(next),
            None => break,
        }
    }
    assert_eq!(seek_ids, vec![e1, e2, e3, e4, e5]);

    Ok(())
}

/// Directed neighbors, both-direction neighbors, relation/weight/limit filters,
/// bounded BFS traversal, and `purge_incident_edges`.
pub async fn neighbors_and_traversal(store: Box<dyn GraphStore>) -> StorageResult<()> {
    let a = Uuid::from_u128(0x0040_0000_0000_4000_8000_0000_0000_0001);
    let b = Uuid::from_u128(0x0040_0000_0000_4000_8000_0000_0000_0002);
    let c = Uuid::from_u128(0x0040_0000_0000_4000_8000_0000_0000_0003);
    let d = Uuid::from_u128(0x0040_0000_0000_4000_8000_0000_0000_0004);
    let e = Uuid::from_u128(0x0040_0000_0000_4000_8000_0000_0000_0005);

    let ab = LinkId(Uuid::from_u128(0x0041_0000_0000_4000_8000_0000_0000_0001));
    let ac = LinkId(Uuid::from_u128(0x0041_0000_0000_4000_8000_0000_0000_0002));
    let da = LinkId(Uuid::from_u128(0x0041_0000_0000_4000_8000_0000_0000_0003));
    let be = LinkId(Uuid::from_u128(0x0041_0000_0000_4000_8000_0000_0000_0004));

    store
        .upsert_edges(vec![
            make_edge(ab, a, b, EdgeRelation::Extends, 0.9, 1_000),
            make_edge(ac, a, c, EdgeRelation::Supports, 0.5, 2_000),
            make_edge(da, d, a, EdgeRelation::Extends, 0.8, 3_000),
            make_edge(be, b, e, EdgeRelation::Extends, 0.7, 4_000),
        ])
        .await?;

    // Outgoing neighbors ordered by weight DESC, node_id ASC, edge_id ASC.
    let out_hits = store
        .neighbors(
            a,
            NeighborQuery {
                direction: Direction::Out,
                relations: None,
                limit: None,
                min_weight: None,
            },
        )
        .await?;
    assert_eq!(
        out_hits.iter().map(|h| h.node_id).collect::<Vec<_>>(),
        vec![b, c]
    );

    // Incoming neighbors.
    let in_hits = store
        .neighbors(
            a,
            NeighborQuery {
                direction: Direction::In,
                relations: None,
                limit: None,
                min_weight: None,
            },
        )
        .await?;
    assert_eq!(
        in_hits.iter().map(|h| h.node_id).collect::<Vec<_>>(),
        vec![d]
    );

    // Both directions combined, ordered by weight DESC (b:0.9, d:0.8, c:0.5).
    let both_hits = store
        .neighbors(
            a,
            NeighborQuery {
                direction: Direction::Both,
                relations: None,
                limit: None,
                min_weight: None,
            },
        )
        .await?;
    assert_eq!(
        both_hits.iter().map(|h| h.node_id).collect::<Vec<_>>(),
        vec![b, d, c]
    );

    // Relation, min_weight, and limit filtering.
    let filtered = store
        .neighbors(
            a,
            NeighborQuery {
                direction: Direction::Both,
                relations: Some(vec![EdgeRelation::Extends]),
                limit: Some(1),
                min_weight: Some(0.6),
            },
        )
        .await?;
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].node_id, b);

    // Directed both-directions lookup tags each hit with Out or In.
    let directed = store
        .neighbors_both_directions(
            a,
            NeighborQuery {
                direction: Direction::Both,
                relations: None,
                limit: None,
                min_weight: None,
            },
        )
        .await?;
    let out_directed: Vec<Uuid> = directed
        .iter()
        .filter(|h| h.direction == Direction::Out)
        .map(|h| h.hit.node_id)
        .collect();
    let in_directed: Vec<Uuid> = directed
        .iter()
        .filter(|h| h.direction == Direction::In)
        .map(|h| h.hit.node_id)
        .collect();
    assert_eq!(out_directed, vec![b, c]);
    assert_eq!(in_directed, vec![d]);

    // Multi-hop outgoing BFS traversal reaches b, c at depth 1 and e at depth 2.
    let paths = store
        .traverse(TraversalRequest {
            roots: vec![a],
            options: TraversalOptions::new(2).with_direction(Direction::Out),
            include_roots: false,
            include_properties: false,
            execution_budget: TraversalExecutionBudget::default(),
        })
        .await?;
    let depth_of = |node: Uuid| {
        paths
            .iter()
            .flat_map(|p| p.nodes.iter())
            .find(|n| n.node_id == node)
            .map(|n| n.depth)
    };
    assert_eq!(depth_of(b), Some(1));
    assert_eq!(depth_of(c), Some(1));
    assert_eq!(depth_of(e), Some(2));
    assert_eq!(depth_of(d), None);

    // Purging edges incident to A removes ab, ac, da and leaves be intact.
    let purged = store.purge_incident_edges(a).await?;
    assert_eq!(purged, 3);
    assert!(store.get_edge_including_deleted(ab).await?.is_none());
    assert!(store.get_edge_including_deleted(ac).await?.is_none());
    assert!(store.get_edge_including_deleted(da).await?.is_none());
    assert!(store.get_edge(be).await?.is_some());

    Ok(())
}

/// Missing-id outcomes across edge reads, deletes, neighbors, and purge.
pub async fn missing_id_outcomes(store: Box<dyn GraphStore>) -> StorageResult<()> {
    let missing_edge = LinkId(Uuid::new_v4());
    let missing_node = Uuid::new_v4();

    assert!(store.get_edge(missing_edge).await?.is_none());
    assert!(store
        .get_edge_including_deleted(missing_edge)
        .await?
        .is_none());
    assert!(store
        .get_edge_by_natural_key_including_deleted(
            TEST_NS,
            missing_node,
            Uuid::new_v4(),
            EdgeRelation::Extends,
        )
        .await?
        .is_none());
    assert!(!store.delete_edge(missing_edge, DeleteMode::Soft).await?);
    assert!(!store.delete_edge(missing_edge, DeleteMode::Hard).await?);
    assert!(store
        .neighbors(
            missing_node,
            NeighborQuery {
                direction: Direction::Both,
                relations: None,
                limit: Some(10),
                min_weight: None,
            },
        )
        .await?
        .is_empty());
    assert_eq!(store.purge_incident_edges(missing_node).await?, 0);

    Ok(())
}

/// Read-only edge queries, natural-key lookup, neighbors, and traversal against
/// the seeded graph fixture.
pub async fn seeded_reads_and_neighbors(
    store: Box<dyn GraphStore>,
    seed: SeedData,
) -> StorageResult<()> {
    let ab = store
        .get_edge(seed.edge_a_to_b)
        .await?
        .expect("seeded live edge must exist");
    assert_eq!(ab.source_id, seed.node_a);
    assert_eq!(ab.target_id, seed.node_b);
    assert_eq!(ab.relation, EdgeRelation::Extends);
    assert_eq!(ab.weight, 0.9);

    assert!(store.get_edge(seed.edge_deleted).await?.is_none());
    let deleted = store
        .get_edge_including_deleted(seed.edge_deleted)
        .await?
        .expect("seeded soft-deleted edge must remain visible to including_deleted");
    assert!(deleted.deleted_at.is_some());

    let by_key = store
        .get_edge_by_natural_key_including_deleted(
            TEST_NS,
            seed.node_a,
            seed.node_b,
            EdgeRelation::Extends,
        )
        .await?
        .expect("natural-key lookup must resolve seeded edge");
    assert_eq!(by_key.id, seed.edge_a_to_b);

    assert_eq!(store.count_edges(EdgeFilter::default()).await?, 4);

    let out_hits = store
        .neighbors(
            seed.node_a,
            NeighborQuery {
                direction: Direction::Out,
                relations: None,
                limit: None,
                min_weight: None,
            },
        )
        .await?;
    assert_eq!(
        out_hits.iter().map(|h| h.node_id).collect::<Vec<_>>(),
        vec![seed.node_b, seed.node_c]
    );

    let in_hits = store
        .neighbors(
            seed.node_a,
            NeighborQuery {
                direction: Direction::In,
                relations: None,
                limit: None,
                min_weight: None,
            },
        )
        .await?;
    assert_eq!(
        in_hits.iter().map(|h| h.node_id).collect::<Vec<_>>(),
        vec![seed.node_d]
    );

    let paths = store
        .traverse(TraversalRequest {
            roots: vec![seed.node_a],
            options: TraversalOptions::new(2).with_direction(Direction::Out),
            include_roots: false,
            include_properties: false,
            execution_budget: TraversalExecutionBudget::default(),
        })
        .await?;
    assert!(paths
        .iter()
        .flat_map(|p| p.nodes.iter())
        .any(|n| n.depth == 2 && n.node_id == seed.node_e));

    Ok(())
}

/// The observed guarded upsert behind `link`: a missing or deleted endpoint is refused with the
/// side named, a new natural key is created under the requested id, a live natural key is
/// replaced in place keeping its id, a tombstone is refused until `resurrect` is set, and an id
/// reused under another natural key moves its edge there.
pub async fn seeded_guarded_observed_upsert(
    store: Box<dyn GraphStore>,
    seed: SeedData,
) -> StorageResult<()> {
    let request =
        |id: Uuid, target: Uuid, weight: f64, micros: i64, resurrect: bool| EdgeUpsertRequest {
            edge: make_edge(
                LinkId(id),
                seed.entity_alpha,
                target,
                EdgeRelation::Extends,
                weight,
                micros,
            ),
            resurrect,
        };

    // An endpoint with no row, and one whose entity is deleted, are both missing.
    for target in [Uuid::new_v4(), seed.entity_deleted] {
        match store
            .upsert_edge_guarded_observed(request(Uuid::new_v4(), target, 0.5, 10_000, false))
            .await?
        {
            GuardedEdgeUpsertOutcome::Refused(EdgeUpsertRefusal::MissingEndpoints(missing)) => {
                assert!(!missing.source && missing.target, "{missing:?}");
            }
            other => panic!("expected a missing-target refusal, got {other:?}"),
        }
    }

    let first = Uuid::new_v4();
    let created = match store
        .upsert_edge_guarded_observed(request(first, seed.entity_beta, 0.5, 10_000, false))
        .await?
    {
        GuardedEdgeUpsertOutcome::Written(result) => result,
        other => panic!("expected a written edge, got {other:?}"),
    };
    assert_eq!(created.disposition, EdgeUpsertDisposition::Created);
    assert!(created.previous.is_none());
    assert_eq!(created.edge.id, LinkId(first));
    assert_eq!(created.edge.weight, 0.5);

    // The same natural key under another id replaces the live row and keeps its id.
    let replaced = match store
        .upsert_edge_guarded_observed(request(
            Uuid::new_v4(),
            seed.entity_beta,
            0.8,
            11_000,
            false,
        ))
        .await?
    {
        GuardedEdgeUpsertOutcome::Written(result) => result,
        other => panic!("expected a replaced edge, got {other:?}"),
    };
    assert_eq!(replaced.disposition, EdgeUpsertDisposition::Updated);
    assert_eq!(replaced.edge.id, LinkId(first));
    assert_eq!(replaced.edge.weight, 0.8);
    assert_eq!(replaced.edge.created_at, ts(10_000));
    assert_eq!(replaced.edge.updated_at, ts(11_000));
    assert_eq!(
        replaced.previous.as_ref().map(|edge| edge.weight),
        Some(0.5)
    );

    // A tombstone is refused without `resurrect` and left as it was.
    assert!(store.delete_edge(LinkId(first), DeleteMode::Soft).await?);
    match store
        .upsert_edge_guarded_observed(request(
            Uuid::new_v4(),
            seed.entity_beta,
            0.3,
            12_000,
            false,
        ))
        .await?
    {
        GuardedEdgeUpsertOutcome::Refused(EdgeUpsertRefusal::ResurrectionRequired { edge }) => {
            assert_eq!(edge.id, LinkId(first));
            assert!(edge.deleted_at.is_some());
        }
        other => panic!("expected a resurrection refusal, got {other:?}"),
    }
    assert!(store.get_edge(LinkId(first)).await?.is_none());

    let restored = match store
        .upsert_edge_guarded_observed(request(Uuid::new_v4(), seed.entity_beta, 0.3, 13_000, true))
        .await?
    {
        GuardedEdgeUpsertOutcome::Written(result) => result,
        other => panic!("expected a resurrected edge, got {other:?}"),
    };
    assert_eq!(restored.disposition, EdgeUpsertDisposition::Resurrected);
    assert_eq!(restored.edge.id, LinkId(first));
    assert!(restored.edge.deleted_at.is_none());
    assert_eq!(restored.edge.weight, 0.3);
    assert!(restored
        .previous
        .as_ref()
        .is_some_and(|edge| edge.deleted_at.is_some()));
    assert!(store.get_edge(LinkId(first)).await?.is_some());

    // The same id under another relation moves that edge onto the new natural key: it keeps its
    // id and creation time, and no edge held the new key, so the outcome is a creation.
    let moved = match store
        .upsert_edge_guarded_observed(EdgeUpsertRequest {
            edge: make_edge(
                LinkId(first),
                seed.entity_alpha,
                seed.entity_beta,
                EdgeRelation::DependsOn,
                0.9,
                14_000,
            ),
            resurrect: false,
        })
        .await?
    {
        GuardedEdgeUpsertOutcome::Written(result) => result,
        other => panic!("expected a moved edge, got {other:?}"),
    };
    assert_eq!(moved.disposition, EdgeUpsertDisposition::Created);
    assert!(moved.previous.is_none());
    assert_eq!(moved.edge.id, LinkId(first));
    assert_eq!(moved.edge.relation, EdgeRelation::DependsOn);
    assert_eq!(moved.edge.weight, 0.9);
    assert_eq!(moved.edge.created_at, ts(10_000));
    assert_eq!(moved.edge.updated_at, ts(14_000));
    let read = store
        .get_edge(LinkId(first))
        .await?
        .expect("the moved edge is live");
    assert_eq!(read.relation, EdgeRelation::DependsOn);

    Ok(())
}
