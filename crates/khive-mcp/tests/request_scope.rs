//! A call dispatched through `VerbRegistry::dispatch_as_with_scope` against the
//! real packs: what it lists, where its default writes land, what it reaches by
//! id, and which memory sources a recall admits.

use std::collections::HashMap;

use khive_runtime::{
    KhiveRuntime, Namespace, RequestIdentity, RequestScope, RuntimeConfig, RuntimeError,
    VerbRegistry, VerbRegistryBuilder, VerifiedActor,
};
use khive_storage::{
    types::{Direction, LinkId, NeighborQuery},
    EdgeRelation, EventFilter,
};
use khive_types::EventKind;
use serde_json::{json, Value};

const BAKED: &str = "scope-baked";
const HOST: &str = "scope-host";
const P: &str = "project-mem";
const P_KG: &str = "project-kg";
const Q: &str = "other-project";

fn runtime() -> KhiveRuntime {
    KhiveRuntime::new(RuntimeConfig {
        db_path: None,
        actor_id: Some(BAKED.into()),
        brain_profile: None,
        packs: ["kg", "gtd", "comm", "memory", "brain"]
            .into_iter()
            .map(str::to_owned)
            .collect(),
        ..RuntimeConfig::no_embeddings()
    })
    .expect("isolated in-memory runtime")
}

fn registry(runtime: &KhiveRuntime) -> VerbRegistry {
    let mut builder = VerbRegistryBuilder::new();
    builder.with_actor_id(runtime.config().actor_id.clone());
    builder.with_gate(runtime.config().gate.clone());
    builder.with_runtime_event_store(runtime).unwrap();
    builder.register(khive_pack_kg::KgPack::new(runtime.clone()));
    builder.register(khive_pack_gtd::GtdPack::new(runtime.clone()));
    builder.register(khive_pack_comm::CommPack::new(runtime.clone()));
    builder.register(khive_pack_memory::MemoryPack::new_with_index_role(
        runtime.clone(),
        false,
    ));
    builder.register(khive_pack_brain::BrainPack::new(runtime.clone()));
    let registry = builder.build().expect("registry builds");
    registry
        .apply_schema_plans_with_map(&Default::default(), runtime.backend())
        .expect("pack schema plans apply");
    runtime.install_edge_rules(registry.all_edge_rules());
    registry
}

fn ns(name: &str) -> Namespace {
    Namespace::parse(name).unwrap()
}

fn scope(write: &str, read: &[&str]) -> RequestScope {
    RequestScope::new(ns(write), read.iter().map(|n| ns(n)).collect(), vec![]).unwrap()
}

fn host() -> VerifiedActor {
    VerifiedActor::new(HOST).unwrap()
}

async fn scoped(
    registry: &VerbRegistry,
    verb: &str,
    params: Value,
    scope: RequestScope,
) -> Result<Value, RuntimeError> {
    registry
        .dispatch_as_with_scope(verb, params, host(), scope)
        .await
}

/// Seed one note in `namespace` through a scope that writes there.
async fn seed_note(registry: &VerbRegistry, namespace: &str, content: &str) -> String {
    let created = scoped(
        registry,
        "create",
        json!({"kind": "observation", "content": content}),
        scope(namespace, &[namespace]),
    )
    .await
    .expect("seed note");
    created["id"].as_str().unwrap().to_owned()
}

/// The stored namespace of a record, read by id through the unscoped registry.
async fn stored_namespace(registry: &VerbRegistry, id: &str) -> String {
    let record = registry
        .dispatch("get", json!({"id": id}))
        .await
        .unwrap_or_else(|e| panic!("get {id}: {e}"));
    record["namespace"]
        .as_str()
        .unwrap_or_else(|| panic!("stored row carries its namespace: {record}"))
        .to_owned()
}

async fn note_counts(runtime: &KhiveRuntime, namespaces: &[&str]) -> HashMap<String, u64> {
    let notes = runtime
        .notes(&runtime.authorize(Namespace::local()).unwrap())
        .unwrap();
    let mut counts = HashMap::new();
    for namespace in namespaces {
        counts.insert(
            namespace.to_string(),
            notes.count_notes(namespace, None).await.unwrap(),
        );
    }
    counts
}

/// The stored namespace of the `depends_on` edge from `task` to `blocker`,
/// found through a read of `read` (the endpoints' namespace) and read back by
/// the edge's id: a neighbour query screens the endpoints, not the edge.
async fn depends_on_edge_namespace(
    runtime: &KhiveRuntime,
    read: &str,
    task: uuid::Uuid,
    blocker: uuid::Uuid,
) -> String {
    let graph = runtime
        .graph(&runtime.authorize(ns(read)).unwrap())
        .unwrap();
    let hits = graph
        .neighbors(
            task,
            NeighborQuery {
                direction: Direction::Out,
                relations: Some(vec![EdgeRelation::DependsOn]),
                limit: Some(16),
                min_weight: None,
            },
        )
        .await
        .unwrap();
    let hit = hits
        .iter()
        .find(|hit| hit.node_id == blocker)
        .unwrap_or_else(|| panic!("depends_on edge {task} -> {blocker} exists"));
    graph
        .get_edge(LinkId(hit.edge_id))
        .await
        .unwrap()
        .expect("edge reads back by id")
        .namespace
}

fn grew(before: &HashMap<String, u64>, after: &HashMap<String, u64>, namespace: &str) -> u64 {
    after[namespace] - before[namespace]
}

/// Arm (i): a scoped `list` returns the rows of its read set and none of
/// `local`'s, the host actor's or the baked actor's namespace. Control: with
/// `local` in the set, the same call returns `local`'s row too.
#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_scoped_list_returns_exactly_the_rows_of_its_set() {
    let runtime = runtime();
    let registry = registry(&runtime);
    let in_p = seed_note(&registry, P, "scope list row in project").await;
    let in_local = seed_note(&registry, "local", "scope list row in local").await;
    let in_host = seed_note(&registry, HOST, "scope list row in host namespace").await;
    let in_baked = seed_note(&registry, BAKED, "scope list row in baked namespace").await;
    let in_q = seed_note(&registry, Q, "scope list row elsewhere").await;

    let listed = scoped(&registry, "list", json!({"kind": "note"}), scope(P, &[P]))
        .await
        .expect("scoped list")
        .to_string();
    assert!(listed.contains(&in_p), "the set's row is listed: {listed}");
    for (label, id) in [
        ("local", &in_local),
        ("host", &in_host),
        ("baked", &in_baked),
        ("outside", &in_q),
    ] {
        assert!(
            !listed.contains(id.as_str()),
            "{label} row must not be listed: {listed}"
        );
    }

    let with_local = scoped(
        &registry,
        "list",
        json!({"kind": "note"}),
        scope(P, &[P, "local"]),
    )
    .await
    .expect("scoped list with local")
    .to_string();
    assert!(with_local.contains(&in_p), "{with_local}");
    assert!(
        with_local.contains(&in_local),
        "control: local listed when in the set: {with_local}"
    );
    assert!(!with_local.contains(&in_q), "{with_local}");
}

/// Arm (iii) against the real packs: a `create` naming a namespace outside the set
/// is refused naming it, and no watched namespace gains a row. Control: the same
/// create naming a member of the set writes one row there.
#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_scoped_create_naming_a_namespace_outside_the_set_writes_nothing() {
    let runtime = runtime();
    let registry = registry(&runtime);
    let watched = [P, P_KG, Q, "local", HOST, BAKED];
    let in_scope = || scope(P, &[P, P_KG]);

    let before = note_counts(&runtime, &watched).await;
    let error = scoped(
        &registry,
        "create",
        json!({"kind": "observation", "content": "outside the set", "namespace": Q}),
        in_scope(),
    )
    .await
    .expect_err("a create naming a namespace outside the set is refused");
    assert!(error.to_string().contains(Q), "{error}");
    let after_refusal = note_counts(&runtime, &watched).await;
    for namespace in watched {
        assert_eq!(
            grew(&before, &after_refusal, namespace),
            0,
            "{namespace}: {after_refusal:?}"
        );
    }

    // Control: the same create naming a member of the set writes there.
    scoped(
        &registry,
        "create",
        json!({"kind": "observation", "content": "inside the set", "namespace": P_KG}),
        in_scope(),
    )
    .await
    .expect("a create naming a member of the set");
    let after_control = note_counts(&runtime, &watched).await;
    assert_eq!(
        grew(&after_refusal, &after_control, P_KG),
        1,
        "{after_control:?}"
    );
}

/// Arm (iv): with no namespace named, every default write of a scoped call lands
/// in `scope.write` and none in `local` or the actor's namespace; the call's
/// audit row is in `scope.write`; a task created with `depends_on`, through
/// `gtd.assign` and through the task hook on `create`, has its edges there.
/// Control: the same calls through `dispatch_as` write where they write today.
#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_scoped_call_writes_its_defaults_into_the_write_namespace() {
    let runtime = runtime();
    let registry = registry(&runtime);
    let watched = [P, P_KG, "local", HOST, BAKED];
    let in_scope = || scope(P, &[P, P_KG]);

    let before = note_counts(&runtime, &watched).await;
    let created = scoped(
        &registry,
        "create",
        json!({"kind": "observation", "content": "scoped default create"}),
        in_scope(),
    )
    .await
    .expect("scoped create");
    let remembered = scoped(
        &registry,
        "memory.remember",
        json!({"content": "scoped default remember", "salience": 0.5}),
        in_scope(),
    )
    .await
    .expect("scoped remember");
    let batch = scoped(
        &registry,
        "memory.apply_batch",
        json!({"batch": "scoped-default", "dry_run": false, "rows": [{
            "action": "create", "content": "scoped default batch row", "part": 1,
            "properties": {"who": HOST}
        }]}),
        in_scope(),
    )
    .await
    .expect("scoped apply_batch");
    let after_writes = note_counts(&runtime, &watched).await;
    for (label, id) in [
        ("create", created["id"].as_str().unwrap()),
        ("memory.remember", remembered["id"].as_str().unwrap()),
        (
            "memory.apply_batch",
            batch["entries"][0]["new_id"].as_str().unwrap(),
        ),
    ] {
        assert_eq!(stored_namespace(&registry, id).await, P, "{label}");
    }
    assert_eq!(grew(&before, &after_writes, P), 3, "{after_writes:?}");
    for other in [P_KG, "local", HOST, BAKED] {
        assert_eq!(
            grew(&before, &after_writes, other),
            0,
            "{other}: {after_writes:?}"
        );
    }

    let sent = scoped(
        &registry,
        "comm.send",
        json!({"to": "scope-recipient", "subject": "scoped", "content": "scoped default send"}),
        in_scope(),
    )
    .await
    .expect("scoped comm.send");
    let after_send = note_counts(&runtime, &watched).await;
    assert_eq!(
        grew(&after_writes, &after_send, P),
        2,
        "the sender copy and the recipient's inbound row both land in the write namespace: {sent} {after_send:?}"
    );
    for other in [P_KG, "local", HOST, BAKED] {
        assert_eq!(
            grew(&after_writes, &after_send, other),
            0,
            "{other}: {after_send:?}"
        );
    }

    let audits_in = |namespace: &'static str| {
        let runtime = runtime.clone();
        async move {
            runtime
                .events(&runtime.authorize(ns(namespace)).unwrap())
                .unwrap()
                .count_events(EventFilter {
                    kinds: vec![EventKind::Audit],
                    verbs: vec!["create".into()],
                    actors: vec![format!("actor:{HOST}")],
                    ..Default::default()
                })
                .await
                .unwrap()
        }
    };
    assert!(
        audits_in(P).await >= 1,
        "the scoped create's audit row is in the write namespace"
    );
    assert_eq!(audits_in("local").await, 0);
    assert_eq!(audits_in(HOST).await, 0);

    // gtd.assign and the task hook on create both put depends_on edges beside the task.
    let blocker = scoped(
        &registry,
        "gtd.assign",
        json!({"title": "scoped blocker"}),
        in_scope(),
    )
    .await
    .expect("scoped blocker");
    let blocker_id = blocker["full_id"].as_str().unwrap().to_owned();
    let assigned = scoped(
        &registry,
        "gtd.assign",
        json!({"title": "scoped dependent", "depends_on": [blocker_id]}),
        in_scope(),
    )
    .await
    .expect("scoped dependent");
    let hooked = scoped(
        &registry,
        "create",
        json!({"kind": "task", "name": "scoped hooked task",
               "properties": {"status": "next", "depends_on": [blocker_id]}}),
        in_scope(),
    )
    .await
    .expect("scoped task create");
    let blocker_uuid = uuid::Uuid::parse_str(&blocker_id).unwrap();
    for (label, task) in [
        ("gtd.assign", assigned["full_id"].as_str()),
        ("create", hooked["id"].as_str()),
    ] {
        let task = uuid::Uuid::parse_str(task.unwrap()).unwrap();
        assert_eq!(
            stored_namespace(&registry, &task.to_string()).await,
            P,
            "{label}"
        );
        assert_eq!(
            depends_on_edge_namespace(&runtime, P, task, blocker_uuid).await,
            P,
            "{label}: the depends_on edge lands beside the task"
        );
    }

    // Control: no scope, the same calls write where they write today.
    let plain = registry
        .dispatch_as(
            "create",
            json!({"kind": "observation", "content": "unscoped create"}),
            host(),
        )
        .await
        .expect("unscoped create");
    assert_eq!(
        stored_namespace(&registry, plain["id"].as_str().unwrap()).await,
        "local"
    );
    let plain = registry
        .dispatch_as(
            "memory.remember",
            json!({"content": "unscoped remember", "salience": 0.5}),
            host(),
        )
        .await
        .expect("unscoped remember");
    assert_eq!(
        stored_namespace(&registry, plain["id"].as_str().unwrap()).await,
        HOST
    );
    let blocker = registry
        .dispatch_as("gtd.assign", json!({"title": "unscoped blocker"}), host())
        .await
        .expect("unscoped blocker");
    let blocker_id = blocker["full_id"].as_str().unwrap().to_owned();
    let task = registry
        .dispatch_as(
            "create",
            json!({"kind": "task", "name": "unscoped hooked task",
                   "properties": {"status": "next", "depends_on": [blocker_id]}}),
            host(),
        )
        .await
        .expect("unscoped task create");
    assert_eq!(task["namespace"], json!("local"), "{task}");
    assert_eq!(
        depends_on_edge_namespace(
            &runtime,
            "local",
            uuid::Uuid::parse_str(task["id"].as_str().unwrap()).unwrap(),
            uuid::Uuid::parse_str(&blocker_id).unwrap(),
        )
        .await,
        "local",
        "an unscoped task create keeps its depends_on edge in local"
    );
}

/// Arm (viii): reach by id is unchanged. Under a scope reading only P, `get`
/// with the id of a record in Q returns it and `update` by that id changes it.
#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_scoped_call_reaches_a_record_outside_its_set_by_id() {
    let runtime = runtime();
    let registry = registry(&runtime);
    let in_q = seed_note(&registry, Q, "by id outside the set").await;

    let got = scoped(&registry, "get", json!({"id": in_q}), scope(P, &[P]))
        .await
        .expect("get by id outside the set");
    assert_eq!(got["namespace"], json!(Q), "{got}");
    scoped(
        &registry,
        "update",
        json!({"id": in_q, "content": "changed by id from a scoped call"}),
        scope(P, &[P]),
    )
    .await
    .expect("update by id outside the set");
    let after = registry.dispatch("get", json!({"id": in_q})).await.unwrap();
    assert_eq!(
        after["content"],
        json!("changed by id from a scoped call"),
        "{after}"
    );
    assert_eq!(after["namespace"], json!(Q), "{after}");
}

/// Arm (xi): under `read = [P_kg, P]`, `write = P`, a recall naming P admits a
/// memory's source in P_kg and screens one in Q. Control on the same fixture:
/// the same recall through `dispatch_with_identity` naming P screens the P_kg
/// source, which is what the scope changes.
#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_scoped_recall_admits_a_source_in_its_set_and_screens_one_outside() {
    let runtime = runtime();
    let registry = registry(&runtime);
    let mut sources = Vec::new();
    for (name, namespace) in [
        ("Scope source in project kg", P_KG),
        ("Scope source elsewhere", Q),
    ] {
        let created = scoped(
            &registry,
            "create",
            json!({"kind": "concept", "name": name, "skip_dedup_check": true}),
            scope(namespace, &[namespace]),
        )
        .await
        .expect("create source entity");
        sources.push(created["id"].as_str().unwrap().to_owned());
    }
    let mut memories = Vec::new();
    for (content, source) in [
        ("scope recall provenance alpha", &sources[0]),
        ("scope recall provenance beta", &sources[1]),
    ] {
        let stored = scoped(
            &registry,
            "memory.remember",
            json!({"content": content, "salience": 0.9, "source_id": source}),
            scope(P, &[P, P_KG, Q]),
        )
        .await
        .expect("remember with source");
        assert!(
            stored["edge_id"].is_string(),
            "annotates edge written: {stored}"
        );
        memories.push(stored["id"].as_str().unwrap().to_owned());
    }

    let recall = json!({
        "query": "scope recall provenance",
        "namespace": P,
        "limit": 20,
        "include_source_id": true,
        "fusion_strategy": "keyword_only",
        "config": {"scoring": {"mmr_penalty": 0.0}}
    });
    let by_id = |hits: Value| -> HashMap<String, Value> {
        hits.as_array()
            .expect("recall returns a bare array")
            .iter()
            .map(|h| (h["id"].as_str().unwrap().to_owned(), h["source_id"].clone()))
            .collect()
    };

    let hits = by_id(
        scoped(
            &registry,
            "memory.recall",
            recall.clone(),
            scope(P, &[P_KG, P]),
        )
        .await
        .expect("scoped recall"),
    );
    assert_eq!(hits.get(&memories[0]), Some(&json!(sources[0])), "{hits:?}");
    assert_eq!(hits.get(&memories[1]), Some(&Value::Null), "{hits:?}");

    let unscoped = by_id(
        registry
            .dispatch_with_identity(
                "memory.recall",
                recall,
                Some(RequestIdentity {
                    namespace: P.into(),
                    actor_id: Some(HOST.into()),
                    ..Default::default()
                }),
            )
            .await
            .expect("unscoped recall"),
    );
    assert_eq!(
        unscoped.get(&memories[0]),
        Some(&Value::Null),
        "{unscoped:?}"
    );
    assert_eq!(
        unscoped.get(&memories[1]),
        Some(&Value::Null),
        "{unscoped:?}"
    );
}
