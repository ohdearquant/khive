//! Pure selection and layout controls for ADR-069's declared taxonomy pipeline.

use std::collections::{BTreeMap, BTreeSet};

use khive_subject::{
    layout_taxonomy, select_declarations, ExtractError, OntologySpec, RawDecl, SelectedDeclaration,
    SelectionPolicy, TaxonomyConfig,
};

fn declaration(name: &str, module: &str, doc: Option<&str>, refs: &[&str]) -> RawDecl {
    RawDecl {
        name: name.to_owned(),
        kind: "theorem".to_owned(),
        type_expr: "∀ n : Nat, n = n".to_owned(),
        refs: refs.iter().map(|name| (*name).to_owned()).collect(),
        doc: doc.map(str::to_owned),
        module: module.to_owned(),
    }
}

fn taxonomy() -> TaxonomyConfig {
    *OntologySpec::formal_math().unwrap().taxonomy()
}

fn names<'a>(selected: &'a [SelectedDeclaration<'_>]) -> Vec<&'a str> {
    selected
        .iter()
        .map(|row| row.declaration.name.as_str())
        .collect()
}

#[test]
fn formal_policy_keeps_the_declared_threshold_tooling_set_and_only_the_stated_cap() {
    let policy = SelectionPolicy::formal_math();
    assert_eq!(policy.minimum_in_degree, 3);
    assert_eq!(
        policy.excluded_disciplines,
        [
            "Tactic",
            "Util",
            "Deprecated",
            "Lean",
            "Mathport",
            "Testing",
            "Std"
        ]
        .into_iter()
        .map(str::to_owned)
        .collect::<BTreeSet<_>>()
    );
    assert_eq!(
        policy.discipline_caps,
        BTreeMap::from([("CategoryTheory".to_owned(), 3_000)])
    );

    let mut rows: Vec<_> = policy
        .excluded_disciplines
        .iter()
        .map(|discipline| {
            declaration(
                discipline,
                &format!("Mathlib.{discipline}.Core"),
                Some("Documented tooling"),
                &[],
            )
        })
        .collect();
    rows.push(declaration(
        "lowercase",
        "Mathlib.tactic.Core",
        Some("Exact distinct label"),
        &[],
    ));
    rows.push(declaration(
        "Mathlib.Tactic.Name",
        "Mathlib.Algebra.Core",
        Some("Module is authoritative"),
        &[],
    ));
    let selected = select_declarations(&rows, &taxonomy(), &policy).unwrap();
    assert_eq!(names(&selected), vec!["lowercase", "Mathlib.Tactic.Name"]);
    assert_eq!(selected[0].discipline, "tactic");
    assert_eq!(selected[1].discipline, "Algebra");
}

#[test]
fn selection_counts_distinct_full_corpus_sources_before_filtering_and_keeps_docs_exact() {
    let rows = vec![
        declaration(
            "documented",
            "Mathlib.Analysis.Calculus",
            Some("  Résumé λ\n"),
            &["hub", "hub", "low", "outside"],
        ),
        declaration("hub", "Mathlib.Algebra.Group", None, &["hub", "low"]),
        declaration("low", "Mathlib.Algebra.Group", None, &["hub"]),
        declaration("empty-doc", "Mathlib.Analysis.Calculus", Some(""), &[]),
        declaration(
            "blank-doc",
            "Mathlib.Analysis.Calculus",
            Some(" \t\n\u{2003}"),
            &[],
        ),
        declaration(
            "tool",
            "Mathlib.Tactic.Basic",
            Some("Excluded even with docs"),
            &["hub", "hub"],
        ),
    ];
    let original = rows.clone();
    let policy = SelectionPolicy::formal_math();
    let selected = select_declarations(&rows, &taxonomy(), &policy).unwrap();
    assert_eq!(selected.len(), 2);
    assert_eq!(names(&selected), vec!["documented", "hub"]);
    assert_eq!(selected[0].in_degree, 0);
    assert_eq!(
        selected[1].in_degree, 3,
        "documented, low and tool each count once; hub's self-reference does not"
    );
    assert_eq!(selected[0].declaration.doc.as_deref(), Some("  Résumé λ\n"));
    assert!(std::ptr::eq(selected[0].declaration, &rows[0]));
    assert!(std::ptr::eq(selected[1].declaration, &rows[1]));
    assert_eq!(
        rows, original,
        "selection must neither enrich nor rewrite source evidence"
    );

    let mut lower = policy.clone();
    lower.minimum_in_degree = 2;
    let selected = select_declarations(&rows, &taxonomy(), &lower).unwrap();
    assert_eq!(names(&selected), vec!["documented", "hub", "low"]);
    assert_eq!(selected[2].in_degree, 2);
    let without_tool = &rows[..5];
    assert_eq!(
        names(&select_declarations(without_tool, &taxonomy(), &policy).unwrap()),
        vec!["documented"]
    );
    let mut higher = policy;
    higher.minimum_in_degree = 4;
    assert_eq!(
        names(&select_declarations(&rows, &taxonomy(), &higher).unwrap()),
        vec!["documented"]
    );
}

#[test]
fn caps_rank_by_degree_then_exact_name_and_return_survivors_in_input_order() {
    let rows = vec![
        declaration("A", "Mathlib.Algebra.Group", Some("A"), &[]),
        declaration("Z", "Mathlib.Algebra.Group", Some("Z"), &[]),
        declaration("B", "Mathlib.Algebra.Group", Some("B"), &[]),
        declaration("other-1", "Mathlib.Order.Lattice", Some("Other"), &[]),
        declaration("other-2", "Mathlib.Order.Lattice", Some("Other"), &[]),
        declaration("r1", "Mathlib.Tactic.Core", None, &["A", "Z", "B"]),
        declaration("r2", "Mathlib.Tactic.Core", None, &["A", "Z", "B"]),
        declaration("r3", "Mathlib.Tactic.Core", None, &["A", "Z", "B"]),
        declaration("r4", "Mathlib.Tactic.Core", None, &["Z"]),
    ];
    let mut policy = SelectionPolicy::formal_math();
    policy.discipline_caps = BTreeMap::from([("Algebra".to_owned(), 2)]);
    let selected = select_declarations(&rows, &taxonomy(), &policy).unwrap();
    assert_eq!(names(&selected), vec!["A", "Z", "other-1", "other-2"]);
    assert_eq!(
        selected.iter().map(|row| row.in_degree).collect::<Vec<_>>(),
        vec![3, 4, 0, 0]
    );
    assert!(
        !names(&selected).contains(&"B"),
        "A wins the exact-name tie for the second place"
    );
    policy.discipline_caps.insert("Algebra".to_owned(), 0);
    assert_eq!(
        names(&select_declarations(&rows, &taxonomy(), &policy).unwrap()),
        vec!["other-1", "other-2"]
    );
    policy.discipline_caps.clear();
    assert_eq!(
        select_declarations(&rows, &taxonomy(), &policy)
            .unwrap()
            .len(),
        5
    );
}

#[test]
fn labels_are_exact_module_segments_and_missing_segments_are_not_invented() {
    let rows = vec![
        declaration(
            "geometry-name",
            "Mathlib.Algebra.Group.Basic",
            Some("Doc"),
            &[],
        ),
        declaration("short", "Mathlib.Topology", Some("Doc"), &[]),
        declaration("empty-sub", "Mathlib.Geometry..Basic", Some("Doc"), &[]),
        declaration("missing-discipline", "Mathlib", Some("Doc"), &[]),
        declaration("empty-discipline", "Mathlib..Group", Some("Doc"), &[]),
        declaration("no-doc", "Mathlib.Order.Lattice", None, &[]),
    ];
    let selected =
        select_declarations(&rows, &taxonomy(), &SelectionPolicy::formal_math()).unwrap();
    assert_eq!(
        names(&selected),
        vec!["geometry-name", "short", "empty-sub"]
    );
    assert_eq!(
        selected
            .iter()
            .map(|row| (row.discipline, row.subdiscipline))
            .collect::<Vec<_>>(),
        vec![
            ("Algebra", Some("Group")),
            ("Topology", None),
            ("Geometry", None)
        ]
    );

    let mut zero = SelectionPolicy::formal_math();
    zero.minimum_in_degree = 0;
    assert_eq!(
        names(&select_declarations(&rows, &taxonomy(), &zero).unwrap()),
        vec!["geometry-name", "short", "empty-sub", "no-doc"]
    );
    let custom = [declaration(
        "unrelated-name",
        "Measure:ignored:σAlgebra",
        Some("Doc"),
        &[],
    )];
    let config = TaxonomyConfig {
        separator: ':',
        discipline_segment: 0,
        subdiscipline_segment: 2,
    };
    let selected = select_declarations(&custom, &config, &zero).unwrap();
    assert_eq!(selected[0].discipline, "Measure");
    assert_eq!(selected[0].subdiscipline, Some("σAlgebra"));
}

#[test]
fn malformed_corpus_names_refuse_before_even_excluded_records_are_filtered() {
    let rows = vec![
        declaration("held", "Mathlib.Algebra.Group", Some("Doc"), &[]),
        declaration("", "Mathlib.Tactic.Core", None, &[]),
    ];
    assert!(matches!(
        select_declarations(&rows, &taxonomy(), &SelectionPolicy::formal_math()),
        Err(ExtractError::EmptyName { record: 2 })
    ));
    let mut duplicate = rows;
    duplicate[1].name = "held".to_owned();
    assert!(
        matches!(select_declarations(&duplicate, &taxonomy(), &SelectionPolicy::formal_math()),
        Err(ExtractError::DuplicateName { ref name, first_record: 1, duplicate_record: 2 }) if name == "held")
    );
}

#[test]
fn affinity_counts_only_distinct_selected_cross_discipline_reference_pairs() {
    let rows = vec![
        declaration(
            "A1",
            "Mathlib.Algebra.Group",
            Some("A1"),
            &["B1", "B1", "B2", "A2", "A1", "missing", "dropped"],
        ),
        declaration("A2", "Mathlib.Algebra.Ring", Some("A2"), &[]),
        declaration(
            "B1",
            "Mathlib.Topology.Basic",
            Some("B1"),
            &["A2", "B1", "B2"],
        ),
        declaration("B2", "Mathlib.Topology.Basic", Some("B2"), &[]),
        declaration("dropped", "Mathlib.Topology.Basic", None, &["A1"]),
        declaration("tool", "Mathlib.Tactic.Core", Some("Not laid out"), &["B1"]),
    ];
    let selected =
        select_declarations(&rows, &taxonomy(), &SelectionPolicy::formal_math()).unwrap();
    assert_eq!(names(&selected), vec!["A1", "A2", "B1", "B2"]);
    let layout = layout_taxonomy(&selected);
    assert_eq!(layout.positions.len(), 4);
    assert_eq!(
        layout
            .discipline_centroids
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        vec!["Algebra", "Topology"]
    );
    assert_eq!(
        layout.affinity("Algebra", "Topology"),
        3,
        "A1→B1, A1→B2 and B1→A2"
    );
    assert_eq!(layout.affinity("Topology", "Algebra"), 3);
    for (left, right) in [
        ("Algebra", "Algebra"),
        ("Topology", "Topology"),
        ("Algebra", "missing"),
        ("Tactic", "Topology"),
    ] {
        assert_eq!(layout.affinity(left, right), 0, "{left}/{right}");
    }
    assert!(!layout.positions.contains_key("dropped"));
    assert!(!layout.positions.contains_key("tool"));

    let mut without_noise = rows.clone();
    without_noise[0].refs = ["B1", "B2", "A2", "dropped"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    without_noise[2].refs = ["A2", "B2"].into_iter().map(str::to_owned).collect();
    let cleaned =
        select_declarations(&without_noise, &taxonomy(), &SelectionPolicy::formal_math()).unwrap();
    assert_eq!(
        layout_taxonomy(&cleaned),
        layout,
        "duplicate, self and out-of-corpus references have no layout effect"
    );
}

fn clusters(left: usize, right: usize) -> Vec<RawDecl> {
    let mut rows = Vec::new();
    for (discipline, size) in [("Algebra", left), ("Topology", right)] {
        for index in 0..size {
            rows.push(declaration(
                &format!("{discipline}.{index}"),
                &format!("Mathlib.{discipline}.Section{}", index % 2),
                Some("A declared result"),
                &[],
            ));
        }
    }
    rows
}

fn squared_distance(left: [f64; 2], right: [f64; 2]) -> f64 {
    (left[0] - right[0]).powi(2) + (left[1] - right[1]).powi(2)
}

#[test]
fn balanced_and_uneven_clusters_are_deterministic_bounded_and_near_their_own_centroid() {
    for (left, right) in [(4, 4), (2, 9)] {
        let rows = clusters(left, right);
        let selected =
            select_declarations(&rows, &taxonomy(), &SelectionPolicy::formal_math()).unwrap();
        let layout = layout_taxonomy(&selected);
        assert_eq!(layout.positions.len(), left + right);
        assert_eq!(layout.discipline_centroids.len(), 2);
        assert_eq!(layout_taxonomy(&selected), layout);
        for point in layout
            .positions
            .values()
            .chain(layout.discipline_centroids.values())
        {
            assert!(
                point
                    .iter()
                    .all(|coordinate| coordinate.is_finite()
                        && (-100.0..=100.0).contains(coordinate)),
                "{point:?}"
            );
        }
        for member in &selected {
            let point = layout.positions[&member.declaration.name];
            let own = layout.discipline_centroids[member.discipline];
            let other = layout.discipline_centroids[if member.discipline == "Algebra" {
                "Topology"
            } else {
                "Algebra"
            }];
            assert!(
                squared_distance(point, own) < squared_distance(point, other),
                "{} is closer to the other discipline in {left}/{right}: {point:?}",
                member.declaration.name
            );
        }
        let before_metric = layout.clone();
        let score = layout
            .silhouette(&selected, selected.len())
            .expect("two non-singleton clusters");
        assert!(
            score.is_finite() && score > 0.0 && score <= 1.0,
            "{left}/{right}: {score}"
        );
        assert_eq!(
            layout, before_metric,
            "optional legibility measurement must not alter layout"
        );
        let mut permuted = rows.clone();
        permuted.reverse();
        let reordered =
            select_declarations(&permuted, &taxonomy(), &SelectionPolicy::formal_math()).unwrap();
        assert_eq!(
            layout_taxonomy(&reordered),
            layout,
            "source order must not choose a different orientation or tie order"
        );
    }
}

#[test]
fn empty_singleton_and_optional_metric_boundaries_are_explicit() {
    let policy = SelectionPolicy::formal_math();
    let empty = select_declarations(&[], &taxonomy(), &policy).unwrap();
    let layout = layout_taxonomy(&empty);
    assert!(layout.positions.is_empty());
    assert!(layout.discipline_centroids.is_empty());
    assert_eq!(layout.affinity("Algebra", "Topology"), 0);
    assert_eq!(layout.silhouette(&empty, 100), None);

    let single = clusters(1, 0);
    let selected = select_declarations(&single, &taxonomy(), &policy).unwrap();
    let layout = layout_taxonomy(&selected);
    assert_eq!(
        layout.positions,
        BTreeMap::from([("Algebra.0".to_owned(), [0.0, 0.0])])
    );
    assert_eq!(
        layout.discipline_centroids,
        BTreeMap::from([("Algebra".to_owned(), [0.0, 0.0])])
    );
    assert_eq!(layout.silhouette(&selected, 1), None);

    let two = clusters(1, 1);
    let selected = select_declarations(&two, &taxonomy(), &policy).unwrap();
    let layout = layout_taxonomy(&selected);
    assert_eq!(layout.silhouette(&selected, 0), None);
    assert_eq!(layout.silhouette(&selected, 1), Some(0.0));
    assert_eq!(layout.silhouette(&selected, 2), Some(0.0));
    assert_eq!(layout.silhouette(&selected, 100), Some(0.0));
}

#[test]
fn measured_affinity_brings_the_connected_disciplines_closer() {
    let mut rows = vec![
        declaration("A", "Mathlib.Algebra.Core", Some("Algebra"), &[]),
        declaration("B", "Mathlib.Analysis.Core", Some("Analysis"), &[]),
        declaration("C", "Mathlib.Topology.Core", Some("Topology"), &[]),
    ];
    let policy = SelectionPolicy::formal_math();
    let distances = |rows: &[RawDecl]| {
        let selected = select_declarations(rows, &taxonomy(), &policy).unwrap();
        let layout = layout_taxonomy(&selected);
        let a = layout.discipline_centroids["Algebra"];
        let b = layout.discipline_centroids["Analysis"];
        let c = layout.discipline_centroids["Topology"];
        [
            squared_distance(a, b),
            squared_distance(a, c),
            squared_distance(b, c),
        ]
    };
    let equal = distances(&rows);
    assert!((equal[0] - equal[1]).abs() < 1e-4, "{equal:?}");
    assert!((equal[0] - equal[2]).abs() < 1e-4, "{equal:?}");

    rows[0].refs.push("B".into());
    let connected = distances(&rows);
    assert!(connected[0] < connected[1], "{connected:?}");
    assert!(connected[0] < connected[2], "{connected:?}");
}
