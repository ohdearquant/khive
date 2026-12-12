//! One bounded provenance graph for an untyped frontier.
//!
//! Roots and items are caller-provided, disjoint node identifiers. Each edge
//! connects a root or parent item to one target item. A root edge costs zero;
//! an item edge costs one. All edges are stored once, including late routes
//! and cycle-closing edges. Item paths refer only to their incoming edge IDs.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde_json::{json, Map, Value};

pub(crate) const MAX_EDGES: usize = 10_000;

// Canonicalize JSON objects recursively so insertion order does not affect edge
// equality or the deterministic order from which per-reply IDs are assigned.
fn canonical(value: Value) -> Value {
    match value {
        Value::Object(object) => {
            let sorted: BTreeMap<_, _> = object
                .into_iter()
                .map(|(key, value)| (key, canonical(value)))
                .collect();
            let mut object = Map::new();
            object.extend(sorted);
            Value::Object(object)
        }
        Value::Array(values) => Value::Array(values.into_iter().map(canonical).collect()),
        other => other,
    }
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct EdgeKey {
    source: String,
    target: String,
    provenance: String,
}

#[derive(Clone, Debug)]
struct Edge {
    source: String,
    target: String,
    cost: u8,
    provenance: Value,
}

impl Edge {
    fn key(&self) -> EdgeKey {
        EdgeKey {
            source: self.source.clone(),
            target: self.target.clone(),
            provenance: self.provenance.to_string(),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum GraphError {
    TooManyEdges { observed: usize, limit: usize },
    InvalidCost(u8),
}

#[derive(Default)]
pub(crate) struct ProvenanceGraph {
    roots: BTreeSet<String>,
    edges: BTreeMap<EdgeKey, Edge>,
}

impl ProvenanceGraph {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn add_root(&mut self, root: &str) {
        self.roots.insert(root.to_owned());
    }

    /// Add one structural edge. A duplicate costs no budget; an error leaves
    /// the graph unchanged. The caller supplies zero for roots and one for
    /// item sources and only targets items included in the final reply.
    pub(crate) fn add_edge(
        &mut self,
        source: &str,
        target: &str,
        cost: u8,
        provenance: Value,
    ) -> Result<(), GraphError> {
        if cost > 1 {
            return Err(GraphError::InvalidCost(cost));
        }
        let edge = Edge {
            source: source.to_owned(),
            target: target.to_owned(),
            cost,
            provenance: canonical(provenance),
        };
        let key = edge.key();
        if let Some(held) = self.edges.get(&key) {
            return if held.cost == cost {
                Ok(())
            } else {
                Err(GraphError::InvalidCost(cost))
            };
        }
        let observed = self.edges.len() + 1;
        if observed > MAX_EDGES {
            return Err(GraphError::TooManyEdges {
                observed,
                limit: MAX_EDGES,
            });
        }
        self.edges.insert(key, edge);
        Ok(())
    }

    /// Shortest depth after discovery; 0–1 BFS also terminates on cycles.
    fn distances(&self) -> BTreeMap<String, usize> {
        let mut outgoing: BTreeMap<&str, Vec<&Edge>> = BTreeMap::new();
        for edge in self.edges.values() {
            outgoing.entry(&edge.source).or_default().push(edge);
        }
        let mut distance = BTreeMap::new();
        let mut pending = VecDeque::new();
        for root in &self.roots {
            distance.insert(root.as_str(), 0);
            pending.push_back((root.as_str(), 0));
        }
        while let Some((current, depth)) = pending.pop_front() {
            if distance.get(current) != Some(&depth) {
                continue;
            }
            for edge in outgoing.get(current).into_iter().flatten() {
                let next = depth + usize::from(edge.cost);
                if distance
                    .get(edge.target.as_str())
                    .is_none_or(|held| next < *held)
                {
                    distance.insert(&edge.target, next);
                    if edge.cost == 0 {
                        pending.push_front((&edge.target, next));
                    } else {
                        pending.push_back((&edge.target, next));
                    }
                }
            }
        }
        distance
            .into_iter()
            .map(|(node, depth)| (node.to_owned(), depth))
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn depth(&self, node: &str) -> Option<usize> {
        self.distances().get(node).copied()
    }

    /// Compute shared graph views once after discovery; grouped copies reuse this snapshot.
    pub(crate) fn finish(&self) -> FinishedProvenance {
        let mut incoming: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut graph = Vec::with_capacity(self.edges.len());
        for (index, edge) in self.edges.values().enumerate() {
            let id = Self::edge_id(index);
            incoming
                .entry(edge.target.clone())
                .or_default()
                .push(id.clone());
            graph.push(json!({"id":id, "source":edge.source, "target":edge.target, "provenance":edge.provenance}));
        }
        FinishedProvenance {
            depths: self.distances(),
            incoming,
            graph,
        }
    }

    fn edge_id(index: usize) -> String {
        format!("edge:{:05}", index + 1)
    }

    /// IDs of this item's direct incoming edges, in deterministic graph order.
    /// Call after discovery: inserting another edge can change the numbering.
    #[cfg(test)]
    pub(crate) fn incoming(&self, item: &str) -> Vec<String> {
        self.edges
            .values()
            .enumerate()
            .filter(|(_, edge)| edge.target == item)
            .map(|(index, _)| Self::edge_id(index))
            .collect()
    }

    /// The single shared edge table. Every target should occur once among the
    /// reply's top-level items; grouped item copies are presentation only.
    /// Call after discovery, alongside `incoming`, for stable per-reply IDs.
    #[cfg(test)]
    pub(crate) fn graph(&self) -> Vec<Value> {
        self.edges
            .values()
            .enumerate()
            .map(|(index, edge)| {
                json!({"id": Self::edge_id(index), "source": edge.source, "target": edge.target, "provenance": edge.provenance})
            })
            .collect()
    }
}

pub(crate) struct FinishedProvenance {
    depths: BTreeMap<String, usize>,
    incoming: BTreeMap<String, Vec<String>>,
    graph: Vec<Value>,
}

impl FinishedProvenance {
    pub(crate) fn depth(&self, item: &str) -> Option<usize> {
        self.depths.get(item).copied()
    }
    pub(crate) fn incoming(&self, item: &str) -> &[String] {
        self.incoming
            .get(item)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }
    pub(crate) fn graph(&self) -> &[Value] {
        &self.graph
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn add(graph: &mut ProvenanceGraph, source: &str, target: &str, cost: u8, line: &str) {
        graph
            .add_edge(source, target, cost, json!({"line":line}))
            .unwrap();
    }

    #[test]
    fn late_diamond_and_cycle_keep_direct_incoming_ids_and_shortest_depths() {
        let mut graph = ProvenanceGraph::new();
        graph.add_root("root");
        add(&mut graph, "root", "a", 0, "root-a");
        add(&mut graph, "a", "b", 1, "a-b");
        add(&mut graph, "b", "c", 1, "b-c");
        assert_eq!(graph.depth("c"), Some(2));
        add(&mut graph, "root", "d", 0, "root-d");
        add(&mut graph, "d", "b", 1, "late-diamond");
        add(&mut graph, "c", "a", 1, "cycle");
        assert_eq!(graph.depth("c"), Some(2));
        assert_eq!(graph.incoming("b").len(), 2);
        assert_eq!(graph.incoming("a").len(), 2);
        assert_eq!(graph.incoming("c").len(), 1);
        assert_eq!(graph.graph().len(), 6);
        let snapshot = graph.finish();
        assert_eq!(snapshot.depth("c"), graph.depth("c"));
        assert_eq!(snapshot.incoming("b").to_vec(), graph.incoming("b"));
        assert_eq!(snapshot.graph().to_vec(), graph.graph());
        assert_eq!(
            ["a", "b", "c", "d"]
                .iter()
                .map(|item| graph.incoming(item).len())
                .sum::<usize>(),
            graph.graph().len()
        );
    }

    #[test]
    fn late_shortcut_and_an_additional_root_change_shortest_depth() {
        let mut graph = ProvenanceGraph::new();
        graph.add_root("r");
        add(&mut graph, "r", "a", 0, "a");
        add(&mut graph, "a", "b", 1, "b");
        add(&mut graph, "b", "c", 1, "c");
        assert_eq!(graph.depth("c"), Some(2));
        add(&mut graph, "r", "c", 0, "shortcut");
        assert_eq!(graph.depth("c"), Some(0));
        graph.add_root("other-root");
        add(&mut graph, "other-root", "b", 0, "other");
        assert_eq!(graph.depth("b"), Some(0));
        assert_eq!(graph.depth("unreachable"), None);
    }

    #[test]
    fn ids_and_alternative_provenance_are_deterministic_across_insertion_order() {
        let mut first = ProvenanceGraph::new();
        let mut second = ProvenanceGraph::new();
        first.add_root("r");
        second.add_root("r");
        let a = json!({"group":"g", "alternative":"a", "detail":{"x":1,"y":2}});
        let b = json!({"alternative":"b", "group":"g"});
        first.add_edge("r", "t", 0, a).unwrap();
        first.add_edge("r", "t", 0, b.clone()).unwrap();
        second.add_edge("r", "t", 0, b).unwrap();
        second
            .add_edge(
                "r",
                "t",
                0,
                json!({"detail":{"y":2,"x":1}, "alternative":"a", "group":"g"}),
            )
            .unwrap();
        assert_eq!(first.graph(), second.graph());
        assert_eq!(first.incoming("t"), second.incoming("t"));
        assert_eq!(first.incoming("t").len(), 2);
        let ids: Vec<_> = first
            .graph()
            .iter()
            .map(|edge| edge["id"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(first.incoming("t"), ids);
    }

    #[test]
    fn edge_limit_counts_unique_edges_and_refusal_does_not_mutate_graph() {
        let mut graph = ProvenanceGraph::new();
        graph.add_root("root");
        for n in 0..MAX_EDGES {
            graph
                .add_edge("root", "item", 0, json!({"line":n}))
                .unwrap();
        }
        assert!(graph.add_edge("root", "item", 0, json!({"line":0})).is_ok());
        assert_eq!(
            graph.add_edge("root", "item", 0, json!({"line":MAX_EDGES})),
            Err(GraphError::TooManyEdges {
                observed: 10_001,
                limit: 10_000
            })
        );
        assert_eq!(graph.graph().len(), MAX_EDGES);
        assert_eq!(graph.incoming("item").len(), MAX_EDGES);
        assert_eq!(
            graph.add_edge("root", "item", 2, Value::Null),
            Err(GraphError::InvalidCost(2))
        );
    }
}
