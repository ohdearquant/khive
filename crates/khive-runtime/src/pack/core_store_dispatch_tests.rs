use std::sync::Arc;

use khive_db::StorageBackend;
use khive_storage::{EntityStore, EventStore, GraphStore, NoteStore, SqlAccess, StorageResult};
use serde_json::{json, Value};

use super::{build_registry, AlphaPack, BetaPack};
use crate::core_stores::{CoreStoreBinding, CoreStores};
use crate::{KhiveRuntime, RuntimeError, VerbRegistryBuilder};

/// Stores no dispatch in these tests reaches: the test packs read no storage.
struct NoStores;

impl CoreStores for NoStores {
    fn entities(&self, _namespace: &str) -> StorageResult<Arc<dyn EntityStore>> {
        unreachable!("the test packs read no entity")
    }

    fn graph(&self, _namespace: &str) -> StorageResult<Arc<dyn GraphStore>> {
        unreachable!("the test packs read no edge")
    }

    fn notes(&self, _namespace: &str) -> StorageResult<Arc<dyn NoteStore>> {
        unreachable!("the test packs read no note")
    }

    fn events(&self, _namespace: &str) -> StorageResult<Arc<dyn EventStore>> {
        unreachable!("these registries have no audit sink")
    }

    fn sql(&self) -> Arc<dyn SqlAccess> {
        unreachable!("the test packs run no SQL")
    }
}

/// A second SQLite backend whose event store the registry's audit sink can use.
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
}

fn assert_unserved(error: RuntimeError, backend: &str, verb: &str) {
    let message = error.to_string();
    match error {
        RuntimeError::BackendUnserved {
            backend: refused_on,
            verb: refused,
        } => {
            assert_eq!(refused_on, backend);
            assert_eq!(refused, verb);
        }
        other => panic!("{verb}: expected BackendUnserved, got {other:?}"),
    }
    assert_eq!(
        message,
        format!("{verb} is not served on the {backend} backend")
    );
}

#[tokio::test]
async fn a_core_store_binding_dispatches_only_the_verbs_it_serves() {
    let mut builder = VerbRegistryBuilder::new();
    builder.register(AlphaPack);
    builder.register(BetaPack);
    builder.with_core_stores(CoreStoreBinding::new(
        "hosted",
        Arc::new(NoStores),
        ["list"],
    ));
    let reg = builder.build().expect("registry with a binding");

    let served = reg
        .dispatch("list", Value::Null)
        .await
        .expect("a served verb dispatches");
    assert_eq!(served["pack"], "alpha");

    for verb in ["create", "beta.notify"] {
        let error = reg
            .dispatch(verb, Value::Null)
            .await
            .expect_err("an unserved verb refuses");
        assert_unserved(error, "hosted", verb);
    }

    // The catalog does not change: help still describes an unserved verb.
    let help = reg
        .dispatch("beta.notify", json!({ "help": true }))
        .await
        .expect("help on an unserved verb");
    assert!(help.is_object(), "{help}");
}

#[tokio::test]
async fn without_a_binding_the_same_verbs_dispatch() {
    let reg = build_registry();
    for verb in ["create", "list", "beta.notify"] {
        reg.dispatch(verb, Value::Null)
            .await
            .unwrap_or_else(|error| panic!("{verb}: {error:?}"));
    }
}

#[tokio::test]
async fn a_registry_takes_the_binding_of_its_audit_runtime() {
    let second = Arc::new(StorageBackend::memory().expect("second backend"));
    let bound = KhiveRuntime::memory()
        .expect("runtime")
        .with_core_stores(CoreStoreBinding::new(
            "second",
            Arc::new(SecondBackend(second)),
            ["list"],
        ));
    let mut builder = VerbRegistryBuilder::new();
    builder.register(AlphaPack);
    builder.register(BetaPack);
    builder
        .with_runtime_event_store(&bound)
        .expect("audit sink from the bound runtime");
    let reg = builder.build().expect("registry over the bound runtime");

    reg.dispatch("list", Value::Null)
        .await
        .expect("a served verb dispatches");
    let error = reg
        .dispatch("beta.notify", Value::Null)
        .await
        .expect_err("an unserved verb refuses");
    assert_unserved(error, "second", "beta.notify");
}
