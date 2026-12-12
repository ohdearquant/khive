//! `operation.conform` (ADR-222 section 12, A15.8, Amendment 26) against an in-memory store: an
//! operation read against the version it pins, and an operation opened with no type read against
//! published versions whose slots carry its roles under other names.

use std::collections::BTreeMap;

use khive_pack_operation::OperationPack;
use khive_runtime::{
    KhiveRuntime, PackRegistry, RequestIdentity, RuntimeConfig, VerbRegistry, VerbRegistryBuilder,
};
use khive_storage::types::SqlStatement;
use khive_types::Pack;
use serde_json::{json, Value};

use khive_pack_forms as _;
use khive_pack_kg as _;

const TYPES: &str = "conform-types";
const LOCAL: &str = "local";
const D0: &str = "2001-01-01T00:00:00Z";
const D1: &str = "2001-01-02T00:00:00Z";
const D2: &str = "2001-01-03T00:00:00Z";

fn identity(kind: &str, key: &str) -> Value {
    json!({"kind": kind, "key": key})
}

fn binding(slot: &str, kind: &str) -> Value {
    json!({"kind": "binding", "key": format!("bind-{slot}"), "slot": slot,
        "identity": identity(kind, "k1"), "role": "applicant", "observed_at": D0})
}

fn act_by(slot: &str, act_type: &str) -> Value {
    json!({"kind": "act", "key": format!("act-{act_type}"), "act_type": act_type, "by": slot,
        "observed_at": D1})
}

fn departures<'a>(reply: &'a Value, kind: &str) -> Vec<&'a Value> {
    reply["departures"]
        .as_array()
        .unwrap_or_else(|| panic!("departures in {reply}"))
        .iter()
        .filter(|row| row["kind"] == kind)
        .collect()
}

fn missing_steps(reply: &Value) -> Vec<String> {
    let mut steps: Vec<String> = departures(reply, "required_step_missing")
        .iter()
        .map(|row| row["step"].as_str().expect("step").to_owned())
        .collect();
    steps.sort();
    steps
}

struct Store {
    runtime: KhiveRuntime,
    registry: VerbRegistry,
}

impl Store {
    async fn new() -> Self {
        let packs = vec![
            "kg".to_owned(),
            "forms".to_owned(),
            OperationPack::NAME.to_owned(),
        ];
        let runtime = KhiveRuntime::new(RuntimeConfig {
            db_path: None,
            packs: packs.clone(),
            actor_id: Some("reader".into()),
            ..RuntimeConfig::no_embeddings()
        })
        .expect("in-memory runtime without embedding services");
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some("reader".into()));
        PackRegistry::register_packs(&packs, runtime.clone(), &mut builder)
            .expect("the operation pack and the packs it requires are discovered");
        let registry = builder.build().expect("registry");
        registry
            .apply_schema_plans_with_map(&Default::default(), runtime.backend())
            .expect("pack schema installation");
        runtime.install_edge_rules(registry.all_edge_rules());
        let store = Self { runtime, registry };
        for namespace in [LOCAL, TYPES] {
            let mut document = json!({
                "form_id": "CONFORM-FIELDS", "revision": "r1", "title": "Conform vocabulary",
                "source": {"url": "https://forms.example/conform.pdf", "sha256": "2".repeat(64)},
                "terms": {"kinds": ["person", "organisation", "vessel"],
                    "roles": ["clerk", "applicant"]},
                "fields": [{"name": "approval", "definition": "The approval result.",
                    "value_type": "text"}],
                "items": [{"label": "Approval", "page": 1, "order": 1, "item_kind": "text",
                    "relation": "states", "field": "approval"}]
            });
            // A field loaded in both namespaces a call reads would be ambiguous to Forms; the
            // types namespace needs only the terms.
            if namespace == TYPES {
                document["fields"] = json!([]);
                document["items"] = json!([]);
            }
            store
                .call(
                    namespace,
                    "forms.load",
                    json!({"namespace": namespace, "document": document}),
                )
                .await;
        }
        store
    }

    async fn dispatch(&self, namespace: &str, verb: &str, params: Value) -> Result<Value, String> {
        let other = if namespace == TYPES { LOCAL } else { TYPES };
        self.registry
            .dispatch_with_identity(
                verb,
                params,
                Some(RequestIdentity {
                    namespace: namespace.to_owned(),
                    actor_id: Some("reader".to_owned()),
                    visible_namespaces: vec![other.to_owned()],
                    ..Default::default()
                }),
            )
            .await
            .map_err(|error| error.to_string())
    }

    async fn call(&self, namespace: &str, verb: &str, params: Value) -> Value {
        let shown = params.to_string();
        self.dispatch(namespace, verb, params)
            .await
            .unwrap_or_else(|error| panic!("{verb} {shown}: {error}"))
    }

    async fn define(&self, operation_type: Value) {
        self.call(
            TYPES,
            "operation.define",
            json!({"namespace": TYPES, "document": {"operation_types": [operation_type]}}),
        )
        .await;
    }

    async fn record(&self, operation: &str, items: Value) {
        self.call(
            LOCAL,
            "operation.record",
            json!({"operation": operation, "items": items}),
        )
        .await;
    }

    /// An operation of `type_id` with its office bound.
    async fn typed(&self, type_id: &str) -> String {
        self.call(
            LOCAL,
            "operation.open",
            json!({"type": type_id, "type_namespace": TYPES, "observed_at": D0,
                "bindings": {"office": identity("person", "clerk-1")}}),
        )
        .await["operation_id"]
            .as_str()
            .expect("operation id")
            .to_owned()
    }

    /// An operation opened with no type, holding `items`.
    async fn untyped(&self, items: Value) -> String {
        let opened = self
            .call(LOCAL, "operation.open", json!({"observed_at": D0}))
            .await;
        let operation = opened["operation_id"]
            .as_str()
            .expect("operation id")
            .to_owned();
        self.record(&operation, items).await;
        operation
    }

    async fn conform(&self, params: Value) -> Result<Value, String> {
        self.dispatch(LOCAL, "operation.conform", params).await
    }

    async fn rows(&self) -> BTreeMap<String, i64> {
        let mut reader = self.runtime.sql().reader().await.expect("sql reader");
        let mut counts = BTreeMap::new();
        for table in [
            "operation_definitions",
            "operations",
            "operation_records",
            "operation_proposals",
            "operation_approvals",
        ] {
            let row = reader
                .query_all(SqlStatement::new(
                    format!("SELECT COUNT(*) AS count FROM {table}"),
                    vec![],
                ))
                .await
                .unwrap_or_else(|error| panic!("{table}: {error}"));
            counts.insert(table.to_owned(), row[0].i64("count").expect("count"));
        }
        counts
    }
}

fn review() -> Value {
    json!({"id": "review", "version": 1,
        "slots": [{"name": "office", "kind": "person", "role": "clerk"}],
        "steps": [{"name": "prepare", "by": "office"},
            {"name": "issue", "by": "office", "after": ["prepare"], "outcome": true}]})
}

/// Two slots carry the applicant role, one a person's and one an organisation's, and each performs
/// a step of the act type sign.
fn signing() -> Value {
    json!({"id": "signing", "version": 1,
        "slots": [{"name": "signer", "kind": "person", "role": "applicant"},
            {"name": "signer_org", "kind": "organisation", "role": "applicant"}],
        "steps": [{"name": "sign", "by": "signer", "act": "sign"},
            {"name": "seal", "by": "signer_org", "act": "sign", "outcome": true}]})
}

#[tokio::test]
async fn an_operation_is_read_against_the_version_it_pins_and_nothing_is_written() {
    let store = Store::new().await;
    store.define(review()).await;
    let operation = store.typed("review").await;
    store
        .record(
            &operation,
            json!([{"kind": "act", "key": "k1", "step": "issue", "observed_at": D1}]),
        )
        .await;
    let before = store.rows().await;
    let read = store
        .conform(json!({"operation": operation}))
        .await
        .expect("conform");
    assert_eq!(store.rows().await, before, "conform writes nothing");
    assert_eq!(read["operation"], json!(operation));
    assert_eq!(read["pinned"], true, "{read}");
    assert_eq!(read["type"]["namespace"], TYPES);
    assert_eq!(read["type"]["id"], "review");
    assert_eq!(read["type"]["version"], 1);
    let early = departures(&read, "before_precondition");
    assert_eq!(early.len(), 1, "{read}");
    assert_eq!(early[0]["step"], "issue");
    assert_eq!(early[0]["after"], json!(["prepare"]));
    // The act on issue infers prepare, so prepare is not reported missing.
    assert!(missing_steps(&read).is_empty(), "{read}");
    assert_eq!(
        read["counts"],
        json!([{"kind": "before_precondition", "count": 1}])
    );
    // Named by type and version, the version it pins is read the same way.
    let named = store
        .conform(json!({"operation": operation, "type": "review", "version": 1}))
        .await
        .expect("conform by type");
    assert_eq!(named["pinned"], true, "{named}");
    assert_eq!(named["departures"], read["departures"]);
}

#[tokio::test]
async fn pinned_conformance_keeps_an_act_on_its_recorded_variant() {
    let store = Store::new().await;
    store
        .define(json!({"id": "variant-review", "version": 1,
            "slots": [{"name": "office", "kind": "person", "role": "clerk"}],
            "steps": [{"name": "prepare", "by": "office"},
                {"name": "local", "by": "office", "act": "review", "after": ["prepare"]},
                {"name": "regional", "by": "office", "act": "review", "after": ["prepare"]},
                {"name": "issue", "by": "office", "after": ["local", "regional"], "outcome": true}],
            "variants": [{"name": "town", "when": [{"fact": {"field": "approval", "equals": "yes"}}], "steps": ["local"]},
                {"name": "county", "when": [], "steps": ["regional"]}]}))
        .await;
    let operation = store.typed("variant-review").await;
    store.record(&operation, json!([{"kind": "fact", "key": "first", "field": "approval", "value": "yes", "observed_at": D0}])).await;
    let placed = store.call(LOCAL, "operation.record", json!({"operation": operation,
        "items": [{"kind": "act", "key": "review", "act_type": "review", "by": "office", "observed_at": D1}]})).await;
    assert_eq!(placed["recorded"][0]["steps"], json!(["local"]), "{placed}");
    store.record(&operation, json!([{"kind": "fact", "key": "second", "field": "approval", "value": "no", "observed_at": D2}])).await;

    for params in [
        json!({"operation": operation}),
        json!({"operation": operation, "type": "variant-review", "version": 1}),
    ] {
        let read = store.conform(params).await.expect("conform");
        assert_eq!(read["pinned"], true, "{read}");
        let early = departures(&read, "before_precondition");
        assert_eq!(early.len(), 1, "{read}");
        assert_eq!(early[0]["step"], "local", "{read}");
        assert_eq!(early[0]["after"], json!(["prepare"]), "{read}");
        assert!(
            missing_steps(&read).contains(&"regional".to_owned()),
            "{read}"
        );
    }
}

fn overlapping_variants() -> Value {
    json!({"id": "overlapping-variants", "version": 1,
        "slots": [{"name": "office", "kind": "person", "role": "clerk"}],
        "steps": [{"name": "prepare-a", "by": "office"},
            {"name": "prepare-b", "by": "office"},
            {"name": "shared", "by": "office", "act": "review",
                "after": ["prepare-a", "prepare-b"]},
            {"name": "only-b", "by": "office", "act": "inspect", "after": ["prepare-b"]},
            {"name": "other", "by": "office"},
            {"name": "issue", "by": "office", "outcome": true}],
        "variants": [
            {"name": "a", "when": [{"fact": {"field": "approval", "equals": "a"}}],
                "steps": ["prepare-a", "shared"]},
            {"name": "b", "when": [{"fact": {"field": "approval", "equals": "b"}}],
                "steps": ["prepare-b", "shared", "only-b"]},
            {"name": "c", "when": [], "steps": ["other"]}]})
}

#[tokio::test]
async fn shared_step_keeps_the_selected_variants_predecessors() {
    let store = Store::new().await;
    store.define(overlapping_variants()).await;
    let mut order_departures = Vec::new();
    for selected in ["a", "b"] {
        let operation = store.typed("overlapping-variants").await;
        store
            .record(
                &operation,
                json!([{"kind": "fact", "key": "first", "field": "approval",
            "value": selected, "observed_at": D0}]),
            )
            .await;
        let placed = store
            .call(
                LOCAL,
                "operation.record",
                json!({"operation": operation,
            "items": [{"kind": "act", "key": "review", "act_type": "review", "by": "office",
                "observed_at": D1}]}),
            )
            .await;
        assert_eq!(
            placed["recorded"][0]["steps"],
            json!(["shared"]),
            "{placed}"
        );
        store
            .record(
                &operation,
                json!([{"kind": "fact", "key": "second", "field": "approval",
            "value": "c", "observed_at": D2}]),
            )
            .await;
        let read = store
            .conform(json!({"operation": operation}))
            .await
            .expect("conform");
        let early = departures(&read, "before_precondition");
        assert_eq!(early.len(), 1, "{read}");
        assert_eq!(early[0]["step"], "shared", "{read}");
        order_departures.push(early.into_iter().cloned().collect::<Vec<_>>());
    }
    assert_eq!(order_departures[0][0]["after"], json!(["prepare-a"]));
    assert_eq!(order_departures[1][0]["after"], json!(["prepare-b"]));
    assert_ne!(order_departures[0], order_departures[1]);
}

#[tokio::test]
async fn a_later_recorded_variant_uses_its_observed_order() {
    let store = Store::new().await;
    store.define(overlapping_variants()).await;
    for (observed_at, expected) in [("2001-01-01T12:00:00Z", "prepare-b"), (D2, "prepare-a")] {
        let operation = store.typed("overlapping-variants").await;
        store
            .record(
                &operation,
                json!([{"kind": "fact", "key": "first", "field": "approval",
                    "value": "a", "observed_at": D0}]),
            )
            .await;
        let placed = store
            .call(
                LOCAL,
                "operation.record",
                json!({"operation": operation,
                    "items": [{"kind": "act", "key": "review", "act_type": "review",
                        "by": "office", "observed_at": D1}]}),
            )
            .await;
        assert_eq!(
            placed["recorded"][0]["steps"],
            json!(["shared"]),
            "{placed}"
        );
        let before = store
            .conform(json!({"operation": operation}))
            .await
            .expect("conform");
        let early = departures(&before, "before_precondition");
        assert_eq!(early.len(), 1, "{before}");
        assert_eq!(early[0]["step"], "shared", "{before}");
        assert_eq!(early[0]["after"], json!(["prepare-a"]), "{before}");

        store
            .record(
                &operation,
                json!([{"kind": "variant", "key": "pin-b", "variant": "b",
                    "observed_at": observed_at}]),
            )
            .await;
        let read = store
            .conform(json!({"operation": operation}))
            .await
            .expect("conform");
        assert_eq!(read["pinned"], true, "{read}");
        let early = departures(&read, "before_precondition");
        assert_eq!(early.len(), 1, "{read}");
        assert_eq!(early[0]["step"], "shared", "{read}");
        assert_eq!(early[0]["after"], json!([expected]), "{read}");
    }
}

#[tokio::test]
async fn a_pinned_variant_and_an_exclusive_step_keep_their_predecessors() {
    let store = Store::new().await;
    store.define(overlapping_variants()).await;
    for (act_type, step) in [("review", "shared"), ("inspect", "only-b")] {
        let operation = store.typed("overlapping-variants").await;
        store
            .record(
                &operation,
                json!([{"kind": "fact", "key": "first", "field": "approval",
            "value": "a", "observed_at": D0}]),
            )
            .await;
        store
            .record(
                &operation,
                json!([{"kind": "variant", "key": "pin-b", "variant": "b",
            "observed_at": D0}]),
            )
            .await;
        let placed = store
            .call(
                LOCAL,
                "operation.record",
                json!({"operation": operation,
            "items": [{"kind": "act", "key": "act", "act_type": act_type, "by": "office",
                "observed_at": D1}]}),
            )
            .await;
        assert_eq!(placed["recorded"][0]["steps"], json!([step]), "{placed}");
        store
            .record(
                &operation,
                json!([{"kind": "variant", "key": "pin-c", "variant": "c",
            "observed_at": D2}]),
            )
            .await;
        let read = store
            .conform(json!({"operation": operation}))
            .await
            .expect("conform");
        let early = departures(&read, "before_precondition");
        assert_eq!(early.len(), 1, "{read}");
        assert_eq!(early[0]["step"], step, "{read}");
        assert_eq!(early[0]["after"], json!(["prepare-b"]), "{read}");
    }
}

#[tokio::test]
async fn proposal_cannot_be_combined_with_type_or_version() {
    let store = Store::new().await;
    store.define(review()).await;
    let operation = store.typed("review").await;
    for params in [
        json!({"operation": operation, "proposal": "p", "type": "review"}),
        json!({"operation": operation, "proposal": "p", "version": 1}),
        json!({"operation": operation, "proposal": "p", "type": "review", "version": 1}),
    ] {
        let error = store
            .conform(params)
            .await
            .expect_err("conflicting arguments");
        assert!(error.contains("invalid input"), "{error}");
        assert!(
            error.contains("proposal") && error.contains("type") && error.contains("version"),
            "{error}"
        );
    }
}

#[tokio::test]
async fn an_operation_with_no_type_names_the_version_it_is_read_against() {
    let store = Store::new().await;
    store.define(review()).await;
    let operation = store
        .untyped(json!([binding("me", "person"), act_by("me", "prepare")]))
        .await;
    let refused = store
        .conform(json!({"operation": operation}))
        .await
        .expect_err("no version named");
    assert!(refused.contains("opened with no type"), "{refused}");
    for params in [
        json!({"operation": operation, "version": 1}),
        json!({"operation": operation, "type": "review"}),
        json!({"operation": operation, "type_namespace": TYPES}),
        json!({"operation": operation, "proposal": "p", "type_namespace": TYPES}),
        json!({"operation": operation, "type": "absent", "version": 1}),
    ] {
        let shown = params.to_string();
        store
            .conform(params)
            .await
            .expect_err(&format!("refused: {shown}"));
    }
    // The office slot is the clerk's; the operation's applicant has no slot there.
    let read = store
        .conform(json!({"operation": operation, "type": "review", "version": 1}))
        .await
        .expect("conform");
    assert_eq!(read["pinned"], false, "{read}");
    assert_eq!(departures(&read, "unplaced_act").len(), 1, "{read}");
}

// A3.6 as written would place a person's sign act on the organisation's seal step as well, since
// both slots carry the applicant role. The bound identity's kind chooses the slot (A26.2).
#[tokio::test]
async fn an_act_is_read_on_the_slot_of_its_role_qualifier_and_kind() {
    let store = Store::new().await;
    store.define(signing()).await;
    let by_person = store
        .untyped(json!([binding("me", "person"), act_by("me", "sign")]))
        .await;
    let read = store
        .conform(json!({"operation": by_person, "type": "signing", "version": 1}))
        .await
        .expect("conform");
    assert!(departures(&read, "unplaced_act").is_empty(), "{read}");
    assert_eq!(missing_steps(&read), vec!["seal"], "{read}");

    let by_organisation = store
        .untyped(json!([
            binding("firm", "organisation"),
            act_by("firm", "sign")
        ]))
        .await;
    let read = store
        .conform(json!({"operation": by_organisation, "type": "signing", "version": 1}))
        .await
        .expect("conform");
    assert!(departures(&read, "unplaced_act").is_empty(), "{read}");
    assert_eq!(missing_steps(&read), vec!["sign"], "{read}");

    // Neither slot is of the bound kind: the act fits no step.
    let by_vessel = store
        .untyped(json!([binding("ship", "vessel"), act_by("ship", "sign")]))
        .await;
    let read = store
        .conform(json!({"operation": by_vessel, "type": "signing", "version": 1}))
        .await
        .expect("conform");
    assert_eq!(departures(&read, "unplaced_act").len(), 1, "{read}");
}

#[tokio::test]
async fn an_act_that_gave_its_role_alone_takes_the_slot_with_no_qualifier() {
    let store = Store::new().await;
    store
        .define(json!({"id": "lead-sign", "version": 1,
            "slots": [{"name": "lead", "kind": "person", "role": "applicant",
                "qualifier": "lead"}],
            "steps": [{"name": "sign", "by": "lead", "act": "sign", "outcome": true}]}))
        .await;
    store
        .define(json!({"id": "plain-sign", "version": 1,
            "slots": [{"name": "anyone", "kind": "person", "role": "applicant"}],
            "steps": [{"name": "sign", "by": "anyone", "act": "sign", "outcome": true}]}))
        .await;
    let operation = store
        .untyped(json!([{"kind": "act", "key": "a1", "act_type": "sign",
            "role": "applicant", "identity": identity("person", "p1"), "observed_at": D1}]))
        .await;
    let qualified = store
        .conform(json!({"operation": operation, "type": "lead-sign", "version": 1}))
        .await
        .expect("conform");
    assert_eq!(
        departures(&qualified, "unplaced_act").len(),
        1,
        "{qualified}"
    );
    let plain = store
        .conform(json!({"operation": operation, "type": "plain-sign", "version": 1}))
        .await
        .expect("conform");
    assert!(departures(&plain, "unplaced_act").is_empty(), "{plain}");
}

// `record` would refuse such an act as act_ambiguous; a read lists it (A26.3).
#[tokio::test]
async fn an_act_whose_every_fitting_step_is_conditional_is_unplaced() {
    let store = Store::new().await;
    store
        .define(json!({"id": "gated-sign", "version": 1,
            "slots": [{"name": "signer", "kind": "person", "role": "applicant"}],
            "steps": [{"name": "sign", "by": "signer", "act": "sign"},
                {"name": "close", "by": "signer", "act": "close", "outcome": true}],
            "rules": [{"step": "sign", "action": "activate",
                "when": [[{"fact": {"field": "approval", "present": true}}]]}]}))
        .await;
    let operation = store
        .untyped(json!([binding("me", "person"), act_by("me", "sign")]))
        .await;
    let read = store
        .conform(json!({"operation": operation, "type": "gated-sign", "version": 1}))
        .await
        .expect("conform");
    assert_eq!(departures(&read, "unplaced_act").len(), 1, "{read}");
}

/// Counts over single reads, as A38.5 defines them: operations with at least one departure of a
/// kind, and per step the operations with that kind there.
fn expected_counts(reads: &[Value]) -> BTreeMap<String, (u64, BTreeMap<String, u64>)> {
    let mut expected: BTreeMap<String, (u64, BTreeMap<String, u64>)> = BTreeMap::new();
    for read in reads {
        let mut kinds = std::collections::BTreeSet::new();
        let mut steps = std::collections::BTreeSet::new();
        for row in read["departures"].as_array().expect("departures") {
            let kind = row["kind"].as_str().expect("kind").to_owned();
            if let Some(step) = row["step"].as_str() {
                steps.insert((kind.clone(), step.to_owned()));
            }
            kinds.insert(kind);
        }
        for kind in kinds {
            expected.entry(kind).or_default().0 += 1;
        }
        for (kind, step) in steps {
            *expected.entry(kind).or_default().1.entry(step).or_default() += 1;
        }
    }
    expected
}

fn population_counts(reply: &Value) -> BTreeMap<String, (u64, BTreeMap<String, u64>)> {
    reply["counts"]
        .as_array()
        .unwrap_or_else(|| panic!("counts in {reply}"))
        .iter()
        .map(|row| {
            let steps = row["steps"]
                .as_array()
                .expect("steps")
                .iter()
                .map(|step| {
                    (
                        step["step"].as_str().expect("step").to_owned(),
                        step["count"].as_u64().expect("count"),
                    )
                })
                .collect();
            (
                row["kind"].as_str().expect("kind").to_owned(),
                (row["count"].as_u64().expect("count"), steps),
            )
        })
        .collect()
}

/// Every list in the reply is ordered by count, largest first, then by name.
fn assert_largest_first(reply: &Value) {
    let order = |rows: &Vec<Value>, name: &str| {
        let keys: Vec<(u64, String)> = rows
            .iter()
            .map(|row| {
                (
                    row["count"].as_u64().expect("count"),
                    row[name].as_str().expect("name").to_owned(),
                )
            })
            .collect();
        let mut sorted = keys.clone();
        sorted.sort_by(|left, right| right.0.cmp(&left.0).then_with(|| left.1.cmp(&right.1)));
        assert_eq!(keys, sorted, "{reply}");
    };
    let counts = reply["counts"].as_array().expect("counts");
    order(counts, "kind");
    for row in counts {
        order(row["steps"].as_array().expect("steps"), "step");
    }
}

// #6893 row 16 (A38.5, A38.7): departures over a population, counted and ordered, with no
// operation id, identity or value in the reply.
#[tokio::test]
async fn a_population_gives_departure_counts_largest_first_and_no_instance_content() {
    let store = Store::new().await;
    store.define(review()).await;
    let mut operations = Vec::new();
    // Two operations act on issue before prepare; one records nothing.
    for key in ["early-1", "early-2"] {
        let operation = store.typed("review").await;
        store
            .record(
                &operation,
                json!([{"kind": "act", "key": key, "step": "issue", "observed_at": D1}]),
            )
            .await;
        operations.push(operation);
    }
    operations.push(store.typed("review").await);

    let mut singles = Vec::new();
    for operation in &operations {
        singles.push(
            store
                .conform(json!({"operation": operation, "type": "review", "version": 1}))
                .await
                .expect("conform one"),
        );
    }
    let before = store.rows().await;
    let params = json!({"operations": operations, "type": "review", "version": 1});
    let reply = store.conform(params.clone()).await.expect("conform many");
    assert_eq!(store.rows().await, before, "conform writes nothing");

    assert_eq!(reply["operations"], 3, "{reply}");
    assert_eq!(reply["measured"], 3, "{reply}");
    assert_eq!(reply["not_measured"], json!([]), "{reply}");
    assert_eq!(reply["record_limit"], 4096, "{reply}");
    assert_eq!(reply["type"]["id"], "review", "{reply}");
    let counts = population_counts(&reply);
    assert_eq!(counts, expected_counts(&singles), "{reply}");
    let (early, early_steps) = &counts["before_precondition"];
    assert_eq!(*early, 2, "{reply}");
    assert_eq!(early_steps.get("issue"), Some(&2), "{reply}");
    assert!(counts.contains_key("required_step_missing"), "{reply}");
    for (count, steps) in counts.values() {
        assert!(*count <= 3, "{reply}");
        assert!(steps.values().all(|n| n <= count), "{reply}");
    }
    assert_largest_first(&reply);

    let shown = reply.to_string();
    for operation in &operations {
        assert!(!shown.contains(operation.as_str()), "{shown}");
    }
    for content in ["clerk-1", "early-1", "sequence", "identity", "observed_at"] {
        assert!(!shown.contains(content), "{content} in {shown}");
    }
    // The same read again gives the same counts.
    assert_eq!(store.conform(params).await.expect("again"), reply);
}

// A38.7: one operation with two unplaced acts adds 1 to unplaced_act.
#[tokio::test]
async fn two_unplaced_acts_of_one_operation_count_it_once() {
    let store = Store::new().await;
    store.define(signing()).await;
    let operation = store
        .untyped(json!([binding("ship", "vessel"),
            {"kind": "act", "key": "sign-1", "act_type": "sign", "by": "ship", "observed_at": D1},
            {"kind": "act", "key": "sign-2", "act_type": "sign", "by": "ship", "observed_at": D2}]))
        .await;
    let single = store
        .conform(json!({"operation": operation, "type": "signing", "version": 1}))
        .await
        .expect("conform one");
    assert_eq!(departures(&single, "unplaced_act").len(), 2, "{single}");
    let reply = store
        .conform(json!({"operations": [operation], "type": "signing", "version": 1}))
        .await
        .expect("conform many");
    let counts = population_counts(&reply);
    assert_eq!(counts["unplaced_act"].0, 1, "{reply}");
    assert_eq!(counts, expected_counts(&[single]), "{reply}");
}

// A38.5: a population names a version, reads every id before measuring and writes nothing on a
// refusal.
#[tokio::test]
async fn a_population_is_refused_whole_and_writes_nothing() {
    let store = Store::new().await;
    store.define(review()).await;
    let operation = store.typed("review").await;
    let before = store.rows().await;
    let unreadable = store
        .conform(
            json!({"operations": [operation, "no-such-operation"], "type": "review", "version": 1}),
        )
        .await
        .expect_err("an id the call does not read");
    assert!(unreadable.contains("not found"), "{unreadable}");
    let repeated = store
        .conform(json!({"operations": [operation, operation], "type": "review", "version": 1}))
        .await
        .expect_err("a repeated id");
    assert!(repeated.contains("more than once"), "{repeated}");
    let ids: Vec<String> = (0..10_001).map(|n| format!("op-{n}")).collect();
    let large = store
        .conform(json!({"operations": ids, "type": "review", "version": 1}))
        .await
        .expect_err("past the bound");
    assert!(large.contains("replay_too_large"), "{large}");
    assert!(large.contains("10000"), "{large}");
    for params in [
        json!({"operations": [], "type": "review", "version": 1}),
        json!({"operations": [operation]}),
        json!({"operations": [operation], "operation": operation, "type": "review", "version": 1}),
        json!({"operations": operation, "type": "review", "version": 1}),
        json!({"operations": [1], "type": "review", "version": 1}),
    ] {
        let shown = params.to_string();
        let error = store
            .conform(params)
            .await
            .expect_err(&format!("refused: {shown}"));
        assert!(error.contains("invalid input"), "{shown}: {error}");
    }
    assert_eq!(store.rows().await, before, "a refusal writes nothing");
}
