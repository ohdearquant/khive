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
        if !approved {
            return;
        }
        let contract = self
            .call(
                auditor(),
                "operation.contract",
                json!({"type": "review", "version": 1, "type_namespace": TYPES}),
            )
            .await;
        for part in contract["parts"].as_array().expect("parts") {
            self.call(
                auditor(),
                "operation.approve",
                json!({"type": "review", "version": 1, "type_namespace": TYPES,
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
