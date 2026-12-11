//! The record budget of `operation.conform` and `operation.replay` over a list of operations
//! (ADR-222 A41), with a small budget passed to the bodies of the two verbs: the cut in the order
//! of the operation ids, the split the reply and the stored row carry, the highest record
//! sequence taken in the same read as the records, and the one read of each operation `propose`
//! measures both versions on.

use std::sync::Arc;
use std::time::Duration;

use khive_runtime::{
    KhiveRuntime, NamespaceToken, PackRegistry, RequestIdentity, RuntimeConfig, VerbRegistry,
    VerbRegistryBuilder,
};
use khive_types::{Namespace, Pack};
use serde_json::{json, Value};
use tokio::sync::Notify;

use khive_pack_forms as _;
use khive_pack_kg as _;

use crate::trace::{change_groups, TraceRecord};

use super::conformance::{AFTER_RECORDS_READ, CONFORM_RECORD_LIMIT};
use super::conforming::{in_read, Version, CALL_RECORD_BUDGET, RECORD_LIMIT_READ};
use super::proposing::digest_of;
use super::replaying::Moments;
use super::{stmt, Applied, OperationPack, Params, RuntimeError, Target, OPERATION_HANDLERS};

const TYPES: &str = "budget-types";
const LOCAL: &str = "local";
const D0: &str = "2001-01-01T00:00:00Z";
const D1: &str = "2001-01-02T00:00:00Z";
const D2: &str = "2001-01-03T00:00:00Z";
const D3: &str = "2001-01-04T00:00:00Z";
const D4: &str = "2001-01-05T00:00:00Z";

struct Store {
    runtime: KhiveRuntime,
    registry: VerbRegistry,
    pack: OperationPack,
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
        let store = Self {
            pack: OperationPack::new(runtime.clone()),
            runtime,
            registry,
        };
        for namespace in [LOCAL, TYPES] {
            let document = json!({
                "form_id": "BUDGET-TERMS", "revision": "r1", "title": "Budget vocabulary",
                "source": {"url": "https://forms.example/budget.pdf", "sha256": "6".repeat(64)},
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
            .call(
                TYPES,
                "operation.define",
                json!({"namespace": TYPES, "document": {"operation_types": [
                    {"id": "chase", "version": 1,
                        "slots": [{"name": "clerk", "kind": "person", "role": "clerk"},
                            {"name": "signer", "kind": "person", "role": "applicant"},
                            {"name": "carrier", "kind": "organisation", "role": "applicant"}],
                        "status_words": ["clerk", "signer", "carrier", "none"],
                        "checks": [{"name": "waiting_on",
                            "results": ["clerk", "signer", "carrier", "none"]}],
                        "steps": [{"name": "prepare", "by": "clerk"},
                            {"name": "sign", "by": "signer", "via": "carrier",
                                "after": ["prepare"], "outcome": true}]}
                ]}}),
            )
            .await;
        store
    }

    async fn call(&self, namespace: &str, verb: &str, params: Value) -> Value {
        let other = if namespace == TYPES { LOCAL } else { TYPES };
        let shown = params.to_string();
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
            .unwrap_or_else(|error| panic!("{verb} {shown}: {error}"))
    }

    fn token(&self, namespace: &str) -> NamespaceToken {
        let other = if namespace == TYPES { LOCAL } else { TYPES };
        self.runtime
            .authorize_with_visibility(
                Namespace::parse(namespace).expect("namespace"),
                vec![Namespace::parse(other).expect("namespace")],
            )
            .expect("token for the namespace and the one beside it")
    }

    /// An operation of `chase` with every slot bound, holding `items`.
    async fn operation(&self, items: Value) -> String {
        let operation = self
            .call(
                LOCAL,
                "operation.open",
                json!({"type": "chase", "type_namespace": TYPES, "observed_at": D0,
                    "bindings": {"clerk": {"kind": "person", "key": "clerk-1"},
                        "signer": {"kind": "person", "key": "signer-1"},
                        "carrier": {"kind": "organisation", "key": "carrier-1"}}}),
            )
            .await["operation_id"]
            .as_str()
            .expect("operation id")
            .to_owned();
        self.record(&operation, items).await;
        operation
    }

    async fn record(&self, operation: &str, items: Value) {
        self.call(
            LOCAL,
            "operation.record",
            json!({"operation": operation, "items": items}),
        )
        .await;
    }

    /// The records one conform read of `operation` takes, as many as it draws from a budget.
    async fn records(&self, operation: &str) -> usize {
        let (applied, _) = self
            .pack
            .records_and_highest(operation)
            .await
            .expect("the operation's records");
        applied.expect("within the record limit").len()
    }

    /// What one operation draws from a `replay` budget: its records and each moment's prefix.
    async fn replay_cost(&self, operation: &str) -> usize {
        let (applied, _) = self
            .pack
            .records_and_highest(operation)
            .await
            .expect("the operation's records");
        let applied = applied.expect("within the record limit");
        applied.len() + Moments::of(&applied, "waiting_on").prefix_records()
    }

    async fn conform(&self, operations: &[String], limit: usize) -> Value {
        let params = Params::new(
            "operation.conform",
            json!({"operations": operations, "type": "chase", "version": 1}),
        )
        .expect("params");
        self.pack
            .conform_within(params, &self.registry, &self.token(LOCAL), limit)
            .await
            .expect("conform over the list")
    }

    async fn replay(&self, operations: &[String], limit: usize) -> Value {
        let params = Params::new(
            "operation.replay",
            json!({"operations": operations, "type": "chase", "version": 1,
                "label": "waiting_on"}),
        )
        .expect("params");
        self.pack
            .replay_within(params, &self.registry, &self.token(TYPES), limit)
            .await
            .expect("replay over the list")["scoreboard"]
            .clone()
    }

    /// The counts each stored scoreboard row holds, as written.
    async fn stored_counts(&self) -> Vec<Value> {
        let mut reader = self.runtime.sql().reader().await.expect("sql reader");
        let rows = reader
            .query_all(stmt(
                "SELECT counts FROM operation_scoreboards ORDER BY observed_at_us",
                vec![],
            ))
            .await
            .expect("scoreboard rows");
        rows.iter()
            .map(|row| {
                serde_json::from_str(row.text("counts").expect("counts")).expect("counts json")
            })
            .collect()
    }
}

fn act(step: &str, key: &str, at: &str) -> Value {
    json!({"kind": "act", "key": key, "step": step, "observed_at": at})
}

fn label(word: &str, key: &str, at: &str) -> Value {
    json!({"kind": "observation", "key": key, "word": word, "producer": "desk",
        "check": "waiting_on", "observed_at": at})
}

/// Five operations of one size: the first two sign before they prepare, a departure, so a cut
/// that kept the last operations named in place of the first by id would count differently.
async fn five(store: &Store) -> Vec<String> {
    let mut operations = Vec::new();
    for n in 0..5 {
        let items = if n < 2 {
            json!([act("sign", "signed", D1), act("prepare", "prepared", D2)])
        } else {
            json!([act("prepare", "prepared", D1), act("sign", "signed", D2)])
        };
        operations.push(store.operation(items).await);
    }
    operations
}

// A41.1, A41.2: past the budget, conform measures the operations in the order of their ids and
// counts the rest under call_limit; its counts are those of a call over the measured ones alone,
// in whatever order the list names them.
#[tokio::test]
async fn conform_past_the_budget_measures_in_id_order_and_counts_the_rest() {
    let store = Store::new().await;
    let operations = five(&store).await;
    let cost = store.records(&operations[0]).await;
    for operation in &operations {
        assert_eq!(store.records(operation).await, cost, "one size");
    }
    let mut sorted = operations.clone();
    sorted.sort();
    let mut reversed = sorted.clone();
    reversed.reverse();

    for (limit, measured) in [
        (3 * cost, 3),
        (4 * cost - 1, 3),
        (4 * cost, 4),
        (cost - 1, 0),
    ] {
        let reply = store.conform(&reversed, limit).await;
        assert_eq!(reply["operations"], 5, "{reply}");
        assert_eq!(reply["measured"], measured, "{limit}: {reply}");
        let cut = 5 - measured;
        let expected = if cut == 0 {
            json!([])
        } else {
            json!([{"reason": "call_limit", "count": cut}])
        };
        assert_eq!(reply["not_measured"], expected, "{limit}: {reply}");
        if measured > 0 {
            let alone = store.conform(&sorted[..measured], CALL_RECORD_BUDGET).await;
            assert_eq!(reply["counts"], alone["counts"], "{limit}: {reply} {alone}");
        } else {
            assert_eq!(reply["counts"], json!([]), "{reply}");
        }
        assert_eq!(
            reply,
            store.conform(&sorted, limit).await,
            "the cut follows the ids, not the order the list names them in"
        );
    }
    // Measured whole, the two that sign first depart, so the comparisons above were not between
    // empty counts alone.
    let reply = store.conform(&sorted, 5 * cost).await;
    assert_eq!(reply["measured"], 5, "{reply}");
    assert_eq!(reply["counts"][0]["kind"], "before_precondition", "{reply}");
    assert_eq!(reply["counts"][0]["count"], 2, "{reply}");
}

// A41.1: the budget is at least the record limit (asserted where it is declared), and an
// operation whose records exactly fill the budget is measured, so a call naming one operation
// within the record limit is never cut.
#[tokio::test]
async fn one_operation_within_the_record_limit_is_never_cut() {
    let store = Store::new().await;
    let operation = store
        .operation(json!([act("prepare", "prepared", D1)]))
        .await;
    let cost = store.records(&operation).await;
    let reply = store.conform(std::slice::from_ref(&operation), cost).await;
    assert_eq!(reply["measured"], 1, "{reply}");
    assert_eq!(reply["not_measured"], json!([]), "{reply}");
}

/// An operation one record past the record limit.
async fn crowded(store: &Store) -> String {
    let mut items: Vec<Value> = (0..=CONFORM_RECORD_LIMIT)
        .map(|n| label("none", &format!("m{n}"), D1))
        .collect();
    let rest = items.split_off(1000);
    let operation = store.operation(Value::Array(items)).await;
    for batch in rest.chunks(1000) {
        store.record(&operation, json!(batch)).await;
    }
    operation
}

// A41.1, A41.2: the read that finds an operation past record_limit is charged the records it
// read, so a population of such operations is cut by call_limit once those reads spend the
// budget, and the rest are counted under call_limit, not record_limit.
#[tokio::test]
async fn reads_past_the_record_limit_draw_from_the_budget_until_it_is_cut() {
    let store = Store::new().await;
    let mut operations = Vec::new();
    for _ in 0..3 {
        operations.push(crowded(&store).await);
    }
    for (limit, past, cut) in [
        (CALL_RECORD_BUDGET, 3, 0),
        (2 * RECORD_LIMIT_READ, 2, 1),
        (2 * RECORD_LIMIT_READ - 1, 1, 2),
        (RECORD_LIMIT_READ - 1, 0, 3),
    ] {
        let mut expected = Vec::new();
        if cut > 0 {
            expected.push(json!({"reason": "call_limit", "count": cut}));
        }
        if past > 0 {
            expected.push(json!({"reason": "record_limit", "count": past}));
        }
        let reply = store.conform(&operations, limit).await;
        assert_eq!(reply["operations"], 3, "{reply}");
        assert_eq!(reply["measured"], 0, "{reply}");
        assert_eq!(reply["not_measured"], json!(expected), "{limit}: {reply}");
        let row = store.replay(&operations, limit).await;
        assert_eq!(
            row["counts"]["not_measured"],
            json!(expected),
            "{limit}: {row}"
        );
    }
}

// A41.1: an operation counted under work_limit is charged the records it read, so the operation
// after it in id order, which fits the budget beside them, is cut.
#[tokio::test]
async fn an_operation_past_the_work_limit_draws_from_the_budget() {
    let store = Store::new().await;
    let mut operations = Vec::new();
    for _ in 0..2 {
        operations.push(
            store
                .operation(json!([act("prepare", "prepared", D1)]))
                .await,
        );
    }
    operations.sort();
    // The first in id order holds acts enough that measuring it passes the work limit.
    let acts: Vec<Value> = (0..1200)
        .map(|n| act("prepare", &format!("again-{n}"), D2))
        .collect();
    for batch in acts.chunks(1000) {
        store.record(&operations[0], json!(batch)).await;
    }
    let heavy = store.records(&operations[0]).await;
    let light = store.records(&operations[1]).await;
    let alone = store.conform(&operations[..1], CALL_RECORD_BUDGET).await;
    assert_eq!(
        alone["not_measured"],
        json!([{"reason": "work_limit", "count": 1}]),
        "{alone}"
    );

    let reply = store.conform(&operations, heavy + light).await;
    assert_eq!(reply["measured"], 1, "{reply}");
    assert_eq!(
        reply["not_measured"],
        json!([{"reason": "work_limit", "count": 1}]),
        "{reply}"
    );
    let reply = store.conform(&operations, heavy + light - 1).await;
    assert_eq!(reply["measured"], 0, "{reply}");
    assert_eq!(
        reply["not_measured"],
        json!([{"reason": "call_limit", "count": 1}, {"reason": "work_limit", "count": 1}]),
        "{reply}"
    );
}

/// Four operations of one size, each with three label results at their own times.
async fn four_labelled(store: &Store) -> Vec<String> {
    let mut operations = Vec::new();
    for _ in 0..4 {
        let items = json!([
            label("clerk", "m1", D1),
            act("prepare", "prepared", D2),
            label("signer", "m2", D2),
            act("sign", "signed", D3),
            label("none", "m3", D4)
        ]);
        operations.push(store.operation(items).await);
    }
    operations
}

// A41.2, A38.7: replay past the budget writes its row with the split in the stored counts; a
// second run over the same population writes the same population and counts digests.
#[tokio::test]
async fn replay_past_the_budget_stores_the_split_and_repeats_its_digests() {
    let store = Store::new().await;
    let operations = four_labelled(&store).await;
    let cost = store.replay_cost(&operations[0]).await;
    let records = store.records(&operations[0]).await;
    assert!(
        cost > records,
        "the moments' prefixes are charged beside the records"
    );

    let first = store.replay(&operations, 2 * cost).await;
    let second = store.replay(&operations, 2 * cost).await;
    assert_ne!(first["id"], second["id"]);
    for member in ["counts", "counts_digest", "population_digest"] {
        assert_eq!(first[member], second[member], "{member}");
    }
    let counts = &first["counts"];
    assert_eq!(counts["operations"], 4, "{first}");
    assert_eq!(counts["measured"], 2, "{first}");
    assert_eq!(
        counts["not_measured"],
        json!([{"reason": "call_limit", "count": 2}]),
        "{first}"
    );
    assert_eq!(
        counts["label"]["moments"], 6,
        "two operations measured: {first}"
    );
    let stored = store.stored_counts().await;
    assert_eq!(stored.len(), 2);
    for row in &stored {
        assert_eq!(
            row, counts,
            "the stored row holds the split, not only the reply"
        );
    }

    // The same population measured whole: a different row, the same population digest.
    let whole = store.replay(&operations, CALL_RECORD_BUDGET).await;
    assert_eq!(whole["counts"]["measured"], 4, "{whole}");
    assert_eq!(whole["counts"]["not_measured"], json!([]), "{whole}");
    assert_eq!(whole["population_digest"], first["population_digest"]);
    assert_ne!(whole["counts_digest"], first["counts_digest"]);
}

// A41.1: a replay whose first operation's moments alone pass the budget measures no operation,
// counts every one under not_measured, and still writes its row.
#[tokio::test]
async fn replay_whose_first_operation_alone_passes_the_budget_measures_none() {
    let store = Store::new().await;
    let operations = four_labelled(&store).await;
    let cost = store.replay_cost(&operations[0]).await;
    let records = store.records(&operations[0]).await;
    // Its records alone fit; with its moments' prefixes it does not.
    let row = store.replay(&operations, cost - 1).await;
    assert!(records < cost);
    let counts = &row["counts"];
    assert_eq!(counts["operations"], 4, "{row}");
    assert_eq!(counts["measured"], 0, "{row}");
    assert_eq!(
        counts["not_measured"],
        json!([{"reason": "call_limit", "count": 4}]),
        "{row}"
    );
    assert_eq!(counts["label"]["moments"], 0, "{row}");
    assert_eq!(store.stored_counts().await, vec![counts.clone()]);
}

// A41.3: the highest sequence is read in the statement that reads the records, typing records
// counted, and the records read afterwards to order them are cut at it, so a record appended
// after that read is in neither the records nor the sequence; read again, it is in both.
#[tokio::test]
async fn a_record_appended_after_the_read_is_in_neither_the_digest_nor_the_counts() {
    let store = Store::new().await;
    let operation = store
        .operation(json!([
            act("prepare", "prepared", D1),
            label("signer", "m1", D2)
        ]))
        .await;
    let token = store.token(LOCAL);
    let target = store
        .pack
        .load_target(&operation, &token)
        .await
        .expect("the operation");
    let Target::Typed(loaded) = &target else {
        panic!("the operation is typed");
    };
    let version = Version {
        read: loaded.type_view(),
        definition: loaded.definition.clone(),
        step_types: loaded.step_types.clone(),
    };

    let (applied, highest) = store
        .pack
        .records_and_highest(&operation)
        .await
        .expect("the read");
    let applied = applied.expect("within the record limit");
    assert_eq!(
        applied.iter().map(|record| record.sequence).max(),
        Some(highest),
        "the highest sequence is that of the records read"
    );

    store
        .record(&operation, json!([act("sign", "signed", D3)]))
        .await;
    let records = store
        .pack
        .trace_records(&operation)
        .await
        .expect("the operation's records");
    let appended = records
        .iter()
        .map(|record| record.sequence)
        .max()
        .expect("records");
    assert!(appended > highest);
    let read = in_read(&target, &version, true, applied, records, highest).expect("in order");
    assert!(
        read.iter().all(|record| record.sequence <= highest),
        "the appended record is not counted"
    );

    let (again, again_highest) = store
        .pack
        .records_and_highest(&operation)
        .await
        .expect("the read");
    assert_eq!(again_highest, appended, "read again, it is in the sequence");
    assert!(
        again
            .expect("within the record limit")
            .iter()
            .any(|record| record.sequence == appended),
        "and in the records"
    );
}

fn sequences(read: &[Applied]) -> Vec<i64> {
    read.iter().map(|record| record.sequence).collect()
}

// A41.3: the highest sequence is taken in the statement that reads the records, so a record
// appended after that statement has run is not in the sequence the call gives.
#[tokio::test]
async fn a_record_appended_after_the_records_statement_is_not_in_the_highest_sequence() {
    let store = Store::new().await;
    let operation = store
        .operation(json!([
            act("prepare", "prepared", D1),
            label("signer", "m1", D2)
        ]))
        .await;
    let reached = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let read = AFTER_RECORDS_READ.scope(
        (reached.clone(), release.clone()),
        store.pack.records_and_highest(&operation),
    );
    let append = async {
        reached.notified().await;
        store
            .record(&operation, json!([act("sign", "signed", D3)]))
            .await;
        release.notify_one();
    };
    let (read, ()) = tokio::time::timeout(Duration::from_secs(60), async {
        tokio::join!(read, append)
    })
    .await
    .expect("the read pauses after its records statement");
    let (applied, highest) = read.expect("the read");
    let applied = applied.expect("within the record limit");
    let appended = store
        .pack
        .highest_sequence(&operation)
        .await
        .expect("the sequence");
    assert_eq!(
        applied.iter().map(|record| record.sequence).max(),
        Some(highest),
        "the sequence is that of the records the statement read"
    );
    assert!(
        appended > highest,
        "the record appended during the call is not in the sequence"
    );
}

// A41.3: the records read to order an operation's records are cut at the highest sequence, so an
// act appended after the read that would join a change group the read holds, and move that group
// before a record it follows, leaves the order as read.
#[tokio::test]
async fn an_act_appended_into_a_read_change_group_leaves_the_order_as_read() {
    let store = Store::new().await;
    let mut grouped = label("signer", "m1", D3);
    grouped["change"] = json!("c1");
    let operation = store
        .operation(json!([act("prepare", "prepared", D1), grouped]))
        .await;
    let token = store.token(LOCAL);
    let target = store
        .pack
        .load_target(&operation, &token)
        .await
        .expect("the operation");
    let Target::Typed(loaded) = &target else {
        panic!("the operation is typed");
    };
    let version = Version {
        read: loaded.type_view(),
        definition: loaded.definition.clone(),
        step_types: loaded.step_types.clone(),
    };

    let (applied, highest) = store
        .pack
        .records_and_highest(&operation)
        .await
        .expect("the read");
    let records = store
        .pack
        .trace_records(&operation)
        .await
        .expect("the operation's records");
    let as_read = in_read(
        &target,
        &version,
        true,
        applied.expect("within the record limit"),
        records,
        highest,
    )
    .expect("in order");
    let prepared = as_read
        .iter()
        .find(|record| record.key == "prepared")
        .expect("the act")
        .sequence;
    assert_eq!(
        sequences(&as_read)[as_read.len() - 2..],
        [prepared, highest],
        "the label is the last record, read after the act it follows"
    );

    let (applied, highest) = store
        .pack
        .records_and_highest(&operation)
        .await
        .expect("the read");
    let mut records = store
        .pack
        .trace_records(&operation)
        .await
        .expect("the operation's records");
    let late = {
        let grouped = records
            .iter()
            .find(|record| record.sequence == highest)
            .expect("the label");
        let act = records
            .iter()
            .find(|record| record.key == "prepared")
            .expect("the act");
        TraceRecord {
            sequence: highest + 1,
            observed_us: act.observed_us - 1,
            recorded_us: grouped.recorded_us,
            key: "late".to_owned(),
            change: grouped.change.clone(),
            payload: act.payload.clone(),
        }
    };
    records.push(late);
    let (group, _) = change_groups(&records);
    let group_of = |sequence: i64| {
        group[records
            .iter()
            .position(|record| record.sequence == sequence)
            .expect("the record")]
    };
    assert_eq!(
        group_of(highest + 1),
        group_of(highest),
        "the appended act joins the label's change group"
    );
    let with_late = in_read(
        &target,
        &version,
        true,
        applied.expect("within the record limit"),
        records,
        highest,
    )
    .expect("in order");
    assert_eq!(
        sequences(&with_late),
        sequences(&as_read),
        "the appended act does not move the label before the act it follows"
    );
}

/// Version 2 of `chase` with prepare alone, its outcome, and no sign step: an operation that has
/// prepared and not signed conforms to version 2 and departs from version 1, and once it signs it
/// conforms to version 1 and departs from version 2.
fn chase_prepared_alone() -> Value {
    json!({"id": "chase",
        "slots": [{"name": "clerk", "kind": "person", "role": "clerk"}],
        "status_words": ["clerk", "none"],
        "checks": [{"name": "waiting_on", "results": ["clerk", "none"]}],
        "steps": [{"name": "prepare", "by": "clerk", "outcome": true}]})
}

impl Store {
    /// `propose` of [`chase_prepared_alone`] against version 1 over `population`.
    async fn propose(&self, population: &[String]) -> Result<Value, RuntimeError> {
        let params = Params::new(
            "operation.propose",
            json!({"type": "chase", "change": chase_prepared_alone(), "population": population}),
        )
        .expect("params");
        self.pack
            .propose_change(params, &self.registry, &self.token(TYPES))
            .await
    }
}

// A37.5, A41.3: propose reads each operation once and measures both versions on that read, so an
// act appended after the read is in neither version's reading nor in the evidence digest. Read
// once, the operation conforms to the proposed version only; read again for the second version,
// it would conform to neither; read again after the call, it conforms to the base version only.
#[tokio::test]
async fn propose_measures_both_versions_on_one_read_of_each_operation() {
    let store = Store::new().await;
    let operation = store
        .operation(json!([act("prepare", "prepared", D1)]))
        .await;
    let before = store
        .pack
        .highest_sequence(&operation)
        .await
        .expect("the sequence");
    let population = [operation.clone()];
    let reached = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let propose = AFTER_RECORDS_READ.scope(
        (reached.clone(), release.clone()),
        store.propose(&population),
    );
    // The first read pauses while a sign act is appended. Any later read is let through, so a
    // call that read the operation again for its second version would measure the act.
    let append = async {
        reached.notified().await;
        store
            .record(&operation, json!([act("sign", "signed", D2)]))
            .await;
        release.notify_one();
        loop {
            reached.notified().await;
            release.notify_one();
        }
    };
    let reply = tokio::time::timeout(Duration::from_secs(60), async {
        tokio::select! {
            reply = propose => reply,
            () = append => unreachable!("the helper never ends"),
        }
    })
    .await
    .expect("the call pauses after its records statement")
    .expect("the proposal");
    let appended = store
        .pack
        .highest_sequence(&operation)
        .await
        .expect("the sequence");
    assert!(appended > before, "the act was appended during the call");

    let comparison = &reply["measure"]["comparison"];
    assert_eq!(comparison["proposed_only"], 1, "{reply}");
    assert_eq!(comparison["neither"]["count"], 0, "{reply}");
    assert_eq!(comparison["not_measured"], 0, "{reply}");
    let digest =
        digest_of(&json!({"population": [[operation, before]], "label": null})).expect("digest");
    assert_eq!(
        reply["counted"]["evidence_digest"],
        json!(digest),
        "the digest holds the sequence the read took: {reply}"
    );

    // Read again after the call, the act is measured: the operation has signed, so it conforms
    // to version 1 and departs from the proposed version 2.
    let proposal = reply["proposal"].as_str().expect("proposal id");
    for (mut params, departs) in [
        (json!({"type": "chase", "version": 1}), false),
        (json!({"proposal": proposal}), true),
    ] {
        params["operations"] = json!(population);
        let read = store
            .pack
            .conform_within(
                Params::new("operation.conform", params).expect("params"),
                &store.registry,
                &store.token(TYPES),
                CALL_RECORD_BUDGET,
            )
            .await
            .expect("conform over the operation");
        assert_eq!(read["measured"], 1, "{read}");
        assert_eq!(
            read["counts"]
                .as_array()
                .is_some_and(|kinds| !kinds.is_empty()),
            departs,
            "{read}"
        );
    }
}

// A37.5: an operation past the record limit is counted under not_measured, in no other comparison
// count, and under not_measured with its reason in the counts of both versions.
#[tokio::test]
async fn propose_counts_an_operation_past_the_record_limit_under_not_measured_alone() {
    let store = Store::new().await;
    let measured = store
        .operation(json!([act("prepare", "prepared", D1)]))
        .await;
    let mut items: Vec<Value> = (0..=CONFORM_RECORD_LIMIT)
        .map(|n| label("none", &format!("m{n}"), D1))
        .collect();
    let rest = items.split_off(1000);
    let crowded = store.operation(Value::Array(items)).await;
    for batch in rest.chunks(1000) {
        store.record(&crowded, json!(batch)).await;
    }
    let (read, _) = store
        .pack
        .records_and_highest(&crowded)
        .await
        .expect("the read");
    assert!(read.is_none(), "past the record limit");

    let reply = store
        .propose(&[measured, crowded])
        .await
        .expect("the proposal");
    let measure = &reply["measure"];
    assert_eq!(measure["operations"], 2, "{measure}");
    let comparison = &measure["comparison"];
    assert_eq!(comparison["not_measured"], 1, "{measure}");
    assert_eq!(comparison["proposed_only"], 1, "{measure}");
    assert_eq!(comparison["both"], 0, "{measure}");
    assert_eq!(comparison["base_only"], 0, "{measure}");
    assert_eq!(comparison["neither"]["count"], 0, "{measure}");
    for side in ["base", "proposed"] {
        assert_eq!(
            measure[side]["counts"]["not_measured"],
            json!([{"reason": "record_limit", "count": 1}]),
            "{side}: {measure}"
        );
    }
}

fn with_separators(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (at, digit) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

// A41.1: the help of both verbs states the budget.
#[test]
fn the_help_of_both_verbs_states_the_budget() {
    let budget = with_separators(CALL_RECORD_BUDGET);
    for verb in ["operation.conform", "operation.replay"] {
        let handler = OPERATION_HANDLERS
            .iter()
            .find(|handler| handler.name == verb)
            .expect("the verb is declared");
        assert!(
            handler.description.contains(&format!("{budget} records")),
            "{verb} states {budget}"
        );
    }
}
