use std::collections::HashMap;

use crate::{
    BackendId, KgNeighborRead, KhiveRuntime, Namespace, PackRegistry, RuntimeConfig, RuntimeError,
    VerbRegistry, VerbRegistryBuilder,
};
use chrono::Utc;
use khive_storage::types::{Direction, LinkId, NeighborCursor, NeighborQuery};
use khive_storage::{Edge, EdgeRelation, Entity};
use uuid::Uuid;

fn runtime(dir: &tempfile::TempDir, name: &str) -> KhiveRuntime {
    let runtime = KhiveRuntime::new_for_test(RuntimeConfig {
        db_path: Some(dir.path().join(format!("{name}.db"))),
        backend_id: BackendId::parse(name).unwrap(),
        ..RuntimeConfig::no_embeddings()
    })
    .unwrap();
    let token = runtime.authorize(Namespace::local()).unwrap();
    let _ = runtime.notes(&token).unwrap();
    runtime
}

fn reads(runtime: &KhiveRuntime) -> u64 {
    runtime
        .backend()
        .pool()
        .reader_acquisition_snapshot()
        .pooled_checkouts
}

fn options(namespace: Option<Namespace>, after: Option<NeighborCursor>) -> KgNeighborRead {
    KgNeighborRead {
        query: NeighborQuery {
            direction: Direction::Out,
            relations: None,
            limit: Some(10),
            min_weight: None,
        },
        after,
        neighbor_kinds: None,
        enrich: false,
        namespace,
    }
}

async fn entity(runtime: &KhiveRuntime, id: u128, namespace: &str) -> Entity {
    let token = runtime
        .authorize(Namespace::parse(namespace).unwrap())
        .unwrap();
    let mut entity = Entity::new(namespace, "concept", format!("neighbor {id}"));
    entity.id = Uuid::from_u128(id);
    runtime
        .entities(&token)
        .unwrap()
        .upsert_entity(entity.clone())
        .await
        .unwrap();
    entity
}

async fn edge(runtime: &KhiveRuntime, anchor: Uuid, target: Uuid, namespace: &str) {
    let token = runtime
        .authorize(Namespace::parse(namespace).unwrap())
        .unwrap();
    let now = Utc::now();
    runtime
        .graph(&token)
        .unwrap()
        .upsert_edge(Edge {
            id: LinkId(Uuid::new_v4()),
            namespace: namespace.into(),
            source_id: anchor,
            target_id: target,
            relation: EdgeRelation::Supports,
            weight: 1.0,
            created_at: now,
            updated_at: now,
            deleted_at: None,
            metadata: None,
            target_backend: None,
        })
        .await
        .unwrap();
}

fn registry(main: &KhiveRuntime, others: HashMap<String, KhiveRuntime>) -> VerbRegistry {
    let mut builder = VerbRegistryBuilder::new();
    PackRegistry::register_packs_with_runtimes(&[], &others, main, &mut builder).unwrap();
    builder.build().unwrap()
}

#[tokio::test]
async fn resolved_window_shares_kind_hint_reads_without_another_anchor_lookup() {
    let dir = tempfile::tempdir().unwrap();
    let main = runtime(&dir, "main");
    let token = main.authorize(Namespace::local()).unwrap();
    let anchor = entity(&main, 1, "local").await;
    let visible = entity(&main, 2, "local").await;
    let foreign = entity(&main, 3, "foreign").await;
    for neighbor in [&visible, &foreign] {
        edge(&main, anchor.id, neighbor.id, "local").await;
    }
    let registry = registry(&main, HashMap::new());
    assert!(registry
        .resolve_kg_read_by_id(&main, &token, anchor.id, false)
        .await
        .unwrap()
        .is_some());
    let before = reads(&main);
    let direct = main
        .neighbors_for_resolved_kg_window(&token, anchor.id, options(None, None), true)
        .await
        .unwrap();
    let direct_reads = reads(&main) - before;
    let before = reads(&main);
    let screened = registry
        .neighbors_for_resolved_kg_read_with_entity_kinds(
            &main,
            &token,
            anchor.id,
            options(None, None),
        )
        .await
        .unwrap();
    let screened_reads = reads(&main) - before;
    assert_eq!(
        screened_reads, direct_reads,
        "the already resolved anchor must not be fetched again"
    );
    assert_eq!(
        serde_json::to_value(&screened.hits).unwrap(),
        serde_json::to_value(&direct.hits).unwrap()
    );
    assert_eq!(screened.entity_kinds, direct.entity_kinds);
    assert_eq!(screened.scanned, 2);
    assert_eq!(screened.hits.len(), 1);
    assert_eq!(screened.hits[0].node_id, visible.id);
    assert!(screened.hits[0].name.is_none() && screened.hits[0].kind.is_none());
    assert_eq!(
        screened.entity_kinds.get(&visible.id).map(String::as_str),
        Some("concept")
    );

    // A measured control proves the accounting detects a repeated anchor lookup.
    let before = reads(&main);
    let checked = registry
        .neighbors_for_kg_read_with_entity_kinds(&main, &token, anchor.id, options(None, None))
        .await
        .unwrap();
    assert!(reads(&main) - before > screened_reads);
    assert_eq!(
        serde_json::to_value(&checked.hits).unwrap(),
        serde_json::to_value(&screened.hits).unwrap()
    );
}

#[tokio::test]
async fn resolved_window_screens_remote_destinations_and_preserves_namespace_and_page_bounds() {
    let dir = tempfile::tempdir().unwrap();
    let main = runtime(&dir, "main");
    let other = runtime(&dir, "secondary");
    let project = Namespace::parse("project").unwrap();
    let token = main
        .authorize_with_visibility(Namespace::local(), vec![project.clone()])
        .unwrap();
    let anchor = entity(&main, 1, "local").await;
    let visible = entity(&other, 2, "local").await;
    let hidden = entity(&other, 3, "foreign").await;
    let project_neighbor = entity(&other, 4, "project").await;
    edge(&main, anchor.id, visible.id, "local").await;
    edge(&main, anchor.id, hidden.id, "local").await;
    edge(&main, anchor.id, project_neighbor.id, "project").await;
    let registry = registry(&main, HashMap::from([("secondary".into(), other.clone())]));
    assert!(main
        .resolve_by_id(&token, anchor.id)
        .await
        .unwrap()
        .is_some());

    let raw = main
        .neighbors_for_resolved_kg_window(
            &token,
            anchor.id,
            options(Some(Namespace::local()), None),
            true,
        )
        .await
        .unwrap();
    assert_eq!(
        raw.hits.len(),
        2,
        "the graph backend has neither remote record"
    );
    assert!(raw.unresolved.contains(&hidden.id));
    let outside = registry
        .kg_ids_outside_read_scope_elsewhere(
            &main,
            &token,
            raw.unresolved.iter().copied().collect(),
        )
        .await
        .unwrap();
    assert!(outside.contains(&hidden.id));
    let expected: Vec<_> = raw
        .hits
        .iter()
        .filter(|hit| !outside.contains(&hit.node_id))
        .collect();

    let before = (reads(&main), reads(&other));
    let baseline = main
        .neighbors_for_resolved_kg_window(
            &token,
            anchor.id,
            options(Some(Namespace::local()), None),
            true,
        )
        .await
        .unwrap();
    registry
        .kg_ids_outside_read_scope_elsewhere(
            &main,
            &token,
            baseline.unresolved.into_iter().collect(),
        )
        .await
        .unwrap();
    let baseline_reads = (reads(&main) - before.0, reads(&other) - before.1);
    let before = (reads(&main), reads(&other));
    let screened = registry
        .neighbors_for_resolved_kg_read_with_entity_kinds(
            &main,
            &token,
            anchor.id,
            options(Some(Namespace::local()), None),
        )
        .await
        .unwrap();
    assert_eq!(
        (reads(&main) - before.0, reads(&other) - before.1),
        baseline_reads
    );
    assert_eq!(
        serde_json::to_value(&screened.hits).unwrap(),
        serde_json::to_value(expected).unwrap()
    );
    assert_eq!(screened.scanned, 2);
    assert!(screened.entity_kinds.is_empty());

    let cursor = NeighborCursor {
        weight: screened.hits[0].weight,
        node_id: screened.hits[0].node_id,
        edge_id: screened.hits[0].edge_id,
    };
    let remaining = registry
        .neighbors_for_resolved_kg_read_with_entity_kinds(
            &main,
            &token,
            anchor.id,
            options(Some(Namespace::local()), Some(cursor)),
        )
        .await
        .unwrap();
    assert_eq!(
        remaining.scanned, 1,
        "the hidden row still occupies its storage position"
    );
    assert!(remaining.hits.is_empty());
    let project_window = registry
        .neighbors_for_resolved_kg_read_with_entity_kinds(
            &main,
            &token,
            anchor.id,
            options(Some(project), None),
        )
        .await
        .unwrap();
    assert_eq!(project_window.scanned, 1);
    assert_eq!(project_window.hits.len(), 1);
    assert_eq!(project_window.hits[0].node_id, project_neighbor.id);

    let before = (reads(&main), reads(&other));
    let refused = registry
        .neighbors_for_resolved_kg_read_with_entity_kinds(
            &main,
            &token,
            anchor.id,
            options(Some(Namespace::parse("outside").unwrap()), None),
        )
        .await;
    assert!(matches!(refused, Err(RuntimeError::InvalidInput(_))));
    assert_eq!(
        (reads(&main), reads(&other)),
        before,
        "namespace widening refuses before storage"
    );
}

#[tokio::test]
async fn zero_limit_scan_refuses_instead_of_reporting_exhaustion() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = runtime(&dir, "main");
    let token = runtime.authorize(Namespace::local()).unwrap();
    let anchor = entity(&runtime, 1, "local").await;
    let target = entity(&runtime, 2, "local").await;
    edge(&runtime, anchor.id, target.id, "local").await;
    let mut zero = options(Some(Namespace::local()), None);
    zero.query.limit = Some(0);
    let before = reads(&runtime);
    let error = runtime
        .neighbors_for_resolved_kg_window(&token, anchor.id, zero, true)
        .await
        .err()
        .expect("zero scan limit must refuse");
    assert!(
        matches!(error, RuntimeError::InvalidInput(ref message)
        if message == "neighbor scan limit must be positive"),
        "{error:?}"
    );
    assert_eq!(reads(&runtime), before);
    let mut positive = options(Some(Namespace::local()), None);
    positive.query.limit = Some(1);
    let window = runtime
        .neighbors_for_resolved_kg_window(&token, anchor.id, positive, true)
        .await
        .unwrap();
    assert_eq!(window.scanned, 1);
    assert_eq!(window.hits[0].node_id, target.id);
}
