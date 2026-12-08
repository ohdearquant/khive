//! A form whose write stages more operations than the ordinary 2,000-operation canonical
//! limit loads and replays, because the forms pack passes its own maximum. Run against an
//! in-memory store with the kg and forms packs installed.

use khive_pack_forms::FormsPack;
use khive_runtime::{KhiveRuntime, PackRegistry, RuntimeConfig, VerbRegistry, VerbRegistryBuilder};
use khive_types::Pack;
use serde_json::{json, Value};

use khive_pack_kg as _;

// 700 printed items and 175 printed rules each add one node and two edges: about 2,640
// operations, past the ordinary limit and well under the forms maximum.
const ITEMS: usize = 700;
const RULES: usize = 175;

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
            ..RuntimeConfig::no_embeddings()
        })
        .expect("in-memory runtime");
        let mut builder = VerbRegistryBuilder::new();
        PackRegistry::register_packs(&packs, runtime.clone(), &mut builder)
            .expect("kg and forms are discovered through their factories");
        let registry = builder.build().expect("registry");
        registry
            .apply_schema_plans_with_map(&Default::default(), runtime.backend())
            .expect("pack schema installation");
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
        "form_id": "LARGE-PRINTED-FORM", "revision": "1", "title": "A large printed form",
        "source": {"url":"https://example.invalid/large-form.pdf", "sha256":"2".repeat(64)},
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

#[tokio::test]
async fn a_form_past_the_default_maximum_loads_and_its_export_replays() {
    let source = Store::new();
    let loaded = source
        .call(
            "forms.load",
            json!({"document": printed_form(ITEMS, RULES)}),
        )
        .await;
    assert_eq!(loaded["loaded"], true, "{loaded}");

    let export = source.call("forms.export", json!({})).await;
    let nodes = export["nodes"].as_array().expect("export nodes").len();
    let edges = export["edges"].as_array().expect("export edges").len();
    // Replay stages one operation per node and per edge, so this is its write size.
    assert!(
        nodes + edges > khive_types::pack::ATOMIC_MAX_OPS_DEFAULT,
        "the form must be past the ordinary limit: {nodes} nodes, {edges} edges"
    );

    let target = Store::new();
    let replayed = target
        .call("forms.replay", json!({"document": export.clone()}))
        .await;
    assert_eq!(replayed["replayed"], true, "{replayed}");
    assert_eq!(replayed["counts"]["nodes"], nodes);
    assert_eq!(replayed["counts"]["edges"], edges);
    assert_eq!(target.call("forms.export", json!({})).await, export);
}
