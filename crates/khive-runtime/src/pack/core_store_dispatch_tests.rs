use std::sync::Arc;

use khive_db::StorageBackend;
use khive_storage::{EntityStore, EventStore, GraphStore, NoteStore, SqlAccess, StorageResult};
use serde_json::{json, Value};

use super::*;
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

    fn read_only(&self) -> bool {
        false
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

    fn read_only(&self) -> bool {
        self.0.is_read_only()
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

/// Stores that refuse every write; nothing in these tests reaches them.
struct ReadOnlyStores;

impl CoreStores for ReadOnlyStores {
    fn entities(&self, _namespace: &str) -> StorageResult<Arc<dyn EntityStore>> {
        unreachable!("no entity is read")
    }

    fn graph(&self, _namespace: &str) -> StorageResult<Arc<dyn GraphStore>> {
        unreachable!("no edge is read")
    }

    fn notes(&self, _namespace: &str) -> StorageResult<Arc<dyn NoteStore>> {
        unreachable!("no note is read")
    }

    fn events(&self, _namespace: &str) -> StorageResult<Arc<dyn EventStore>> {
        unreachable!("no event is read")
    }

    fn sql(&self) -> Arc<dyn SqlAccess> {
        unreachable!("no SQL runs")
    }

    fn read_only(&self) -> bool {
        true
    }
}

/// A pack over one runtime: `touch.local` reaches that runtime's SQLite backend through
/// `backend()`, `touch.clean` reaches no storage.
struct TouchPack {
    runtime: KhiveRuntime,
}

const TOUCH_HANDLERS: &[HandlerDef] = &[
    HandlerDef {
        name: "touch.local",
        description: "reach the runtime's SQLite backend",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[],
    },
    HandlerDef {
        name: "touch.clean",
        description: "reach no storage",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[],
    },
];

impl Pack for TouchPack {
    const NAME: &'static str = "touch";
    const NOTE_KINDS: &'static [&'static str] = &[];
    const ENTITY_KINDS: &'static [&'static str] = &[];
    const HANDLERS: &'static [HandlerDef] = TOUCH_HANDLERS;
}

#[async_trait]
impl PackRuntime for TouchPack {
    fn name(&self) -> &str {
        "touch"
    }
    fn note_kinds(&self) -> &'static [&'static str] {
        &[]
    }
    fn entity_kinds(&self) -> &'static [&'static str] {
        &[]
    }
    fn handlers(&self) -> &'static [HandlerDef] {
        TOUCH_HANDLERS
    }
    async fn dispatch(
        &self,
        verb: &str,
        _params: Value,
        _registry: &VerbRegistry,
        _token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        if verb == "touch.local" {
            let _ = self.runtime.backend().is_file_backed();
        }
        Ok(json!({ "verb": verb }))
    }
}

fn bound_touch_registry() -> (KhiveRuntime, CoreStoreBinding, VerbRegistry) {
    let second = Arc::new(StorageBackend::memory().expect("second backend"));
    let binding = CoreStoreBinding::new(
        "second",
        Arc::new(SecondBackend(second)),
        ["touch.local", "touch.clean"],
    );
    let bound = KhiveRuntime::memory()
        .expect("runtime")
        .with_core_stores(binding.clone());
    let mut builder = VerbRegistryBuilder::new();
    builder.register(TouchPack {
        runtime: bound.clone(),
    });
    builder.with_core_stores(binding.clone());
    let reg = builder.build().expect("registry over the bound runtime");
    (bound, binding, reg)
}

fn assert_touched(error: RuntimeError, backend: &str, verb: &str, touches: u64) {
    match error {
        RuntimeError::BackendTouched {
            backend: bound_to,
            verb: refused,
            touches: counted,
        } => {
            assert_eq!(bound_to, backend);
            assert_eq!(refused, verb);
            assert_eq!(counted, touches);
        }
        other => panic!("{verb}: expected BackendTouched, got {other:?}"),
    }
}

#[tokio::test]
async fn a_served_verb_that_reaches_the_sqlite_backend_refuses_in_place_of_its_reply() {
    let (_bound, binding, reg) = bound_touch_registry();
    let outside_before = binding.local_touches_outside_dispatch();

    let clean = reg
        .dispatch("touch.clean", Value::Null)
        .await
        .expect("a served verb that reaches no SQLite store answers");
    assert_eq!(clean["verb"], "touch.clean");

    let error = reg
        .dispatch("touch.local", Value::Null)
        .await
        .expect_err("a served verb that reaches the SQLite backend refuses");
    assert_touched(error, "second", "touch.local", 1);

    // A touch inside a dispatch counts against the dispatch, not on the binding.
    assert_eq!(binding.local_touches_outside_dispatch(), outside_before);
}

#[tokio::test]
async fn a_touch_outside_any_dispatch_counts_on_the_binding() {
    let (bound, binding, _reg) = bound_touch_registry();
    let before = binding.local_touches_outside_dispatch();
    let _ = bound.backend().is_file_backed();
    let _ = bound.text_for_notes(&NamespaceToken::for_namespace(Namespace::local()));
    assert_eq!(binding.local_touches_outside_dispatch(), before + 2);

    // An unbound runtime counts nothing anywhere.
    let unbound = KhiveRuntime::memory().expect("unbound runtime");
    let _ = unbound.backend().is_file_backed();
    assert_eq!(binding.local_touches_outside_dispatch(), before + 2);
}

#[tokio::test]
async fn the_intercepted_path_refuses_unserved_and_touching_verbs_too() {
    let (bound, _binding, reg) = bound_touch_registry();

    let unserved = reg
        .dispatch_intercepted_with_token_and_disposition(
            "touch.unknown",
            &Value::Null,
            None,
            |_token| async { Ok(InterceptedDispatchResult::new(Value::Null, ())) },
        )
        .await
        .expect_err("an unserved verb refuses on the intercepted path");
    assert_unserved(unserved.into_source(), "second", "touch.unknown");

    let touching = reg
        .dispatch_intercepted_with_token_and_disposition(
            "touch.clean",
            &Value::Null,
            None,
            |_token| async move {
                let _ = bound.backend().is_file_backed();
                Ok(InterceptedDispatchResult::new(Value::Null, ()))
            },
        )
        .await
        .expect_err("an intercepted operation that reaches the SQLite backend refuses");
    assert_touched(touching.into_source(), "second", "touch.clean", 1);
}

#[tokio::test]
async fn each_pack_answers_to_its_own_binding() {
    let kg = CoreStoreBinding::new("kg-project", Arc::new(NoStores), ["list"]);
    let everyone = CoreStoreBinding::new("other-project", Arc::new(NoStores), Vec::<String>::new());
    let mut builder = VerbRegistryBuilder::new();
    builder.register(AlphaPack);
    builder.register(BetaPack);
    builder.with_core_stores(everyone);
    builder.with_pack_core_stores("kg", Some(kg));
    builder.with_pack_core_stores("beta", None);
    let reg = builder.build().expect("registry with per-pack bindings");

    reg.dispatch("list", Value::Null)
        .await
        .expect("a verb its pack's binding serves dispatches");
    let error = reg
        .dispatch("create", Value::Null)
        .await
        .expect_err("a verb its pack's binding does not serve refuses");
    assert_unserved(error, "kg-project", "create");
    // beta is named unbound, so the registry-wide binding (which serves nothing) does not
    // govern it.
    reg.dispatch("beta.notify", Value::Null)
        .await
        .expect("a pack named unbound dispatches unrestricted");
}

#[test]
fn a_binding_for_an_unregistered_pack_fails_the_build() {
    let mut builder = VerbRegistryBuilder::new();
    builder.register(AlphaPack);
    builder.with_pack_core_stores("knowledge", None);
    let Err(error) = builder.build() else {
        panic!("a binding naming no registered pack is refused");
    };
    assert!(
        error.to_string().contains("\"knowledge\""),
        "the refusal names the pack: {error}"
    );
}

#[test]
fn a_bound_runtime_reports_the_bound_stores_read_only_state() {
    let runtime = KhiveRuntime::memory().expect("writable runtime");
    assert!(!runtime.is_read_only());
    let bound = runtime.with_core_stores(CoreStoreBinding::new(
        "read-only",
        Arc::new(ReadOnlyStores),
        ["list"],
    ));
    assert!(bound.is_read_only());
}
