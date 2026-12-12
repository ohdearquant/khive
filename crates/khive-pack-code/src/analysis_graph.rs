use std::collections::{HashMap, HashSet};

use serde::Serialize;
use serde_json::{json, Value};

use super::snapshot::{Node, Snapshot};
use super::Analysis;
use crate::cyclic_components;

#[derive(Serialize)]
struct Coupling {
    entity_id: String,
    name: String,
    fan_in: usize,
    fan_out: usize,
}

fn degrees(nodes: &[Node], edges: &[(&str, &str)]) -> Vec<Coupling> {
    let indices: HashMap<_, _> = nodes
        .iter()
        .enumerate()
        .map(|(i, node)| (node.entity_id.as_str(), i))
        .collect();
    let mut rows: Vec<_> = nodes
        .iter()
        .map(|node| Coupling {
            entity_id: node.entity_id.clone(),
            name: node.name.clone(),
            fan_in: 0,
            fan_out: 0,
        })
        .collect();
    for &(source, target) in edges {
        rows[indices[source]].fan_out += 1;
        rows[indices[target]].fan_in += 1;
    }
    rows
}

fn rank(rows: &mut [Coupling], project: bool) {
    rows.sort_by(|a, b| {
        (b.fan_in + b.fan_out)
            .cmp(&(a.fan_in + a.fan_out))
            .then_with(|| {
                if project {
                    a.name.cmp(&b.name)
                } else {
                    std::cmp::Ordering::Equal
                }
            })
            .then_with(|| a.entity_id.cmp(&b.entity_id))
    });
}

fn module_edges(snapshot: &Snapshot) -> Vec<(&str, &str)> {
    snapshot
        .dependencies
        .iter()
        .map(|(source, target)| (source.as_str(), target.as_str()))
        .collect()
}

fn project_rows(snapshot: &Snapshot) -> Vec<Coupling> {
    let mut parents: HashMap<&str, HashSet<&str>> = HashMap::new();
    let mut eligible = HashSet::new();
    for (project, module) in &snapshot.membership {
        parents.entry(module).or_default().insert(project);
        eligible.insert(project.as_str());
    }
    let mut neighbors: HashSet<(&str, &str)> = snapshot
        .project_dependencies
        .iter()
        .map(|(source, target)| (source.as_str(), target.as_str()))
        .filter(|(source, target)| source != target)
        .collect();
    for (source, target) in &snapshot.dependencies {
        if let (Some(sources), Some(targets)) =
            (parents.get(source.as_str()), parents.get(target.as_str()))
        {
            for &source in sources {
                for &target in targets {
                    if source != target {
                        neighbors.insert((source, target));
                    }
                }
            }
        }
    }
    let mut rows = degrees(
        &snapshot.projects,
        &neighbors.into_iter().collect::<Vec<_>>(),
    );
    rows.retain(|row| eligible.contains(row.entity_id.as_str()));
    rank(&mut rows, true);
    rows
}

pub(super) fn report(snapshot: Snapshot, analysis: Analysis) -> Value {
    if let Analysis::Projects { top_n } = analysis {
        let mut rows = project_rows(&snapshot);
        rows.truncate(top_n);
        return json!({"level": "project", "rows": rows});
    }
    let edges = module_edges(&snapshot);
    if let Analysis::Cycles { limit, max_members } = analysis {
        let mut components = cyclic_components(&edges);
        components.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a[0].cmp(&b[0])));
        let nodes: HashMap<_, _> = snapshot
            .modules
            .iter()
            .map(|node| (node.entity_id.as_str(), node))
            .collect();
        let components: Vec<_> = components
            .into_iter()
            .take(limit)
            .map(|members| {
                let count = members.len();
                let members: Vec<_> = members
                    .iter()
                    .take(max_members)
                    .map(|id| nodes[id.as_str()])
                    .collect();
                json!({"member_count": count, "truncated": count > max_members, "members": members})
            })
            .collect();
        return json!({"components": components});
    }
    let mut rows = degrees(&snapshot.modules, &edges);
    let dead = rows.iter().filter(|row| row.fan_in == 0).count();
    rank(&mut rows, false);
    match analysis {
        Analysis::Modules { top_n } => {
            rows.truncate(top_n);
            json!({"level": "module", "rows": rows})
        }
        Analysis::Health { top_n } => {
            rows.truncate(top_n);
            json!({
                "entities_by_kind": snapshot.entities_by_kind,
                "edges_by_relation": snapshot.edges_by_relation,
                "coupling_outliers": rows,
                "dead_module_candidate_count": dead,
                "cyclic_component_count": cyclic_components(&edges).len(),
            })
        }
        Analysis::Projects { .. } | Analysis::Cycles { .. } => unreachable!("handled above"),
    }
}
