//! A registered hook prevents whole-call sole-write evidence.
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use std::time::Duration;

use async_trait::async_trait;
use khive_pack_kg::KgPack;
use khive_runtime::{
    runtime_error_value, DomainDisposition, KhiveRuntime, KindHook, Namespace, NamespaceToken,
    PackRuntime, RuntimeConfig, RuntimeError, VerbRegistry, VerbRegistryBuilder,
};
use khive_storage::StorageError;
use khive_types::{HandlerDef, Pack};
use serde_json::{json, Value};

#[derive(Debug)]
struct ObservationHook(Arc<AtomicUsize>);

#[async_trait]
impl KindHook for ObservationHook {
    async fn prepare_create(&self, _: &KhiveRuntime, _: &mut Value) -> Result<(), RuntimeError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

/// Fills the create fields a hooked kind derives from an object record.
#[derive(Debug)]
struct NamingHook;

#[async_trait]
impl KindHook for NamingHook {
    async fn prepare_create(&self, _: &KhiveRuntime, args: &mut Value) -> Result<(), RuntimeError> {
        args["name"] = args["title"].clone();
        args["properties"] = json!({"prepared_by": "hook"});
        Ok(())
    }
}

struct HookedKg {
    inner: KgPack,
    hook: Option<Arc<dyn KindHook>>,
}

impl Pack for HookedKg {
    const NAME: &'static str = <KgPack as Pack>::NAME;
    const NOTE_KINDS: &'static [&'static str] = <KgPack as Pack>::NOTE_KINDS;
    const ENTITY_KINDS: &'static [&'static str] = <KgPack as Pack>::ENTITY_KINDS;
    const HANDLERS: &'static [HandlerDef] = <KgPack as Pack>::HANDLERS;
}

#[async_trait]
impl PackRuntime for HookedKg {
    khive_runtime::pack_runtime_metadata!();

    fn kind_hook(&self, kind: &str) -> Option<Arc<dyn KindHook>> {
        if kind == "observation" {
            self.hook.clone()
        } else {
            None
        }
    }

    async fn dispatch(
        &self,
        verb: &str,
        args: Value,
        registry: &VerbRegistry,
        token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        self.inner.dispatch(verb, args, registry, token).await
    }
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn registered_observation_hook_keeps_append_and_atomic_batch_refusals_unknown() {
    for registered_hook in [false, true] {
        for (verb, args, prepared_count) in [
            (
                "stream.append",
                json!({"stream":"hooked", "record":{}, "embed":false}),
                1,
            ),
            (
                "stream.batch",
                json!({"atomic":true, "ops":[
                    {"op":"append", "stream":"hooked", "record":{}},
                    {"op":"append", "stream":"hooked", "record":{}, "embed":false}
                ]}),
                // Each atomic append member runs the kind hook's prepare_create
                // before any write, so both members reach the hook before the
                // busy writer refuses the batch.
                2,
            ),
        ] {
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join("streams.db");
            let backend = khive_db::StorageBackend::sqlite_for_test_with_journal_mode_in(
                &path,
                true,
                Duration::from_millis(10),
                directory.path().join("leases"),
            )
            .unwrap();
            backend.prepare_core_schema().unwrap();
            let runtime = KhiveRuntime::from_backend(
                Arc::new(backend),
                RuntimeConfig {
                    db_path: None,
                    events_split: None,
                    actor_id: Some("actor:stream-hook-test".into()),
                    packs: vec!["kg".into()],
                    ..RuntimeConfig::no_embeddings()
                },
            );
            let calls = Arc::new(AtomicUsize::new(0));
            let mut builder = VerbRegistryBuilder::new();
            builder.register(HookedKg {
                inner: KgPack::new(runtime.clone()),
                hook: registered_hook
                    .then(|| Arc::new(ObservationHook(calls.clone())) as Arc<dyn KindHook>),
            });
            builder.with_actor_id(Some("actor:stream-hook-test".into()));
            builder.with_default_namespace("local");
            let registry = builder.build().unwrap();
            assert_eq!(
                registry.find_kind_hook("observation").is_some(),
                registered_hook
            );
            let token = runtime.authorize(Namespace::local()).unwrap();
            runtime.notes_async(&token).await.unwrap();
            let writer = rusqlite::Connection::open(&path).unwrap();
            writer.execute_batch("BEGIN IMMEDIATE").unwrap();

            let error = registry
                .dispatch_with_disposition(verb, args, None)
                .await
                .unwrap_err();
            let (source, disposition) = error.into_parts();
            assert!(
                matches!(source.refusal_source(), RuntimeError::Storage(storage)
                    if matches!(storage.without_sqlite_write_stage(), StorageError::WriterTaskBusy { .. })),
                "{source:?}"
            );
            let expected = if registered_hook {
                DomainDisposition::Unknown
            } else {
                DomainDisposition::NotCommitted
            };
            assert_eq!(disposition, expected, "{verb}: {source:?}");
            let wire = runtime_error_value(source, disposition);
            assert_eq!(
                wire["domain_disposition"],
                if registered_hook {
                    "unknown"
                } else {
                    "not_committed"
                }
            );
            assert_eq!(wire["retryable"], true);
            assert_eq!(
                calls.load(Ordering::SeqCst),
                if registered_hook { prepared_count } else { 0 }
            );
            assert!(runtime
                .list_notes(&token, None, 10, 0)
                .await
                .unwrap()
                .is_empty());
            writer.execute_batch("ROLLBACK").unwrap();
        }
    }
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn an_atomic_batch_append_stores_the_note_a_single_append_stores() {
    let directory = tempfile::tempdir().unwrap();
    let backend = khive_db::StorageBackend::sqlite_for_test_with_journal_mode_in(
        directory.path().join("streams.db"),
        true,
        Duration::from_millis(500),
        directory.path().join("leases"),
    )
    .unwrap();
    backend.prepare_core_schema().unwrap();
    let runtime = KhiveRuntime::from_backend(
        Arc::new(backend),
        RuntimeConfig {
            db_path: None,
            events_split: None,
            actor_id: Some("actor:stream-hook-test".into()),
            packs: vec!["kg".into()],
            ..RuntimeConfig::no_embeddings()
        },
    );
    let mut builder = VerbRegistryBuilder::new();
    builder.register(HookedKg {
        inner: KgPack::new(runtime.clone()),
        hook: Some(Arc::new(NamingHook)),
    });
    builder.with_actor_id(Some("actor:stream-hook-test".into()));
    builder.with_default_namespace("local");
    let registry = builder.build().unwrap();
    let token = runtime.authorize(Namespace::local()).unwrap();
    let record = json!({"title": "quarterly filing", "amount": 3});

    registry
        .dispatch(
            "stream.append",
            json!({"stream":"single", "record":record, "embed":false}),
        )
        .await
        .unwrap();
    registry
        .dispatch(
            "stream.batch",
            json!({"atomic":true, "ops":[
                {"op":"append", "stream":"batched", "record":record, "embed":false}
            ]}),
        )
        .await
        .unwrap();

    let notes = runtime.list_notes(&token, None, 10, 0).await.unwrap();
    assert_eq!(notes.len(), 2, "{notes:?}");
    for note in &notes {
        assert_eq!(note.kind, "observation", "{note:?}");
        assert_eq!(note.name.as_deref(), Some("quarterly filing"), "{note:?}");
        assert_eq!(
            note.properties.as_ref().and_then(|p| p.get("prepared_by")),
            Some(&json!("hook")),
            "{note:?}"
        );
    }
    assert_eq!(notes[0].content, notes[1].content);
    assert_eq!(notes[0].salience, notes[1].salience);
    assert_eq!(notes[0].decay_factor, notes[1].decay_factor);
}
