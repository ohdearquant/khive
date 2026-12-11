//! The measurement the call budget of `operation.conform` and `operation.replay` is set from
//! (ADR-222 A41.1): one conform read per operation and one frontier read per moment, on
//! operations with hundreds of records and tens of label results, and on operations whose every
//! record is a label result, which splits the frontier read into a cost per moment and a cost per
//! record of its prefix. Run it with
//! `cargo test --release -p khive-pack-operation --test call_budget_measure -- --ignored --nocapture`.

use std::time::Instant;

use khive_pack_operation::OperationPack;
use khive_runtime::{
    KhiveRuntime, PackRegistry, RequestIdentity, RuntimeConfig, VerbRegistry, VerbRegistryBuilder,
};
use khive_types::Pack;
use serde_json::{json, Value};

use khive_pack_forms as _;
use khive_pack_kg as _;

const TYPES: &str = "budget-types";
const LOCAL: &str = "local";
const OPERATIONS: usize = 10;
const ROUNDS: usize = 5;

struct Store {
    _runtime: KhiveRuntime,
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
        let store = Self {
            _runtime: runtime,
            registry,
        };
        for namespace in [LOCAL, TYPES] {
            let document = json!({
                "form_id": "BUDGET-TERMS", "revision": "r1", "title": "Budget vocabulary",
                "source": {"url": "https://forms.example/budget.pdf", "sha256": "5".repeat(64)},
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
}

fn at(n: usize) -> String {
    format!("2001-01-02T{:02}:{:02}:00Z", n / 60, n % 60)
}

/// Records of one operation, each at its own time: every `every`th a result of the label check,
/// the rest observations naming no check, then the two acts. Also the label results' prefix
/// lengths summed.
fn history(records: usize, every: usize) -> (Vec<Value>, usize, usize) {
    let words = ["clerk", "signer", "carrier", "none"];
    let mut moments = 0;
    let mut prefixes = 0;
    let mut items: Vec<Value> = (0..records - 2)
        .map(|n| {
            let word = words[n % words.len()];
            if n % every == every - 1 {
                moments += 1;
                prefixes += n + 1;
                json!({"kind": "observation", "key": format!("m{n}"), "word": word,
                    "producer": "desk", "check": "waiting_on", "observed_at": at(n)})
            } else {
                json!({"kind": "observation", "key": format!("o{n}"), "word": word,
                    "producer": "desk", "observed_at": at(n)})
            }
        })
        .collect();
    items.push(json!({"kind": "act", "key": "prepared", "step": "prepare",
        "observed_at": at(records - 2)}));
    items.push(json!({"kind": "act", "key": "signed", "step": "sign",
        "observed_at": at(records - 1)}));
    (items, moments, prefixes)
}

struct Measured {
    records: usize,
    moments: usize,
    prefixes: usize,
    conform_us: f64,
    frontier_us: f64,
}

async fn measure(store: &Store, records: usize, every: usize) -> Measured {
    let mut operations = Vec::new();
    let (items, moments, prefixes) = history(records, every);
    for _ in 0..OPERATIONS {
        let operation = store
            .call(
                LOCAL,
                "operation.open",
                json!({"type": "chase", "type_namespace": TYPES,
                    "observed_at": "2001-01-01T00:00:00Z",
                    "bindings": {"clerk": {"kind": "person", "key": "clerk-1"},
                        "signer": {"kind": "person", "key": "signer-1"},
                        "carrier": {"kind": "organisation", "key": "carrier-1"}}}),
            )
            .await["operation_id"]
            .as_str()
            .expect("operation id")
            .to_owned();
        store
            .call(
                LOCAL,
                "operation.record",
                json!({"operation": operation, "items": items}),
            )
            .await;
        operations.push(operation);
    }
    let conform = json!({"operations": operations, "type": "chase", "version": 1});
    let replay = json!({"namespace": TYPES, "operations": operations, "type": "chase",
        "version": 1, "label": "waiting_on"});
    // One warm call each, then the timed rounds.
    store
        .call(LOCAL, "operation.conform", conform.clone())
        .await;
    store.call(TYPES, "operation.replay", replay.clone()).await;
    let mut conform_us = Vec::new();
    let mut replay_us = Vec::new();
    for _ in 0..ROUNDS {
        let started = Instant::now();
        let reply = store
            .call(LOCAL, "operation.conform", conform.clone())
            .await;
        conform_us.push(started.elapsed().as_micros() as f64);
        assert_eq!(reply["measured"], OPERATIONS, "{reply}");
        let started = Instant::now();
        let reply = store.call(TYPES, "operation.replay", replay.clone()).await;
        replay_us.push(started.elapsed().as_micros() as f64);
        assert_eq!(
            reply["scoreboard"]["counts"]["label"]["moments"],
            OPERATIONS * moments,
            "{reply}"
        );
    }
    conform_us.sort_by(f64::total_cmp);
    replay_us.sort_by(f64::total_cmp);
    let conform = conform_us[ROUNDS / 2];
    let replay = replay_us[ROUNDS / 2];
    println!(
        "{OPERATIONS} operations of {records} records, a label result every {every}: \
         conform median {conform:.0} us {conform_us:?}, replay median {replay:.0} us {replay_us:?}"
    );
    Measured {
        records: OPERATIONS * records,
        moments: OPERATIONS * moments,
        prefixes: OPERATIONS * prefixes,
        conform_us: conform,
        frontier_us: replay - conform,
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "a timing measurement; run in release with --ignored --nocapture"]
async fn call_budget_measure() {
    let store = Store::new().await;
    let wide = measure(&store, 300, 10).await;
    let dense = measure(&store, 30, 1).await;
    // The frontier reads as a cost per moment and a cost per prefix record, solved from the two
    // fixtures.
    let (m1, p1, t1) = (wide.moments as f64, wide.prefixes as f64, wide.frontier_us);
    let (m2, p2, t2) = (
        dense.moments as f64,
        dense.prefixes as f64,
        dense.frontier_us,
    );
    let per_prefix_record = (t1 * m2 - t2 * m1) / (p1 * m2 - p2 * m1);
    let per_moment = (t1 - per_prefix_record * p1) / m1;
    for (name, fixture) in [("wide", &wide), ("dense", &dense)] {
        println!(
            "{name}: records {}, moments {}, prefix records {}, conform read {:.2} us per record, \
             frontier reads {:.2} us per prefix record",
            fixture.records,
            fixture.moments,
            fixture.prefixes,
            fixture.conform_us / fixture.records as f64,
            fixture.frontier_us / fixture.prefixes as f64,
        );
    }
    println!(
        "frontier read: {per_moment:.1} us per moment plus {per_prefix_record:.3} us per prefix record"
    );
}
