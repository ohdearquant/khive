//! operation.define refuses a field the namespace's forms pack does not hold, and the refusal
//! names the two ways a field is declared. Both are run here: the worked example of the
//! operation.define help (a system document type that states the field), and forms.add_item
//! with forms.same on a form a person fills in. After either, the same define publishes.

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

/// What the refusal says to do, after the forms read it quotes.
const DECLARE_A_FIELD: &str = "a field is declared in one of two ways: forms.load a document \
    that lists it under fields and has an item stating it (document_type {id, name, system: \
    true} for a record a system keeps) or asking for it (a document type with an origin for a \
    line a person fills in), or forms.add_item an item proposing it on a form already loaded, \
    then forms.same with new_field when the reply is no_match";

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
    registry
}

/// The help's operation type: one slot given by neither kind nor role, and one step that
/// produces `field` and is the outcome.
fn counting_type(id: &str, field: &str) -> Value {
    json!({"operation_types": [{
        "id": id, "version": 1,
        "slots": [{"name": "office"}],
        "steps": [{"name": "count", "by": "office",
            "produces": [{"field": field, "class": "read"}], "outcome": true}]
    }]})
}

/// Define `document` before its field is declared: refused as unknown_field, quoting the
/// forms read of the name and naming the two ways.
async fn refused_before(registry: &VerbRegistry, field: &str, document: &Value) {
    let read = call(registry, "forms.neighbourhood", json!({"node": field}))
        .await
        .expect_err("the field is not loaded yet");
    let RuntimeError::InvalidInput(said) = &read else {
        panic!("{field}: the forms read refuses as invalid input: {read}");
    };
    let refused = call(registry, "operation.define", json!({"document": document}))
        .await
        .expect_err("a field no form declares is refused")
        .to_string();
    let expected = format!(
        "field \"{field}\" is not a field of this namespace (forms.neighbourhood: {said}); \
         {DECLARE_A_FIELD}"
    );
    assert!(refused.contains("unknown_field"), "{refused}");
    assert!(refused.contains(&expected), "{refused}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_helps_example_declares_the_field_with_a_system_document_type_and_define_publishes() {
    let registry = registry().await;
    let document = counting_type("permit-count", "permits issued");
    refused_before(&registry, "permits issued", &document).await;

    // The operation.define help's example, with a source of its own.
    let record = json!({
        "form_id": "permit-register", "revision": "1", "title": "Permit register",
        "source": {"url": "https://forms.example/permit-register", "sha256": "3".repeat(64)},
        "document_type": {"id": "permit-register", "name": "Permit register", "system": true},
        "fields": [{"name": "permits issued",
            "definition": "How many permits the office has issued", "value_type": "amount"}],
        "items": [{"label": "Permits issued", "page": 1, "order": 1, "item_kind": "text",
            "relation": "states", "field": "permits issued"}]
    });
    let loaded = call(&registry, "forms.load", json!({"document": record}))
        .await
        .expect("the system document type loads");
    assert_eq!(loaded["loaded"], true, "{loaded}");

    let defined = call(&registry, "operation.define", json!({"document": document}))
        .await
        .expect("the field is declared, so the type publishes");
    assert!(defined.is_object(), "{defined}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_item_added_to_a_loaded_form_declares_the_field_and_define_publishes() {
    let registry = registry().await;
    let document = counting_type("refund-count", "refund due");
    refused_before(&registry, "refund due", &document).await;

    // A form a person fills in, holding another amount field.
    let slip = json!({
        "form_id": "FEE-SLIP", "revision": "1", "title": "Fee slip",
        "source": {"url": "https://forms.example/fee-slip", "sha256": "4".repeat(64)},
        "document_type": {"id": "fee-slip", "name": "Fee slip", "origin": "applicant"},
        "fields": [{"name": "fee paid", "definition": "The fee the applicant paid",
            "value_type": "amount"}],
        "items": [{"label": "Fee paid", "page": 1, "order": 1, "item_kind": "text",
            "filled_by": "applicant", "field": "fee paid"}]
    });
    let loaded = call(&registry, "forms.load", json!({"document": slip}))
        .await
        .expect("the fee slip loads");
    assert_eq!(loaded["loaded"], true, "{loaded}");

    let proposed = json!({"name": "refund due", "definition": "The refund owed to the applicant",
        "value_type": "amount"});
    let added = call(
        &registry,
        "forms.add_item",
        json!({"form": "FEE-SLIP",
            "item": {"label": "Refund due", "page": 1, "order": 2, "item_kind": "text",
                "filled_by": "applicant"},
            "field": proposed}),
    )
    .await
    .expect("the item is added");
    // An amount field exists, so the proposal comes back for a decision.
    assert_eq!(added["status"], "no_match", "{added}");
    let item = added["item"]["id"].as_str().expect("item id").to_owned();
    // Still not a field: the item was added without one.
    refused_before(&registry, "refund due", &document).await;

    let same = call(
        &registry,
        "forms.same",
        json!({"item": item, "new_field": proposed}),
    )
    .await
    .expect("the item takes the new field");
    assert!(same.is_object(), "{same}");

    let defined = call(&registry, "operation.define", json!({"document": document}))
        .await
        .expect("the field is declared, so the type publishes");
    assert!(defined.is_object(), "{defined}");
}
