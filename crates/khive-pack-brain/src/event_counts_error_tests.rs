use khive_pack_kg::KgPack;
use khive_runtime::{KhiveRuntime, Namespace, RuntimeConfig, VerbRegistry, VerbRegistryBuilder};
use khive_storage::Event;
use khive_types::{EventKind, EventOutcome, SubstrateKind};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use uuid::Uuid;

use crate::BrainPack;

const CALLER: &str = "lambda:reader";
const SINCE: i64 = 1_000_000;
const UNTIL: i64 = 2_000_000;
const CLASSES: [&str; 12] = [
    "policy_refusal",
    "gate_refusal",
    "invalid_params",
    "not_found_or_not_addressed",
    "deadline_exceeded",
    "admission_exhausted",
    "conflict",
    "unsupported",
    "configuration",
    "storage",
    "unavailable",
    "internal",
];

fn fixture() -> (KhiveRuntime, VerbRegistry) {
    let mut config = RuntimeConfig {
        db_path: None,
        brain_profile: None,
        actor_id: Some(CALLER.into()),
        visible_namespaces: vec![Namespace::parse("lambda:visible").unwrap()],
        ..RuntimeConfig::no_embeddings()
    };
    config.brain.fleet_readers = vec![CALLER.into()];
    let runtime = KhiveRuntime::new(config).unwrap();
    let mut builder = VerbRegistryBuilder::new();
    builder.with_actor_id(Some(CALLER.into()));
    builder.with_visible_namespaces(runtime.config().visible_namespaces.clone());
    builder.register(KgPack::new(runtime.clone()));
    builder.register(BrainPack::new(runtime.clone()));
    (runtime, builder.build().unwrap())
}

fn window() -> Value {
    json!({"since": khive_runtime::micros_to_iso(SINCE),
        "until": khive_runtime::micros_to_iso(UNTIL)})
}

fn audit(outcome: EventOutcome, payload: Value, at: i64) -> Event {
    let mut event = Event::new(
        "local",
        "test.audit",
        EventKind::Audit,
        SubstrateKind::Note,
        CALLER,
    )
    .with_outcome(outcome)
    .with_payload(payload);
    event.created_at = at;
    event
}

async fn seed(runtime: &KhiveRuntime, event: Event) -> Uuid {
    let id = event.id;
    // Preserve fixture actor and historical payload rather than restamping it.
    runtime
        .backend()
        .events_for_namespace(&event.namespace)
        .unwrap()
        .append_event(event)
        .await
        .unwrap();
    id
}

#[tokio::test]
async fn failed_audit_classes_exclude_success_and_other_kinds_without_relabeling_history() {
    let (runtime, registry) = fixture();
    for (i, class) in CLASSES.iter().enumerate() {
        let outcome = if i % 2 == 0 {
            EventOutcome::Error
        } else {
            EventOutcome::Denied
        };
        seed(
            &runtime,
            audit(outcome, json!({"error_class": class}), SINCE + i as i64),
        )
        .await;
    }
    let malformed = [
        json!({}),
        Value::Null,
        json!({"error_class": null}),
        json!({"error_class": 1}),
        json!({"error_class": {"name": "internal"}}),
        json!({"error_class": "future_class"}),
        json!({"error_class": "STORAGE"}),
        json!({"error_class": " storage "}),
    ];
    let mut preserved = Vec::new();
    for (i, payload) in malformed.into_iter().enumerate() {
        let id = seed(
            &runtime,
            audit(EventOutcome::Error, payload.clone(), SINCE + 20 + i as i64),
        )
        .await;
        preserved.push((id, payload));
    }
    for payload in [json!({"error_class": "storage"}), json!({"error_class": 3})] {
        seed(&runtime, audit(EventOutcome::Success, payload, SINCE + 40)).await;
    }
    let mut non_audit = audit(
        EventOutcome::Error,
        json!({"error_class": "internal", "result_kind": "note"}),
        SINCE + 50,
    );
    non_audit.kind = EventKind::SearchExecuted;
    seed(&runtime, non_audit).await;
    let expected: BTreeMap<_, _> = CLASSES.into_iter().map(|class| (class, 1)).collect();
    for exhaustive in [false, true] {
        let mut args = window();
        args["exhaustive"] = json!(exhaustive);
        let result = registry.dispatch("brain.event_counts", args).await.unwrap();
        assert_eq!(result["counts_by_error_class"], json!(expected));
        assert_eq!(result["unclassified_error_count"], 8);
        assert_eq!(
            result["counts_by_kind"],
            json!({"audit": 22, "search_executed": 1})
        );
        assert_eq!(result["window_event_total"], 23);
        assert_eq!(result["total"], 23);
        assert_eq!(result["truncated"], false);
        assert!(result.get("counts_by_error_class_page_scoped").is_none());
        assert!(result.get("unclassified_error_count_page_scoped").is_none());
    }
    let store = runtime.backend().events_for_namespace("local").unwrap();
    for (id, payload) in preserved {
        assert_eq!(store.get_event(id).await.unwrap().unwrap().payload, payload);
    }
}

#[tokio::test]
async fn failed_audit_classes_keep_namespace_actor_alias_and_window_scope() {
    let (runtime, registry) = fixture();
    for (namespace, actor, class, at) in [
        ("local", CALLER, "storage", SINCE),
        ("local", "actor:lambda:reader", "conflict", SINCE + 1),
        ("local", "actor:lambda:visible", "gate_refusal", SINCE + 2),
        ("local", "actor:lambda:hidden", "invalid_params", SINCE + 3),
        ("lambda:visible", CALLER, "unavailable", SINCE + 4),
        ("local", CALLER, "internal", UNTIL),
    ] {
        let mut event = audit(EventOutcome::Error, json!({"error_class": class}), at);
        event.namespace = namespace.into();
        event.actor = actor.into();
        seed(&runtime, event).await;
    }
    let own = registry
        .dispatch("brain.event_counts", window())
        .await
        .unwrap();
    assert_eq!(
        own["counts_by_error_class"],
        json!({"storage": 1, "conflict": 1})
    );
    assert_eq!(own["counts_by_actor"], json!({CALLER: 2}));
    assert_eq!(own["unclassified_error_count"], 0);
    let mut args = window();
    args["actor"] = json!("lambda:visible");
    let other_actor = registry.dispatch("brain.event_counts", args).await.unwrap();
    assert_eq!(
        other_actor["counts_by_error_class"],
        json!({"gate_refusal": 1})
    );
    let mut args = window();
    args["namespace"] = json!("lambda:visible");
    let other_namespace = registry.dispatch("brain.event_counts", args).await.unwrap();
    assert_eq!(other_namespace["scope"]["namespace"], "lambda:visible");
    assert_eq!(
        other_namespace["counts_by_error_class"],
        json!({"unavailable": 1})
    );
    let mut args = window();
    args["all_actors"] = json!(true);
    let all = registry.dispatch("brain.event_counts", args).await.unwrap();
    assert_eq!(
        all["counts_by_error_class"],
        json!({"storage": 1, "conflict": 1, "gate_refusal": 1, "invalid_params": 1})
    );
    assert_eq!(all["total"], 4);
}

#[tokio::test]
async fn error_count_keys_are_absent_without_failed_audits() {
    let (runtime, registry) = fixture();
    for populated in [false, true] {
        if populated {
            seed(
                &runtime,
                audit(
                    EventOutcome::Success,
                    json!({"error_class": "internal"}),
                    SINCE,
                ),
            )
            .await;
            let mut non_audit = audit(
                EventOutcome::Error,
                json!({"error_class": "storage", "result_kind": "note"}),
                SINCE + 1,
            );
            non_audit.kind = EventKind::SearchExecuted;
            seed(&runtime, non_audit).await;
        }
        let result = registry
            .dispatch("brain.event_counts", window())
            .await
            .unwrap();
        assert_eq!(result["total"], if populated { 2 } else { 0 });
        for key in [
            "counts_by_error_class",
            "unclassified_error_count",
            "counts_by_error_class_page_scoped",
            "unclassified_error_count_page_scoped",
        ] {
            assert!(result.get(key).is_none(), "unexpected {key} in {result}");
        }
    }
    seed(&runtime, audit(EventOutcome::Denied, json!({}), SINCE + 2)).await;
    let historical = registry
        .dispatch("brain.event_counts", window())
        .await
        .unwrap();
    assert_eq!(historical["counts_by_error_class"], json!({}));
    assert_eq!(historical["unclassified_error_count"], 1);
    assert_eq!(historical["total"], 3);
}

fn verb_audit(verb: &str, outcome: EventOutcome, class: Option<&str>, at: i64) -> Event {
    let payload = class.map_or_else(|| json!({}), |class| json!({"error_class": class}));
    let mut event = audit(outcome, payload, at);
    event.verb = verb.into();
    event
}

async fn seed_two_verbs(runtime: &KhiveRuntime) {
    for (i, (verb, outcome, class)) in [
        ("search", EventOutcome::Error, Some("invalid_params")),
        ("search", EventOutcome::Denied, Some("internal")),
        ("search", EventOutcome::Success, None),
        ("recall", EventOutcome::Error, Some("storage")),
        ("recall", EventOutcome::Error, Some("invalid_params")),
        ("recall", EventOutcome::Success, None),
    ]
    .into_iter()
    .enumerate()
    {
        seed(runtime, verb_audit(verb, outcome, class, SINCE + i as i64)).await;
    }
    let mut non_audit = verb_audit("search", EventOutcome::Success, None, SINCE + 10);
    non_audit.kind = EventKind::SearchExecuted;
    seed(runtime, non_audit).await;
}

#[tokio::test]
async fn verb_filter_scopes_error_classes_and_totals_to_the_named_verbs() {
    let (runtime, registry) = fixture();
    seed_two_verbs(&runtime).await;
    for exhaustive in [false, true] {
        let mut args = window();
        args["kind"] = json!("audit");
        args["exhaustive"] = json!(exhaustive);
        args["verb"] = json!("search");
        let search = registry
            .dispatch("brain.event_counts", args.clone())
            .await
            .unwrap();
        assert_eq!(search["verb"], "search");
        assert_eq!(
            search["counts_by_error_class"],
            json!({"invalid_params": 1, "internal": 1})
        );
        assert_eq!(search["counts_by_verb"], json!({"search": 3}));
        assert_eq!(search["window_event_total"], 3);
        assert_eq!(search["total"], 3);
        assert_eq!(search["truncated"], false);

        args["verb"] = json!(["search", "recall", "search"]);
        let both = registry
            .dispatch("brain.event_counts", args.clone())
            .await
            .unwrap();
        assert_eq!(both["verb"], json!(["search", "recall", "search"]));
        assert_eq!(
            both["counts_by_error_class"],
            json!({"invalid_params": 2, "internal": 1, "storage": 1})
        );
        assert_eq!(both["window_event_total"], 6);

        args["verb"] = json!("no.such_verb");
        let none = registry.dispatch("brain.event_counts", args).await.unwrap();
        assert_eq!(none["window_event_total"], 0);
        assert_eq!(none["total"], 0);
        assert!(none.get("counts_by_error_class").is_none(), "{none}");
    }

    // Without `kind`, the verb filter still reaches both halves of the
    // audit/non-audit split.
    let mut args = window();
    args["verb"] = json!("search");
    let all_kinds = registry.dispatch("brain.event_counts", args).await.unwrap();
    assert_eq!(
        all_kinds["counts_by_kind"],
        json!({"audit": 3, "search_executed": 1})
    );
    assert_eq!(all_kinds["window_event_total"], 4);

    // Absent and null both leave the window unfiltered.
    for verb in [None, Some(Value::Null)] {
        let mut args = window();
        if let Some(verb) = verb {
            args["verb"] = verb;
        }
        let unfiltered = registry.dispatch("brain.event_counts", args).await.unwrap();
        assert_eq!(unfiltered["window_event_total"], 7);
        assert_eq!(unfiltered["verb"], Value::Null);
    }
}

#[tokio::test]
async fn verb_filter_keeps_page_scoped_names_when_truncated() {
    use crate::event_counts_grouping::EventCountsAccumulator;
    use crate::handlers::fetch_event_counts_window;
    use khive_storage::event::EventFilter;

    let (runtime, _) = fixture();
    seed_two_verbs(&runtime).await;
    let store = runtime.backend().events_for_namespace("local").unwrap();
    let filter = EventFilter {
        kinds: vec![EventKind::Audit],
        verbs: vec!["search".into()],
        after: Some(SINCE - 1),
        before: Some(UNTIL),
        ..EventFilter::default()
    };
    let (items, total, truncated) = fetch_event_counts_window(store.as_ref(), &filter, false, 2)
        .await
        .unwrap();
    assert_eq!((items.len(), total, truncated), (2, 3, true));
    assert!(items.iter().all(|event| event.verb == "search"));
    let mut counts = EventCountsAccumulator::new(None, None);
    for event in &items {
        counts.observe(event);
    }
    let mut result = json!({"window_event_total": total, "truncated": truncated});
    counts.add_to_result(&mut result, truncated);
    assert!(result.get("counts_by_error_class").is_none(), "{result}");
    assert!(result.get("unclassified_error_count").is_none(), "{result}");
    assert!(
        result.get("counts_by_error_class_page_scoped").is_some(),
        "{result}"
    );
}

#[tokio::test]
async fn verb_filter_refuses_malformed_values_without_echoing_them() {
    let (_, registry) = fixture();
    for verb in [
        json!([]),
        json!(""),
        json!("   "),
        json!([""]),
        json!(7),
        json!(true),
        json!({"name": "search"}),
        json!(["search", 1]),
        json!(["search", null]),
    ] {
        let mut args = window();
        args["verb"] = verb.clone();
        let error = registry
            .dispatch("brain.event_counts", args)
            .await
            .expect_err("malformed verb must be refused");
        let message = error.to_string();
        assert!(
            message.contains("invalid `verb`: expected one verb name or a non-empty array"),
            "{verb}: {message}"
        );
        assert!(!message.contains("name\": \"search"), "{verb}: {message}");
    }
}

#[tokio::test]
async fn verb_filter_caps_the_array_at_64_names_and_matches_repeats_once() {
    let (runtime, registry) = fixture();
    seed_two_verbs(&runtime).await;
    let mut args = window();
    args["kind"] = json!("audit");

    let mut names: Vec<Value> = (0..63)
        .map(|i| json!(format!("no.such_verb_{i}")))
        .collect();
    names.push(json!("search"));
    args["verb"] = Value::Array(names.clone());
    let at_limit = registry
        .dispatch("brain.event_counts", args.clone())
        .await
        .unwrap();
    assert_eq!(at_limit["window_event_total"], 3);

    names.push(json!("recall"));
    args["verb"] = Value::Array(names);
    let error = registry
        .dispatch("brain.event_counts", args.clone())
        .await
        .expect_err("65 names must be refused");
    assert!(
        matches!(error, khive_runtime::RuntimeError::InvalidInput(_)),
        "{error:?}"
    );
    let message = error.to_string();
    assert!(
        message.contains("invalid `verb`: at most 64 verb names, got 65"),
        "{message}"
    );
    assert!(!message.contains("no.such_verb"), "{message}");

    // Repeats count toward the limit and match once.
    args["verb"] = json!(vec!["search"; 64]);
    let repeated = registry
        .dispatch("brain.event_counts", args.clone())
        .await
        .unwrap();
    assert_eq!(repeated["window_event_total"], 3);
    assert_eq!(repeated["counts_by_verb"], json!({"search": 3}));
    args["verb"] = json!(vec!["search"; 65]);
    let error = registry
        .dispatch("brain.event_counts", args)
        .await
        .expect_err("65 repeated names must be refused");
    assert!(
        error
            .to_string()
            .contains("invalid `verb`: at most 64 verb names, got 65"),
        "{error}"
    );
}

#[tokio::test]
async fn verb_error_class_grouping_dispatch_preserves_marginals_filters_and_empty_mode() {
    let (runtime, registry) = fixture();
    seed_two_verbs(&runtime).await;
    for (verb, outcome, class, at) in [
        ("search", EventOutcome::Error, None, SINCE + 20),
        (
            "search",
            EventOutcome::Denied,
            Some("future_class"),
            SINCE + 21,
        ),
        ("recall", EventOutcome::Success, Some("storage"), SINCE + 22),
    ] {
        seed(&runtime, verb_audit(verb, outcome, class, at)).await;
    }
    let mut malformed = verb_audit("recall", EventOutcome::Error, None, SINCE + 23);
    malformed.payload = json!({"error_class": 9});
    seed(&runtime, malformed).await;
    let mut non_audit = verb_audit("recall", EventOutcome::Error, Some("storage"), SINCE + 24);
    non_audit.kind = EventKind::SearchExecuted;
    seed(&runtime, non_audit).await;

    let expected = json!({
        "search":{"invalid_params":1,"internal":1,"unclassified":2},
        "recall":{"invalid_params":1,"storage":1,"unclassified":1}
    });
    for exhaustive in [false, true] {
        let mut args = window();
        args["exhaustive"] = json!(exhaustive);
        let baseline = registry
            .dispatch("brain.event_counts", args.clone())
            .await
            .unwrap();
        assert!(baseline.get("counts_by_verb_and_error_class").is_none());
        args["group_by"] = json!(["verb", "error_class"]);
        let mut grouped = registry
            .dispatch("brain.event_counts", args.clone())
            .await
            .unwrap();
        assert_eq!(grouped["counts_by_verb_and_error_class"], expected);
        assert!(grouped
            .get("counts_by_verb_and_error_class_page_scoped")
            .is_none());
        let mut sums = BTreeMap::<String, u64>::new();
        for row in grouped["counts_by_verb_and_error_class"]
            .as_object()
            .unwrap()
            .values()
        {
            for (class, count) in row.as_object().unwrap() {
                *sums.entry(class.clone()).or_default() += count.as_u64().unwrap();
            }
        }
        assert_eq!(
            sums.remove("unclassified"),
            grouped["unclassified_error_count"].as_u64()
        );
        assert_eq!(json!(sums), grouped["counts_by_error_class"]);
        grouped
            .as_object_mut()
            .unwrap()
            .remove("counts_by_verb_and_error_class");
        assert_eq!(
            grouped, baseline,
            "grouping preserves every existing response member"
        );

        args["verb"] = json!("search");
        let search = registry
            .dispatch("brain.event_counts", args.clone())
            .await
            .unwrap();
        assert_eq!(
            search["counts_by_verb_and_error_class"],
            json!({"search": expected["search"]})
        );
        args["verb"] = json!("no.such_verb");
        let empty = registry.dispatch("brain.event_counts", args).await.unwrap();
        assert_eq!(
            empty.get("counts_by_verb_and_error_class"),
            Some(&json!({}))
        );
        assert!(empty.get("counts_by_error_class").is_none());
        assert!(empty.get("unclassified_error_count").is_none());
    }
    for invalid in [
        json!(["error_class", "verb"]),
        json!(["verb", "error_class", "error_class"]),
        json!(["error_class", "error_class"]),
        json!(["verb", "future_class"]),
    ] {
        let mut args = window();
        args["group_by"] = invalid;
        let error = registry
            .dispatch("brain.event_counts", args)
            .await
            .unwrap_err();
        assert!(
            matches!(error, khive_runtime::RuntimeError::InvalidInput(_)),
            "{error:?}"
        );
    }
}
