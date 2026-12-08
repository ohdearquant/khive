//! operation.define checks the fields its steps produce, the places it names and the document
//! types it names against the forms graph a bounded number of times, whatever the number of
//! names (ADR-222 A22.3). Before, it loaded the graph once per name it checked.
//!
//! This file holds one test so the forms graph load counter, one per process, counts that
//! test's loads alone.

use std::collections::BTreeSet;
use std::time::Instant;

use khive_pack_forms::graph_loads;
use khive_pack_operation::OperationPack;
use khive_runtime::{
    KhiveRuntime, PackRegistry, RequestIdentity, RuntimeConfig, RuntimeError, VerbRegistry,
    VerbRegistryBuilder,
};
use khive_types::Pack;
use serde_json::{json, Value};

use khive_pack_kg as _;

const TYPES: &str = "office-types";
const POOL: usize = 188;
const ITEMS: usize = 74;
const FORMS: usize = 100;
const PRODUCED: usize = 60;

fn field_name(k: usize) -> String {
    format!("shared field {k}")
}

/// Form `n`: 74 lines over a pool of 188 fields the forms share.
fn form(n: usize) -> Value {
    let used: BTreeSet<usize> = (0..ITEMS).map(|i| (n * 7 + i) % POOL).collect();
    let fields: Vec<Value> = used
        .iter()
        .map(|k| {
            json!({"name": field_name(*k), "definition": format!("Definition of shared field {k}."), "value_type": "text"})
        })
        .collect();
    let items: Vec<Value> = (0..ITEMS)
        .map(|i| {
            json!({"label": format!("Item {i}"), "page": 1 + i / 25, "order": 1 + i % 25, "item_kind": "text",
                "relation": "states", "about": "office", "field": field_name((n * 7 + i) % POOL)})
        })
        .collect();
    json!({
        "form_id": format!("OFFICE-{n}"), "revision": "2026-01", "title": format!("Office form {n}"),
        "source": {"url": format!("https://forms.example/office-{n}.pdf"), "sha256": format!("{:064x}", n + 1)},
        "terms": {"kinds": ["party"], "roles": ["clerk", "registrar"]},
        "subjects": [{"id": "office", "kind": "party", "role": "clerk"}],
        "fields": fields,
        "items": items,
    })
}

/// An operation type whose first step produces `fields` fields and whose rule reads each.
fn operation_type(id: &str, fields: usize) -> Value {
    let groups: Vec<Value> = (0..fields)
        .map(|k| json!([{"fact": {"field": field_name(k), "present": true}}]))
        .collect();
    let produced: Vec<Value> = (0..fields)
        .map(|k| json!({"field": field_name(k), "class": "read"}))
        .collect();
    json!({"operation_types": [{
        "id": id, "version": 1,
        "slots": [{"name": "office", "kind": "party", "role": "clerk"}, {"name": "registry", "kind": "party", "role": "registrar"}],
        "steps": [
            {"name": "review", "by": "office", "act": "review", "produces": produced},
            {"name": "audit", "by": "registry", "act": "audit"},
            {"name": "issue", "by": "office", "act": "issue", "after": ["review"], "outcome": true}
        ],
        "rules": [{"step": "audit", "action": "activate", "when": groups}]
    }]})
}

async fn call(
    registry: &VerbRegistry,
    verb: &str,
    mut params: Value,
) -> Result<Value, RuntimeError> {
    params["namespace"] = json!(TYPES);
    let identity = RequestIdentity {
        namespace: TYPES.to_owned(),
        actor_id: Some("clerk".to_owned()),
        visible_namespaces: vec![TYPES.to_owned()],
        ..Default::default()
    };
    registry
        .dispatch_with_identity(verb, params, Some(identity))
        .await
}

#[tokio::test(flavor = "multi_thread")]
async fn define_reads_the_forms_graph_a_bounded_number_of_times() {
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
    .expect("in-memory runtime");
    let mut builder = VerbRegistryBuilder::new();
    builder.with_actor_id(Some("clerk".to_owned()));
    PackRegistry::register_packs(&packs, runtime.clone(), &mut builder)
        .expect("kg, forms and operation are discovered through their factories");
    let registry = builder.build().expect("registry");
    registry
        .apply_schema_plans_with_map(&Default::default(), runtime.backend())
        .expect("pack schema installation");
    runtime.install_edge_rules(registry.all_edge_rules());

    for n in 0..FORMS {
        let loaded = call(&registry, "forms.load", json!({"document": form(n)}))
            .await
            .unwrap_or_else(|error| panic!("form {n} loads: {error}"));
        assert_eq!(loaded["loaded"], true, "form {n}: {loaded}");
    }

    let before = graph_loads();
    let started = Instant::now();
    let defined = call(
        &registry,
        "operation.define",
        json!({"document": operation_type("office-review", PRODUCED)}),
    )
    .await
    .expect("the operation type is published");
    let took = started.elapsed();
    let loads = graph_loads() - before;
    println!(
        "operation.define with {PRODUCED} produced fields beside {FORMS} forms of {ITEMS} lines: \
         {loads} forms graph loads, {} ms",
        took.as_millis()
    );
    assert!(defined.is_object(), "{defined}");
    assert!(
        loads <= 3,
        "operation.define loaded the forms graph {loads} times for {PRODUCED} fields"
    );
}
