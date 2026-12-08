//! The operation maximum a canonical changeset is prepared under (ADR-099 Amendment 9).

use super::*;
use khive_changeset::{CreateOp, EntityCreateFields, Envelope};
use khive_types::{Namespace, Timestamp};

struct Fixture {
    runtime: KhiveRuntime,
    _dir: tempfile::TempDir,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let runtime = KhiveRuntime::new_for_test(crate::RuntimeConfig {
        db_path: Some(dir.path().join("max-ops.db")),
        embedding_model: None,
        additional_embedding_models: Vec::new(),
        ..Default::default()
    })
    .unwrap();
    Fixture { runtime, _dir: dir }
}

fn creates(count: usize) -> ChangeSet {
    let ops = (0..count)
        .map(|index| {
            Op::Create(CreateOp {
                id: id128(Uuid::from_u128(index as u128 + 1)),
                namespace: Namespace::local(),
                target: CreateTarget::Entity(EntityCreateFields {
                    entity_kind: khive_types::EntityKind::Concept,
                    entity_type: None,
                    name: format!("entity {index}"),
                    description: None,
                    properties: Default::default(),
                    tags: Vec::new(),
                    key: None,
                    aliases: vec![],
                }),
            })
        })
        .collect();
    ChangeSet::new(
        Envelope::new("agent:test", "test", Timestamp::from_secs(1)),
        ops,
    )
}

fn refusal(prepared: RuntimeResult<Vec<AtomicOpPlan>>) -> String {
    match prepared {
        Ok(plans) => panic!("prepared {} plans", plans.len()),
        Err(error) => error.to_string(),
    }
}

#[tokio::test]
async fn a_caller_without_its_own_maximum_is_refused_one_operation_past_the_default() {
    let f = fixture();
    let token = f.runtime.authorize(Namespace::local()).unwrap();
    let registry = crate::VerbRegistryBuilder::new().build().unwrap();
    let max = khive_types::pack::ATOMIC_MAX_OPS_DEFAULT;
    let refused = refusal(
        prepare_canonical_changeset(&f.runtime, &registry, &token, &creates(max + 1)).await,
    );
    assert!(
        refused.contains(&format!("has {} operations; maximum is {max}", max + 1)),
        "{refused}"
    );
}

#[tokio::test]
async fn a_caller_maximum_admits_up_to_it_and_refuses_past_it_naming_both_numbers() {
    let f = fixture();
    let token = f.runtime.authorize(Namespace::local()).unwrap();
    let registry = crate::VerbRegistryBuilder::new().build().unwrap();
    let plans = prepare_canonical_changeset_within(&f.runtime, &registry, &token, &creates(3), 3)
        .await
        .unwrap();
    assert_eq!(plans.len(), 3);
    let refused = refusal(
        prepare_canonical_changeset_within(&f.runtime, &registry, &token, &creates(4), 3).await,
    );
    assert!(
        refused.contains("has 4 operations; maximum is 3"),
        "{refused}"
    );
}
