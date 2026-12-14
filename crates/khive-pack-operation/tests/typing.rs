//! The typing record (ADR-222 A15.9) against an in-memory store: an operation opened with no type
//! is bound by one `typing` item to a published version approved in its namespace, and is read
//! against that version from then on, its earlier records placed at each read.

use khive_pack_operation::OperationPack;
use khive_runtime::{
    KhiveRuntime, PackRegistry, RequestIdentity, RuntimeConfig, VerbRegistry, VerbRegistryBuilder,
};
use khive_types::Pack;
use serde_json::{json, Value};

use khive_pack_forms as _;
use khive_pack_kg as _;

const TYPES: &str = "typing-types";
const OFFICE: &str = "typing-office";
const AUTHOR: &str = "type-author";
const AUDITOR: &str = "auditor-1";
const CLERK: &str = "clerk-1";
const D0: &str = "2001-01-01T00:00:00Z";
const D1: &str = "2001-01-02T00:00:00Z";
const D2: &str = "2001-01-03T00:00:00Z";
const D3: &str = "2001-01-04T00:00:00Z";

fn caller(actor: &str, namespace: &str, visible: &str) -> RequestIdentity {
    RequestIdentity {
        namespace: namespace.to_owned(),
        actor_id: Some(actor.to_owned()),
        visible_namespaces: vec![visible.to_owned()],
        owned_namespaces: vec![namespace.to_owned()],
        ..Default::default()
    }
}

fn author() -> RequestIdentity {
    caller(AUTHOR, TYPES, OFFICE)
}

fn auditor() -> RequestIdentity {
    caller(AUDITOR, OFFICE, TYPES)
}

fn clerk() -> RequestIdentity {
    caller(CLERK, OFFICE, TYPES)
}

struct Store {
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
            actor_id: Some(AUTHOR.to_owned()),
            ..RuntimeConfig::no_embeddings()
        })
        .expect("in-memory runtime without embedding services");
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some(AUTHOR.to_owned()));
        PackRegistry::register_packs(&packs, runtime.clone(), &mut builder)
            .expect("the operation pack and the packs it requires are discovered");
        let registry = builder.build().expect("registry");
        registry
            .apply_schema_plans_with_map(&Default::default(), runtime.backend())
            .expect("pack schema installation");
        runtime.install_edge_rules(registry.all_edge_rules());
        let store = Self { registry };
        for who in [author(), clerk()] {
            store
                .call(
                    who,
                    "forms.load",
                    json!({"document": {
                        "form_id": "TYPING-TERMS", "revision": "r1", "title": "Typing vocabulary",
                        "source": {"url": "https://forms.example/typing.pdf",
                            "sha256": "3".repeat(64)},
                        "terms": {"kinds": ["person"], "roles": ["clerk"]},
                        "fields": [], "items": []}}),
                )
                .await;
        }
        store
    }

    async fn dispatch(
        &self,
        who: RequestIdentity,
        verb: &str,
        mut params: Value,
    ) -> Result<Value, String> {
        if let Value::Object(map) = &mut params {
            map.insert("namespace".to_owned(), json!(who.namespace));
        }
        self.registry
            .dispatch_with_identity(verb, params, Some(who))
            .await
            .map_err(|error| error.to_string())
    }

    async fn call(&self, who: RequestIdentity, verb: &str, params: Value) -> Value {
        let shown = params.to_string();
        self.dispatch(who, verb, params)
            .await
            .unwrap_or_else(|error| panic!("{verb} {shown}: {error}"))
    }

    async fn refused(&self, verb: &str, params: Value) -> String {
        let shown = params.to_string();
        match self.dispatch(clerk(), verb, params).await {
            Ok(reply) => panic!("{verb} {shown} was accepted: {reply}"),
            Err(error) => error,
        }
    }

    async fn record(&self, operation: &str, items: Value) -> Result<Value, String> {
        self.dispatch(
            clerk(),
            "operation.record",
            json!({"operation": operation, "items": items}),
        )
        .await
    }

    async fn read(&self, verb: &str, operation: &str) -> Value {
        self.call(clerk(), verb, json!({"operation": operation}))
            .await
    }

    /// review v1 published in the types namespace, with an approver list in the office giving
    /// the auditor the auditor role; `approved` approves each of its parts there.
    async fn published(&self, approved: bool) {
        self.call(
            author(),
            "operation.define",
            json!({"document": {"operation_types": [review()]}}),
        )
        .await;
        self.call(
            clerk(),
            "operation.define",
            json!({"document": {"approver_list": {"version": 1,
                "approvers": [{"actor": AUDITOR, "roles": ["auditor"]}]}}}),
        )
        .await;
        if approved {
            self.approve("review").await;
        }
    }

    /// Each part of version 1 of `type_id`, published in the types namespace, approved in the
    /// office.
    async fn approve(&self, type_id: &str) {
        let contract = self
            .call(
                auditor(),
                "operation.contract",
                json!({"type": type_id, "version": 1, "type_namespace": TYPES}),
            )
            .await;
        for part in contract["parts"].as_array().expect("parts") {
            self.call(
                auditor(),
                "operation.approve",
                json!({"type": type_id, "version": 1, "type_namespace": TYPES,
                    "part": part["part"], "part_digest": part["digest"], "role": "auditor"}),
            )
            .await;
        }
    }

    /// An operation of the office opened with no type, the clerk bound to the slot `me`.
    async fn untyped(&self, items: &[Value]) -> String {
        let opened = self
            .call(clerk(), "operation.open", json!({"observed_at": D0}))
            .await;
        let operation = opened["operation_id"]
            .as_str()
            .expect("operation id")
            .to_owned();
        let mut all = vec![json!({"kind": "binding", "key": "bind-me", "slot": "me",
            "identity": {"kind": "person", "key": "c1"}, "role": "clerk", "observed_at": D0})];
        all.extend(items.iter().cloned());
        self.record(&operation, Value::Array(all))
            .await
            .expect("untyped records");
        operation
    }

    async fn listed(&self, typed: bool) -> Vec<Value> {
        let listed = self
            .call(clerk(), "operation.list", json!({"typed": typed}))
            .await;
        listed["headers"]
            .as_array()
            .unwrap_or_else(|| panic!("headers in {listed}"))
            .iter()
            .map(|header| header["operation_id"].clone())
            .collect()
    }
}

fn review() -> Value {
    json!({"id": "review", "version": 1,
        "slots": [{"name": "office", "kind": "person", "role": "clerk"}],
        "steps": [{"name": "prepare", "by": "office"},
            {"name": "issue", "by": "office", "after": ["prepare"], "outcome": true}],
        "approvers": {"slot:office": ["auditor"], "outcome": ["auditor"]}})
}

/// review with a variant: `local` is asked once `prepare` is done.
fn routed() -> Value {
    json!({"id": "routed", "version": 1,
        "slots": [{"name": "office", "kind": "person", "role": "clerk"}],
        "steps": [{"name": "prepare", "by": "office"}, {"name": "local", "by": "office"},
            {"name": "issue", "by": "office", "after": ["prepare"], "outcome": true}],
        "variants": [{"name": "town", "when": [{"step": {"name": "prepare", "done": true}}],
            "steps": ["local"]}],
        "approvers": {"slot:office": ["auditor"], "outcome": ["auditor"]}})
}

fn typing(key: &str) -> Value {
    json!({"kind": "typing", "key": key, "type": "review", "version": 1,
        "type_namespace": TYPES, "observed_at": D2})
}

fn act(key: &str, act_type: &str, observed_at: &str) -> Value {
    json!({"kind": "act", "key": key, "act_type": act_type, "by": "me",
        "observed_at": observed_at})
}

fn step_status(frontier: &Value, step: &str) -> Value {
    frontier["steps"]
        .as_array()
        .unwrap_or_else(|| panic!("steps in {frontier}"))
        .iter()
        .find(|row| row["step"] == step)
        .unwrap_or_else(|| panic!("step {step} in {frontier}"))["status"]
        .clone()
}

fn departures<'a>(reply: &'a Value, kind: &str) -> Vec<&'a Value> {
    reply["departures"]
        .as_array()
        .unwrap_or_else(|| panic!("departures in {reply}"))
        .iter()
        .filter(|row| row["kind"] == kind)
        .collect()
}

// An act recorded before the typing record is placed on the bound version at each read, and the
// operation takes a typed operation's items from then on.
#[tokio::test]
async fn a_typing_record_reads_an_untyped_operation_against_the_approved_version() {
    let store = Store::new().await;
    store.published(true).await;
    let operation = store.untyped(&[act("act-prepare", "prepare", D1)]).await;
    assert_eq!(store.listed(false).await, vec![json!(operation)]);
    assert!(store.listed(true).await.is_empty());

    let typed = store
        .record(&operation, json!([typing("type-it")]))
        .await
        .expect("typing recorded");
    assert_eq!(typed["recorded"][0]["replayed"], false, "{typed}");
    // The same key with the same item is recorded once.
    let again = store
        .record(&operation, json!([typing("type-it")]))
        .await
        .expect("typing replayed");
    assert_eq!(again["recorded"][0]["replayed"], true, "{again}");

    let frontier = store.read("operation.frontier", &operation).await;
    assert_eq!(step_status(&frontier, "prepare"), "done", "{frontier}");
    assert_ne!(step_status(&frontier, "issue"), "done", "{frontier}");
    assert_eq!(store.listed(true).await, vec![json!(operation)]);
    assert!(store.listed(false).await.is_empty());
    // The header gives the bound type, naming the typing record it came from.
    let header = store
        .call(clerk(), "operation.get", json!({"id": operation}))
        .await;
    assert_eq!(header["type"]["id"], "review", "{header}");
    assert_eq!(header["type"]["version"], 1, "{header}");
    assert_eq!(header["type"]["namespace"], TYPES, "{header}");
    assert!(header["type"]["typed_by"].is_i64(), "{header}");
    let listed = store
        .call(clerk(), "operation.list", json!({"typed": true}))
        .await;
    assert_eq!(listed["headers"][0]["type"], header["type"], "{listed}");
    // type selects the operation by the type its typing record names, and no other type does.
    for (type_id, expected) in [("review", vec![json!(operation)]), ("routed", vec![])] {
        let listed = store
            .call(clerk(), "operation.list", json!({"type": type_id}))
            .await;
        let ids: Vec<Value> = listed["headers"]
            .as_array()
            .unwrap_or_else(|| panic!("headers in {listed}"))
            .iter()
            .map(|header| header["operation_id"].clone())
            .collect();
        assert_eq!(ids, expected, "{type_id}: {listed}");
    }

    // From the typing record on, an act names its step and a binding gives no role.
    store
        .record(
            &operation,
            json!([{"kind": "act", "key": "act-issue", "step": "issue", "observed_at": D3}]),
        )
        .await
        .expect("an act of a step");
    let role = store
        .record(
            &operation,
            json!([{"kind": "binding", "key": "bind-2", "slot": "office",
                "identity": {"kind": "person", "key": "c2"}, "role": "clerk", "observed_at": D3}]),
        )
        .await
        .expect_err("a role on a typed operation");
    assert!(role.contains("role"), "{role}");
    let frontier = store.read("operation.frontier", &operation).await;
    assert_eq!(step_status(&frontier, "issue"), "done", "{frontier}");

    let conform = store.read("operation.conform", &operation).await;
    assert_eq!(conform["pinned"], true, "{conform}");
    assert_eq!(conform["type"]["namespace"], TYPES, "{conform}");
    assert!(departures(&conform, "unplaced_act").is_empty(), "{conform}");
    let trace = store.read("operation.trace", &operation).await;
    assert_eq!(
        trace["elements"].as_array().map(Vec::len),
        Some(2),
        "{trace}"
    );
    let resolve = store
        .refused(
            "operation.resolve",
            json!({"operation": operation, "form": "TYPING-TERMS"}),
        )
        .await;
    assert!(resolve.contains("operation_typed"), "{resolve}");
}

// An act before the typing record that fits no step is not refused: it is history, and conform
// lists it.
#[tokio::test]
async fn an_earlier_act_that_fits_no_step_is_history() {
    let store = Store::new().await;
    store.published(true).await;
    let operation = store
        .untyped(&[
            act("act-prepare", "prepare", D1),
            act("act-file", "file", D1),
        ])
        .await;
    store
        .record(&operation, json!([typing("type-it")]))
        .await
        .expect("typing recorded");
    let frontier = store.read("operation.frontier", &operation).await;
    assert_eq!(step_status(&frontier, "prepare"), "done", "{frontier}");
    let conform = store.read("operation.conform", &operation).await;
    let unplaced = departures(&conform, "unplaced_act");
    assert_eq!(unplaced.len(), 1, "{conform}");
}

#[tokio::test]
async fn a_typing_record_is_refused_unless_it_binds_once_alone_to_an_approved_version() {
    let store = Store::new().await;
    store.published(false).await;
    let operation = store.untyped(&[act("act-prepare", "prepare", D1)]).await;
    let unapproved = store
        .record(&operation, json!([typing("type-it")]))
        .await
        .expect_err("not approved");
    assert!(unapproved.contains("type_not_approved"), "{unapproved}");

    let store = Store::new().await;
    store.published(true).await;
    let operation = store.untyped(&[]).await;
    let mixed = store
        .record(
            &operation,
            json!([typing("type-it"), act("act-prepare", "prepare", D1)]),
        )
        .await
        .expect_err("not alone");
    assert!(mixed.contains("typing_not_alone"), "{mixed}");
    store
        .record(&operation, json!([typing("type-it")]))
        .await
        .expect("typing recorded");
    let twice = store
        .record(&operation, json!([typing("type-again")]))
        .await
        .expect_err("typed twice");
    assert!(twice.contains("operation_typed"), "{twice}");

    let opened_typed = store
        .call(
            clerk(),
            "operation.open",
            json!({"type": "review", "type_namespace": TYPES, "observed_at": D0,
                "bindings": {"office": {"kind": "person", "key": "c1"}}}),
        )
        .await;
    let opened_typed = opened_typed["operation_id"].as_str().expect("operation id");
    let typed = store
        .refused(
            "operation.record",
            json!({"operation": opened_typed, "items": [typing("type-it")]}),
        )
        .await;
    assert!(typed.contains("operation_typed"), "{typed}");
}

// A retry of items written before the typing record replays them: a held key is read by its
// digest, not checked again against the type the operation took since. Another item under a held
// key is still refused.
#[tokio::test]
async fn an_earlier_item_retried_after_the_typing_record_is_replayed() {
    let store = Store::new().await;
    store.published(true).await;
    let operation = store.untyped(&[act("act-prepare", "prepare", D1)]).await;
    store
        .record(&operation, json!([typing("type-it")]))
        .await
        .expect("typing recorded");
    let binding = json!({"kind": "binding", "key": "bind-me", "slot": "me",
        "identity": {"kind": "person", "key": "c1"}, "role": "clerk", "observed_at": D0});
    let again = store
        .record(
            &operation,
            json!([binding, act("act-prepare", "prepare", D1)]),
        )
        .await
        .expect("the earlier items replayed");
    assert_eq!(again["recorded"][0]["replayed"], true, "{again}");
    assert_eq!(again["recorded"][1]["replayed"], true, "{again}");
    let other = store
        .record(&operation, json!([act("act-prepare", "prepare", D3)]))
        .await
        .expect_err("another item under a held key");
    assert!(other.contains("caller_key_conflict"), "{other}");
}

// An act written before the typing record is placed on the records written before it, in the
// order they were written. A record written after the typing record is no part of that fit,
// however early it was observed.
#[tokio::test]
async fn an_earlier_act_is_placed_on_the_records_written_before_it() {
    let store = Store::new().await;
    store.published(true).await;
    store
        .call(
            author(),
            "operation.define",
            json!({"document": {"operation_types": [routed()]}}),
        )
        .await;
    store.approve("routed").await;
    let operation = store.untyped(&[act("act-local", "local", D2)]).await;
    store
        .record(
            &operation,
            json!([{"kind": "typing", "key": "type-it", "type": "routed", "version": 1,
                "type_namespace": TYPES, "observed_at": D2}]),
        )
        .await
        .expect("typing recorded");
    store
        .record(
            &operation,
            json!([{"kind": "act", "key": "act-prepare", "step": "prepare", "observed_at": D0}]),
        )
        .await
        .expect("an act observed before the earlier act");
    let frontier = store.read("operation.frontier", &operation).await;
    assert_eq!(step_status(&frontier, "prepare"), "done", "{frontier}");
    assert_ne!(step_status(&frontier, "local"), "done", "{frontier}");
    // conform on the bound version leaves the earlier act unplaced, as the frontier does.
    let conform = store.read("operation.conform", &operation).await;
    assert_eq!(conform["pinned"], true, "{conform}");
    assert_eq!(departures(&conform, "unplaced_act").len(), 1, "{conform}");
}

// An observation written before the typing record is read as the frontier reads it: on a version
// that does not hold its word it is left out, so an act it sent back stays done.
#[tokio::test]
async fn an_earlier_sent_back_observation_is_read_as_the_frontier_reads_it() {
    let store = Store::new().await;
    store.published(true).await;
    store
        .call(
            clerk(),
            "operation.define",
            json!({"document": {"word_list": {"version": 1,
                "words": [{"word": "returned", "means": "sent_back"}]}}}),
        )
        .await;
    let operation = store
        .untyped(&[
            act("act-prepare", "prepare", D1),
            json!({"kind": "observation", "key": "sent-back", "word": "returned",
                "producer": "registry", "about": ["act-prepare"], "observed_at": D1}),
        ])
        .await;
    store
        .record(&operation, json!([typing("type-it")]))
        .await
        .expect("typing recorded");
    let frontier = store.read("operation.frontier", &operation).await;
    assert_eq!(step_status(&frontier, "prepare"), "done", "{frontier}");
    let conform = store.read("operation.conform", &operation).await;
    assert_eq!(conform["pinned"], true, "{conform}");
    let prepare_missing = departures(&conform, "required_step_missing")
        .into_iter()
        .filter(|row| row["step"] == "prepare")
        .count();
    assert_eq!(prepare_missing, 0, "{conform}");
}

/// Two slots of different roles: `office` (clerk) prepares and issues, `desk` (reviewer) checks.
fn split() -> Value {
    json!({"id": "split", "version": 1,
        "slots": [{"name": "office", "kind": "person", "role": "clerk"},
            {"name": "desk", "kind": "person", "role": "reviewer"}],
        "steps": [{"name": "prepare", "by": "office"},
            {"name": "check", "by": "desk", "after": ["prepare"]},
            {"name": "issue", "by": "office", "after": ["check"], "outcome": true}],
        "approvers": {"slot:office": ["auditor"], "slot:desk": ["auditor"],
            "outcome": ["auditor"]}})
}

// An act written before the typing record takes its slot from the bindings written before it: a
// binding of another role in the same untyped slot, written after the act, does not change where
// the act fits. Written before the act, the same binding leaves the slot's choice undecided and
// the act fits no step.
#[tokio::test]
async fn a_binding_written_after_an_earlier_act_does_not_move_it() {
    let mut prepared = Vec::new();
    let mut unplaced = Vec::new();
    for after in [true, false] {
        let store = Store::new().await;
        for who in [author(), clerk()] {
            store
                .call(
                    who,
                    "forms.load",
                    json!({"document": {
                        "form_id": "TYPING-ROLES", "revision": "r1", "title": "Typing roles",
                        "source": {"url": "https://forms.example/roles.pdf",
                            "sha256": "4".repeat(64)},
                        "terms": {"kinds": ["person"], "roles": ["reviewer"]},
                        "fields": [], "items": []}}),
                )
                .await;
        }
        store
            .call(
                author(),
                "operation.define",
                json!({"document": {"operation_types": [split()]}}),
            )
            .await;
        store
            .call(
                clerk(),
                "operation.define",
                json!({"document": {"approver_list": {"version": 1,
                    "approvers": [{"actor": AUDITOR, "roles": ["auditor"]}]}}}),
            )
            .await;
        store.approve("split").await;
        let other = json!({"kind": "binding", "key": "bind-other", "slot": "me",
            "identity": {"kind": "person", "key": "r1"}, "role": "reviewer", "observed_at": D0});
        let prepare = act("act-prepare", "prepare", D1);
        let items = if after {
            [prepare, other]
        } else {
            [other, prepare]
        };
        let operation = store.untyped(&items).await;
        store
            .record(
                &operation,
                json!([{"kind": "typing", "key": "type-it", "type": "split", "version": 1,
                    "type_namespace": TYPES, "observed_at": D2}]),
            )
            .await
            .expect("typing recorded");
        let frontier = store.read("operation.frontier", &operation).await;
        prepared.push(step_status(&frontier, "prepare") == "done");
        // conform on the bound version places the act as the frontier does.
        let conform = store.read("operation.conform", &operation).await;
        assert_eq!(conform["pinned"], true, "{conform}");
        unplaced.push(departures(&conform, "unplaced_act").len());
    }
    assert_eq!(prepared, [true, false]);
    assert_eq!(unplaced, [0, 1]);
}

// On a typed operation a typing item under another key is refused as operation_typed before the
// version it names is looked up, whether that version is unpublished or no type of the name is.
#[tokio::test]
async fn a_second_typing_key_is_refused_as_typed_before_any_lookup() {
    let store = Store::new().await;
    store.published(true).await;
    let operation = store.untyped(&[]).await;
    store
        .record(&operation, json!([typing("type-it")]))
        .await
        .expect("typing recorded");
    for (type_id, version) in [("review", 2), ("absent", 1)] {
        let refused = store
            .record(
                &operation,
                json!([{"kind": "typing", "key": "type-again", "type": type_id,
                    "version": version, "type_namespace": TYPES, "observed_at": D2}]),
            )
            .await
            .expect_err("a second typing key");
        assert!(refused.contains("operation_typed"), "{type_id}: {refused}");
    }
}

// A retry of the typing record is read from the record the operation holds, so it replays after
// a lookup of the version it names would answer otherwise: here the office publishes a type of
// the same name and version, and a lookup with no type namespace then finds two.
#[tokio::test]
async fn a_typing_record_retried_after_the_lookup_changes_is_replayed() {
    let store = Store::new().await;
    store.published(true).await;
    let operation = store.untyped(&[]).await;
    let unnamed = json!({"kind": "typing", "key": "type-it", "type": "review", "version": 1,
        "observed_at": D2});
    store
        .record(&operation, json!([unnamed.clone()]))
        .await
        .expect("typing found by lookup");
    store
        .call(
            clerk(),
            "operation.define",
            json!({"document": {"operation_types": [review()]}}),
        )
        .await;
    let again = store
        .record(&operation, json!([unnamed]))
        .await
        .expect("the typing record replayed");
    assert_eq!(again["recorded"][0]["replayed"], true, "{again}");
    let header = store
        .call(clerk(), "operation.get", json!({"id": operation}))
        .await;
    assert_eq!(header["type"]["namespace"], TYPES, "{header}");
    let other = store
        .record(
            &operation,
            json!([{"kind": "typing", "key": "type-it", "type": "review", "version": 2,
                "observed_at": D2}]),
        )
        .await
        .expect_err("another version under the typing key");
    assert!(other.contains("caller_key_conflict"), "{other}");
}

// conform reads at most 4096 records of an operation; the typing record is no record of its
// history and is not counted.
#[tokio::test]
async fn the_typing_record_is_not_counted_in_the_conform_limit() {
    let store = Store::new().await;
    store.published(true).await;
    // The binding untyped writes and 4095 facts: 4096 records.
    let operation = store.untyped(&[]).await;
    let facts: Vec<Value> = (0..4095)
        .map(|index| {
            json!({"kind": "fact", "key": format!("fact-{index}"), "field": "note",
                "value": index.to_string(), "observed_at": D1})
        })
        .collect();
    for batch in facts.chunks(1000) {
        store
            .record(&operation, json!(batch))
            .await
            .expect("facts recorded");
    }
    store
        .record(&operation, json!([typing("type-it")]))
        .await
        .expect("typing recorded");
    let conform = store.read("operation.conform", &operation).await;
    assert_eq!(conform["pinned"], true, "{conform}");
    store
        .record(
            &operation,
            json!([{"kind": "act", "key": "over", "step": "issue", "observed_at": D3}]),
        )
        .await
        .expect("one more act");
    let over = store
        .refused("operation.conform", json!({"operation": operation}))
        .await;
    assert!(over.contains("record limit"), "{over}");
}

/// The digest `operation.record` gives a record whose item stated its observed time: blake3 over
/// the canonical form of the payload and that time.
fn payload_digest(payload: &Value, observed_at_us: &Value) -> String {
    fn sorted(value: &Value) -> Value {
        match value {
            Value::Object(map) => {
                let mut keys: Vec<&String> = map.keys().collect();
                keys.sort();
                Value::Object(
                    keys.into_iter()
                        .map(|key| (key.clone(), sorted(&map[key])))
                        .collect(),
                )
            }
            Value::Array(items) => Value::Array(items.iter().map(sorted).collect()),
            other => other.clone(),
        }
    }
    let envelope = json!({"payload": payload, "observed_at_us": observed_at_us});
    let bytes = serde_json::to_string(&sorted(&envelope)).expect("envelope");
    format!("blake3:{}", blake3::hash(bytes.as_bytes()).to_hex())
}

/// The typing record of `operation` in a records document.
fn typing_record<'a>(document: &'a mut Value, operation: &str) -> &'a mut Value {
    document["operations"]
        .as_array_mut()
        .expect("operations")
        .iter_mut()
        .find(|entry| entry["operation_id"] == operation)
        .expect("the operation")["records"]
        .as_array_mut()
        .expect("records")
        .iter_mut()
        .find(|record| record["kind"] == "typing")
        .expect("the typing record")
}

/// Sets `key` of the typing record payload of `operation` to `value`, its record digest restated
/// so the document is otherwise sound.
fn alter_typing(document: &mut Value, operation: &str, key: &str, value: Value) {
    let record = typing_record(document, operation);
    record["payload"][key] = value;
    let restated = payload_digest(&record["payload"], &record["observed_at_us"]);
    record["payload_digest"] = json!(restated);
}

/// Gives the typing record of `operation` another version digest.
fn alter_digest(document: &mut Value, operation: &str) {
    let zeros = json!(format!("blake3:{}", "0".repeat(64)));
    alter_typing(document, operation, "digest", zeros);
}

// An operation typed by a typing record is exported with that record. import_records checks it as
// record checks the item, against the namespace the import writes: the version must be approved
// there, its digest must be the published version's, and it must be the only typing of an
// operation opened with no type. A refused import writes nothing.
#[tokio::test]
async fn an_imported_typing_record_is_checked_against_the_namespace_it_is_written_in() {
    let source = Store::new().await;
    source.published(true).await;
    let operation = source.untyped(&[act("act-prepare", "prepare", D1)]).await;
    source
        .record(&operation, json!([typing("type-it")]))
        .await
        .expect("typing recorded");
    let second = source.untyped(&[]).await;
    source
        .record(&second, json!([typing("type-it")]))
        .await
        .expect("typing recorded");
    let pair = source
        .call(
            clerk(),
            "operation.export_records",
            json!({"ids": [operation, second]}),
        )
        .await;
    let mut exported = pair.clone();
    exported["operations"]
        .as_array_mut()
        .expect("operations")
        .retain(|entry| entry["operation_id"] == operation.as_str());
    assert_eq!(exported["operations"].as_array().map(Vec::len), Some(1));
    let opened_typed = source
        .call(
            clerk(),
            "operation.open",
            json!({"type": "review", "type_namespace": TYPES, "observed_at": D0,
                "bindings": {"office": {"kind": "person", "key": "c1"}}}),
        )
        .await;
    let opened_entry = source
        .call(
            clerk(),
            "operation.export_records",
            json!({"ids": [opened_typed["operation_id"]]}),
        )
        .await["operations"][0]
        .clone();
    let pinned = opened_entry["definition"].clone();
    assert!(pinned.is_object(), "{pinned}");

    // The same version published in another store, not yet approved in its office.
    let target = Store::new().await;
    target.published(false).await;
    let held = &target;
    let import = move |document: Value| async move {
        held.refused("operation.import_records", json!({"document": document}))
            .await
    };
    let unapproved = import(exported.clone()).await;
    assert!(unapproved.contains("type_not_approved"), "{unapproved}");

    let mut altered = exported.clone();
    alter_digest(&mut altered, &operation);
    let mismatch = import(altered).await;
    assert!(mismatch.contains("definition_mismatch"), "{mismatch}");

    let mut twice = exported.clone();
    let mut again = typing_record(&mut twice, &operation).clone();
    let records = twice["operations"][0]["records"]
        .as_array_mut()
        .expect("records");
    again["sequence"] = json!(records.len() + 1);
    again["caller_key"] = json!("type-again");
    records.push(again);
    let two = import(twice.clone()).await;
    assert!(two.contains("operation_typed"), "{two}");

    let mut both = exported.clone();
    both["operations"][0]["definition"] = pinned;
    let opened = import(both).await;
    assert!(opened.contains("operation_typed"), "{opened}");

    // Into the types namespace, which publishes review: two typing records are still
    // operation_typed, checked before the namespace is, and one is refused for the namespace.
    let publishing = |document: Value| async move {
        held.dispatch(
            author(),
            "operation.import_records",
            json!({"document": document}),
        )
        .await
        .expect_err("an import into the types namespace is refused")
    };
    let typed_there = publishing(twice).await;
    assert!(typed_there.contains("operation_typed"), "{typed_there}");
    let there = publishing(exported.clone()).await;
    assert!(there.contains("instance_in_type_namespace"), "{there}");

    // Pins are checked in document order: a typing record naming a type nobody publishes, ahead of
    // an operation opened with a type at another digest, is definition_missing, and behind it
    // definition_mismatch.
    let mut absent = exported.clone();
    alter_typing(&mut absent, &operation, "type", json!("absent"));
    let mut mismatched = opened_entry;
    mismatched["definition"]["digest"] = json!(format!("blake3:{}", "0".repeat(64)));
    let mut ahead = absent.clone();
    ahead["operations"]
        .as_array_mut()
        .expect("operations")
        .push(mismatched.clone());
    let missing_first = import(ahead).await;
    assert!(
        missing_first.contains("definition_missing"),
        "{missing_first}"
    );
    let mut behind = absent;
    behind["operations"]
        .as_array_mut()
        .expect("operations")
        .insert(0, mismatched);
    let mismatch_first = import(behind).await;
    assert!(
        mismatch_first.contains("definition_mismatch"),
        "{mismatch_first}"
    );

    // Approved in the office the import writes: a document holding a sound operation and one
    // refused writes neither.
    target.approve("review").await;
    let mut mixed = pair.clone();
    alter_digest(&mut mixed, &second);
    let one_refused = import(mixed).await;
    assert!(one_refused.contains("definition_mismatch"), "{one_refused}");

    // The pair as exported is written, so no refused import above wrote either operation, and the
    // first reads against the bound version.
    let imported = target
        .call(
            clerk(),
            "operation.import_records",
            json!({"document": pair}),
        )
        .await;
    let mut written: Vec<&str> = imported["operations"]
        .as_array()
        .unwrap_or_else(|| panic!("operations in {imported}"))
        .iter()
        .filter_map(Value::as_str)
        .collect();
    written.sort_unstable();
    let mut expected = vec![operation.as_str(), second.as_str()];
    expected.sort_unstable();
    assert_eq!(written, expected, "{imported}");
    let frontier = target.read("operation.frontier", &operation).await;
    assert_eq!(step_status(&frontier, "prepare"), "done", "{frontier}");
}

// The untyped role and the typed slot both carry the issuing class, but typing is a
// present-day classification even when the frontier reads history from before the typing record.
#[tokio::test]
async fn issuer_mapping_crosses_typing_and_respects_the_history_basis() {
    let store = Store::new().await;
    for who in [author(), clerk()] {
        for document in [
            json!({"form_id":"CERT", "revision":"1", "title":"Certificate",
                "source":{"url":"https://forms.example/cert.pdf", "sha256":"1".repeat(64)},
                "document_type":{"id":"certificate", "name":"Certificate", "origin":"third_party", "issuer_class":"court"},
                "terms":{"roles":[{"name":"clerk", "issuer_classes":["court"]}]}}),
            json!({"form_id":"APP", "revision":"1", "title":"Application",
                "source":{"url":"https://forms.example/app.pdf", "sha256":"2".repeat(64)},
                "document_type":{"id":"application", "name":"Application", "origin":"applicant"},
                "items":[{"label":"Certificate", "page":1, "order":1, "item_kind":"attachment",
                    "relation":"requires", "filled_by":"applicant", "document_type":"certificate", "necessity":"required"}]}),
        ] {
            store
                .call(who.clone(), "forms.load", json!({"document":document}))
                .await;
        }
    }
    store.call(author(), "operation.define", json!({"document":{"operation_types":[{
        "id":"issuer-review", "version":1,
        "slots":[{"name":"office", "kind":"person", "role":"clerk", "issuer_classes":["court"]}],
        "steps":[{"name":"submit", "by":"office", "document_type":"application", "documents_required":true, "outcome":true}],
        "approvers":{"slot:office":["auditor"], "outcome":["auditor"]}
    }]}})).await;
    store
        .call(
            clerk(),
            "operation.define",
            json!({"document":{"approver_list":{"version":1,
        "approvers":[{"actor":AUDITOR, "roles":["auditor"]}]}}}),
        )
        .await;
    store.approve("issuer-review").await;

    let missing = |view: &Value| {
        view["items"]
            .as_array()
            .expect("frontier items")
            .iter()
            .filter(|item| {
                item["kind"] == "document_missing" && item["document_type"] == "certificate"
            })
            .count()
    };
    for (issuer, expected) in [("c1", 0), ("other", 1)] {
        let document = json!({"kind":"document", "key":"certificate", "document_type":"certificate",
            "reference":"copy", "digest":format!("sha256:{}", "3".repeat(64)),
            "issued_by":{"kind":"person", "key":issuer}, "observed_at":D1});
        let operation = store.untyped(&[document]).await;
        let before = store
            .call(
                clerk(),
                "operation.frontier",
                json!({"operation":operation, "forms":["APP"], "as_of":D1}),
            )
            .await;
        assert_eq!(before["assessment"]["type"], "not_assessed", "{before}");
        assert_eq!(missing(&before), expected, "{before}");

        store
            .record(
                &operation,
                json!([{"kind":"typing", "key":"typed", "type":"issuer-review",
            "version":1, "type_namespace":TYPES, "observed_at":D2}]),
            )
            .await
            .expect("typing approved");
        // D1 precedes typing's observed time. The bound type still selects the typed frontier.
        let at_document = store
            .call(
                clerk(),
                "operation.frontier",
                json!({"operation":operation, "as_of":D1, "basis":"observed"}),
            )
            .await;
        assert!(
            at_document["steps"]
                .as_array()
                .is_some_and(|steps| !steps.is_empty()),
            "{at_document}"
        );
        assert_eq!(missing(&at_document), expected, "{at_document}");
        let before_document = store
            .call(
                clerk(),
                "operation.frontier",
                json!({"operation":operation, "as_of":D0, "basis":"observed"}),
            )
            .await;
        assert!(
            before_document["steps"]
                .as_array()
                .is_some_and(|steps| !steps.is_empty()),
            "{before_document}"
        );
        assert_eq!(missing(&before_document), 1, "{before_document}");
        // The records were written now, not in 2001, so the same cut on recorded time sees none.
        let recorded = store
            .call(
                clerk(),
                "operation.frontier",
                json!({"operation":operation, "as_of":D1, "basis":"recorded"}),
            )
            .await;
        assert!(
            recorded["steps"]
                .as_array()
                .is_some_and(|steps| !steps.is_empty()),
            "{recorded}"
        );
        assert_eq!(missing(&recorded), 1, "{recorded}");
    }
}

// operation.check on a typed operation names, for an act recorded before typing, the recorded type
// of the document the act names before its step's type, and the step's type when it names none
// (ADR-222 A45.4).
#[tokio::test]
async fn a_typed_check_takes_the_named_documents_type_before_the_steps() {
    let store = Store::new().await;
    for who in [author(), clerk()] {
        for (form, id, name, digit) in [
            ("APP", "application", "Application", "1"),
            ("LET", "letter", "Letter", "2"),
        ] {
            store
                .call(
                    who.clone(),
                    "forms.load",
                    json!({"document": {"form_id": form, "revision": "1", "title": name,
                        "source": {"url": format!("https://forms.example/{id}.pdf"),
                            "sha256": digit.repeat(64)},
                        "document_type": {"id": id, "name": name, "origin": "applicant"},
                        "fields": [], "items": []}}),
                )
                .await;
        }
    }
    store
        .call(
            author(),
            "operation.define",
            json!({"document": {"operation_types": [{"id": "filed", "version": 1,
                "slots": [{"name": "office", "kind": "person", "role": "clerk"}],
                "steps": [{"name": "file", "by": "office", "document_type": "application",
                    "outcome": true}],
                "approvers": {"slot:office": ["auditor"], "outcome": ["auditor"]}}]}}),
        )
        .await;
    store
        .call(
            clerk(),
            "operation.define",
            json!({"document": {"approver_list": {"version": 1,
                "approvers": [{"actor": AUDITOR, "roles": ["auditor"]}]}}}),
        )
        .await;
    store.approve("filed").await;
    let operation = store
        .untyped(&[
            json!({"kind": "document", "key": "letter-1", "document_type": "letter",
                "reference": "ref-letter", "digest": format!("sha256:{}", "3".repeat(64)),
                "issued_by": {"kind": "person", "key": "c1"}, "observed_at": D1}),
        ])
        .await;
    // One change key per call: the first change names the letter, the next names no document.
    for items in [
        json!([{"kind": "fact", "key": "fee-1", "field": "permit fee", "value": 120,
                "change": "first", "observed_at": D1},
            {"kind": "act", "key": "on-letter", "act_type": "file", "by": "me",
                "document": "letter-1", "change": "first", "observed_at": D1}]),
        json!([{"kind": "fact", "key": "fee-2", "field": "permit fee", "value": 150,
                "change": "next", "observed_at": D1},
            {"kind": "act", "key": "unnamed", "act_type": "file", "by": "me",
                "change": "next", "observed_at": D1}]),
    ] {
        store
            .record(&operation, items)
            .await
            .expect("untyped change");
    }
    store
        .record(
            &operation,
            json!([{"kind": "typing", "key": "typed", "type": "filed", "version": 1,
                "type_namespace": TYPES, "observed_at": D2}]),
        )
        .await
        .expect("typing approved");
    let checked = store
        .call(clerk(), "operation.check", json!({"operation": operation}))
        .await;
    let differing: Vec<_> = checked["findings"]
        .as_array()
        .unwrap_or_else(|| panic!("findings in {checked}"))
        .iter()
        .filter(|finding| finding["kind"] == "values_differ")
        .collect();
    assert_eq!(differing.len(), 1, "{checked}");
    let values = differing[0]["values"].as_array().expect("values");
    assert_eq!(values.len(), 2, "{checked}");
    // The step declares application; the letter's own record says letter, and that wins.
    assert_eq!(
        values[0]["documents"],
        json!([{"act": "on-letter", "step": "file", "document": "letter-1",
            "document_type": "letter"}]),
        "{checked}"
    );
    assert_eq!(
        values[1]["documents"],
        json!([{"act": "unnamed", "step": "file", "document": null,
            "document_type": "application"}]),
        "{checked}"
    );
}
