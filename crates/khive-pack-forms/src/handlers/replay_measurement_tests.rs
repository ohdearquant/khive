//! Owner-run measurements for #7313; no timing assertion or production shortcut.

use std::hint::black_box;
use std::time::{Duration, Instant};

use khive_pack_kg as _;
use khive_runtime::{KhiveRuntime, PackRegistry, RuntimeConfig, VerbRegistry, VerbRegistryBuilder};
use khive_types::Pack;
use serde_json::{json, Value};

use super::replay_necessity;
use crate::handlers::{params, replay_premises, rule_origin};
use crate::vocab::{FORM_ITEM, FORM_RULE};
use crate::FormsPack;

// The largest shape remains below the real 2,000-operation canonical write bound.
// Each printed item and rule adds one node and two edges; fixed vocabulary adds a few more.
const ITEM_COUNTS: [usize; 3] = [32, 128, 512];
const RULE_COUNTS: [usize; 3] = [8, 32, 128];
const VALIDATION_WARMUPS: usize = 2;
const VALIDATION_SAMPLES: usize = 5;
const VALIDATION_BATCH: usize = 10;
const REPLAY_SAMPLES: usize = 3;

struct Store {
    registry: VerbRegistry,
    _runtime: KhiveRuntime,
}

impl Store {
    fn new() -> Self {
        let packs = vec!["kg".to_owned(), FormsPack::NAME.to_owned()];
        let runtime = KhiveRuntime::new(RuntimeConfig {
            db_path: None,
            packs: packs.clone(),
            actor_id: Some("replay-measurement".to_owned()),
            ..RuntimeConfig::no_embeddings()
        })
        .expect("in-memory runtime");
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some("replay-measurement".to_owned()));
        PackRegistry::register_packs(&packs, runtime.clone(), &mut builder).unwrap();
        let registry = builder.build().unwrap();
        registry
            .apply_schema_plans_with_map(&Default::default(), runtime.backend())
            .unwrap();
        runtime.install_edge_rules(registry.all_edge_rules());
        Self {
            registry,
            _runtime: runtime,
        }
    }

    async fn call(&self, verb: &str, args: Value) -> Value {
        self.registry
            .dispatch(verb, args)
            .await
            .unwrap_or_else(|error| panic!("{verb}: {error}"))
    }
}

fn printed_form(items: usize, rules: usize) -> Value {
    assert!(items >= 2 && rules > 0);
    let items: Vec<_> = (0..items)
        .map(|index| {
            json!({
                "label": format!("Line {index}"), "page": 1 + index / 32, "order": index,
                "item_kind": if index == 0 { "choice" } else { "text" },
                "filled_by": "applicant", "about": "applicant", "necessity": "optional",
                "field": if index == 0 { "Gate" } else { "Detail" }
            })
        })
        .collect();
    let rules: Vec<_> = (0..rules)
        .map(|index| {
            json!({
                "text": format!("Printed condition {index}: supply the detail if Gate is yes"),
                "page": 1 + index / 32,
                "when": {"any": [{"all": [{"field":"Gate", "value":"yes", "subject":"applicant"}]}]},
                "enables": [{"item": format!("Line {}", 1 + index % (items.len() - 1))}]
            })
        })
        .collect();
    json!({
        "form_id": "REPLAY-MEASUREMENT", "revision": "1", "title": "Synthetic printed form",
        "source": {"url":"https://example.invalid/replay-measurement.pdf", "sha256":"1".repeat(64)},
        "terms": {"kinds":["party"], "roles":["applicant"]},
        "subjects": [{"id":"applicant", "kind":"party", "role":"applicant"}],
        "fields": [
            {"name":"Gate", "definition":"Whether the printed condition applies", "value_type":"choice",
                "values":[{"name":"yes", "definition":"The condition applies"},
                    {"name":"no", "definition":"The condition does not apply"}]},
            {"name":"Detail", "definition":"The supporting detail", "value_type":"text"}
        ],
        "items": items, "rules": rules
    })
}

async fn exported_fixture(items: usize, rules: usize) -> Value {
    let source = Store::new();
    let loaded = source
        .call(
            "forms.load",
            json!({"document": printed_form(items, rules)}),
        )
        .await;
    assert_eq!(loaded["loaded"], true);
    let doc = source.call("forms.export", json!({})).await;
    assert_eq!(doc["format"], "khive.forms/2");
    let nodes = doc["nodes"].as_array().unwrap();
    assert_eq!(doc["log"], json!([]));
    assert!(
        nodes.len() + doc["edges"].as_array().unwrap().len()
            <= khive_types::pack::ATOMIC_MAX_OPS_DEFAULT,
        "the measurement must fit the ordinary replay write bound"
    );
    assert_eq!(
        nodes.iter().filter(|n| n["type"] == FORM_ITEM).count(),
        items
    );
    let printed_rules: Vec<_> = nodes.iter().filter(|n| n["type"] == FORM_RULE).collect();
    assert_eq!(printed_rules.len(), rules);
    for rule in printed_rules {
        let groups = rule["properties"]["premise_groups"].as_array().unwrap();
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].as_array().unwrap().len(), 1);
        let leaf = &groups[0][0];
        assert_eq!(leaf["subject"], "applicant");
        let target = leaf["target"].as_str().unwrap();
        assert!(nodes
            .iter()
            .any(|n| n["key"] == target && n["type"] == "field_value"));
        assert!(rule["properties"].get("origin").is_none());
        assert!(rule["properties"].get("source_page").is_some());
    }
    doc
}

fn validate(doc: &params::Args) {
    // Keep the same order as write::replay_from. These are the real validators.
    replay_necessity::check(doc).unwrap();
    replay_premises::check(doc).unwrap();
    rule_origin::replay(doc).unwrap();
}

fn timed(mut work: impl FnMut()) -> Duration {
    let start = Instant::now();
    for _ in 0..VALIDATION_BATCH {
        work();
    }
    start.elapsed()
}

async fn replay_once(doc: &Value) -> Duration {
    // Runtime/schema construction and request cloning are deliberately outside timing.
    // Each replay gets an empty store, rather than an already-replayed idempotent path.
    let target = Store::new();
    let request = json!({"document": doc.clone()});
    let start = Instant::now();
    let result = target.call("forms.replay", request).await;
    let elapsed = start.elapsed();
    assert_eq!(result["replayed"], true);
    assert_eq!(
        result["counts"]["nodes"],
        doc["nodes"].as_array().unwrap().len()
    );
    assert_eq!(
        result["counts"]["edges"],
        doc["edges"].as_array().unwrap().len()
    );
    assert_eq!(
        result["counts"]["log"],
        doc["log"].as_array().unwrap().len()
    );
    // Export and equality are outside timing; missing or altered content cannot look fast.
    assert_eq!(target.call("forms.export", json!({})).await, *doc);
    elapsed
}

#[tokio::test]
async fn measurement_fixture_roundtrips_and_exercises_each_replay_guard() {
    let doc = exported_fixture(4, 2).await;
    validate(doc.as_object().unwrap());
    replay_once(&doc).await;

    let mut invalid_necessity = doc.clone();
    let item = invalid_necessity["nodes"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|n| n["type"] == FORM_ITEM)
        .unwrap();
    item["properties"]["necessity"] = json!("not-a-necessity");
    assert!(replay_necessity::check(invalid_necessity.as_object().unwrap()).is_err());

    let mut missing_premise_edge = doc.clone();
    missing_premise_edge["edges"]
        .as_array_mut()
        .unwrap()
        .retain(|edge| edge["relation"] != "depends_on");
    assert!(replay_premises::check(missing_premise_edge.as_object().unwrap()).is_err());

    let mut invalid_printed_origin = doc.clone();
    let rule = invalid_printed_origin["nodes"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|n| n["type"] == FORM_RULE)
        .unwrap();
    rule["properties"]["evidence"] = json!(["not printed authority"]);
    assert!(rule_origin::replay(invalid_printed_origin.as_object().unwrap()).is_err());
}

#[tokio::test]
#[ignore = "owner-run #7313 measurement; emits timings, never enforces a wall-clock threshold"]
async fn measure_printed_form_replay() {
    println!(
        "forms_replay_measurement {}",
        json!({
            "kind":"configuration", "schema":1, "items":ITEM_COUNTS, "rules":RULE_COUNTS,
            "validation_warmups":VALIDATION_WARMUPS, "validation_samples":VALIDATION_SAMPLES,
            "validation_batch":VALIDATION_BATCH, "replay_warmups":1, "replay_samples":REPLAY_SAMPLES,
            "fixture":"printed grouped rules, one scoped choice-value leaf per rule", "timing_unit":"nanoseconds"
        })
    );
    for items in ITEM_COUNTS {
        for rules in RULE_COUNTS {
            let doc = exported_fixture(items, rules).await;
            let args = doc.as_object().unwrap();
            println!(
                "forms_replay_measurement {}",
                json!({
                    "kind":"shape", "items":items, "rules":rules, "leaves":rules,
                    "nodes":doc["nodes"].as_array().unwrap().len(),
                    "edges":doc["edges"].as_array().unwrap().len(),
                    "log":doc["log"].as_array().unwrap().len(), "json_bytes":serde_json::to_vec(&doc).unwrap().len()
                })
            );
            for _ in 0..VALIDATION_WARMUPS {
                validate(black_box(args));
            }
            for sample in 0..VALIDATION_SAMPLES {
                let necessity = timed(|| replay_necessity::check(black_box(args)).unwrap());
                let premises = timed(|| replay_premises::check(black_box(args)).unwrap());
                let origin = timed(|| rule_origin::replay(black_box(args)).unwrap());
                let all = timed(|| validate(black_box(args)));
                println!(
                    "forms_replay_measurement {}",
                    json!({
                        "kind":"validation", "items":items, "rules":rules, "sample":sample,
                        "iterations":VALIDATION_BATCH, "necessity_ns":necessity.as_nanos(),
                        "premises_ns":premises.as_nanos(), "origin_ns":origin.as_nanos(),
                        "all_ns":all.as_nanos()
                    })
                );
            }
            replay_once(&doc).await;
            for sample in 0..REPLAY_SAMPLES {
                let elapsed = replay_once(&doc).await;
                println!(
                    "forms_replay_measurement {}",
                    json!({
                        "kind":"replay", "items":items, "rules":rules, "sample":sample,
                        "elapsed_ns":elapsed.as_nanos()
                    })
                );
            }
        }
    }
}
