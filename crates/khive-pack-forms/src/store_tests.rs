use std::collections::HashSet;

use khive_storage::Edge;

use super::*;

#[tokio::test]
async fn graph_loads_every_node_and_edge_across_page_boundaries() {
    let runtime = KhiveRuntime::memory().expect("in-memory runtime");
    let token = runtime.authorize(Namespace::local()).expect("namespace");
    let namespace = token.namespace().as_str();
    // Crosses the entity page and two source chunks of the edge read.
    let chunk = u32::try_from(KhiveRuntime::EDGE_SOURCE_CHUNK).expect("chunk fits u32");
    let count = ENTITY_PAGE.max(2 * chunk) + 2;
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

fn contains_edge(id: u128, source: Uuid, target: Uuid, namespace: &str) -> Edge {
    let at = chrono::Utc::now();
    Edge {
        id: Uuid::from_u128(id).into(),
        namespace: namespace.to_owned(),
        source_id: source,
        target_id: target,
        relation: EdgeRelation::Contains,
        weight: 1.0,
        created_at: at,
        updated_at: at,
        deleted_at: None,
        metadata: None,
        target_backend: None,
    }
}

/// The load reads the forms nodes' own edges and nothing else: edges among
/// other entities of the namespace, in a relation the forms graph uses, do
/// not reach it. An edge from a forms node to another entity is read and then
/// left out of the graph.
#[tokio::test]
async fn graph_load_reads_only_edges_leaving_forms_nodes() {
    let runtime = KhiveRuntime::memory().expect("in-memory runtime");
    let token = runtime.authorize(Namespace::local()).expect("namespace");
    let namespace = token.namespace().as_str();
    let section = Uuid::from_u128(1);
    let item = Uuid::from_u128(2);
    let others: Vec<Uuid> = (0..201).map(|i| Uuid::from_u128(1_000 + i)).collect();
    let mut entities: Vec<Entity> = others
        .iter()
        .map(|&id| Entity::minimal(id, namespace, "concept", id.to_string(), 1, 1))
        .collect();
    for (id, entity_type) in [(section, FORM_SECTION), (item, FORM_ITEM)] {
        let mut entity = Entity::minimal(id, namespace, "concept", id.to_string(), 1, 1);
        entity.entity_type = Some(entity_type.to_owned());
        entities.push(entity);
    }
    let graph_store = runtime.graph(&token).expect("graph store");
    runtime
        .entities(&token)
        .expect("entity store")
        .upsert_entities(entities)
        .await
        .expect("entities");
    graph_store
        .upsert_edges(vec![contains_edge(10, section, item, namespace)])
        .await
        .expect("forms edge");
    let forms_edges = vec![(section, EdgeRelation::Contains, item)];

    let (graph, received) = Graph::load_with_receipt(&runtime, &token)
        .await
        .expect("forms graph");
    assert_eq!((graph.edges(), received), (forms_edges.as_slice(), 1));

    let unrelated = others
        .windows(2)
        .enumerate()
        .map(|(i, pair)| contains_edge(20_000 + i as u128, pair[0], pair[1], namespace))
        .collect::<Vec<_>>();
    assert_eq!(unrelated.len(), 200);
    graph_store
        .upsert_edges(unrelated)
        .await
        .expect("unrelated edges");
    let (graph, received) = Graph::load_with_receipt(&runtime, &token)
        .await
        .expect("forms graph");
    assert_eq!(
        (graph.edges(), received),
        (forms_edges.as_slice(), 1),
        "edges among other entities must not be read"
    );

    graph_store
        .upsert_edges(vec![contains_edge(30_000, section, others[0], namespace)])
        .await
        .expect("edge out of the forms graph");
    let (graph, received) = Graph::load_with_receipt(&runtime, &token)
        .await
        .expect("forms graph");
    assert_eq!(
        (graph.edges(), received),
        (forms_edges.as_slice(), 2),
        "an edge leaving a forms node is read and kept out of the graph"
    );
}
