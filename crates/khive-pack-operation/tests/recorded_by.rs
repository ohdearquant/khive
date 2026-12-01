//! Who recorded each record (ADR-222 Amendment 11, A11.1 and A11.2), run against an in-memory
//! store with the joint filing of the acceptance cases. Two actors write the same namespace.

use std::sync::{Arc, Mutex};

use khive_pack_operation::OperationPack;
use khive_runtime::{
    AllowAllGate, Gate, GateDecision, GateError, GateRequest, KhiveRuntime, PackRegistry,
    RequestIdentity, RuntimeConfig, VerbRegistry, VerbRegistryBuilder,
};
use khive_storage::{SqlRow, SqlStatement, SqlValue};
use khive_types::Pack;
use serde_json::{json, Value};

use khive_pack_forms as _;
use khive_pack_kg as _;

const TYPES: &str = "filing-types";
const X: &str = "clerk-x";
const Y: &str = "clerk-y";

/// Keeps the verb and the actor of every request the gate is asked about, which are the verb
/// and the actor of the audit event the dispatch leaves.
#[derive(Debug, Default)]
struct Seen {
    requests: Mutex<Vec<(String, String)>>,
}

impl Seen {
    fn take(&self) -> Vec<(String, String)> {
        std::mem::take(&mut *self.requests.lock().expect("seen requests"))
    }
}

impl Gate for Seen {
    fn check(&self, request: &GateRequest) -> Result<GateDecision, GateError> {
        self.requests
            .lock()
            .expect("seen requests")
            .push((request.verb.clone(), request.actor.id.clone()));
        AllowAllGate.check(request)
    }
}

fn author() -> RequestIdentity {
    RequestIdentity {
        namespace: TYPES.to_owned(),
        actor_id: Some("type-author".to_owned()),
        ..Default::default()
    }
}

/// An actor that writes operations in the default namespace and reads the types.
fn clerk(actor: &str) -> RequestIdentity {
    RequestIdentity {
        namespace: "local".to_owned(),
        actor_id: Some(actor.to_owned()),
        visible_namespaces: vec![TYPES.to_owned()],
        ..Default::default()
    }
}

fn person(key: &str) -> Value {
    json!({"kind": "person", "key": key})
}

fn request() -> Value {
    json!({"kind": "act", "key": "request-1", "step": "request"})
}

fn channel() -> Value {
    json!({"kind": "fact", "key": "channel", "field": "channel", "value": "paper"})
}

struct Store {
    registry: VerbRegistry,
    runtime: KhiveRuntime,
    seen: Arc<Seen>,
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
            actor_id: Some(X.to_owned()),
            ..RuntimeConfig::no_embeddings()
        })
        .expect("in-memory runtime without embedding services");
        let seen = Arc::new(Seen::default());
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some(X.to_owned()));
        builder.with_gate(seen.clone());
        PackRegistry::register_packs(&packs, runtime.clone(), &mut builder)
            .expect("the operation pack and the packs it requires are discovered");
        let registry = builder.build().expect("registry");
        registry
            .apply_schema_plans_with_map(&Default::default(), runtime.backend())
            .expect("pack schema installation");
        runtime.install_edge_rules(registry.all_edge_rules());
        let store = Self {
            registry,
            runtime,
            seen,
        };
        let document: Value =
            serde_json::from_str(include_str!("fixtures/joint-filing.json")).expect("fixture");
        store
            .call(
                author(),
                "operation.define",
                json!({"document": document, "namespace": TYPES}),
            )
            .await;
        store
    }

    async fn call(&self, identity: RequestIdentity, verb: &str, params: Value) -> Value {
        self.registry
            .dispatch_with_identity(verb, params.clone(), Some(identity))
            .await
            .unwrap_or_else(|e| panic!("{verb} {params}: {e}"))
    }

    /// An operation opened by X with two applicants, the office and the preparer: four records.
    async fn opened(&self) -> String {
        let opened = self
            .call(
                clerk(X),
                "operation.open",
                json!({
                    "type": "joint-filing",
                    "bindings": {
                        "applicant": [person("a1"), person("a2")],
                        "office": {"kind": "office", "key": "registry"},
                        "preparer": person("preparer-1"),
                    }
                }),
            )
            .await;
        opened["operation_id"]
            .as_str()
            .expect("operation id")
            .to_owned()
    }

    async fn record(&self, actor: &str, operation: &str, items: Value) -> Value {
        self.call(
            clerk(actor),
            "operation.record",
            json!({"operation": operation, "items": items}),
        )
        .await
    }

    async fn rows(&self, sql: &str, operation: &str) -> Vec<SqlRow> {
        let mut reader = self.runtime.sql().reader().await.expect("sql reader");
        reader
            .query_all(SqlStatement::new(
                sql,
                vec![SqlValue::Text(operation.to_owned())],
            ))
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"))
    }

    /// `(sequence, recorded_by)` for every actor row of the operation, in sequence order.
    async fn actors(&self, operation: &str) -> Vec<(i64, String)> {
        self.rows(
            "SELECT sequence, recorded_by FROM operation_record_actors \
             WHERE operation_id = ?1 ORDER BY sequence",
            operation,
        )
        .await
        .iter()
        .map(|row| {
            (
                row.i64("sequence").expect("sequence"),
                row.text("recorded_by").expect("recorded_by").to_owned(),
            )
        })
        .collect()
    }

    async fn record_count(&self, operation: &str) -> i64 {
        self.rows(
            "SELECT COUNT(*) AS count FROM operation_records WHERE operation_id = ?1",
            operation,
        )
        .await[0]
            .i64("count")
            .expect("count")
    }

    async fn execute(&self, sql: &str, params: Vec<SqlValue>) -> Result<u64, String> {
        let mut writer = self.runtime.sql().writer().await.expect("sql writer");
        writer
            .execute(SqlStatement::new(sql, params))
            .await
            .map_err(|e| e.to_string())
    }
}

#[tokio::test]
async fn a_record_call_names_its_actor_in_the_reply_and_in_one_row_per_record() {
    let store = Store::new().await;
    let operation = store.opened().await;
    let reply = store
        .record(X, &operation, json!([request(), channel()]))
        .await;
    assert_eq!(
        reply["recorded"],
        json!([
            {"key": "request-1", "sequence": 5, "replayed": false, "recorded_by": X},
            {"key": "channel", "sequence": 6, "replayed": false, "recorded_by": X}
        ])
    );
    // The four bindings `open` wrote and the two records, one actor row each.
    let expected: Vec<(i64, String)> = (1..=6).map(|sequence| (sequence, X.to_owned())).collect();
    assert_eq!(store.actors(&operation).await, expected);
    assert_eq!(store.record_count(&operation).await, 6);
}

#[tokio::test]
async fn a_replay_by_another_actor_writes_nothing_and_names_the_first_actor() {
    let store = Store::new().await;
    let operation = store.opened().await;
    store.record(X, &operation, json!([request()])).await;
    store.seen.take();

    let replay = store.record(Y, &operation, json!([request()])).await;
    assert_eq!(
        replay["recorded"],
        json!([{"key": "request-1", "sequence": 5, "replayed": true, "recorded_by": X}])
    );
    assert_eq!(store.record_count(&operation).await, 5);
    assert_eq!(store.actors(&operation).await.len(), 5);
    let audited: Vec<(String, String)> = store
        .seen
        .take()
        .into_iter()
        .filter(|(verb, _)| verb == "operation.record")
        .collect();
    assert_eq!(
        audited,
        vec![("operation.record".to_owned(), Y.to_owned())],
        "the replaying call is audited under its own actor"
    );

    // `bind` replies the same way.
    let bind = json!({"operation": operation, "slot": "applicant", "identity": person("a3"),
        "key": "bind-a3"});
    let first = store.call(clerk(X), "operation.bind", bind.clone()).await;
    assert_eq!(first["replayed"], false, "{first}");
    assert_eq!(first["recorded_by"], X, "{first}");
    let again = store.call(clerk(Y), "operation.bind", bind).await;
    assert_eq!(again["replayed"], true, "{again}");
    assert_eq!(again["sequence"], first["sequence"], "{again}");
    assert_eq!(again["recorded_by"], X, "{again}");
}

/// A store from before the amendment holds records with no actor row.
#[tokio::test]
async fn a_record_with_no_actor_row_replays_with_no_actor() {
    let store = Store::new().await;
    let operation = store.opened().await;
    store.record(X, &operation, json!([request()])).await;
    store
        .execute("DROP TRIGGER operation_record_actors_no_delete", vec![])
        .await
        .expect("drop the delete trigger");
    store
        .execute(
            "DELETE FROM operation_record_actors WHERE operation_id = ?1",
            vec![SqlValue::Text(operation.clone())],
        )
        .await
        .expect("remove the actor rows");

    let replay = store.record(Y, &operation, json!([request()])).await;
    assert_eq!(replay["recorded"][0]["replayed"], true, "{replay}");
    assert!(replay["recorded"][0]["recorded_by"].is_null(), "{replay}");
    // A new record written beside them is still attributed.
    let new = store.record(Y, &operation, json!([channel()])).await;
    assert_eq!(new["recorded"][0]["recorded_by"], Y, "{new}");
    assert_eq!(store.actors(&operation).await, vec![(6, Y.to_owned())]);
}

#[tokio::test]
async fn the_actor_table_refuses_an_update_a_delete_and_a_second_row() {
    let store = Store::new().await;
    let operation = store.opened().await;
    store.record(X, &operation, json!([request()])).await;
    let id = || SqlValue::Text(operation.clone());
    let refusals = [
        (
            "UPDATE operation_record_actors SET recorded_by = ?2 WHERE operation_id = ?1",
            vec![id(), SqlValue::Text(Y.to_owned())],
            "operation record actors are immutable",
        ),
        (
            "DELETE FROM operation_record_actors WHERE operation_id = ?1",
            vec![id()],
            "operation record actors are immutable",
        ),
        (
            "INSERT INTO operation_record_actors (operation_id, sequence, namespace, recorded_by) \
             SELECT operation_id, sequence, namespace, ?2 FROM operation_records \
             WHERE operation_id = ?1 AND sequence = 5",
            vec![id(), SqlValue::Text(Y.to_owned())],
            "operation record actors are immutable",
        ),
        (
            "INSERT INTO operation_record_actors (operation_id, sequence, namespace, recorded_by) \
             SELECT operation_id, 99, namespace, ?2 FROM operation_records \
             WHERE operation_id = ?1 AND sequence = 5",
            vec![id(), SqlValue::Text(Y.to_owned())],
            "an operation record actor names a record in its namespace",
        ),
    ];
    for (sql, params, refusal) in refusals {
        let error = store
            .execute(sql, params)
            .await
            .expect_err(&format!("{sql} is refused"));
        assert!(error.contains(refusal), "{sql}: {error}");
    }
    let expected: Vec<(i64, String)> = (1..=5).map(|sequence| (sequence, X.to_owned())).collect();
    assert_eq!(store.actors(&operation).await, expected);
}

/// Any actor that writes the namespace may record an act, and the act counts (A6.3). The held
/// variant of this arm is added once holds are on main.
#[tokio::test]
async fn an_act_recorded_by_another_actor_counts_and_names_that_actor() {
    let store = Store::new().await;
    let operation = store.opened().await;
    let reply = store.record(Y, &operation, json!([request()])).await;
    assert_eq!(reply["recorded"][0]["recorded_by"], Y, "{reply}");
    let frontier = store
        .call(
            clerk(X),
            "operation.frontier",
            json!({"operation": operation}),
        )
        .await;
    let request = frontier["steps"]
        .as_array()
        .expect("steps")
        .iter()
        .find(|row| row["step"] == "request")
        .unwrap_or_else(|| panic!("step request in {frontier}"));
    assert_eq!(request["status"], "done", "{frontier}");
}
