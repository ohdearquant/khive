//! kg reads served from a bound core store never reach the runtime's own SQLite backend.
//!
//! Each documented argument shape of `get`, `neighbors` and `context` runs against a runtime
//! whose core stores are bound to a second backend. Two instruments watch the runtime's own
//! backend: the binding's touch count (a touching verb refuses with `BackendTouched`) and the
//! own backend's pool acquisition counters, which must not move. A positive control shows the
//! counters move when the same read runs on an unbound runtime.
use std::sync::Arc;

use chrono::Utc;
use khive_db::StorageBackend;
use khive_pack_kg::KgPack;
use khive_runtime::{
    CoreStoreBinding, CoreStores, KhiveRuntime, Namespace, RuntimeConfig, RuntimeError,
    VerbRegistry, VerbRegistryBuilder,
};
use khive_storage::types::{Edge, LinkId};
use khive_storage::{
    EdgeRelation, Entity, EntityStore, EventStore, GraphStore, Note, NoteStore, SqlAccess,
    StorageResult,
};
use serde_json::{json, Value};
use uuid::Uuid;

const SERVED: [&str; 3] = ["get", "neighbors", "context"];

struct SecondBackend(Arc<StorageBackend>);

impl CoreStores for SecondBackend {
    fn entities(&self, namespace: &str) -> StorageResult<Arc<dyn EntityStore>> {
        Ok(self
            .0
            .entities_for_namespace(namespace)
            .expect("second backend entities"))
    }

    fn graph(&self, namespace: &str) -> StorageResult<Arc<dyn GraphStore>> {
        Ok(self
            .0
            .graph_for_namespace(namespace)
            .expect("second backend graph"))
    }

    fn notes(&self, namespace: &str) -> StorageResult<Arc<dyn NoteStore>> {
        Ok(self
            .0
            .notes_for_namespace(namespace)
            .expect("second backend notes"))
    }

    fn events(&self, namespace: &str) -> StorageResult<Arc<dyn EventStore>> {
        Ok(self
            .0
            .events_for_namespace(namespace)
            .expect("second backend events"))
    }

    fn sql(&self) -> Arc<dyn SqlAccess> {
        self.0.sql()
    }

    fn read_only(&self) -> bool {
        self.0.is_read_only()
    }
}

fn own_runtime() -> KhiveRuntime {
    KhiveRuntime::new(RuntimeConfig {
        db_path: None,
        ..RuntimeConfig::no_embeddings()
    })
    .expect("runtime")
}

fn registry_over(runtime: &KhiveRuntime) -> VerbRegistry {
    let mut builder = VerbRegistryBuilder::new();
    builder
        .with_runtime_event_store(runtime)
        .expect("audit sink");
    builder.register(KgPack::new(runtime.clone()));
    let registry = builder.build().expect("registry");
    runtime.install_edge_rules(registry.all_edge_rules());
    registry.call_register_entity_type_validators(runtime);
    registry
}

struct Seeded {
    a: Uuid,
    b: Uuid,
    c: Uuid,
    note: Uuid,
    edge: Uuid,
}

async fn seed(runtime: &KhiveRuntime) -> Seeded {
    let token = runtime.authorize(Namespace::local()).expect("token");
    let entities = runtime.entities(&token).expect("entities");
    let mut ids = Vec::new();
    for name in ["Alpha", "Beta", "Gamma"] {
        let entity = Entity::new("local", "concept", name);
        ids.push(entity.id);
        entities.upsert_entity(entity).await.expect("entity");
    }
    let graph = runtime.graph(&token).expect("graph");
    let mut edge_ids = Vec::new();
    for (source, target, relation, weight) in [
        (ids[0], ids[1], EdgeRelation::Extends, 0.9),
        (ids[1], ids[2], EdgeRelation::DependsOn, 0.4),
        (ids[2], ids[0], EdgeRelation::Extends, 0.7),
    ] {
        let now = Utc::now();
        let id = Uuid::new_v4();
        edge_ids.push(id);
        graph
            .upsert_edge(Edge {
                id: LinkId(id),
                namespace: "local".into(),
                source_id: source,
                target_id: target,
                relation,
                weight,
                created_at: now,
                updated_at: now,
                deleted_at: None,
                metadata: None,
                target_backend: None,
            })
            .await
            .expect("edge");
    }
    let mut note = Note::new("local", "observation", "{\"answer\": 42}").with_name("Bound note");
    note.key = Some("bound-note".into());
    let note_id = note.id;
    runtime
        .notes(&token)
        .expect("notes")
        .upsert_note(note)
        .await
        .expect("note");
    Seeded {
        a: ids[0],
        b: ids[1],
        c: ids[2],
        note: note_id,
        edge: edge_ids[0],
    }
}

/// The documented shapes of each served verb, as (verb, label, args). A label naming a
/// refused shape starts with `refused:` and the shape name.
fn shapes(s: &Seeded) -> Vec<(&'static str, &'static str, Value)> {
    let a = s.a.to_string();
    vec![
        ("get", "entity id", json!({"id": s.a})),
        ("get", "entity id prefix", json!({"id": &a[..8]})),
        ("get", "note id", json!({"id": s.note})),
        (
            "get",
            "note id parse_content",
            json!({"id": s.note, "parse_content": true}),
        ),
        ("get", "edge id", json!({"id": s.edge})),
        (
            "get",
            "note key",
            json!({"key": "bound-note", "kind": "note"}),
        ),
        (
            "get",
            "note key note_kind",
            json!({"key": "bound-note", "kind": "note", "note_kind": "observation"}),
        ),
        (
            "get",
            "entity id include_deleted",
            json!({"id": s.a, "include_deleted": true}),
        ),
        (
            "get",
            "refused:hydrate",
            json!({"id": s.a, "hydrate": ["source"]}),
        ),
        ("neighbors", "id", json!({"id": s.a})),
        (
            "neighbors",
            "outgoing",
            json!({"id": s.a, "direction": "outgoing"}),
        ),
        (
            "neighbors",
            "incoming",
            json!({"id": s.a, "direction": "incoming"}),
        ),
        (
            "neighbors",
            "relations",
            json!({"id": s.a, "relations": ["extends"]}),
        ),
        (
            "neighbors",
            "min_weight",
            json!({"id": s.b, "min_weight": 0.5}),
        ),
        ("neighbors", "limit", json!({"id": s.a, "limit": 1})),
        (
            "neighbors",
            "limit after",
            json!({"id": s.a, "limit": 1, "after": ""}),
        ),
        (
            "neighbors",
            "neighbor_kinds",
            json!({"id": s.a, "neighbor_kinds": ["concept"]}),
        ),
        (
            "neighbors",
            "projection edge",
            json!({"id": s.a, "projection": "edge"}),
        ),
        (
            "neighbors",
            "projection summary",
            json!({"id": s.a, "projection": "summary"}),
        ),
        (
            "neighbors",
            "projection full",
            json!({"id": s.a, "projection": "full"}),
        ),
        (
            "neighbors",
            "include_entity_type",
            json!({"id": s.a, "include_entity_type": true}),
        ),
        ("context", "entity_ids", json!({"entity_ids": [s.a]})),
        (
            "context",
            "entity_ids hops 2",
            json!({"entity_ids": [s.a, s.c], "hops": 2}),
        ),
        (
            "context",
            "entity_ids direction",
            json!({"entity_ids": [s.a], "direction": "outgoing"}),
        ),
        (
            "context",
            "entity_ids relations",
            json!({"entity_ids": [s.a], "relations": ["extends"]}),
        ),
        (
            "context",
            "entity_ids budget limit",
            json!({"entity_ids": [s.a], "budget": 4096, "limit": 2}),
        ),
        ("context", "refused:query", json!({"query": "Alpha"})),
        (
            "context",
            "refused:query",
            json!({"query": "Alpha", "entity_ids": [s.a]}),
        ),
    ]
}

fn outcome(result: &Result<Value, RuntimeError>) -> String {
    match result {
        Ok(_) => "ok".to_owned(),
        Err(RuntimeError::BackendTouched { touches, .. }) => format!("touched({touches})"),
        Err(RuntimeError::ShapeUnserved {
            backend,
            verb,
            shape,
            needs,
        }) => format!("refused:{shape} ({verb} on {backend}, needs {needs})"),
        Err(error) => format!("error: {error}"),
    }
}

#[tokio::test]
async fn every_served_shape_reads_the_bound_store_and_never_the_own_backend() {
    let runtime = own_runtime();
    let second = Arc::new(StorageBackend::memory().expect("second backend"));
    second.prepare_core_schema().expect("core schema");
    let bound = runtime.clone().with_core_stores(CoreStoreBinding::new(
        "second",
        Arc::new(SecondBackend(Arc::clone(&second))),
        SERVED,
    ));
    let registry = registry_over(&bound);
    let seeded = seed(&bound).await;

    let own = runtime.backend();
    let mut table = Vec::new();
    let mut mismatches = Vec::new();
    for (verb, label, args) in shapes(&seeded) {
        let readers = own.pool().reader_acquisition_snapshot();
        let writers = own.pool().writer_acquisition_snapshot();
        let result = registry.dispatch(verb, args).await;
        let moved = own.pool().reader_acquisition_snapshot() != readers
            || own.pool().writer_acquisition_snapshot() != writers;
        let outcome = outcome(&result);
        let row = format!("{verb:9} {label:28} {outcome:20} own_pool_moved={moved}");
        let expected = match label.strip_prefix("refused:") {
            Some(shape) => outcome.starts_with(&format!("refused:{shape} ({verb} on second")),
            None => outcome == "ok",
        };
        if !expected || moved {
            mismatches.push(row.clone());
        }
        table.push(row);
    }
    eprintln!("{}", table.join("\n"));
    assert!(
        mismatches.is_empty(),
        "shapes that touched the own backend or failed:\n{}",
        mismatches.join("\n")
    );

    // The replies come from the bound store: its records, and no attachment map.
    let entity = registry
        .dispatch("get", json!({"id": seeded.a}))
        .await
        .expect("bound get");
    assert_eq!(entity["name"], "Alpha");
    assert!(entity.get("attachments").is_none(), "{entity}");
    let note = registry
        .dispatch("get", json!({"key": "bound-note", "kind": "note"}))
        .await
        .expect("bound note key get");
    assert_eq!(note["id"], json!(seeded.note));
    let neighbors = registry
        .dispatch(
            "neighbors",
            json!({"id": seeded.a, "direction": "outgoing"}),
        )
        .await
        .expect("bound neighbors");
    assert!(
        neighbors.to_string().contains(&seeded.b.to_string()),
        "{neighbors}"
    );
    let own_token = runtime.authorize(Namespace::local()).expect("own token");
    assert!(
        runtime
            .entities(&own_token)
            .expect("own entities")
            .get_entity(seeded.a)
            .await
            .expect("own read")
            .is_none(),
        "the seed went to the bound store, not the runtime's own backend"
    );
    assert!(seeded.b != seeded.c);
}

#[tokio::test]
async fn the_pool_counters_see_a_read_on_an_unbound_runtime() {
    let runtime = own_runtime();
    let registry = registry_over(&runtime);
    let seeded = seed(&runtime).await;
    let own = runtime.backend();
    let readers = own.pool().reader_acquisition_snapshot();
    let writers = own.pool().writer_acquisition_snapshot();
    registry
        .dispatch("get", json!({"id": seeded.a}))
        .await
        .expect("unbound get");
    assert!(
        own.pool().reader_acquisition_snapshot() != readers
            || own.pool().writer_acquisition_snapshot() != writers,
        "an unbound get must move the own backend's pool counters"
    );
}

#[test]
fn the_bound_read_list_is_exactly_the_verbs_covered_here() {
    let seeded = Seeded {
        a: Uuid::new_v4(),
        b: Uuid::new_v4(),
        c: Uuid::new_v4(),
        note: Uuid::new_v4(),
        edge: Uuid::new_v4(),
    };
    let mut covered: Vec<&str> = shapes(&seeded).iter().map(|(verb, _, _)| *verb).collect();
    covered.dedup();
    let mut served = SERVED.to_vec();
    served.sort_unstable();
    covered.sort_unstable();
    covered.dedup();
    assert_eq!(covered, served);
}
