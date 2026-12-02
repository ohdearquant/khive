use super::*;

fn ordered_cases() -> [(f64, u128, u128); 12] {
    [
        (f64::INFINITY, 90, 1),
        (0.5 + 2.0_f64.powi(-40), 80, 1),
        (0.5, 70, 1),
        (0.25, 60, 9),
        (0.25, 61, 2),
        (0.25, 61, 3),
        (0.0, 50, 1),
        (-0.0, 1, 1),
        (f64::NEG_INFINITY, 40, 1),
        (f64::from_bits(0xfff8_0000_0000_0001), 0, 1),
        (f64::from_bits(0x7ff8_0000_0000_0002), 2, 2),
        (f64::from_bits(0x7ff8_0000_0000_0001), 2, 3),
    ]
}

fn candidate(
    weight: f64,
    node: u128,
    edge: u128,
    created_at: i64,
    direction: &'static str,
) -> NeighborCandidate {
    NeighborCandidate {
        id: Uuid::from_u128(node),
        edge_id: Uuid::from_u128(edge),
        relation: EdgeRelation::Extends,
        weight,
        direction,
        created_at,
        is_note: false,
    }
}

fn hop2_order(a: &(Uuid, NeighborCandidate), b: &(Uuid, NeighborCandidate)) -> std::cmp::Ordering {
    compare_hop2_neighbors(a.0, &a.1, b.0, &b.1)
}

#[test]
fn context_neighbors_order_raw_weights_and_node_edge_ties() {
    let expected: Vec<_> = ordered_cases()
        .into_iter()
        .map(|(weight, node, edge)| candidate(weight, node, edge, 0, "outgoing"))
        .collect();
    let keys = |items: &[NeighborCandidate]| {
        items
            .iter()
            .map(|c| (c.weight.to_bits(), c.id, c.edge_id, c.direction.to_string()))
            .collect::<Vec<_>>()
    };
    for rotation in 0..expected.len() {
        let mut actual = expected.clone();
        actual.rotate_left(rotation);
        actual.reverse();
        assert_eq!(
            compare_context_neighbors(&expected[9], &expected[0]),
            std::cmp::Ordering::Greater
        );
        actual.sort_by(compare_context_neighbors);
        assert_eq!(keys(&actual), keys(&expected), "rotation {rotation}");
    }
}

#[test]
fn hop2_neighbors_order_raw_weights_and_node_parent_ties() {
    let expected: Vec<_> = ordered_cases()
        .into_iter()
        .map(|(weight, node, parent)| {
            (
                Uuid::from_u128(parent),
                candidate(weight, node, 0, 0, "incoming"),
            )
        })
        .collect();
    let keys = |items: &[(Uuid, NeighborCandidate)]| {
        items
            .iter()
            .map(|item| (item.0, item.1.id, item.1.weight.to_bits()))
            .collect::<Vec<_>>()
    };
    for rotation in 0..expected.len() {
        let mut actual = expected.clone();
        actual.rotate_left(rotation);
        actual.reverse();
        assert_eq!(
            hop2_order(&expected[9], &expected[0]),
            std::cmp::Ordering::Greater
        );
        actual.sort_by(hop2_order);
        assert_eq!(keys(&actual), keys(&expected), "rotation {rotation}");
    }
}

#[test]
fn equal_weights_order_newest_first_then_by_uuid() {
    // Dates break a weight tie before the node UUID, a date tie still falls to the
    // node UUID, and a higher weight outranks any date.
    let expected = vec![
        candidate(0.9, 50, 1, 100, "outgoing"),
        candidate(0.5, 90, 1, 300, "outgoing"),
        candidate(0.5, 10, 1, 200, "outgoing"),
        candidate(0.5, 20, 1, 200, "outgoing"),
        candidate(0.5, 5, 1, 100, "outgoing"),
        candidate(0.4, 1, 1, 900, "outgoing"),
    ];
    let keys = |items: &[NeighborCandidate]| {
        items
            .iter()
            .map(|c| (c.id, c.created_at))
            .collect::<Vec<_>>()
    };
    for rotation in 0..expected.len() {
        let mut actual = expected.clone();
        actual.rotate_left(rotation);
        actual.reverse();
        actual.sort_by(compare_context_neighbors);
        assert_eq!(keys(&actual), keys(&expected), "rotation {rotation}");
    }

    let expected = vec![
        (Uuid::from_u128(1), candidate(0.5, 30, 0, 200, "incoming")),
        (Uuid::from_u128(2), candidate(0.5, 30, 0, 200, "incoming")),
        (Uuid::from_u128(0), candidate(0.5, 70, 0, 100, "incoming")),
    ];
    let keys = |items: &[(Uuid, NeighborCandidate)]| {
        items
            .iter()
            .map(|item| (item.0, item.1.id))
            .collect::<Vec<_>>()
    };
    for rotation in 0..expected.len() {
        let mut actual = expected.clone();
        actual.rotate_left(rotation);
        actual.reverse();
        actual.sort_by(hop2_order);
        assert_eq!(keys(&actual), keys(&expected), "rotation {rotation}");
    }
}

#[test]
fn context_equal_keys_preserve_direction_order_and_nan_payloads() {
    for weights in [
        [0.5; 3],
        [
            f64::from_bits(0xfff8_0000_0000_0001),
            f64::NAN,
            f64::from_bits(0x7ff8_0000_0000_0002),
        ],
    ] {
        let mut actual: Vec<_> = weights
            .into_iter()
            .zip(["incoming", "outgoing", "both"])
            .map(|(weight, direction)| candidate(weight, 4, 5, 7, direction))
            .collect();
        let expected: Vec<_> = actual
            .iter()
            .map(|c| (c.weight.to_bits(), c.direction))
            .collect();
        assert_eq!(
            compare_context_neighbors(&actual[0], &actual[1]),
            std::cmp::Ordering::Equal
        );
        actual.sort_by(compare_context_neighbors);
        assert_eq!(
            actual
                .iter()
                .map(|c| (c.weight.to_bits(), c.direction))
                .collect::<Vec<_>>(),
            expected
        );
    }
}

#[test]
fn hop2_equal_keys_preserve_relation_direction_order_and_nan_payloads() {
    for weights in [
        [0.5; 3],
        [
            f64::from_bits(0xfff8_0000_0000_0001),
            f64::NAN,
            f64::from_bits(0x7ff8_0000_0000_0002),
        ],
    ] {
        let mut actual: Vec<_> = weights
            .into_iter()
            .zip([
                (EdgeRelation::Extends, "incoming"),
                (EdgeRelation::Contains, "outgoing"),
                (EdgeRelation::CompetesWith, "both"),
            ])
            .map(|(weight, (relation, direction))| {
                let mut c = candidate(weight, 5, 0, 7, direction);
                c.relation = relation;
                (Uuid::from_u128(4), c)
            })
            .collect();
        let expected: Vec<_> = actual
            .iter()
            .map(|item| (item.1.relation, item.1.weight.to_bits(), item.1.direction))
            .collect();
        assert_eq!(
            hop2_order(&actual[0], &actual[1]),
            std::cmp::Ordering::Equal
        );
        actual.sort_by(hop2_order);
        assert_eq!(
            actual
                .iter()
                .map(|item| (item.1.relation, item.1.weight.to_bits(), item.1.direction))
                .collect::<Vec<_>>(),
            expected
        );
    }
}
