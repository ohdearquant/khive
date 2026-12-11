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
/// `backend()`, `touch.clean` reaches no storage. `touch.spawn` and `touch.blocking` reach it
/// from a spawned task and a blocking thread the handler awaits; `touch.detach` leaves a task
/// behind that reaches it once `release` is notified, after the reply.
struct TouchPack {
    runtime: KhiveRuntime,
    release: Arc<tokio::sync::Notify>,
    detached: Arc<std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>>,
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
    HandlerDef {
        name: "touch.fail",
        description: "reach the runtime's SQLite backend, then fail",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[],
    },
    HandlerDef {
        name: "touch.spawn",
        description: "reach the runtime's SQLite backend from a spawned task",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[],
    },
    HandlerDef {
        name: "touch.blocking",
        description: "reach the runtime's SQLite backend from a blocking thread",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[],
    },
    HandlerDef {
        name: "touch.detach",
        description: "leave a task that reaches the runtime's SQLite backend after the reply",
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
        if verb == "touch.local" || verb == "touch.fail" {
            let _ = self.runtime.backend().is_file_backed();
        }
        if verb == "touch.fail" {
            return Err(RuntimeError::InvalidInput(
                "an answer read from the SQLite backend".into(),
            ));
        }
        if verb == "touch.spawn" {
            let runtime = self.runtime.clone();
            tokio::spawn(async move {
                let _ = runtime.backend().is_file_backed();
            })
            .await
            .expect("spawned touch");
        }
        if verb == "touch.blocking" {
            let runtime = self.runtime.clone();
            tokio::task::spawn_blocking(move || {
                let _ = runtime.backend().is_file_backed();
            })
            .await
            .expect("blocking touch");
        }
        if verb == "touch.detach" {
            let runtime = self.runtime.clone();
            let release = Arc::clone(&self.release);
            let task = tokio::spawn(async move {
                release.notified().await;
                let _ = runtime.backend().is_file_backed();
            });
            *self.detached.lock().expect("detached slot") = Some(task);
        }
        Ok(json!({ "verb": verb }))
    }
}

struct TouchRegistry {
    bound: KhiveRuntime,
    binding: CoreStoreBinding,
    reg: VerbRegistry,
    release: Arc<tokio::sync::Notify>,
    detached: Arc<std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>>,
}

/// A registry over a runtime bound to a second backend. `before_build` runs on the bound
/// runtime before the registry is built, while the binding is not yet sealed.
fn bound_touch_registry_with(before_build: impl FnOnce(&KhiveRuntime)) -> TouchRegistry {
    let second = Arc::new(StorageBackend::memory().expect("second backend"));
    let binding = CoreStoreBinding::new(
        "second",
        Arc::new(SecondBackend(second)),
        [
            "touch.local",
            "touch.clean",
            "touch.fail",
            "touch.spawn",
            "touch.blocking",
            "touch.detach",
        ],
    );
    let bound = KhiveRuntime::memory()
        .expect("runtime")
        .with_core_stores(binding.clone());
    before_build(&bound);
    let release = Arc::new(tokio::sync::Notify::new());
    let detached = Arc::new(std::sync::Mutex::new(None));
    let mut builder = VerbRegistryBuilder::new();
    builder.register(TouchPack {
        runtime: bound.clone(),
        release: Arc::clone(&release),
        detached: Arc::clone(&detached),
    });
    builder.with_core_stores(binding.clone());
    let reg = builder.build().expect("registry over the bound runtime");
    TouchRegistry {
        bound,
        binding,
        reg,
        release,
        detached,
    }
}

fn bound_touch_registry() -> (KhiveRuntime, CoreStoreBinding, VerbRegistry) {
    let touch = bound_touch_registry_with(|_| {});
    (touch.bound, touch.binding, touch.reg)
}

fn assert_touched(error: RuntimeError, backend: &str, verb: &str, touches: u64, attributed: u64) {
    let message = error.to_string();
    match error {
        RuntimeError::BackendTouched {
            backend: bound_to,
            verb: refused,
            touches: counted,
            attributed: own_task,
        } => {
            assert_eq!(bound_to, backend);
            assert_eq!(refused, verb);
            assert_eq!(counted, touches, "{verb}: touches");
            assert_eq!(
                own_task, attributed,
                "{verb}: touches on the dispatch's own task"
            );
        }
        other => panic!("{verb}: expected BackendTouched, got {other:?}"),
    }
    assert!(
        message.contains(&format!("{attributed} on this dispatch's own task")),
        "the refusal says how many touches were its own: {message}"
    );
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
    assert_touched(error, "second", "touch.local", 1, 1);

    // An error computed after a touch is withheld too.
    let error = reg
        .dispatch("touch.fail", Value::Null)
        .await
        .expect_err("a served verb that fails after a touch refuses");
    assert_touched(error, "second", "touch.fail", 1, 1);

    // A touch inside a dispatch counts against the dispatch, not on the binding.
    assert_eq!(binding.local_touches_outside_dispatch(), outside_before);
}

#[tokio::test]
async fn a_touch_from_a_spawned_task_or_a_blocking_thread_refuses_the_dispatch() {
    let (_bound, _binding, reg) = bound_touch_registry();

    for verb in ["touch.spawn", "touch.blocking"] {
        let error = reg
            .dispatch(verb, Value::Null)
            .await
            .expect_err("a touch off the dispatch's own task refuses it");
        // The touch was made on another task, so none of it is the dispatch's own.
        assert_touched(error, "second", verb, 1, 0);
    }

    // A verified actor's dispatch takes the same watch.
    let error = reg
        .dispatch_as(
            "touch.spawn",
            Value::Null,
            crate::VerifiedActor::new("host:principal").expect("verified actor"),
        )
        .await
        .expect_err("a verified actor's dispatch refuses for a spawned touch too");
    assert_touched(error, "second", "touch.spawn", 1, 0);

    // Nothing is left held: the next clean dispatch answers.
    reg.dispatch("touch.clean", Value::Null)
        .await
        .expect("a clean dispatch after the refusals answers");
}

#[tokio::test]
async fn a_detached_touch_after_the_reply_refuses_the_next_dispatch_on_the_binding() {
    let touch = bound_touch_registry_with(|_| {});

    // The reply leaves before the detached task touches, so this dispatch answers.
    touch
        .reg
        .dispatch("touch.detach", Value::Null)
        .await
        .expect("the reply is sent before the detached touch");

    touch.release.notify_one();
    let task = touch
        .detached
        .lock()
        .expect("detached slot")
        .take()
        .expect("the detached task was left behind");
    task.await.expect("the detached task touched and ended");

    // The binding is sealed, so the late touch is held and the next dispatch on the binding
    // answers for it, naming that the touch was not its own.
    assert!(touch.binding.is_sealed());
    let error = touch
        .reg
        .dispatch("touch.clean", Value::Null)
        .await
        .expect_err("the next dispatch on the binding refuses for the late touch");
    assert_touched(error, "second", "touch.clean", 1, 0);

    // The held touch is answered once: the dispatch after that answers.
    touch
        .reg
        .dispatch("touch.clean", Value::Null)
        .await
        .expect("a held touch refuses one dispatch, not every later one");
}

#[tokio::test]
async fn a_touch_before_the_registry_seals_the_binding_is_not_held() {
    let touch = bound_touch_registry_with(|bound| {
        let _ = bound.backend().is_file_backed();
    });
    assert_eq!(touch.binding.local_touches_outside_dispatch(), 1);
    touch
        .reg
        .dispatch("touch.clean", Value::Null)
        .await
        .expect("a boot-time touch does not refuse the first dispatch");

    // After the seal, a touch outside any dispatch is held.
    let _ = touch.bound.backend().is_file_backed();
    let error = touch
        .reg
        .dispatch("touch.clean", Value::Null)
        .await
        .expect_err("a sealed binding holds a touch outside any dispatch");
    assert_touched(error, "second", "touch.clean", 1, 0);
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
    assert_touched(touching.into_source(), "second", "touch.clean", 1, 1);
}

/// Builds [`TouchPack`] over the runtime registration hands it.
struct TouchFactory;

impl PackFactory for TouchFactory {
    fn name(&self) -> &'static str {
        "touch"
    }
    fn create(&self, runtime: KhiveRuntime) -> Box<dyn PackRuntime> {
        Box::new(TouchPack {
            runtime,
            release: Arc::new(tokio::sync::Notify::new()),
            detached: Arc::new(std::sync::Mutex::new(None)),
        })
    }
}

inventory::submit! { PackRegistration(&TouchFactory) }

#[tokio::test]
async fn a_pack_built_over_a_bound_runtime_answers_to_that_runtimes_binding() {
    let second = Arc::new(StorageBackend::memory().expect("second backend"));
    let bound = KhiveRuntime::memory()
        .expect("runtime")
        .with_core_stores(CoreStoreBinding::new(
            "second",
            Arc::new(SecondBackend(second)),
            ["touch.local", "touch.clean"],
        ));
    let unbound = KhiveRuntime::memory().expect("default runtime");
    let runtimes = HashMap::from([("touch".to_string(), bound)]);
    let mut builder = VerbRegistryBuilder::new();
    PackRegistry::register_packs_with_runtimes(
        &["touch".to_string()],
        &runtimes,
        &unbound,
        &mut builder,
    )
    .expect("touch registers over its own runtime");
    let reg = builder.build().expect("registry");

    // No binding was named to the builder: the pack carries its runtime's.
    reg.dispatch("touch.clean", Value::Null)
        .await
        .expect("a served verb that reaches no SQLite store answers");
    let unserved = reg
        .dispatch("touch.spawn", Value::Null)
        .await
        .expect_err("a verb the runtime's binding does not serve refuses");
    assert_unserved(unserved, "second", "touch.spawn");
    let touched = reg
        .dispatch("touch.local", Value::Null)
        .await
        .expect_err("a touch of the runtime the pack was built over refuses its dispatch");
    assert_touched(touched, "second", "touch.local", 1, 1);
}

#[tokio::test]
async fn a_registry_binding_does_not_govern_a_pack_built_over_an_unbound_runtime() {
    let unbound = KhiveRuntime::memory().expect("runtime");
    let mut builder = VerbRegistryBuilder::new();
    builder.with_core_stores(CoreStoreBinding::new(
        "elsewhere",
        Arc::new(NoStores),
        Vec::<String>::new(),
    ));
    PackRegistry::register_packs(&["touch".to_string()], unbound, &mut builder)
        .expect("touch registers over an unbound runtime");
    let reg = builder.build().expect("registry");

    // A binding whose counter the pack's storage access never reaches would read clean while
    // the pack answers from SQLite, so it governs nothing here: the pack runs on SQLite and
    // dispatches as a pack on SQLite.
    let reply = reg
        .dispatch("touch.local", Value::Null)
        .await
        .expect("a pack over an unbound runtime dispatches unrestricted");
    assert_eq!(reply["verb"], "touch.local");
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
