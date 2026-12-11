use std::sync::Arc;

use khive_db::StorageBackend;
use khive_storage::{
    Entity, EntityStore, EventStore, GraphStore, NoteStore, SqlAccess, StorageResult,
};

use super::{CoreStoreBinding, CoreStores};
use crate::runtime::NamespaceToken;
use crate::{KhiveRuntime, Namespace};

/// A second SQLite backend standing in for another backend's core stores.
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

#[tokio::test]
async fn a_bound_core_store_serves_the_entity_accessor_and_survives_core() {
    let runtime = KhiveRuntime::memory().expect("runtime");
    let second = Arc::new(StorageBackend::memory().expect("second backend"));
    second
        .prepare_core_schema()
        .expect("core schema on the second backend");
    let bound = runtime.clone().with_core_stores(CoreStoreBinding::new(
        "second",
        Arc::new(SecondBackend(Arc::clone(&second))),
        ["get"],
    ));
    let token = NamespaceToken::for_namespace(Namespace::local());

    let entity = Entity::new("local", "concept", "Bound");
    let id = entity.id;
    bound
        .entities(&token)
        .expect("bound entities")
        .upsert_entity(entity)
        .await
        .expect("write through the binding");

    let in_second = second
        .entities_for_namespace("local")
        .expect("second entities")
        .get_entity(id)
        .await
        .expect("read the second backend");
    assert!(in_second.is_some(), "the write reached the bound store");
    let in_own = runtime
        .entities(&token)
        .expect("own entities")
        .get_entity(id)
        .await
        .expect("read the runtime's own backend");
    assert!(in_own.is_none(), "the runtime's own backend holds nothing");

    let through_core = bound
        .core()
        .entities(&token)
        .expect("core entities")
        .get_entity(id)
        .await
        .expect("read through core()");
    assert_eq!(through_core.map(|found| found.id), Some(id));
    assert_eq!(
        bound.core_store_binding().map(CoreStoreBinding::backend),
        Some("second")
    );
    assert!(runtime.core_store_binding().is_none());
}
