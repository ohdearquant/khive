//! Independent #6960 paired-census expectations applied to actual linked metadata.
//! Optional rows use the owning MCP feature; absent handlers must never be skipped.

use khive_types::{HandlerDef, VerbPresentationPolicy, Visibility};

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
    #[cfg(feature = "pack-moodboard")]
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
    #[cfg(feature = "pack-telemetry")]
    ("telemetry.channels", &["channels"]),
    #[cfg(feature = "pack-telemetry")]
    ("telemetry.read", &["events"]),
    ("tool.list", &["tools"]),
    ("tool.policies", &["policies"]),
    ("tool.requests", &["requests"]),
    ("tool.suggest", &["capabilities", "results"]),
    ("verbs", &["verbs"]),
    #[cfg(feature = "pack-web")]
    ("web.search", &["results"]),
];

pub(super) fn assert_registered_collections(handlers: &[(&str, &'static HandlerDef)]) {
    assert_eq!(
        COLLECTIONS.len(),
        56 + usize::from(cfg!(feature = "pack-moodboard"))
            + 2 * usize::from(cfg!(feature = "pack-telemetry"))
            + usize::from(cfg!(feature = "pack-web"))
    );
    for &(name, fields) in COLLECTIONS {
        let matching: Vec<_> = handlers
            .iter()
            .filter(|(_, handler)| handler.name == name)
            .collect();
        assert_eq!(matching.len(), 1, "exactly one linked handler for {name}");
        let (pack, handler) = *matching[0];
        let expected_pack = name.split_once('.').map_or("kg", |(pack, _)| pack);
        assert_eq!(pack, expected_pack, "owning pack for {name}");
        assert_eq!(
            handler.visibility,
            Visibility::Verb,
            "public handler {name}"
        );
        assert_eq!(
            handler.presentation_policy().structural_root_arrays(),
            fields,
            "registered {name}"
        );
    }

    // These existing modes must survive registration with their specialized
    // transforms, including collections outside the #6960 paired population.
    use VerbPresentationPolicy::*;
    for (name, policy) in [
        ("gtd.next", GtdTaskPage),
        ("gtd.tasks", GtdTaskPage),
        ("memory.recall", RecallCompact),
        ("session.list", SessionList),
        ("schedule.agenda", AgendaContinuation),
        ("stream.batch", StreamBatchReceipts),
    ] {
        let (_, handler) = handlers
            .iter()
            .find(|(_, handler)| handler.name == name)
            .unwrap_or_else(|| panic!("missing specialized handler {name}"));
        assert_eq!(
            handler.presentation_policy(),
            policy,
            "registered mode {name}"
        );
    }
}
