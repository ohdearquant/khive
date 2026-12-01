//! Forms writes that read the namespace before a concurrent write committed.

use khive_pack_kg as _;
use khive_runtime::{PackRegistry, RuntimeConfig, VerbRegistry, VerbRegistryBuilder};
use khive_types::{Namespace, Pack};

use super::*;
use crate::FormsPack;

struct Harness {
    runtime: khive_runtime::KhiveRuntime,
    registry: VerbRegistry,
}

impl Harness {
    fn new() -> Self {
        let packs = vec!["kg".to_owned(), FormsPack::NAME.to_owned()];
        let config = RuntimeConfig {
            db_path: None,
            packs: packs.clone(),
            ..RuntimeConfig::no_embeddings()
        };
        let runtime = khive_runtime::KhiveRuntime::new(config).expect("in-memory runtime");
        let mut builder = VerbRegistryBuilder::new();
        PackRegistry::register_packs(&packs, runtime.clone(), &mut builder)
            .expect("kg and forms are discovered through their factories");
        let registry = builder.build().expect("registry");
        registry
            .apply_schema_plans_with_map(&Default::default(), runtime.backend())
            .expect("pack schema installation");
        runtime.install_edge_rules(registry.all_edge_rules());
        Self { runtime, registry }
    }
}

fn document() -> Value {
    json!({
        "form_id": "RACE-1",
        "revision": "1",
        "title": "Two loads at once",
        "source": {"url": "https://forms.example/race-1.pdf", "sha256": "2".repeat(64)},
        "fields": [
            {"name": "holder name", "definition": "Name of the account holder.", "value_type": "text"}
        ],
        "items": [
            {"label": "Holder name", "page": 1, "order": 1, "item_kind": "text", "filled_by": "customer", "field": "holder name"}
        ]
    })
}

/// The second load reads the namespace before the first commits, so its
/// snapshot holds no form and its write reaches the revision claim, which the
/// first load already holds.
#[tokio::test(flavor = "multi_thread")]
async fn a_load_that_loses_the_revision_claim_answers_already_loaded() {
    let harness = Harness::new();
    let token = harness
        .runtime
        .authorize(Namespace::local())
        .expect("namespace");
    let ctx = Ctx {
        runtime: &harness.runtime,
        registry: &harness.registry,
        token: &token,
    };
    let stale = Graph::load(ctx.runtime, ctx.token).await.expect("graph");
    assert!(stale.form_by_key("form:RACE-1@1").is_none());

    let first = load(&ctx, json!({"document": document()}))
        .await
        .expect("the first load writes");
    assert_eq!(first["loaded"], true, "{first}");

    let second = load_from(&ctx, json!({"document": document()}), stale)
        .await
        .expect("the load that lost the claim answers");
    assert_eq!(second["loaded"], false, "{second}");
    assert_eq!(second["form"]["id"], first["form"]["id"], "{second}");
    assert_eq!(
        second["warnings"],
        json!(["form:RACE-1@1 is already loaded; nothing changed"]),
        "{second}"
    );

    let latest = Graph::load(ctx.runtime, ctx.token).await.expect("graph");
    assert_eq!(latest.of_type(FORM).len(), 1);
    assert_eq!(latest.of_type(FORM_ITEM).len(), 1);
    assert_eq!(latest.of_type(FIELD).len(), 1);
}
