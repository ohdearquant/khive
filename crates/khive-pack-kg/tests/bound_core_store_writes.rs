//! kg writes served from a bound core store never reach the runtime's own SQLite backend.
//!
//! `create`, `update`, `delete`, `link` and `apply_changeset` run against a runtime whose core
//! stores are bound to a second backend. Two instruments watch the runtime's own backend: the
//! binding's touch count (a touching verb refuses with `BackendTouched`) and the own backend's
//! pool acquisition counters, which must not move. Each write is read back from the second
//! backend.
use std::sync::Arc;

use khive_changeset::Envelope;
use khive_db::StorageBackend;
use khive_pack_kg::KgPack;
use khive_runtime::{
    CoreStoreBinding, CoreStores, KhiveRuntime, RuntimeConfig, RuntimeError, VerbRegistry,
    VerbRegistryBuilder,
};
use khive_storage::{
    EntityStore, EventFilter, EventStore, GraphStore, NoteStore, PageRequest, SqlAccess,
    StorageResult, TextSearch, VectorStore,
};
use khive_types::{EventKind, Timestamp};
use serde_json::{json, Value};
use uuid::Uuid;

const SERVED: [&str; 7] = [
    "get",
    "search",
    "create",
    "update",
    "delete",
    "link",
    "apply_changeset",
];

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

    fn text(&self, corpus: &str) -> StorageResult<Option<Arc<dyn TextSearch>>> {
        Ok(Some(self.0.text(corpus).expect("second backend text")))
    }

    fn vectors(
        &self,
        model_key: &str,
        model_name: &str,
        dimensions: usize,
        namespace: &str,
    ) -> StorageResult<Option<Arc<dyn VectorStore>>> {
        Ok(Some(
            self.0
                .vectors_for_namespace(model_key, model_name, dimensions, namespace)
                .expect("second backend vectors"),
        ))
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

fn delta(ops: &[Value]) -> String {
    let mut text = serde_json::to_string(&Envelope::new(
        "producer",
        "family",
        Timestamp::from_secs(1),
    ))
    .expect("envelope");
    text.push('\n');
    for op in ops {
        text.push_str(&serde_json::to_string(op).expect("op"));
        text.push('\n');
    }
    text
}

fn outcome(result: &Result<Value, RuntimeError>) -> String {
    match result {
        Ok(_) => "ok".to_owned(),
        Err(RuntimeError::BackendTouched { touches, .. }) => format!("touched({touches})"),
        Err(error) => format!("error: {error}"),
    }
}

#[tokio::test]
async fn every_served_write_lands_in_the_bound_store_and_never_the_own_backend() {
    let runtime = own_runtime();
    let second = Arc::new(StorageBackend::memory().expect("second backend"));
    second.prepare_core_schema().expect("core schema");
    let bound = runtime.clone().with_core_stores(CoreStoreBinding::new(
        "second",
        Arc::new(SecondBackend(Arc::clone(&second))),
        SERVED,
    ));
    let registry = registry_over(&bound);
    let own = runtime.backend();

    let mut table = Vec::new();
    let mut mismatches = Vec::new();
    let mut run = |label: &str, result: &Result<Value, RuntimeError>, moved: bool| {
        let outcome = outcome(result);
        let row = format!("{label:32} {outcome:40} own_pool_moved={moved}");
        if outcome != "ok" || moved {
            mismatches.push(row.clone());
        }
        table.push(row);
    };

    macro_rules! step {
        ($label:expr, $verb:expr, $args:expr) => {{
            let readers = own.pool().reader_acquisition_snapshot();
            let writers = own.pool().writer_acquisition_snapshot();
            let result = registry.dispatch($verb, $args).await;
            let moved = own.pool().reader_acquisition_snapshot() != readers
                || own.pool().writer_acquisition_snapshot() != writers;
            run($label, &result, moved);
            result.ok()
        }};
    }

    let alpha = step!(
        "create entity",
        "create",
        json!({"kind": "concept", "name": "Alpha", "description": "first"})
    );
    let beta = step!(
        "create entity 2",
        "create",
        json!({"kind": "concept", "name": "Beta"})
    );
    let note = step!(
        "create note",
        "create",
        json!({"kind": "observation", "content": "Alpha was seen", "key": "seen"})
    );
    let alpha_id = alpha
        .as_ref()
        .map(|v| v["id"].clone())
        .unwrap_or(Value::Null);
    let beta_id = beta
        .as_ref()
        .map(|v| v["id"].clone())
        .unwrap_or(Value::Null);
    let note_id = note
        .as_ref()
        .map(|v| v["id"].clone())
        .unwrap_or(Value::Null);
    step!(
        "update entity",
        "update",
        json!({"id": alpha_id, "description": "renamed"})
    );
    step!(
        "update note",
        "update",
        json!({"id": note_id, "content": "Alpha was seen twice"})
    );
    let edge = step!(
        "link",
        "link",
        json!({"source_id": alpha_id, "target_id": beta_id, "relation": "extends"})
    );
    step!(
        "search after write",
        "search",
        json!({"query": "Alpha", "kind": "entity"})
    );
    let edge_id = edge
        .as_ref()
        .map(|v| v["id"].clone())
        .unwrap_or(Value::Null);
    step!("delete edge", "delete", json!({"id": edge_id}));
    step!("delete note", "delete", json!({"id": note_id}));
    step!("delete entity", "delete", json!({"id": beta_id}));
    let created = Uuid::from_u128(0x7001);
    step!(
        "apply_changeset create",
        "apply_changeset",
        json!({"delta": delta(&[json!({"op": "create", "id": created, "namespace": "local",
            "target": {"kind": "entity", "entity_kind": "concept", "name": "Changeset"}})])})
    );

    eprintln!("{}", table.join("\n"));
    assert!(
        mismatches.is_empty(),
        "writes that touched the own backend or failed:\n{}",
        mismatches.join("\n")
    );

    // Every write landed in the second backend.
    let entities = second.entities_for_namespace("local").expect("entities");
    let alpha_uuid: Uuid = serde_json::from_value(alpha_id).expect("alpha id");
    let stored = entities
        .get_entity(alpha_uuid)
        .await
        .expect("read alpha")
        .expect("alpha in the second backend");
    assert_eq!(stored.description.as_deref(), Some("renamed"));
    assert!(entities
        .get_entity(created)
        .await
        .expect("read changeset entity")
        .is_some());

    // The link wrote its edge through the bound graph store and its event to the bound event
    // store.
    let edge_uuid: Uuid = serde_json::from_value(edge_id).expect("edge id");
    let link_events = second
        .events_for_namespace("local")
        .expect("events")
        .query_events(
            EventFilter {
                target_id: Some(edge_uuid),
                kinds: vec![EventKind::LinkCreated],
                ..EventFilter::default()
            },
            PageRequest {
                offset: 0,
                limit: 10,
            },
        )
        .await
        .expect("read link events");
    assert_eq!(
        link_events.items.len(),
        1,
        "one link event in the second backend"
    );
}
