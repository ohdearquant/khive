//! Contract pins from the #6960 paired census and the existing #6696 repair.

use super::{HandlerDef, VerbCategory, VerbPresentationPolicy, Visibility};

// GTD additionally publishes an opted-in `items` page on current main.
// Each entry is a handler declaration, not a recursive field-name allowlist.
const COLLECTIONS: &[(&str, &[&str])] = &[
    ("brain.bindings", &["bindings"]),
    ("brain.event_page", &["events"]),
    ("brain.profiles", &["profiles"]),
    ("charter.list", &["charters"]),
    ("charter.runs", &["runs"]),
    ("charter.waiting", &["waiting"]),
    ("code.deps", &["edges"]),
    ("code.list", &["items"]),
    ("code.search", &["items"]),
    ("comm.health", &["channels"]),
    ("comm.inbox", &["messages"]),
    ("comm.probe", &["new_messages"]),
    ("comm.suppression_list", &["items"]),
    ("comm.thread", &["messages"]),
    ("context", &["anchor_edges", "anchors", "edges"]),
    ("exec.events", &["events"]),
    ("exec.runs", &["runs"]),
    ("exec.tree_diff", &["changed"]),
    ("exec.tree_get", &["entries"]),
    ("forms.check", &["findings", "learned_rules", "requiring"]),
    ("forms.export", &["edges", "log", "nodes"]),
    (
        "forms.lint",
        &[
            "fields_without_definition",
            "fields_without_items",
            "forms_without_document_type",
            "malformed_bindings",
            "minted_document_types",
            "missing_required",
            "missing_source",
            "rules_without_conclusion",
            "rules_without_premise",
            "shared_names",
            "unbound_items",
            "values_without_options",
        ],
    ),
    (
        "forms.neighbourhood",
        &[
            "constraints",
            "edges",
            "nodes",
            "outline",
            "purposes",
            "rules",
            "subjects",
        ],
    ),
    ("forms.resolve", &["general", "hits", "near"]),
    ("forms.subjects", &["subjects"]),
    ("git.issue_list", &["issues"]),
    ("git.log", &["commits"]),
    ("git.pr_list", &["pull_requests"]),
    ("git.receipts", &["receipts"]),
    ("git.status", &["entries"]),
    ("gtd.next", &["items", "tasks"]),
    ("gtd.tasks", &["items", "tasks"]),
    ("knowledge.lint", &["violations"]),
    ("knowledge.list", &["results"]),
    ("knowledge.search", &["results"]),
    ("knowledge.suggest", &["results"]),
    ("knowledge.topic", &["results"]),
    ("memory.recall", &["results"]),
    ("moodboard.search", &["hits"]),
    ("operation.check", &["findings"]),
    (
        "operation.conform",
        &["counts", "departures", "not_measured"],
    ),
    ("operation.contract", &["parts"]),
    ("operation.export_records", &["operations"]),
    ("operation.facts", &["facts"]),
    (
        "operation.frontier",
        &[
            "form_revisions",
            "graph",
            "groups",
            "issuer_unmapped",
            "items",
            "steps",
        ],
    ),
    ("operation.get", &["goals"]),
    ("operation.list", &["headers"]),
    (
        "operation.propose",
        &[
            "diff",
            "order_not_observed",
            "partial",
            "sources",
            "unbound",
        ],
    ),
    ("operation.resolve", &["lapsed", "subjects"]),
    ("operation.trace", &["elements", "left_out", "sent_back"]),
    ("operation.traces", &["groups", "refused"]),
    ("session.list", &["sessions"]),
    ("telemetry.channels", &["channels"]),
    ("telemetry.read", &["events"]),
    ("tool.list", &["tools"]),
    ("tool.policies", &["policies"]),
    ("tool.requests", &["requests"]),
    ("tool.suggest", &["capabilities", "results"]),
    ("verbs", &["verbs"]),
    ("web.search", &["results"]),
];

fn handler(name: &'static str) -> HandlerDef {
    // This five-field public struct literal is intentionally unchanged.
    HandlerDef {
        name,
        description: "presentation contract fixture",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[],
    }
}

#[test]
fn paired_collection_census_has_exact_root_declarations() {
    assert_eq!(COLLECTIONS.len(), 60);
    assert!(COLLECTIONS.windows(2).all(|pair| pair[0].0 < pair[1].0));
    for &(name, fields) in COLLECTIONS {
        assert_eq!(
            handler(name).presentation_policy().structural_root_arrays(),
            fields,
            "{name} must declare every structural root from its response modes"
        );
        assert!(!fields.is_empty(), "{name}");
        assert!(fields.windows(2).all(|pair| pair[0] < pair[1]), "{name}");
    }
}

#[test]
fn specialized_policies_keep_their_modes_and_root_declarations() {
    use VerbPresentationPolicy::*;
    let specialized: &[(&str, VerbPresentationPolicy, &[&str])] = &[
        ("stream.append", StreamAppendReceipt, &[]),
        ("stream.batch", StreamBatchReceipts, &["results"]),
        ("gtd.next", GtdTaskPage, &["items", "tasks"]),
        ("gtd.tasks", GtdTaskPage, &["items", "tasks"]),
        ("schedule.agenda", AgendaContinuation, &["events"]),
        ("session.list", SessionList, &["sessions"]),
        ("memory.recall", RecallCompact, &["results"]),
    ];
    for &(name, mode, fields) in specialized {
        let policy = handler(name).presentation_policy();
        assert_eq!(policy, mode, "{name} must retain its specialized transform");
        assert_eq!(policy.structural_root_arrays(), fields, "{name}");
    }
    for name in [
        "get",
        "link",
        "query",
        "traverse",
        "neighbors",
        "brain.feedback",
        "brain.auto_feedback",
        "memory.feedback",
        "comm.delivered",
        "comm.transport_status",
        "forms.terms",
        "git.digest",
        "git.ingest_cursor",
        "forms.fields",
        "schema",
    ] {
        assert_eq!(handler(name).presentation_policy(), AlwaysVerbose, "{name}");
    }
}

#[test]
fn undeclared_verbs_and_lookalikes_keep_standard_presentation() {
    for name in [
        "create",
        "list",
        "search",
        "stream.read",
        "session.search",
        "gtd.census",
        "brain.event_counts",
        "comm.inbox.other",
        "other.comm.inbox",
        "knowledge.listing",
        "tool.suggest.other",
        "forms.resolve.extra",
        "operation.frontier.extra",
        "schedule.agenda.extra",
        "memory.recall.extra",
    ] {
        let policy = handler(name).presentation_policy();
        assert_eq!(policy, VerbPresentationPolicy::Standard, "{name}");
        assert!(policy.structural_root_arrays().is_empty(), "{name}");
    }
    assert_eq!(
        VerbPresentationPolicy::default(),
        VerbPresentationPolicy::Standard
    );
}

#[test]
fn declarations_do_not_promote_optional_diagnostics_or_cursor_scalars() {
    for &(name, _) in COLLECTIONS {
        let fields = handler(name).presentation_policy().structural_root_arrays();
        for optional in [
            "timings",
            "warnings",
            "debug",
            "trace",
            "properties",
            "next_after",
            "next_cursor",
            "next_offset",
            "next",
            "filter_excluded",
            "hint",
        ] {
            assert!(!fields.contains(&optional), "{name}: {optional}");
        }
        assert!(
            fields.iter().all(|field| !field.contains('.')),
            "{name}: root keys only"
        );
    }
    // An agenda cursor remains governed by AgendaContinuation, not array policy.
    assert_eq!(
        handler("schedule.agenda")
            .presentation_policy()
            .structural_root_arrays(),
        &["events"]
    );
    assert!(!handler("forms.neighbourhood")
        .presentation_policy()
        .structural_root_arrays()
        .contains(&"general"));
    assert!(!handler("context")
        .presentation_policy()
        .structural_root_arrays()
        .contains(&"dropped"));
}

#[test]
fn explicit_structural_policy_carries_its_static_root_keys() {
    const POLICY: VerbPresentationPolicy = VerbPresentationPolicy::StructuralRootArrays(&["rows"]);
    const ROOTS: &[&str] = POLICY.structural_root_arrays();
    assert_eq!(ROOTS, &["rows"]);
    let copied = POLICY;
    assert_eq!(copied, POLICY);
    assert!(VerbPresentationPolicy::Standard
        .structural_root_arrays()
        .is_empty());
}
