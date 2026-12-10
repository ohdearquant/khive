//! Namespace bindings beyond named reads and writes (ADR-007 Rule 9 bindings): mail to an actor
//! whose id is a bound namespace, the neighbours a traversal returns, and a scheduled action
//! (arms (xiv), (xvi) and (xvii)).

use std::sync::Arc;

use khive_runtime::{
    CallerEnrollmentGate, KhiveRuntime, Namespace, NamespaceBinding, NamespaceBindingMode,
    NamespaceBindings, RequestIdentity, RuntimeConfig, VerbRegistry, VerbRegistryBuilder,
};
use serde_json::{json, Value};

fn runtime() -> KhiveRuntime {
    KhiveRuntime::new(RuntimeConfig {
        db_path: None,
        actor_id: None,
        brain_profile: None,
        packs: ["kg", "comm", "schedule"]
            .into_iter()
            .map(str::to_owned)
            .collect(),
        ..RuntimeConfig::no_embeddings()
    })
    .expect("isolated in-memory runtime")
}

/// A registry whose gate enrolls `actors` and binds `namespace` under `mode`.
fn registry(
    runtime: &KhiveRuntime,
    mode: NamespaceBindingMode,
    actors: &[&str],
    binding: NamespaceBinding,
) -> VerbRegistry {
    let bindings =
        NamespaceBindings::new(Some(mode), vec![binding]).expect("a valid binding table");
    let gate = CallerEnrollmentGate::new(actors.iter().map(|a| a.to_string()).collect(), false)
        .with_namespace_bindings(bindings);
    let mut builder = VerbRegistryBuilder::new();
    builder.with_gate(Arc::new(gate));
    builder.with_runtime_event_store(runtime).unwrap();
    builder.register(khive_pack_kg::KgPack::new(runtime.clone()));
    builder.register(khive_pack_comm::CommPack::new(runtime.clone()));
    builder.register(khive_pack_schedule::SchedulePack::new(runtime.clone()));
    let registry = builder.build().expect("registry builds");
    registry
        .apply_schema_plans_with_map(&Default::default(), runtime.backend())
        .expect("pack schema plans apply");
    runtime.install_edge_rules(registry.all_edge_rules());
    registry
}

fn identity(actor: &str, visible: &[&str]) -> RequestIdentity {
    RequestIdentity {
        namespace: "local".into(),
        actor_id: Some(actor.into()),
        visible_namespaces: visible.iter().map(|n| n.to_string()).collect(),
        ..Default::default()
    }
}

async fn call(
    registry: &VerbRegistry,
    verb: &str,
    params: Value,
    identity: RequestIdentity,
) -> Value {
    registry
        .dispatch_with_identity(verb, params.clone(), Some(identity))
        .await
        .unwrap_or_else(|e| panic!("{verb} {params}: {e}"))
}

async fn note_count(runtime: &KhiveRuntime, namespace: &str) -> u64 {
    runtime
        .notes(&runtime.authorize(Namespace::local()).unwrap())
        .unwrap()
        .count_notes(namespace, None)
        .await
        .unwrap()
}

fn row(namespace: &str, read: &[&str], write: &[&str]) -> NamespaceBinding {
    NamespaceBinding {
        namespace: namespace.into(),
        read: read.iter().map(|a| a.to_string()).collect(),
        write: write.iter().map(|a| a.to_string()).collect(),
    }
}

/// Arm (xiv): with `N` equal to actor B's id, an actor outside `N`'s `write` and `read` lists
/// sends to B under enforce. The send succeeds, both copies are stored in the sender's token
/// namespace and none in `N`, and B's inbox lists the message. Control: an actor in `N`'s
/// `write` list sends the same message with the same outcome.
#[tokio::test]
async fn mail_to_an_actor_whose_id_is_a_bound_namespace_is_delivered() {
    const A: &str = "mail-sender";
    const B: &str = "mail-recipient";
    const C: &str = "mail-writer";
    let runtime = runtime();
    let registry = registry(
        &runtime,
        NamespaceBindingMode::Enforce,
        &[A, B, C],
        row(B, &[B, C], &[C]),
    );
    for (sender, subject) in [(A, "from outside the lists"), (C, "from the write list")] {
        let before = (
            note_count(&runtime, "local").await,
            note_count(&runtime, B).await,
        );
        let sent = call(
            &registry,
            "comm.send",
            json!({"to": B, "subject": subject, "content": "bound mail"}),
            identity(sender, &[]),
        )
        .await;
        let after = (
            note_count(&runtime, "local").await,
            note_count(&runtime, B).await,
        );
        assert_eq!(
            after.0,
            before.0 + 2,
            "{sender}: both copies are stored in the sender's token namespace: {sent}"
        );
        assert_eq!(
            after.1, before.1,
            "{sender}: no copy is stored in the bound namespace"
        );
        let inbox = call(
            &registry,
            "comm.inbox",
            json!({"limit": 10}),
            identity(B, &[]),
        )
        .await;
        assert!(
            inbox["messages"]
                .as_array()
                .is_some_and(|messages| messages.iter().any(|m| m["subject"] == subject)),
            "{sender}: the recipient's inbox lists the message: {inbox}"
        );
    }
}

const N: &str = "bound-reach";
const OUTSIDER: &str = "reach-outsider";
const READER: &str = "reach-reader";
const OWNER: &str = "reach-owner";

fn id(record: &Value) -> String {
    record["id"]
        .as_str()
        .unwrap_or_else(|| panic!("created record carries its id: {record}"))
        .to_owned()
}

/// Arm (xvi): a note and an entity in `N` are each joined by an edge in `local` to a record in
/// `local`. An actor outside `N`'s `read` list calls `neighbors` on the `local` record in each
/// projection: neither record of `N` is among the hits, under enforce and under observe.
/// Controls: a `local` neighbour of the same record is among the hits, and the same call by an
/// actor in `N`'s `read` list returns both records of `N`.
#[tokio::test]
async fn neighbors_of_a_local_record_leave_out_a_bound_namespace_the_caller_does_not_read() {
    for mode in [NamespaceBindingMode::Enforce, NamespaceBindingMode::Observe] {
        let runtime = runtime();
        let registry = registry(
            &runtime,
            mode,
            &[OUTSIDER, READER, OWNER],
            row(N, &[READER, OWNER], &[OWNER]),
        );
        let owner = || identity(OWNER, &[N]);
        let bound_entity = id(&call(
            &registry,
            "create",
            json!({"kind": "concept", "name": "bound entity", "namespace": N}),
            owner(),
        )
        .await);
        let bound_note = id(&call(
            &registry,
            "create",
            json!({"kind": "observation", "content": "bound note", "namespace": N}),
            owner(),
        )
        .await);
        let hub = id(&call(
            &registry,
            "create",
            json!({"kind": "concept", "name": "local hub"}),
            owner(),
        )
        .await);
        let plain = id(&call(
            &registry,
            "create",
            json!({"kind": "concept", "name": "local neighbour"}),
            owner(),
        )
        .await);
        for (source, target, relation) in [
            (&hub, &bound_entity, "extends"),
            (&bound_note, &hub, "annotates"),
            (&hub, &plain, "extends"),
        ] {
            let edge = call(
                &registry,
                "link",
                json!({"source_id": source, "target_id": target, "relation": relation}),
                owner(),
            )
            .await;
            assert_eq!(
                edge["namespace"], "local",
                "the edge is stamped local: {edge}"
            );
        }
        for projection in ["edge", "summary", "record", "full"] {
            let params = json!({"id": hub, "projection": projection});
            let outside = call(
                &registry,
                "neighbors",
                params.clone(),
                identity(OUTSIDER, &[]),
            )
            .await
            .to_string();
            assert!(
                outside.contains(&plain),
                "{mode:?} {projection}: the local neighbour is among the hits: {outside}"
            );
            for bound in [&bound_entity, &bound_note] {
                assert!(
                    !outside.contains(bound.as_str()),
                    "{mode:?} {projection}: a record of the bound namespace is not among the hits: {outside}"
                );
            }
            let inside = call(&registry, "neighbors", params, identity(READER, &[N]))
                .await
                .to_string();
            for bound in [&bound_entity, &bound_note, &plain] {
                assert!(
                    inside.contains(bound.as_str()),
                    "{mode:?} {projection}: a reader of the bound namespace gets {bound}: {inside}"
                );
            }
        }
    }
}

const SCHEDULED: &str = "bound-schedule";
const LATE: &str = "schedule-late";

/// Schedules `create` of an observation reading `content` in [`SCHEDULED`], as `actor`.
async fn schedule_in_bound(
    registry: &VerbRegistry,
    actor: &str,
    content: &str,
) -> Result<Value, String> {
    let at = (chrono::Utc::now() + chrono::Duration::seconds(60)).to_rfc3339();
    registry
        .dispatch_with_identity(
            "schedule.schedule",
            json!({
                "at": at,
                "action": format!("create(kind=\"observation\", content=\"{content}\")"),
                "namespace": SCHEDULED,
            }),
            Some(identity(actor, &[SCHEDULED])),
        )
        .await
        .map_err(|e| e.to_string())
}

/// Moves the trigger of the scheduled event `created` into the past.
async fn make_due(runtime: &KhiveRuntime, created: &Value) {
    let id = created["full_id"]
        .as_str()
        .unwrap_or_else(|| panic!("scheduled event id: {created}"))
        .parse()
        .unwrap();
    let store = runtime
        .notes(
            &runtime
                .authorize(Namespace::parse(SCHEDULED).unwrap())
                .unwrap(),
        )
        .unwrap();
    let mut props = store
        .get_note(id)
        .await
        .unwrap()
        .expect("scheduled event")
        .properties
        .expect("event properties");
    props["trigger_at"] = json!((chrono::Utc::now() - chrono::Duration::seconds(1)).to_rfc3339());
    assert!(store
        .update_note_properties(id, Some(props), chrono::Utc::now().timestamp_micros())
        .await
        .unwrap());
}

/// Arm (xvii): an actor outside `N`'s `write` list schedules an action with `namespace=N`:
/// refused when it is created. An action scheduled in `N` by an actor in the list before a
/// binding leaving that actor out is configured is refused when it fires. Control: an action
/// scheduled and fired by an actor in the list runs.
#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_scheduled_action_in_a_bound_namespace_is_checked_when_created_and_when_it_fires() {
    let runtime = runtime();
    let actors = [OUTSIDER, OWNER, LATE];
    let before = registry(
        &runtime,
        NamespaceBindingMode::Enforce,
        &actors,
        row(SCHEDULED, &[OWNER, LATE], &[OWNER, LATE]),
    );
    let refused = schedule_in_bound(&before, OUTSIDER, "fired by the outsider")
        .await
        .expect_err("an actor outside the write list is refused at create");
    assert!(refused.contains("namespace_not_bound"), "{refused}");
    let late = schedule_in_bound(&before, LATE, "fired by the late writer")
        .await
        .expect("an actor in the write list schedules");
    make_due(&runtime, &late).await;

    // The binding now leaves LATE out of both lists.
    let after = registry(
        &runtime,
        NamespaceBindingMode::Enforce,
        &actors,
        row(SCHEDULED, &[OWNER], &[OWNER]),
    );
    let owner = schedule_in_bound(&after, OWNER, "fired by the owner")
        .await
        .expect("an actor in the write list schedules");
    make_due(&runtime, &owner).await;
    let summary = khive_pack_schedule::pending_events::run_pending_events_on_registry(
        &runtime, &after, false,
    )
    .await
    .expect("the due events are drained");
    assert_eq!(summary.invoked, 2, "both due events fire");

    let listed = call(
        &after,
        "list",
        json!({"kind": "observation", "namespace": SCHEDULED, "limit": 50}),
        identity(OWNER, &[SCHEDULED]),
    )
    .await
    .to_string();
    assert!(
        listed.contains("fired by the owner"),
        "the owner's action runs: {listed}"
    );
    assert!(
        !listed.contains("fired by the late writer"),
        "the late writer's action is refused when it fires: {listed}"
    );
    assert!(!listed.contains("fired by the outsider"), "{listed}");
}
