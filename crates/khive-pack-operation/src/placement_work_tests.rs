//! Count the actual history reads and state replays of record calls, isolated per async task.
use std::cell::Cell;
use std::future::Future;

use khive_runtime::{
    KhiveRuntime, PackRegistry, RequestIdentity, RuntimeConfig, RuntimeError, VerbRegistry,
    VerbRegistryBuilder,
};
use khive_types::Pack;
use serde_json::{json, Value};

use khive_pack_forms as _;
use khive_pack_kg as _;

use crate::OperationPack;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Work {
    reads: usize,
    replays: usize,
}

tokio::task_local! {
    static WORK: Cell<Work>;
}

pub(crate) fn record_list_read() {
    let _ = WORK.try_with(|work| {
        let mut count = work.get();
        count.reads += 1;
        work.set(count);
    });
}

pub(crate) fn state_replay() {
    let _ = WORK.try_with(|work| {
        let mut count = work.get();
        count.replays += 1;
        work.set(count);
    });
}

async fn measured<F: Future>(future: F) -> (F::Output, Work) {
    WORK.scope(Cell::new(Work::default()), async {
        let result = future.await;
        (result, WORK.with(Cell::get))
    })
    .await
}

const TYPES: &str = "placement-types";
const D1: &str = "2030-01-01T09:00:00Z";
const D2: &str = "2030-01-02T09:00:00Z";

struct Store {
    registry: VerbRegistry,
    _runtime: KhiveRuntime,
}

impl Store {
    async fn new(variants: bool) -> Self {
        let packs = vec![
            "kg".to_owned(),
            "forms".to_owned(),
            OperationPack::NAME.to_owned(),
        ];
        let runtime = KhiveRuntime::new(RuntimeConfig {
            db_path: None,
            packs: packs.clone(),
            actor_id: Some("clerk".to_owned()),
            ..RuntimeConfig::no_embeddings()
        })
        .unwrap();
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some("clerk".to_owned()));
        PackRegistry::register_packs(&packs, runtime.clone(), &mut builder).unwrap();
        let registry = builder.build().unwrap();
        registry
            .apply_schema_plans_with_map(&Default::default(), runtime.backend())
            .unwrap();
        runtime.install_edge_rules(registry.all_edge_rules());
        let store = Self {
            registry,
            _runtime: runtime,
        };
        store.call("forms.load", json!({"document": {
            "form_id": "PLACEMENT", "revision": "1", "title": "Parcel",
            "source": {"url": "https://forms.example/placement.pdf", "sha256": "1".repeat(64)},
            "subjects": [{"id": "office", "kind": "party", "role": "holder"}],
            "terms": {"kinds": ["party"], "roles": ["holder"]},
            "fields": [{"name": "parcel number", "definition": "The parcel's registered number.", "value_type": "text"}],
            "items": [{"label": "Parcel", "page": 1, "order": 1, "item_kind": "text", "relation": "states", "about": "office", "field": "parcel number"}]
        }})).await.unwrap();
        let mut definition = json!({
            "id": "permit", "version": 1,
            "slots": [{"name": "office", "kind": "party", "role": "holder"}],
            "steps": [
                {"name": "stamp", "by": "office", "act": "stamp"},
                {"name": "seal", "by": "office", "act": "stamp"},
                {"name": "conditional_stamp", "by": "office", "act": "stamp"},
                {"name": "audit", "by": "office", "act": "audit"},
                {"name": "issue", "by": "office", "act": "issue", "after": ["stamp", "seal"], "outcome": true}
            ],
            "rules": [
                {"step": "conditional_stamp", "action": "activate", "when": [[{"fact": {"field": "parcel number", "present": true}}]]},
                {"step": "audit", "action": "activate", "when": [[{"fact": {"field": "parcel number", "present": true}}]]}
            ]
        });
        if variants {
            definition["variants"] = json!([
                {"name": "stamped", "when": [], "steps": ["stamp", "seal"]}
            ]);
        }
        store
            .call(
                "operation.define",
                json!({"document": {"operation_types": [definition]}}),
            )
            .await
            .unwrap();
        store
    }

    async fn call(&self, verb: &str, mut params: Value) -> Result<Value, RuntimeError> {
        let namespace = if matches!(verb, "forms.load" | "operation.define") {
            TYPES
        } else {
            "local"
        };
        if namespace == TYPES {
            params["namespace"] = json!(namespace);
        }
        self.registry
            .dispatch_with_identity(
                verb,
                params,
                Some(RequestIdentity {
                    namespace: namespace.to_owned(),
                    actor_id: Some("clerk".to_owned()),
                    visible_namespaces: vec![TYPES.to_owned()],
                    ..Default::default()
                }),
            )
            .await
    }

    async fn open(&self) -> String {
        let opened = self
            .call(
                "operation.open",
                json!({"type": "permit", "observed_at": D1,
                    "bindings": {"office": {"kind": "party", "key": "clerk"}}
                }),
            )
            .await
            .unwrap();
        opened["operation_id"].as_str().unwrap().to_owned()
    }

    async fn record(&self, operation: &str, items: &[Value]) -> Result<Value, RuntimeError> {
        self.call(
            "operation.record",
            json!({"operation": operation, "items": items}),
        )
        .await
    }

    async fn frontier(&self, operation: &str) -> Value {
        self.call(
            "operation.frontier",
            json!({"operation": operation, "as_of": D2}),
        )
        .await
        .unwrap()
    }
}

fn act(index: usize) -> Value {
    let mut value = json!({"kind": "act", "key": format!("act-{index}"), "observed_at": D1});
    if index % 3 == 2 {
        value["act_type"] = json!("issue");
        value["by"] = json!("office");
    } else {
        value["act_type"] = json!("stamp");
        if index.is_multiple_of(3) {
            value["by"] = json!("office");
        } else {
            value["role"] = json!("holder");
        }
    }
    value
}

fn without_header_times_and_id(mut frontier: Value) -> Value {
    let object = frontier.as_object_mut().unwrap();
    object.remove("operation_id");
    object.remove("opened_at");
    object.remove("recorded_at");
    frontier
}

#[tokio::test]
async fn fifty_acts_on_a_thousand_records_read_and_replay_once_like_fifty_single_calls() {
    let store = Store::new(false).await;
    let batch = store.open().await;
    let singles = store.open().await;
    let history: Vec<Value> = (0..999)
        .map(|index| {
            json!({
                "kind": "fact", "key": format!("fact-{index}"), "field": "parcel number",
                "value": format!("parcel-{index}"), "observed_at": D1
            })
        })
        .collect();
    for operation in [&batch, &singles] {
        let (result, work) = measured(store.record(operation, &history)).await;
        result.unwrap();
        assert_eq!(
            work,
            Work {
                reads: 0,
                replays: 0
            }
        );
        // The binding written by open plus these facts is exactly 1,000 stored records.
        assert_eq!(store.frontier(operation).await["records_applied"], 1000);
    }
    let acts: Vec<Value> = (0..50).map(act).collect();
    let (batched, work) = measured(store.record(&batch, &acts)).await;
    let batched = batched.unwrap();
    assert_eq!(
        work,
        Work {
            reads: 1,
            replays: 1
        }
    );
    let (separate, work) = measured(async {
        let mut entries = Vec::new();
        for item in &acts {
            let reply = store
                .record(&singles, std::slice::from_ref(item))
                .await
                .unwrap();
            entries.extend(reply["recorded"].as_array().unwrap().iter().cloned());
        }
        entries
    })
    .await;
    assert_eq!(
        work,
        Work {
            reads: 50,
            replays: 50
        },
        "the counters also observe the control path"
    );
    assert_eq!(batched["recorded"], json!(separate));
    for (index, entry) in batched["recorded"].as_array().unwrap().iter().enumerate() {
        assert_eq!(entry["sequence"], json!(1001 + index));
        assert_eq!(entry["replayed"], false);
        assert_eq!(
            entry["steps"],
            if index % 3 == 2 {
                json!(["issue"])
            } else {
                json!(["stamp", "seal"])
            }
        );
    }
    let batch_view = store.frontier(&batch).await;
    assert_eq!(batch_view["records_applied"], 1050);
    assert_eq!(
        without_header_times_and_id(batch_view.clone()),
        without_header_times_and_id(store.frontier(&singles).await)
    );

    // Already held keys bypass placement, retaining the first placement and record sequence: a
    // call whose keys are all held reads no records to place.
    let (replay, work) = measured(store.record(&batch, &acts)).await;
    let replay = replay.unwrap();
    assert_eq!(
        work,
        Work {
            reads: 0,
            replays: 0
        }
    );
    let mut expected = batched["recorded"].clone();
    for entry in expected.as_array_mut().unwrap() {
        entry["replayed"] = json!(true);
    }
    assert_eq!(replay["recorded"], expected);
    assert_eq!(store.frontier(&batch).await, batch_view);

    // Held keys beside fresh acts neither enter the replay nor change the new placement.
    let mixed = vec![acts[0].clone(), act(50), acts[1].clone(), act(51)];
    let (mixed, work) = measured(store.record(&batch, &mixed)).await;
    let mixed = mixed.unwrap();
    assert_eq!(
        work,
        Work {
            reads: 1,
            replays: 1
        }
    );
    assert_eq!(mixed["recorded"][0], expected[0]);
    assert_eq!(mixed["recorded"][2], expected[1]);
    assert_eq!(mixed["recorded"][1]["sequence"], 1051);
    assert_eq!(mixed["recorded"][1]["steps"], json!(["issue"]));
    assert_eq!(mixed["recorded"][3]["sequence"], 1052);
    assert_eq!(mixed["recorded"][3]["steps"], json!(["stamp", "seal"]));
}

#[tokio::test]
async fn a_later_unplaceable_or_ambiguous_act_still_refuses_the_whole_batch() {
    let store = Store::new(false).await;
    let operation = store.open().await;
    let before = store.frontier(&operation).await;
    for (act_type, refusal) in [("absent", "act_unplaced"), ("audit", "act_ambiguous")] {
        let items = [
            act(0),
            json!({"kind": "act", "key": "refused", "act_type": act_type,
            "by": "office", "observed_at": D1}),
        ];
        let (reply, work) = measured(store.record(&operation, &items)).await;
        assert!(reply.unwrap_err().to_string().contains(refusal));
        assert_eq!(
            work,
            Work {
                reads: 1,
                replays: 1
            }
        );
        assert_eq!(store.frontier(&operation).await, before);
    }
}

#[tokio::test]
async fn a_variant_type_still_refuses_two_fresh_acts_before_replaying_state() {
    let store = Store::new(true).await;
    let operation = store.open().await;
    let before = store.frontier(&operation).await;
    let (reply, work) = measured(store.record(&operation, &[act(0), act(1)])).await;
    assert!(reply
        .unwrap_err()
        .to_string()
        .contains("act_placement_mixed"));
    assert_eq!(
        work,
        Work {
            reads: 1,
            replays: 0
        }
    );
    assert_eq!(store.frontier(&operation).await, before);
    let (reply, work) = measured(store.record(&operation, &[act(0)])).await;
    assert_eq!(
        reply.unwrap()["recorded"][0]["steps"],
        json!(["stamp", "seal"])
    );
    assert_eq!(
        work,
        Work {
            reads: 1,
            replays: 1
        }
    );
}
