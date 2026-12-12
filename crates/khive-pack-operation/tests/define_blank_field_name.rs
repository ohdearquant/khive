//! operation.define reads the fields its steps name in one forms read (ADR-222 A22.2), and a
//! blank or whitespace-only name among them is refused as a read of that name alone refuses it:
//! the same refusal, with the same message, whatever valid names stand beside it.

use khive_pack_operation::OperationPack;
use khive_runtime::{
    KhiveRuntime, PackRegistry, RequestIdentity, RuntimeConfig, RuntimeError, VerbRegistry,
    VerbRegistryBuilder,
};
use khive_types::Pack;
use serde_json::{json, Value};

use khive_pack_forms as _;
use khive_pack_kg as _;

const TYPES: &str = "office-types";
const FIELDS: [&str; 2] = ["legal name", "fee amount"];

fn form() -> Value {
    let fields: Vec<Value> = FIELDS
        .iter()
        .map(|name| json!({"name": name, "definition": format!("The {name}."), "value_type": "text"}))
        .collect();
    let items: Vec<Value> = FIELDS
        .iter()
        .enumerate()
        .map(|(i, name)| {
            json!({"label": format!("Item {i}"), "page": 1, "order": 1 + i, "item_kind": "text",
                "relation": "states", "about": "office", "field": name})
        })
        .collect();
    json!({
        "form_id": "OFFICE-1", "revision": "2026-01", "title": "Office form",
        "source": {"url": "https://forms.example/office-1.pdf", "sha256": format!("{:064x}", 1)},
        "terms": {"kinds": ["party"], "roles": ["clerk"]},
        "subjects": [{"id": "office", "kind": "party", "role": "clerk"}],
        "fields": fields,
        "items": items,
    })
}

/// An operation type whose review step produces `produced`, in that order.
fn operation_type(id: &str, produced: &[&str]) -> Value {
    let produced: Vec<Value> = produced
        .iter()
        .map(|field| json!({"field": field, "class": "read"}))
        .collect();
    json!({"operation_types": [{
        "id": id, "version": 1,
        "slots": [{"name": "office", "kind": "party", "role": "clerk"}],
        "steps": [
            {"name": "review", "by": "office", "act": "review", "produces": produced},
            {"name": "issue", "by": "office", "act": "issue", "after": ["review"], "outcome": true}
        ]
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

async fn registry() -> VerbRegistry {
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
    let loaded = call(&registry, "forms.load", json!({"document": form()}))
        .await
        .expect("the form loads");
    assert_eq!(loaded["loaded"], true, "{loaded}");
    registry
}

#[tokio::test(flavor = "multi_thread")]
async fn a_blank_field_name_beside_valid_ones_is_refused_as_its_own_read_refuses_it() {
    let registry = registry().await;

    // The control: the valid names alone define.
    let defined = call(
        &registry,
        "operation.define",
        json!({"document": operation_type("office-review", &FIELDS)}),
    )
    .await
    .expect("the valid names define");
    assert!(defined.is_object(), "{defined}");

    for (n, blank) in ["", "   "].into_iter().enumerate() {
        let alone = call(&registry, "forms.neighbourhood", json!({"node": blank}))
            .await
            .expect_err("a blank node name is refused");
        let RuntimeError::InvalidInput(said) = &alone else {
            panic!("{blank:?}: the one-name read refuses as invalid input: {alone}");
        };
        let expected = format!(
            "field \"{blank}\" is not a field of this namespace (forms.neighbourhood: {said}); \
             a field is declared in one of two ways"
        );
        let produced = [FIELDS[0], blank, FIELDS[1]];
        let refused = call(
            &registry,
            "operation.define",
            json!({"document": operation_type(&format!("office-blank-{n}"), &produced)}),
        )
        .await
        .expect_err("a blank field name is refused")
        .to_string();
        assert!(refused.contains("unknown_field"), "{blank:?}: {refused}");
        assert!(refused.contains(&expected), "{blank:?}: {refused}");
    }
}
