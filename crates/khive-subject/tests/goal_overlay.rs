use std::io::Cursor;

use khive_subject::{
    overlay_goals, ExtractError, Extractor, FormalExtractor, GoalOverlayError, GoalReferenceStatus,
    LeanJsonlScanner, OntologySpec, RawDecl, Scanner, TerritoryAnchor,
};
use khive_types::EntityKind;

fn goal(name: &str, refs: &[&str]) -> RawDecl {
    RawDecl {
        name: name.into(),
        kind: "goal".into(),
        type_expr: "x = x".into(),
        refs: refs.iter().map(|name| (*name).into()).collect(),
        doc: None,
        module: "".into(),
    }
}

fn anchor(name: &str, position: Option<[f64; 2]>) -> TerritoryAnchor {
    TerritoryAnchor {
        namespace: "mathlib".into(),
        name: name.into(),
        kind: EntityKind::Concept,
        entity_type: "theorem".into(),
        position,
    }
}

#[test]
fn scanner_goals_are_separate_from_declaration_extraction_and_retain_source_text() {
    let source = r#"{"name":"Goal.λ","kind":"proof_goal","type":"  ∀ x, x = x\n","refs":["Mathlib.A"],"doc":" exact source\n","module":"Unsorry.Basic"}
"#;
    let goals = LeanJsonlScanner.scan(Cursor::new(source)).unwrap();
    let before = goals.clone();
    let territory = vec![anchor("Mathlib.A", Some([123.0, -456.0]))];
    let placements = overlay_goals(&goals, "mathlib", &territory).unwrap();
    assert_eq!(placements.len(), 1);
    assert!(std::ptr::eq(placements[0].goal, &goals[0]));
    assert_eq!(placements[0].goal.type_expr, "  ∀ x, x = x\n");
    assert_eq!(placements[0].goal.doc.as_deref(), Some(" exact source\n"));
    assert_eq!(placements[0].position, Some([123.0, -456.0]));
    assert_eq!(goals, before);
    assert!(matches!(
        FormalExtractor.extract(&goals, &OntologySpec::formal_math().unwrap()),
        Err(ExtractError::Kind { .. })
    ));
}

#[test]
fn one_and_two_anchors_use_stored_coordinates_and_preserve_every_goal() {
    let goals = vec![
        goal("single", &["A"]),
        goal("pair", &["B", "A"]),
        goal("unplaced", &[]),
    ];
    let territory = vec![
        anchor("A", Some([400.0, -40.0])),
        anchor("B", Some([600.0, 80.0])),
    ];
    let before = territory.clone();
    let placements = overlay_goals(&goals, "mathlib", &territory).unwrap();
    assert_eq!(placements.len(), 3);
    assert_eq!(placements[0].position, Some([400.0, -40.0]));
    assert_eq!(placements[1].position, Some([500.0, 20.0]));
    assert_eq!(placements[2].position, None);
    assert!(placements[2].references.is_empty());
    for (placement, original) in placements.iter().zip(&goals) {
        assert!(std::ptr::eq(placement.goal, original));
        assert_eq!(placement.territory_namespace, "mathlib");
    }
    assert_eq!(
        territory, before,
        "overlay never writes territory coordinates"
    );
}

#[test]
fn duplicate_references_have_one_vote_and_anchor_order_is_deterministic() {
    let goals = vec![goal("G", &["Z", "A", "A", "unknown", "Z"])];
    let territory = vec![
        anchor("Z", Some([8.0, 24.0])),
        anchor("A", Some([0.0, 8.0])),
    ];
    let before = goals.clone();
    let first = overlay_goals(&goals, "mathlib", &territory).unwrap();
    assert_eq!(first[0].position, Some([4.0, 16.0]));
    assert_eq!(
        first[0]
            .references
            .iter()
            .map(|reference| reference.name.as_str())
            .collect::<Vec<_>>(),
        ["A", "Z", "unknown"]
    );
    assert_eq!(first[0].references[2].status, GoalReferenceStatus::Unknown);
    let mut reordered = territory.clone();
    reordered.reverse();
    assert_eq!(first, overlay_goals(&goals, "mathlib", &reordered).unwrap());
    let reordered_goals = vec![goal("G", &["unknown", "A", "Z"])];
    let second = overlay_goals(&reordered_goals, "mathlib", &reordered).unwrap();
    assert_eq!(first[0].position, second[0].position);
    assert_eq!(first[0].references, second[0].references);
    assert_eq!(
        goals, before,
        "original repeated references remain source evidence"
    );
}

#[test]
fn anchors_require_exact_case_namespace_and_name_without_fallback() {
    let goals = vec![goal("A", &["A", "a", "Mathlib.A", "prefix"])];
    let mut foreign = anchor("A", Some([9_999.0, 9_999.0]));
    foreign.namespace = "Mathlib".into();
    let mut foreign_prefix = anchor("prefix", Some([8_888.0, 8_888.0]));
    foreign_prefix.namespace = "elsewhere".into();
    let territory = vec![
        foreign,
        anchor("A", Some([10.0, 20.0])),
        anchor("prefix.suffix", Some([300.0, 400.0])),
        foreign_prefix,
    ];
    let placements = overlay_goals(&goals, "mathlib", &territory).unwrap();
    assert_eq!(placements[0].position, Some([10.0, 20.0]));
    assert_eq!(placements[0].references[0].name, "A");
    assert_eq!(
        placements[0].references[0].status,
        GoalReferenceStatus::Anchored
    );
    assert!(placements[0].references[1..]
        .iter()
        .all(|r| r.status == GoalReferenceStatus::Unknown));
    let foreign = overlay_goals(&goals, "Mathlib", &territory).unwrap();
    assert_eq!(foreign[0].position, Some([9_999.0, 9_999.0]));
    let absent = overlay_goals(&goals, "missing", &territory).unwrap();
    assert_eq!(absent[0].position, None);
    assert_eq!(absent[0].references.len(), 4);
}

#[test]
fn missing_and_nonfinite_positions_preserve_relations_without_inventing_geometry() {
    let territory = vec![
        anchor("A", None),
        anchor("B", Some([f64::NAN, 7.0])),
        anchor("C", Some([8.0, f64::INFINITY])),
        anchor("D", Some([f64::NEG_INFINITY, 9.0])),
        anchor("E", Some([32.0, 64.0])),
    ];
    let goals = vec![
        goal("unplaced", &["A", "B", "C", "D", "unknown"]),
        goal("placed", &["A", "B", "C", "D", "E", "unknown"]),
    ];
    let placements = overlay_goals(&goals, "mathlib", &territory).unwrap();
    assert_eq!(placements.len(), 2);
    assert_eq!(placements[0].position, None);
    assert_eq!(placements[1].position, Some([32.0, 64.0]));
    assert_eq!(
        placements[0]
            .references
            .iter()
            .map(|r| r.status)
            .collect::<Vec<_>>(),
        [
            GoalReferenceStatus::MissingPosition,
            GoalReferenceStatus::NonFinitePosition,
            GoalReferenceStatus::NonFinitePosition,
            GoalReferenceStatus::NonFinitePosition,
            GoalReferenceStatus::Unknown,
        ]
    );
    assert_eq!(placements[1].references.len(), 6);
    assert!(territory[1].position.unwrap()[0].is_nan());
}

#[test]
fn actual_formal_endpoint_rules_accept_four_types_and_refuse_other_pairs() {
    let goals = vec![goal("G", &["A"])];
    for entity_type in ["theorem", "definition", "structure", "axiom"] {
        let mut target = anchor("A", Some([4.0, 8.0]));
        target.entity_type = entity_type.into();
        assert_eq!(
            overlay_goals(&goals, "mathlib", &[target]).unwrap()[0].position,
            Some([4.0, 8.0])
        );
    }
    for (kind, entity_type) in [
        (EntityKind::Concept, "instance"),
        (EntityKind::Concept, "goal"),
        (EntityKind::Concept, "THEOREM"),
        (EntityKind::Artifact, "theorem"),
    ] {
        let mut target = anchor("A", None);
        target.kind = kind;
        target.entity_type = entity_type.into();
        assert!(matches!(
            overlay_goals(&goals, "mathlib", &[target]),
            Err(GoalOverlayError::ForbiddenTarget { goal, target, .. }) if goal == "G" && target == "A"
        ));
    }
}

#[test]
fn malformed_or_ambiguous_inputs_refuse_without_a_partial_plan() {
    let goals = vec![goal("G", &["A"])];
    let territory = vec![anchor("A", Some([1.0, 2.0])), anchor("A", Some([3.0, 4.0]))];
    assert!(
        matches!(overlay_goals(&goals, "mathlib", &territory), Err(GoalOverlayError::DuplicateTerritoryName { name }) if name == "A")
    );
    assert!(matches!(
        overlay_goals(&goals, " ", &[]),
        Err(GoalOverlayError::BlankTerritoryNamespace)
    ));
    assert!(matches!(
        overlay_goals(&[goal(" ", &[])], "mathlib", &[]),
        Err(GoalOverlayError::BlankGoalName)
    ));
    assert!(matches!(
        overlay_goals(&[goal("G", &[]), goal("G", &[])], "mathlib", &[]),
        Err(GoalOverlayError::Source(ExtractError::DuplicateName { .. }))
    ));
    let mut declarations = vec![goal("valid", &[]), goal("not-goal", &[])];
    declarations[1].kind = "theorem".into();
    assert!(
        matches!(overlay_goals(&declarations, "mathlib", &[]), Err(GoalOverlayError::NotGoal { name, .. }) if name == "not-goal")
    );
    assert!(matches!(
        overlay_goals(&goals, "mathlib", &[anchor(" ", None)]),
        Err(GoalOverlayError::BlankTerritoryName)
    ));
    let mut foreign_duplicate = territory;
    for row in &mut foreign_duplicate {
        row.namespace = "foreign".into();
    }
    assert_eq!(
        overlay_goals(&goals, "mathlib", &foreign_duplicate).unwrap()[0].position,
        None
    );
}

#[test]
fn finite_extreme_coordinates_do_not_overflow_or_change_the_frame() {
    let goals = vec![goal("G", &["A", "B"])];
    let territory = vec![
        anchor("A", Some([f64::MAX, -f64::MAX])),
        anchor("B", Some([f64::MAX, f64::MAX])),
    ];
    let position = overlay_goals(&goals, "mathlib", &territory).unwrap()[0]
        .position
        .unwrap();
    assert_eq!(position, [f64::MAX, 0.0]);
    assert!(position.iter().all(|axis| axis.is_finite()));
    let subnormal = f64::from_bits(1);
    let one = vec![goal("G", &["A"])];
    assert_eq!(
        overlay_goals(
            &one,
            "mathlib",
            &[anchor("A", Some([subnormal, -subnormal]))]
        )
        .unwrap()[0]
            .position,
        Some([subnormal, -subnormal])
    );
}
