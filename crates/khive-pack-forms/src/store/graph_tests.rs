use std::collections::{HashMap, HashSet};

use super::{EdgeRelation, Entity, Graph, Uuid};
use crate::vocab::{FIELD, FIELD_VALUE};

/// A graph read for one document that named `named`, whose chain of narrows reached
/// `broader`: `named` contains a value and narrows `broader`, and `unread` contains a value
/// the read never saw.
fn document_graph() -> (Graph, [Uuid; 4]) {
    let [named, broader, unread, value] = [11, 12, 13, 14].map(Uuid::from_u128);
    let nodes: HashMap<Uuid, Entity> = [
        (named, FIELD),
        (broader, FIELD),
        (unread, FIELD),
        (value, FIELD_VALUE),
    ]
    .into_iter()
    .map(|(id, entity_type)| {
        let mut node = Entity::new("local", "concept", id.to_string());
        node.id = id;
        node.entity_type = Some(entity_type.to_owned());
        (id, node)
    })
    .collect();
    let contains = EdgeRelation::Contains;
    let edges = vec![(named, contains, value), (broader, contains, named)];
    let graph = Graph::read_for_document(
        nodes,
        edges,
        HashSet::from([named]),
        HashSet::from([named, broader]),
    );
    (graph, [named, broader, unread, value])
}

#[test]
fn a_document_graph_answers_the_edges_it_read_without_a_miss() {
    let (graph, [named, broader, _, value]) = document_graph();
    assert_eq!(graph.values_of_field(named), [value]);
    assert!(graph.children_of_field(named).is_empty());
    assert_eq!(graph.broader_of(named), Some(broader));
    assert_eq!(graph.broader_of(broader), None);
    assert_eq!(graph.parent_field(value), Some(named));
    assert!(graph.either(value, EdgeRelation::CompetesWith).is_empty());
    assert!(!graph.edge_miss().happened());
    graph.answered_from_reads().expect("every query was read");
}

#[test]
fn a_field_whose_edges_were_not_read_is_a_miss_not_an_empty_answer() {
    let (graph, [_, _, unread, _]) = document_graph();
    assert!(graph.values_of_field(unread).is_empty());
    assert!(graph.edge_miss().happened());
    let refused = graph
        .answered_from_reads()
        .expect_err("a write never commits on the empty answer");
    assert!(
        refused.to_string().contains("forms_partial_read"),
        "{refused}"
    );

    // A field up the chain of narrows had only its incoming edges read: its outgoing ones
    // in the graph are those that came in to the field below it, which is not all of them.
    let (graph, [named, broader, _, _]) = document_graph();
    assert_eq!(graph.children_of_field(broader), [named]);
    assert!(graph.edge_miss().happened());

    // A relation the read made for no field.
    let (graph, [named, _, _, _]) = document_graph();
    assert!(graph.items_of_field(named).is_empty());
    assert!(graph.edge_miss().happened());

    // A whole graph records nothing.
    let (whole, _) = document_graph();
    let whole = Graph::from_parts(whole.nodes, whole.edges);
    assert!(whole.values_of_field(Uuid::from_u128(13)).is_empty());
    assert!(!whole.edge_miss().happened());
}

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
