//! `version_states` reads every published version of a type in two queries of the definitions
//! table, whatever the number of versions, and reads each version as `published_type` reads it
//! alone.

use std::cell::Cell;

use khive_runtime::{
    KhiveRuntime, Namespace, PackRegistry, RequestIdentity, RuntimeConfig, VerbRegistry,
    VerbRegistryBuilder,
};
use khive_types::Pack;
use serde_json::{json, Value};

use khive_pack_forms as _;
use khive_pack_kg as _;

use super::super::contract_projection::{Published, DEFINITION_READS};
use super::{OperationPack, Params};
use crate::definition::contract_parts::project;

const TYPE: &str = "permit";

fn identity() -> RequestIdentity {
    RequestIdentity {
        namespace: "local".to_owned(),
        actor_id: Some("clerk".to_owned()),
        ..Default::default()
    }
}

fn store() -> (KhiveRuntime, VerbRegistry) {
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
    .expect("runtime");
    let mut builder = VerbRegistryBuilder::new();
    builder.with_actor_id(Some("clerk".to_owned()));
    PackRegistry::register_packs(&packs, runtime.clone(), &mut builder).expect("packs");
    let registry = builder.build().expect("registry");
    registry
        .apply_schema_plans_with_map(&Default::default(), runtime.backend())
        .expect("schemas");
    runtime.install_edge_rules(registry.all_edge_rules());
    (runtime, registry)
}

/// One step from version 1; a second step, before it, from version 3 on.
fn permit(version: i64) -> Value {
    let mut slots = vec![json!({"name": "clerk"})];
    let mut steps = vec![json!({"name": "sign", "by": "clerk", "outcome": true})];
    if version >= 3 {
        slots.push(json!({"name": "reviewer"}));
        steps.insert(0, json!({"name": "review", "by": "reviewer"}));
        steps[1]["after"] = json!(["review"]);
    }
    json!({"id": TYPE, "version": version, "slots": slots, "steps": steps})
}

fn parts(published: &Published) -> Vec<Value> {
    project(&published.definition, &published.step_types).expect("parts")
}

#[tokio::test]
async fn every_version_of_a_type_is_read_in_two_queries() {
    let (runtime, registry) = store();
    let pack = OperationPack::new(runtime.clone());
    let token = runtime.authorize(Namespace::local()).expect("token");
    let params = Params::new("operation.contract", json!({})).expect("params");

    let mut reads = Vec::new();
    for version in 1..=4 {
        registry
            .dispatch_with_identity(
                "operation.define",
                json!({"document": {"operation_types": [permit(version)]}}),
                Some(identity()),
            )
            .await
            .unwrap_or_else(|error| panic!("define v{version}: {error}"));
        let (states, count) = DEFINITION_READS
            .scope(Cell::new(0), async {
                let states = pack
                    .version_states(&params, &token, TYPE, "local", "local")
                    .await
                    .expect("version states");
                (states, DEFINITION_READS.with(Cell::get))
            })
            .await;
        assert_eq!(
            states.iter().map(|state| state.version).collect::<Vec<_>>(),
            (1..=version).collect::<Vec<_>>()
        );
        reads.push(count);
    }
    assert_eq!(
        reads,
        vec![2, 2, 2, 2],
        "reads per call as versions are added"
    );

    // Each version reads as `published_type` reads it alone, which takes one read for the type and
    // one per step.
    let versions = pack
        .published_versions(&params, &token, TYPE, "local")
        .await
        .expect("versions");
    assert_eq!(versions.len(), 4);
    for (_, together) in &versions {
        let version = together.definition.version;
        let (alone, count) = DEFINITION_READS
            .scope(Cell::new(0), async {
                let alone = pack
                    .published_type(&params, TYPE, version, Some("local"), &token)
                    .await
                    .expect("one version");
                (alone, DEFINITION_READS.with(Cell::get))
            })
            .await;
        assert_eq!(count, 1 + alone.definition.steps.len(), "v{version}");
        assert_eq!(together.namespace, alone.namespace, "v{version}");
        assert_eq!(together.digest, alone.digest, "v{version}");
        assert_eq!(
            together.step_types.keys().collect::<Vec<_>>(),
            alone.step_types.keys().collect::<Vec<_>>(),
            "v{version}"
        );
        assert_eq!(parts(together), parts(&alone), "v{version}");
    }
}
