use std::collections::{BTreeSet, HashMap};

/// Return cyclic strongly connected components, including singleton self-loops.
///
/// Identities are opaque, exact strings; names and edge metadata do not participate.
/// Members and components are lexicographically ordered. Duplicate edges do not
/// duplicate members. The iterative Tarjan pass visits each vertex and edge once
/// after indexing; deterministic identity/output sorting is separate from the pass.
/// This shares the code-audit traversal without recursive stack growth.
pub fn cyclic_components(edges: &[(&str, &str)]) -> Vec<Vec<String>> {
    let nodes: Vec<_> = edges
        .iter()
        .flat_map(|&(source, target)| [source, target])
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let ids: HashMap<_, _> = nodes.iter().enumerate().map(|(i, &id)| (id, i)).collect();
    let mut adjacency = vec![Vec::new(); nodes.len()];
    let mut self_loop = vec![false; nodes.len()];
    for &(source, target) in edges {
        let source = ids[source];
        let target = ids[target];
        adjacency[source].push(target);
        self_loop[source] |= source == target;
    }
    let mut index_counter = 0;
    let mut stack = Vec::new();
    let mut on_stack = vec![false; nodes.len()];
    let mut indices = vec![None; nodes.len()];
    let mut lowlink = vec![0; nodes.len()];
    let mut result = Vec::new();
    for start in 0..nodes.len() {
        if indices[start].is_some() {
            continue;
        }
        let mut work = vec![(start, 0)];
        while let Some((node, child_idx)) = work.pop() {
            if child_idx == 0 {
                indices[node] = Some(index_counter);
                lowlink[node] = index_counter;
                index_counter += 1;
                stack.push(node);
                on_stack[node] = true;
            }
            if let Some(&next) = adjacency[node].get(child_idx) {
                work.push((node, child_idx + 1));
                match indices[next] {
                    None => work.push((next, 0)),
                    Some(next_idx) if on_stack[next] => {
                        lowlink[node] = lowlink[node].min(next_idx);
                    }
                    Some(_) => {}
                }
                continue;
            }
            if let Some(&(parent, _)) = work.last() {
                lowlink[parent] = lowlink[parent].min(lowlink[node]);
            }
            if Some(lowlink[node]) == indices[node] {
                let mut members = Vec::new();
                loop {
                    let member = stack.pop().expect("Tarjan root remains on its stack");
                    on_stack[member] = false;
                    members.push(nodes[member].to_owned());
                    if member == node {
                        break;
                    }
                }
                if members.len() > 1 || self_loop[node] {
                    members.sort();
                    result.push(members);
                }
            }
        }
    }
    result.sort();
    result
}

#[cfg(test)]
#[path = "components_tests.rs"]
mod tests;
