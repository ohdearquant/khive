use super::cyclic_components;

#[test]
fn cyclic_components_preserve_exact_identity_and_ignore_edge_order_duplicates() {
    let edges = [
        ("a", "b"),
        ("b", "c"),
        ("c", "a"),
        ("d", "d"),
        ("a", "b"),
        ("c", "d"),
        ("e", "f"),
        ("same name:1", "same name:2"),
    ];
    let expected = vec![vec!["a", "b", "c"], vec!["d"]];
    assert_eq!(cyclic_components(&edges), expected);
    assert_eq!(
        cyclic_components(&edges.into_iter().rev().collect::<Vec<_>>()),
        expected
    );
    assert!(cyclic_components(&[]).is_empty());
    assert!(cyclic_components(&[("a", "b"), ("a", "c"), ("b", "c")]).is_empty());
}

#[test]
fn cyclic_components_match_independent_reachability_for_every_three_vertex_graph() {
    for mask in 0u16..(1 << 9) {
        let names = ["a", "b", "c"];
        let mut edges = Vec::new();
        let mut reachable = [[false; 3]; 3];
        for (source, row) in reachable.iter_mut().enumerate() {
            for (target, reaches) in row.iter_mut().enumerate() {
                *reaches = mask & (1 << (source * 3 + target)) != 0;
                if *reaches {
                    edges.push((names[source], names[target]));
                }
            }
        }
        for (via, _) in names.iter().enumerate() {
            let through = reachable[via];
            for row in &mut reachable {
                let reaches_via = row[via];
                for (target, reaches) in row.iter_mut().enumerate() {
                    *reaches |= reaches_via && through[target];
                }
            }
        }
        let mut seen = [false; 3];
        let mut expected = Vec::new();
        for (source, _) in names.iter().enumerate() {
            if seen[source] || !reachable[source][source] {
                continue;
            }
            let members: Vec<_> = (0..3)
                .filter(|&target| reachable[source][target] && reachable[target][source])
                .map(|target| {
                    seen[target] = true;
                    names[target].to_owned()
                })
                .collect();
            expected.push(members);
        }
        assert_eq!(cyclic_components(&edges), expected, "edge mask {mask}");
    }
}

#[test]
fn deep_component_uses_an_explicit_stack() {
    let names: Vec<_> = (0..20_000).map(|i| format!("node-{i:05}")).collect();
    let mut edges: Vec<_> = names
        .windows(2)
        .map(|pair| (pair[0].as_str(), pair[1].as_str()))
        .collect();
    assert!(cyclic_components(&edges).is_empty());
    edges.push((names.last().unwrap().as_str(), names[0].as_str()));
    assert_eq!(cyclic_components(&edges), vec![names]);
}
