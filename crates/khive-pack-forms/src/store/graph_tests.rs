use super::{EdgeRelation, Entity, Graph, Uuid};

#[test]
fn indexed_lookups_keep_edge_order_and_sort_distinct_neighbours() {
    let [first, second, index, contents] = [1, 2, 3, 4].map(Uuid::from_u128);
    let nodes = [
        (first, "Appendix"),
        (second, "Appendix"),
        (index, "Index"),
        (contents, "Contents"),
    ]
    .into_iter()
    .map(|(id, name)| {
        let mut node = Entity::new("local", "concept", name);
        node.id = id;
        (id, node)
    })
    .collect();
    let links = EdgeRelation::LinksTo;
    let rows = vec![
        (contents, links, index),
        (first, EdgeRelation::DependsOn, second),
        (first, links, contents),
        (contents, links, second),
        (contents, EdgeRelation::Contains, first),
        (contents, links, index),
    ];
    let graph = Graph::from_parts(nodes, rows.clone());
    assert_eq!(graph.edges(), rows.as_slice());
    assert_eq!(
        graph.incident_edges(contents).copied().collect::<Vec<_>>(),
        [rows[0], rows[2], rows[3], rows[4], rows[5]]
    );
    assert_eq!(graph.out(contents, links), [second, index]);
    assert_eq!(graph.incoming(contents, links), [first]);
    assert_eq!(graph.either(contents, links), [first, second, index]);
    assert_eq!(graph.out(contents, EdgeRelation::Contains), [first]);
    assert!(graph.incoming(contents, EdgeRelation::Contains).is_empty());
}
