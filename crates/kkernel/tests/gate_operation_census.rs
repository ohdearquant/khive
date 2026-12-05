//! The reviewed access table must cover the complete linked production surface.
//!
//! This includes internal handlers and optional packs, not only MCP-visible
//! verbs. Dynamic/mounted names still fail closed at runtime; they cannot be
//! inferred safe from a namespace, synonym, or speech-act category.

use std::collections::{BTreeMap, BTreeSet};

use khive_runtime::pack::{PackRegistry, VerbRegistryBuilder, Visibility};
use khive_runtime::{
    classify_operation, KhiveRuntime, OperationAccess, PackMetadataRegistry, RuntimeConfig,
    CLASSIFIED_OPERATIONS, OPERATION_CLASSIFIER_VERSION,
};
// Keep kkernel's production force-link anchors, including feature-gated packs.
use kkernel as _;

fn production_registry() -> PackMetadataRegistry {
    let discovered: BTreeSet<String> = PackRegistry::discovered_names()
        .into_iter()
        .map(str::to_owned)
        .collect();
    let mut expected_packs: BTreeSet<String> =
        RuntimeConfig::built_in_packs().into_iter().collect();
    expected_packs.insert("charter".into());
    expected_packs.insert("forms".into());
    expected_packs.insert("operation".into());
    expected_packs.insert("projects".into());
    // These packs are linked by the executable but are not enabled by default;
    // the access census must cover their handlers as well as the shipping set.
    // Each is an optional feature, so it is expected only in a build that links it.
    for (name, linked) in [
        ("agent", cfg!(feature = "pack-agent")),
        ("telemetry", cfg!(feature = "pack-telemetry")),
        ("web", cfg!(feature = "pack-web")),
    ] {
        if linked {
            expected_packs.insert(name.into());
        }
    }
    if cfg!(feature = "pack-formal") {
        expected_packs.insert("formal".into());
    }
    if cfg!(feature = "pack-moodboard") {
        expected_packs.insert("moodboard".into());
    }
    assert_eq!(
        discovered, expected_packs,
        "review new production packs; do not silently narrow the census"
    );

    let packs: Vec<String> = discovered.into_iter().collect();
    let runtime = KhiveRuntime::new(RuntimeConfig {
        db_path: None,
        packs: packs.clone(),
        actor_id: None,
        brain_profile: None,
        ..RuntimeConfig::no_embeddings()
    })
    .expect("in-memory metadata runtime");
    let mut builder = VerbRegistryBuilder::new();
    PackRegistry::register_packs(&packs, runtime, &mut builder)
        .expect("register every discovered production pack");
    builder.build_metadata().expect("complete handler metadata")
}

#[test]
fn every_production_handler_has_an_explicit_reviewed_access_class() {
    let registry = production_registry();
    let handlers = registry.all_handlers_with_names();
    assert!(
        handlers
            .iter()
            .any(|(_, handler)| matches!(handler.visibility, Visibility::Subhandler)),
        "the census must include internal handlers"
    );
    let unclassified: Vec<_> = handlers
        .iter()
        .filter(|(_, handler)| classify_operation(handler.name).is_none())
        .map(|(pack, handler)| format!("{pack}: {}", handler.name))
        .collect();
    assert!(
        unclassified.is_empty(),
        "review and classify every new handler in operation.rs and \
         khive-gate/docs/api/operation-access.md (classifier {OPERATION_CLASSIFIER_VERSION}): \
         {unclassified:?}"
    );

    let actual: BTreeSet<_> = handlers.iter().map(|(_, handler)| handler.name).collect();
    assert_eq!(actual.len(), handlers.len(), "duplicate registered names");
    let reviewed_static: BTreeSet<_> = CLASSIFIED_OPERATIONS
        .iter()
        .map(|(name, _)| *name)
        .filter(|name| !matches!(*name, "authorize" | "authorize.visible"))
        .filter(|name| cfg!(feature = "pack-agent") || !name.starts_with("agent."))
        .filter(|name| cfg!(feature = "pack-telemetry") || !name.starts_with("telemetry."))
        .filter(|name| cfg!(feature = "pack-web") || !name.starts_with("web."))
        .filter(|name| cfg!(feature = "pack-moodboard") || !name.starts_with("moodboard."))
        .collect();
    assert_eq!(
        actual, reviewed_static,
        "the table must name actual handlers, including aliases and subhandlers"
    );
}

#[test]
fn reviewed_document_and_pseudo_operations_match_the_classifier() {
    let document = include_str!("../../khive-gate/docs/api/operation-access.md");
    let documented: BTreeSet<_> = document
        .lines()
        .filter_map(|line| {
            let mut cells = line.strip_prefix('|')?.split('|').map(str::trim);
            let name = cells.next()?.strip_prefix('`')?.strip_suffix('`')?;
            Some((name, cells.next()?))
        })
        .collect();
    assert!(!OPERATION_CLASSIFIER_VERSION.is_empty());
    for &(name, access) in CLASSIFIED_OPERATIONS {
        let label = match access {
            OperationAccess::Read => "Read",
            OperationAccess::Write => "Write",
        };
        assert!(
            documented.contains(&(name, label)),
            "missing reviewed table row: {name} {label}"
        );
    }
    assert_eq!(
        classify_operation("authorize"),
        Some(OperationAccess::Write)
    );
    assert_eq!(
        classify_operation("authorize.visible"),
        Some(OperationAccess::Read)
    );
    assert_eq!(
        classify_operation("brain.emit"),
        Some(OperationAccess::Write)
    );
    assert_eq!(
        classify_operation("memory.recall_embed"),
        Some(OperationAccess::Read)
    );
    for name in ["new_pack.read", "memory.recall.embed", "mounted.safe_read"] {
        assert_eq!(
            classify_operation(name),
            None,
            "unreviewed operation {name} must remain distinguishable from explicit Write"
        );
    }
}

// This is a declaration drift guard, not a claim that all handlers have had
// their effects reviewed. See ../docs/read-only-parameter-audit.md before
// updating a snapshot entry. Keep the ordinary read-only admission unchanged.
type ReadParameterSignatures = BTreeMap<String, Vec<(String, String, bool)>>;

fn declared_read_parameters(registry: &PackMetadataRegistry) -> ReadParameterSignatures {
    registry
        .all_handlers_with_names()
        .into_iter()
        .filter(|(_, handler)| classify_operation(handler.name) == Some(OperationAccess::Read))
        .map(|(_, handler)| {
            let mut parameters: Vec<_> = handler
                .params
                .iter()
                .map(|parameter| {
                    (
                        parameter.name.to_owned(),
                        parameter.param_type.to_owned(),
                        parameter.required,
                    )
                })
                .collect();
            parameters.sort();
            (handler.name.to_owned(), parameters)
        })
        .collect()
}

fn read_parameter_baseline() -> ReadParameterSignatures {
    serde_json::from_str(include_str!("fixtures/read-parameter-signatures.json"))
        .expect("source-derived read parameter signatures")
}

fn assert_read_parameters_match(
    expected: &ReadParameterSignatures,
    actual: &ReadParameterSignatures,
) {
    let names: BTreeSet<_> = expected.keys().chain(actual.keys()).collect();
    let changed: Vec<_> = names
        .into_iter()
        .filter(|name| expected.get(*name) != actual.get(*name))
        .collect();
    assert!(
        changed.is_empty(),
        "read parameter declarations changed; review their write effects and update \
         tests/fixtures/read-parameter-signatures.json with the review: {changed:?}"
    );
}

#[test]
fn read_parameter_baseline_covers_every_classified_handler() {
    let baseline = read_parameter_baseline();
    let classified: BTreeSet<_> = CLASSIFIED_OPERATIONS
        .iter()
        .filter(|(name, access)| *access == OperationAccess::Read && *name != "authorize.visible")
        .map(|(name, _)| *name)
        .collect();
    assert_eq!(
        baseline.keys().map(String::as_str).collect::<BTreeSet<_>>(),
        classified,
        "include every classified read, even optional packs and excluded assertives"
    );
    for (name, parameters) in baseline {
        let distinct: BTreeSet<_> = parameters.iter().map(|parameter| &parameter.0).collect();
        assert_eq!(
            distinct.len(),
            parameters.len(),
            "duplicate parameter: {name}"
        );
        assert!(
            parameters.windows(2).all(|pair| pair[0] < pair[1]),
            "sort parameters: {name}"
        );
    }
}

#[test]
fn every_linked_read_handler_retains_its_parameter_declarations() {
    let mut expected = read_parameter_baseline();
    // Same feature boundaries as the access census above. Known optional rows
    // stay in the file and the all-features job compares their actual metadata.
    expected.retain(|name, _| {
        (cfg!(feature = "pack-agent") || !name.starts_with("agent."))
            && (cfg!(feature = "pack-telemetry") || !name.starts_with("telemetry."))
            && (cfg!(feature = "pack-web") || !name.starts_with("web."))
            && (cfg!(feature = "pack-moodboard") || !name.starts_with("moodboard."))
    });
    let actual = declared_read_parameters(&production_registry());
    assert_read_parameters_match(&expected, &actual);
}

#[test]
fn read_parameter_guard_rejects_added_and_changed_declarations() {
    // Synthetic metadata only: never dispatch a state-changing operation.
    // Exercise the same guard as the linked-handler test with each kind of drift.
    let baseline = BTreeMap::from([(
        "session.export".to_owned(),
        vec![("format".to_owned(), "string".to_owned(), false)],
    )]);
    assert_read_parameters_match(&baseline, &baseline);
    let mut added = baseline.clone();
    added.get_mut("session.export").unwrap().push((
        "refresh".to_owned(),
        "boolean".to_owned(),
        false,
    ));
    let mut changed_type = baseline.clone();
    changed_type.get_mut("session.export").unwrap()[0].1 = "boolean".to_owned();
    let mut changed_required = baseline.clone();
    changed_required.get_mut("session.export").unwrap()[0].2 = true;
    let mut added_handler = baseline.clone();
    added_handler.insert("example.read".to_owned(), Vec::new());
    for actual in [added, changed_type, changed_required, added_handler] {
        assert!(
            std::panic::catch_unwind(|| assert_read_parameters_match(&baseline, &actual)).is_err(),
            "the guard accepted an unreviewed declaration change"
        );
    }
}
