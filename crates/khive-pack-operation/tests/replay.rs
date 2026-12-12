//! `operation.replay` (ADR-222 sections 10 and 12, Amendment 38) against an in-memory store: the
//! label at each moment compared with the frontier as of its time, the scoreboard row each call
//! writes, and the refusals that write nothing.

use khive_pack_operation::OperationPack;
use khive_runtime::{
    KhiveRuntime, PackRegistry, RequestIdentity, RuntimeConfig, VerbRegistry, VerbRegistryBuilder,
};
use khive_storage::types::SqlStatement;
use khive_types::Pack;
use serde_json::{json, Value};

use khive_pack_forms as _;
use khive_pack_kg as _;

const TYPES: &str = "replay-types";
const LOCAL: &str = "local";
const D0: &str = "2001-01-01T00:00:00Z";
const D1: &str = "2001-01-02T00:00:00Z";
const D2: &str = "2001-01-03T00:00:00Z";
const D3: &str = "2001-01-04T00:00:00Z";

fn identity(kind: &str, key: &str) -> Value {
    json!({"kind": kind, "key": key})
}

/// A result of the label check, about the operation.
fn label(word: &str, key: &str, at: &str) -> Value {
    json!({"kind": "observation", "key": key, "word": word, "producer": "desk",
        "check": "waiting_on", "observed_at": at})
}

fn act(step: &str, key: &str, at: &str) -> Value {
    json!({"kind": "act", "key": key, "step": step, "observed_at": at})
}

/// The clerk prepares, then the signer signs through the carrier; the check `waiting_on` names
/// the party waited on, or none.
fn chase(id: &str) -> Value {
    json!({"id": id, "version": 1,
        "slots": [{"name": "clerk", "kind": "person", "role": "clerk"},
            {"name": "signer", "kind": "person", "role": "applicant"},
            {"name": "carrier", "kind": "organisation", "role": "applicant"}],
        "status_words": ["clerk", "signer", "carrier", "none"],
        "checks": [{"name": "waiting_on", "results": ["clerk", "signer", "carrier", "none"]}],
        "steps": [{"name": "prepare", "by": "clerk"},
            {"name": "sign", "by": "signer", "via": "carrier", "after": ["prepare"],
                "outcome": true}]})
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
            let document = json!({
                "form_id": "REPLAY-TERMS", "revision": "r1", "title": "Replay vocabulary",
                "source": {"url": "https://forms.example/replay.pdf", "sha256": "3".repeat(64)},
                "terms": {"kinds": ["person", "organisation"], "roles": ["clerk", "applicant"]},
                "fields": [], "items": []
            });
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
                    owned_namespaces: vec![namespace.to_owned()],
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

    /// An operation of `type_id` with every slot bound.
    async fn open(&self, type_id: &str) -> String {
        self.call(
            LOCAL,
            "operation.open",
            json!({"type": type_id, "type_namespace": TYPES, "observed_at": D0,
                "bindings": {"clerk": identity("person", "clerk-1"),
                    "signer": identity("person", "signer-1"),
                    "carrier": identity("organisation", "carrier-1")}}),
        )
        .await["operation_id"]
            .as_str()
            .expect("operation id")
            .to_owned()
    }

    /// `replay` naming the namespace that publishes the types, a declared verb reading the
    /// operations of the default read set beside it.
    async fn replay(&self, mut params: Value) -> Result<Value, String> {
        params["namespace"] = json!(TYPES);
        self.dispatch(TYPES, "operation.replay", params).await
    }

    async fn scoreboards(&self) -> i64 {
        let mut reader = self.runtime.sql().reader().await.expect("sql reader");
        let rows = reader
            .query_all(SqlStatement::new(
                "SELECT COUNT(*) AS count FROM operation_scoreboards",
                vec![],
            ))
            .await
            .expect("scoreboard count");
        rows[0].i64("count").expect("count")
    }
}

// A38.1, A38.2, A38.7: each moment against the frontier as of its time. A label naming the via
// slot agrees and does not agree exactly; none with nothing owed agrees exactly.
#[tokio::test]
async fn each_moment_is_compared_with_what_the_frontier_owed_then() {
    let store = Store::new().await;
    store.define(chase("chase")).await;
    let operation = store.open("chase").await;
    store
        .record(
            &operation,
            json!([
                label("clerk", "m1", D1),
                label("signer", "m2", D1),
                act("prepare", "prepared", D2),
                label("carrier", "m3", D2),
                label("signer", "m4", D2),
                act("sign", "signed", D3),
                label("none", "m5", D3),
                label("clerk", "m6", D3)
            ]),
        )
        .await;
    let reply = store
        .replay(
            json!({"type": "chase", "version": 1, "operations": [operation],
            "label": "waiting_on"}),
        )
        .await
        .expect("replay");
    let row = &reply["scoreboard"];
    assert_eq!(
        row["counts"]["label"],
        json!({
            "moments": 6, "agreed": 4, "agreed_exactly": 3,
            "labels": [
                {"label": "carrier", "moments": 1, "agreed": 1, "agreed_exactly": 0},
                {"label": "clerk", "moments": 2, "agreed": 1, "agreed_exactly": 1},
                {"label": "none", "moments": 1, "agreed": 1, "agreed_exactly": 1},
                {"label": "signer", "moments": 2, "agreed": 1, "agreed_exactly": 1}
            ],
            "misses": [
                {"label": "clerk", "owed": [], "count": 1},
                {"label": "signer", "owed": ["clerk"], "count": 1}
            ]
        }),
        "{reply}"
    );
    assert_eq!(row["counts"]["operations"], 1, "{reply}");
    assert_eq!(row["counts"]["measured"], 1, "{reply}");
    assert_eq!(row["counts"]["departures"], json!([]), "{reply}");
    assert_eq!(row["namespace"], TYPES, "{reply}");
    assert_eq!(row["type"]["id"], "chase", "{reply}");
    assert_eq!(row["label"], "waiting_on", "{reply}");
    assert_eq!(row["recorded_by"], "reader", "{reply}");
    assert_eq!(store.scoreboards().await, 1);
}

// #6893 row 10 (A38.4, A38.7): ten operations give counts only, the same on a second run, with a
// row each time holding the same digests; a record added to one operation changes the
// population digest.
#[tokio::test]
async fn a_replay_writes_one_row_per_call_and_its_digests_follow_the_population() {
    let store = Store::new().await;
    store.define(chase("chase")).await;
    let mut operations = Vec::new();
    for n in 0..10 {
        let operation = store.open("chase").await;
        let word = if n % 2 == 0 { "clerk" } else { "signer" };
        store
            .record(&operation, json!([label(word, "m1", D1)]))
            .await;
        operations.push(operation);
    }
    let params = json!({"type": "chase", "version": 1, "operations": operations,
        "label": "waiting_on"});
    let first = store.replay(params.clone()).await.expect("first replay");
    let second = store.replay(params.clone()).await.expect("second replay");
    assert_eq!(store.scoreboards().await, 2);
    let (a, b) = (&first["scoreboard"], &second["scoreboard"]);
    assert_ne!(a["id"], b["id"]);
    for member in ["counts", "counts_digest", "population_digest", "type"] {
        assert_eq!(a[member], b[member], "{member}");
    }
    assert_eq!(a["counts"]["label"]["moments"], 10, "{first}");
    assert_eq!(a["counts"]["label"]["agreed"], 5, "{first}");
    assert_eq!(
        a["counts"]["label"]["misses"],
        json!([{"label": "signer", "owed": ["clerk"], "count": 5}]),
        "{first}"
    );
    let shown = first.to_string();
    for operation in &operations {
        assert!(!shown.contains(operation.as_str()), "{shown}");
    }
    for content in ["clerk-1", "signer-1", "m1", "sequence"] {
        assert!(!shown.contains(content), "{content} in {shown}");
    }

    store
        .record(&operations[3], json!([act("prepare", "prepared", D2)]))
        .await;
    let third = store.replay(params).await.expect("third replay");
    assert_ne!(
        third["scoreboard"]["population_digest"], a["population_digest"],
        "a record added to one operation changes the population digest"
    );
    assert_eq!(store.scoreboards().await, 3);
}

// A41.1 and section 9: a moment's frontier is read over every record observed at or before its
// time, whatever its sequence, so an act sharing the moment's observed time is read whether it
// was recorded before the label result or after it.
#[tokio::test]
async fn an_act_at_the_moments_time_is_read_in_either_sequence_order() {
    for act_first in [true, false] {
        let store = Store::new().await;
        store.define(chase("chase")).await;
        let operation = store.open("chase").await;
        let prepared = act("prepare", "prepared", D2);
        let waiting = label("signer", "m1", D2);
        let items = if act_first {
            json!([prepared, waiting])
        } else {
            json!([waiting, prepared])
        };
        store.record(&operation, items).await;
        let reply = store
            .replay(
                json!({"type": "chase", "version": 1, "operations": [operation],
                "label": "waiting_on"}),
            )
            .await
            .expect("replay");
        assert_eq!(
            reply["scoreboard"]["counts"]["label"],
            json!({
                "moments": 1, "agreed": 1, "agreed_exactly": 1,
                "labels": [{"label": "signer", "moments": 1, "agreed": 1, "agreed_exactly": 1}],
                "misses": []
            }),
            "act recorded first: {act_first}: {reply}"
        );
    }
}

// #6893 row 11 and A38.1, A38.3, A38.5: each refusal names its code and writes nothing.
#[tokio::test]
async fn a_refused_replay_writes_nothing() {
    let store = Store::new().await;
    store.define(chase("chase")).await;
    let mut loose = chase("chase-loose");
    loose["status_words"] = json!(["clerk", "signer", "carrier", "none", "maybe"]);
    loose["checks"] = json!([{"name": "waiting_on", "results": ["clerk", "maybe"]}]);
    store.define(loose).await;
    let mut by_check = chase("chase-check");
    by_check["steps"][1]["activated_by"] =
        json!([[{"check": {"name": "waiting_on", "result": "signer"}}]]);
    store.define(by_check).await;
    let mut by_word = chase("chase-word");
    by_word["steps"][1]["activated_by"] = json!([[{"observation": {"word": "signer"}}]]);
    store.define(by_word).await;
    let operation = store.open("chase").await;
    store
        .record(&operation, json!([label("clerk", "m1", D1)]))
        .await;

    let refused = |type_id: &str, label: &str, operations: Value| json!({"type": type_id, "version": 1, "operations": operations, "label": label});
    for (params, code, names) in [
        (
            refused("chase", "nothing", json!([operation])),
            "label_not_check",
            "nothing",
        ),
        (
            refused("chase-loose", "waiting_on", json!([operation])),
            "label_result_not_slot",
            "maybe",
        ),
        (
            refused("chase-check", "waiting_on", json!([operation])),
            "label_in_predicate",
            "the activate rule of step sign",
        ),
        (
            refused("chase-word", "waiting_on", json!([operation])),
            "label_in_predicate",
            "observation",
        ),
        (
            refused(
                "chase",
                "waiting_on",
                json!([operation, "no-such-operation"]),
            ),
            "not found",
            "no-such-operation",
        ),
    ] {
        let shown = params.to_string();
        let error = store
            .replay(params)
            .await
            .expect_err(&format!("refused: {shown}"));
        assert!(error.contains(code), "{shown}: {error}");
        assert!(error.contains(names), "{shown}: {error}");
    }
    // A type the namespace the call writes does not publish is not found there.
    let elsewhere = store
        .dispatch(
            LOCAL,
            "operation.replay",
            refused("chase", "waiting_on", json!([operation])),
        )
        .await
        .expect_err("the writing namespace publishes no chase");
    assert!(elsewhere.contains("chase"), "{elsewhere}");
    assert_eq!(store.scoreboards().await, 0, "a refusal writes nothing");
}
