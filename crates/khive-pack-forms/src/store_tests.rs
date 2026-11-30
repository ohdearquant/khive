use std::collections::HashSet;

use khive_storage::Edge;

use super::*;

#[tokio::test]
async fn graph_loads_every_node_and_edge_across_page_boundaries() {
    let runtime = KhiveRuntime::memory().expect("in-memory runtime");
    let token = runtime.authorize(Namespace::local()).expect("namespace");
    let namespace = token.namespace().as_str();
    let count = ENTITY_PAGE.max(EDGE_PAGE) + 2;
    let ids: Vec<_> = (1..=count)
        .rev()
        .map(|i| Uuid::from_u128(i.into()))
        .collect();
    let nodes = ids
        .iter()
        .map(|&id| {
            let mut entity = Entity::minimal(id, namespace, "concept", id.to_string(), 1, 1);
            entity.entity_type = Some(FORM_SECTION.to_owned());
            entity
        })
        .collect();
    runtime
        .entities(&token)
        .expect("entity store")
        .upsert_entities(nodes)
        .await
        .expect("nodes");

    let now = chrono::Utc::now();
    let oldest = now - chrono::Duration::seconds(1);
    let newest_source = ids[ids.len() - 2];
    let edges = ids
        .windows(2)
        .map(|pair| Edge {
            id: Uuid::from_u128(u128::from(count) + pair[0].as_u128()).into(),
            namespace: namespace.to_owned(),
            source_id: pair[0],
            target_id: pair[1],
            relation: EdgeRelation::Contains,
            weight: 1.0,
            created_at: if pair[0] == newest_source {
                now
            } else {
                oldest
            },
            updated_at: now,
            deleted_at: None,
            metadata: None,
            target_backend: None,
        })
        .collect();
    runtime
        .graph(&token)
        .expect("graph store")
        .upsert_edges(edges)
        .await
        .expect("edges");

    let graph = Graph::load(&runtime, &token).await.expect("forms graph");
    let loaded: HashSet<_> = graph.nodes().map(|node| node.id).collect();
    assert_eq!(loaded, ids.iter().copied().collect::<HashSet<_>>());
    let mut expected: Vec<_> = ids
        .windows(2)
        .rev()
        .map(|pair| (pair[0], EdgeRelation::Contains, pair[1]))
        .collect();
    // Among the ties, lower edge UUIDs come first. The newest edge has the lowest ID.
    expected.rotate_left(1);
    assert_eq!(graph.edges(), expected);
}
