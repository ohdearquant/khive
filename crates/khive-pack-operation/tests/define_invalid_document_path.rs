//! `operation.define` names the member of a malformed document by its path, and the example
//! document in its help publishes as given.

use khive_pack_operation::OperationPack;
use khive_runtime::{
    KhiveRuntime, PackRegistry, RequestIdentity, RuntimeConfig, VerbRegistry, VerbRegistryBuilder,
};
use khive_types::Pack;
use serde_json::{json, Value};

use khive_pack_forms as _;
use khive_pack_kg as _;

const TYPES: &str = "permit-types";

fn author() -> RequestIdentity {
    RequestIdentity {
        namespace: TYPES.to_owned(),
        actor_id: Some("type-author".to_owned()),
        ..Default::default()
    }
}

fn registry() -> VerbRegistry {
    let packs = vec![
        "kg".to_owned(),
        "forms".to_owned(),
        OperationPack::NAME.to_owned(),
    ];
    let runtime = KhiveRuntime::new(RuntimeConfig {
        db_path: None,
        packs: packs.clone(),
        actor_id: Some("type-author".to_owned()),
        ..RuntimeConfig::no_embeddings()
    })
    .expect("in-memory runtime without embedding services");
    let mut builder = VerbRegistryBuilder::new();
    builder.with_actor_id(Some("type-author".to_owned()));
    PackRegistry::register_packs(&packs, runtime.clone(), &mut builder)
        .expect("the operation pack and the packs it requires are discovered");
    let registry = builder.build().expect("registry");
    registry
        .apply_schema_plans_with_map(&Default::default(), runtime.backend())
        .expect("pack schema installation");
    runtime.install_edge_rules(registry.all_edge_rules());
    registry
}

async fn define(registry: &VerbRegistry, document: Value) -> Result<Value, String> {
    registry
        .dispatch_with_identity(
            "operation.define",
            json!({"document": document, "namespace": TYPES}),
            Some(author()),
        )
        .await
        .map_err(|e| e.to_string())
}

/// The document the help of `operation.define` gives after `Example: `.
fn help_example() -> Value {
    let define = <OperationPack as Pack>::HANDLERS
        .iter()
        .find(|handler| handler.name == "operation.define")
        .expect("operation.define is a handler");
    let document = define
        .params
        .iter()
        .find(|param| param.name == "document")
        .expect("operation.define takes document");
    let (_, example) = document
        .description
        .split_once("Example: ")
        .expect("the document help carries an example");
    serde_json::from_str(example).expect("the example is one JSON document")
}

#[tokio::test]
async fn the_help_example_publishes_as_given() {
    let registry = registry();
    let reply = define(&registry, help_example())
        .await
        .expect("the help example publishes");
    assert!(
        reply.to_string().contains("permit"),
        "the reply names the published type: {reply}"
    );
}

#[tokio::test]
async fn the_documented_status_checks_and_variants_publish() {
    let define_help = <OperationPack as Pack>::HANDLERS
        .iter()
        .find(|handler| handler.name == "operation.define")
        .expect("operation.define is a handler");
    let help = define_help
        .params
        .iter()
        .find(|param| param.name == "document")
        .expect("operation.define takes document")
        .description;
    for phrase in [
        "Exactly one step of each type must set outcome: true",
        "status_words?: [word, ...]",
        "checks?: [{name, results: [word, ...]}]",
        "variants?: [{name, when, steps: [step, ...]}]",
        "For operations opened without a type, word_list",
    ] {
        assert!(help.contains(phrase), "missing {phrase} in {help}");
    }

    let registry = registry();
    let mut document = help_example();
    let operation = &mut document["operation_types"][0];
    operation["status_words"] = json!(["valid", "invalid"]);
    operation["checks"] = json!([{"name": "eligibility", "results": ["valid", "invalid"]}]);
    operation["variants"] = json!([{
        "name": "eligible",
        "when": [{"step": {"name": "apply", "done": true}}],
        "steps": ["approve"]
    }]);
    document["word_list"] = json!({"version": 1, "words": [
        {"word": "granted", "means": "reached"},
        {"word": "withdrawn", "means": "abandoned"},
        {"word": "returned", "means": "sent_back"},
        {"word": "pending", "means": "none"}
    ]});
    define(&registry, document)
        .await
        .expect("the documented declarations publish");
}

#[tokio::test]
async fn a_malformed_member_is_refused_by_its_path() {
    let registry = registry();
    let mut document = help_example();
    document["operation_types"][0]["steps"] = json!({});
    let refusal = define(&registry, document)
        .await
        .expect_err("steps as a map is refused");
    assert!(refusal.contains("invalid_document"), "{refusal}");
    assert!(
        refusal.contains("operation_types[0].steps: invalid type: map, expected a sequence"),
        "the refusal names the member: {refusal}"
    );

    let mut document = help_example();
    document["operation_types"][0]["steps"][1]["after"] = json!("apply");
    let refusal = define(&registry, document)
        .await
        .expect_err("after as a string is refused");
    assert!(
        refusal.contains("operation_types[0].steps[1].after: invalid type: string"),
        "the refusal names the nested member: {refusal}"
    );

    let refusal = define(
        &registry,
        json!({"source_order": {"version": 1, "places": "forms"}}),
    )
    .await
    .expect_err("places as a string is refused");
    assert!(
        refusal.contains("source_order.places: invalid type: string"),
        "the refusal names the source order member: {refusal}"
    );

    let refusal = define(
        &registry,
        json!({"step_types": [{"id": "sign", "version": 1, "by": 7}]}),
    )
    .await
    .expect_err("by as a number is refused");
    assert!(
        refusal.contains("step_types[0].by: invalid type: integer"),
        "the refusal names the step type member: {refusal}"
    );
}

#[tokio::test]
async fn a_document_member_of_the_wrong_kind_is_named() {
    let registry = registry();
    let refusal = define(&registry, json!({"operation_types": {}}))
        .await
        .expect_err("operation_types as a map is refused");
    assert!(
        refusal.contains("operation_types: invalid type: map, expected a sequence"),
        "the refusal names the top-level member: {refusal}"
    );
}
