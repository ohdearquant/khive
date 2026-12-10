//! A form whose revision is a full commit id loads and replays: the secret gate reads the
//! `form:<id>@<revision>` references the pack writes as source coordinates. Run against an
//! in-memory store with the kg and forms packs installed.

use khive_pack_forms::FormsPack;
use khive_runtime::{KhiveRuntime, PackRegistry, RuntimeConfig, VerbRegistry, VerbRegistryBuilder};
use khive_types::Pack;
use serde_json::{json, Value};

use khive_pack_kg as _;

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

/// A 40-digit lowercase hex commit id, built at run time.
fn commit_id() -> String {
    let digits = b"0123456789abcdef";
    (0..40)
        .map(|i| char::from(digits[(i * 7 + 3) % digits.len()]))
        .collect()
}

fn printed_form(revision: &str) -> Value {
    json!({
        "form_id": "PERMIT-7", "revision": revision, "title": "A permit form",
        "source": {"url": "https://example.invalid/permit-7.pdf", "sha256": "2".repeat(64)},
        "terms": {"kinds": ["party"], "roles": ["applicant"]},
        "subjects": [{"id": "applicant", "kind": "party", "role": "applicant"}],
        "fields": [{"name": "Applicant name", "definition": "The applicant's name", "value_type": "text"}],
        "items": [{"label": "1 Applicant name", "page": 1, "order": 0, "item_kind": "text",
            "filled_by": "applicant", "about": "applicant", "necessity": "required",
            "field": "Applicant name"}]
    })
}

#[tokio::test]
async fn a_revision_that_is_not_a_commit_id_is_refused_naming_the_property() {
    let digits = b"0123456789abcdef";
    let revision: String = (0..64)
        .map(|i| char::from(digits[(i * 7 + 3) % digits.len()]))
        .collect();
    let store = Store::new();
    let error = store
        .registry
        .dispatch("forms.load", json!({"document": printed_form(&revision)}))
        .await
        .expect_err("a 64-digit revision beside a key label is still refused")
        .to_string();
    assert!(error.contains("properties.form_key"), "{error}");
    assert!(!error.contains(&revision), "{error}");
}

#[tokio::test]
async fn a_form_whose_revision_is_a_commit_id_loads_and_its_export_replays() {
    let revision = commit_id();
    let source = Store::new();
    let loaded = source
        .call("forms.load", json!({"document": printed_form(&revision)}))
        .await;
    assert_eq!(loaded["loaded"], true, "{loaded}");

    let export = source.call("forms.export", json!({})).await;
    let target = Store::new();
    let replayed = target
        .call("forms.replay", json!({"document": export.clone()}))
        .await;
    assert_eq!(replayed["replayed"], true, "{replayed}");
    assert_eq!(target.call("forms.export", json!({})).await, export);
}
