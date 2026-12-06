use super::{StreamAppendSpec, StreamBatchMember, StreamWriteSpec};
use crate::embedder_registry::EmbedderProvider;
use crate::pack::{KindHook, PackRuntime};
use crate::{
    KhiveRuntime, NamespaceToken, RuntimeError, RuntimeResult, VerbRegistry, VerbRegistryBuilder,
};
use async_trait::async_trait;
use khive_storage::{Note, SqlStatement};
use khive_types::{HandlerDef, Namespace, Pack};
use lattice_embed::{EmbedError, EmbeddingModel, EmbeddingService};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use uuid::Uuid;

const MODEL: &str = "append-preparation-test";
const KIND: &str = "prepared-append";

#[derive(Default, Debug)]
struct Hook {
    prepared: Mutex<Vec<String>>,
    completed: Mutex<Vec<Uuid>>,
}

#[async_trait]
impl KindHook for Hook {
    async fn prepare_create(&self, _: &KhiveRuntime, args: &mut Value) -> RuntimeResult<()> {
        let record: Value = serde_json::from_str(args["content"].as_str().unwrap()).unwrap();
        let label = record["label"].as_str().unwrap();
        if args.get("key").is_none() {
            assert_eq!(
                args["label"], record["label"],
                "append forwards object create fields"
            );
        }
        self.prepared.lock().unwrap().push(label.into());
        if record["mode"] == "refuse" {
            return Err(RuntimeError::InvalidInput(
                "synthetic append hook refusal".into(),
            ));
        }
        args["content"] = json!(json!({"prepared": label}).to_string());
        args["name"] = json!(format!("Prepared {label}"));
        args["properties"] = json!({"prepared": label, "tags": ["overridden"]});
        args["tags"] = json!(["prepared-tag"]);
        args["salience"] = json!(0.625);
        args["decay_factor"] = json!(0.125);
        args["embed"] = record["embed_enabled"].clone();
        if record["mode"] == "malformed-embed" {
            args["embed"] = json!("false");
        } else if record["mode"] == "malformed-properties" {
            args["properties"] = json!(false);
        }
        Ok(())
    }

    async fn after_create(&self, _: &KhiveRuntime, id: Uuid, _: &Value) -> RuntimeResult<()> {
        self.completed.lock().unwrap().push(id);
        Ok(())
    }
}

struct TestPack(Arc<Hook>);

impl Pack for TestPack {
    const NAME: &'static str = "append-preparation-test";
    const NOTE_KINDS: &'static [&'static str] = &[KIND];
    const ENTITY_KINDS: &'static [&'static str] = &[];
    const HANDLERS: &'static [HandlerDef] = &[];
}

#[async_trait]
impl PackRuntime for TestPack {
    fn name(&self) -> &str {
        Self::NAME
    }
    fn note_kinds(&self) -> &'static [&'static str] {
        Self::NOTE_KINDS
    }
    fn entity_kinds(&self) -> &'static [&'static str] {
        Self::ENTITY_KINDS
    }
    fn handlers(&self) -> &'static [HandlerDef] {
        Self::HANDLERS
    }
    fn kind_hook(&self, kind: &str) -> Option<Arc<dyn KindHook>> {
        (kind == KIND).then(|| self.0.clone() as Arc<dyn KindHook>)
    }
    async fn dispatch(
        &self,
        _: &str,
        _: Value,
        _: &VerbRegistry,
        _: &NamespaceToken,
    ) -> RuntimeResult<Value> {
        unreachable!("the fixture exercises the Runtime stream methods")
    }
}

struct Provider(Arc<Mutex<Vec<Vec<String>>>>);
struct Service(Arc<Mutex<Vec<Vec<String>>>>);

#[async_trait]
impl EmbedderProvider for Provider {
    fn name(&self) -> &str {
        MODEL
    }
    fn dimensions(&self) -> usize {
        4
    }
    async fn build(&self) -> RuntimeResult<Arc<dyn EmbeddingService>> {
        Ok(Arc::new(Service(self.0.clone())))
    }
}

#[async_trait]
impl EmbeddingService for Service {
    async fn embed(
        &self,
        texts: &[String],
        _: EmbeddingModel,
    ) -> Result<Vec<Vec<f32>>, EmbedError> {
        self.0.lock().unwrap().push(texts.to_vec());
        Ok(texts.iter().map(|_| vec![0.5; 4]).collect())
    }
    fn supports_model(&self, _: EmbeddingModel) -> bool {
        true
    }
    fn name(&self) -> &'static str {
        MODEL
    }
}

struct Fixture {
    runtime: KhiveRuntime,
    token: NamespaceToken,
    registry: VerbRegistry,
    hook: Arc<Hook>,
    embeddings: Arc<Mutex<Vec<Vec<String>>>>,
}

impl Fixture {
    async fn new() -> Self {
        let runtime = KhiveRuntime::memory().unwrap();
        runtime.install_kind_registry(vec![], vec![KIND.into(), "observation".into()]);
        let token = runtime.authorize(Namespace::local()).unwrap();
        // Refusal snapshots start after normal schema/readiness preparation.
        runtime.notes_async(&token).await.unwrap();
        runtime.events(&token).unwrap();
        let hook = Arc::new(Hook::default());
        let embeddings = Arc::new(Mutex::new(vec![]));
        runtime.register_embedder(Provider(embeddings.clone()));
        runtime.embedder_with_token(&token, MODEL).await.unwrap();
        runtime.vectors_for_model(&token, MODEL).unwrap();
        let mut builder = VerbRegistryBuilder::new();
        builder.register(TestPack(hook.clone()));
        Self {
            runtime,
            token,
            registry: builder.build().unwrap(),
            hook,
            embeddings,
        }
    }

    async fn vector_count(&self) -> u64 {
        self.runtime
            .vectors_for_model(&self.token, MODEL)
            .unwrap()
            .count()
            .await
            .unwrap()
    }

    async fn note(&self, result: &Value) -> Note {
        let id = Uuid::parse_str(result["id"].as_str().unwrap()).unwrap();
        self.runtime
            .notes_async(&self.token)
            .await
            .unwrap()
            .get_note(id)
            .await
            .unwrap()
            .unwrap()
    }

    async fn snapshot(&self) -> Value {
        let mut reader = self.runtime.sql().reader().await.unwrap();
        let mut snapshot = serde_json::Map::new();
        for (table, order) in [
            ("notes", "id"),
            ("notes_seq", "seq"),
            ("note_streams", "namespace, stream, seq"),
            ("events", "id"),
            ("fts_notes", "rowid"),
            ("fts_notes_rowids", "rowid"),
            ("fts_notes_rowids_state", "key"),
            ("ann_write_log", "rowid"),
            ("sqlite_sequence", "name"),
        ] {
            let rows = reader
                .query_all(
                    SqlStatement::new(format!("SELECT * FROM {table} ORDER BY {order}"), vec![])
                        .labelled("stream"),
                )
                .await
                .unwrap();
            snapshot.insert(table.into(), serde_json::to_value(rows).unwrap());
        }
        Value::Object(snapshot)
    }
}

#[derive(Clone, Copy, Debug)]
enum Route {
    Single,
    Atomic,
    PerMember,
}

impl Route {
    async fn append(
        self,
        fixture: &Fixture,
        specs: Vec<StreamAppendSpec>,
    ) -> RuntimeResult<Vec<Value>> {
        let Fixture {
            runtime,
            token,
            registry,
            ..
        } = fixture;
        match self {
            Self::Single => {
                let mut results = vec![];
                for spec in specs {
                    results.push(
                        runtime
                            .stream_append(
                                token,
                                &spec.stream,
                                &spec.record,
                                spec.expected_seq,
                                &spec.note_kind,
                                spec.tags,
                                spec.fence,
                                spec.embed,
                                spec.embedding_model,
                                registry,
                            )
                            .await?,
                    );
                }
                Ok(results)
            }
            Self::Atomic => Ok(runtime
                .stream_batch_atomic(
                    token,
                    specs.into_iter().map(StreamBatchMember::Append).collect(),
                    None,
                    vec![],
                    registry,
                )
                .await?
                .expect("the fixture has no failing writer predicates")),
            Self::PerMember => {
                runtime
                    .stream_batch_per_member(
                        token,
                        specs.into_iter().map(StreamBatchMember::Append).collect(),
                        registry,
                    )
                    .await
            }
        }
    }
}

fn spec(label: &str, embed_enabled: bool) -> StreamAppendSpec {
    StreamAppendSpec {
        stream: "preparation".into(),
        record: json!({"label": label, "embed_enabled": embed_enabled}),
        expected_seq: None,
        note_kind: KIND.into(),
        tags: Some(vec!["caller-tag".into()]),
        fence: None,
        embed: Some(true),
        embedding_model: None,
    }
}

fn projection(note: &Note) -> Value {
    json!({
        "namespace": note.namespace, "kind": note.kind, "status": note.status,
        "content": note.content, "name": note.name, "properties": note.properties,
        "salience": note.salience, "decay_factor": note.decay_factor,
        "key": note.key, "version": note.version, "deleted_at": note.deleted_at,
    })
}

#[tokio::test]
async fn append_routes_persist_the_same_prepared_fields_and_embedding_decision() {
    let mut baseline = None;
    for route in [Route::Single, Route::Atomic, Route::PerMember] {
        let fixture = Fixture::new().await;
        let results = route
            .append(&fixture, vec![spec("on", true), spec("off", false)])
            .await
            .unwrap();
        let mut projections = vec![];
        for (index, label) in ["on", "off"].into_iter().enumerate() {
            let note = fixture.note(&results[index]).await;
            assert_eq!(results[index]["seq"], index + 1, "{route:?}");
            assert_eq!(note.content, json!({"prepared": label}).to_string());
            assert_eq!(
                note.name.as_deref(),
                Some(format!("Prepared {label}").as_str())
            );
            assert_eq!(
                note.properties,
                Some(json!({"prepared": label, "tags": ["prepared-tag"]}))
            );
            assert_eq!(note.salience, Some(0.625));
            assert_eq!(note.decay_factor, Some(0.125));
            projections.push(projection(&note));
        }
        if let Some(expected) = &baseline {
            assert_eq!(&projections, expected, "{route:?}");
        } else {
            baseline = Some(projections);
        }
        assert_eq!(*fixture.hook.prepared.lock().unwrap(), ["on", "off"]);
        assert!(
            fixture.hook.completed.lock().unwrap().is_empty(),
            "append has no after_create callback"
        );
        assert_eq!(
            fixture.vector_count().await,
            1,
            "{route:?}: hook embed=false overrides caller true"
        );
        let inputs: Vec<_> = fixture
            .embeddings
            .lock()
            .unwrap()
            .iter()
            .flatten()
            .cloned()
            .collect();
        assert_eq!(inputs.len(), 1, "{route:?}");
        assert!(inputs[0].contains(&json!({"prepared": "on"}).to_string()));
        assert!(!inputs[0].contains("embed_enabled"));

        // The same registered hook still receives keyed-write callbacks after commit.
        let keyed = fixture
            .runtime
            .stream_batch_atomic(
                &fixture.token,
                vec![StreamBatchMember::Write(StreamWriteSpec {
                    key: "callback-control".into(),
                    kind: KIND.into(),
                    doc: json!({"label": "keyed", "embed_enabled": false}),
                    tags: None,
                    embed: Some(false),
                    expected_version: None,
                })],
                None,
                vec![],
                &fixture.registry,
            )
            .await
            .unwrap()
            .unwrap();
        let keyed_note = fixture.note(&keyed[0]).await;
        assert_eq!(
            fixture.hook.completed.lock().unwrap().as_slice(),
            &[keyed_note.id]
        );
    }
}

#[tokio::test]
async fn append_hook_refusal_precedes_every_batch_write_in_both_modes() {
    for route in [Route::Single, Route::Atomic, Route::PerMember] {
        let fixture = Fixture::new().await;
        let before = fixture.snapshot().await;
        let mut refused = spec("refused", true);
        refused.record["mode"] = json!("refuse");
        let specs = if matches!(route, Route::Single) {
            vec![refused]
        } else {
            vec![spec("prepared-first", true), refused]
        };
        let error = route.append(&fixture, specs).await.unwrap_err();
        assert!(
            matches!(error, RuntimeError::InvalidInput(ref message) if message == "synthetic append hook refusal"),
            "{route:?}: {error:?}"
        );
        assert_eq!(fixture.snapshot().await, before, "{route:?}");
        assert_eq!(fixture.vector_count().await, 0);
        assert!(fixture.embeddings.lock().unwrap().is_empty());
        assert!(fixture.hook.completed.lock().unwrap().is_empty());
        let expected = if matches!(route, Route::Single) {
            vec!["refused"]
        } else {
            vec!["prepared-first", "refused"]
        };
        assert_eq!(*fixture.hook.prepared.lock().unwrap(), expected);
    }
}

#[tokio::test]
async fn malformed_append_hook_fields_refuse_before_storage_or_embedding() {
    for mode in ["malformed-embed", "malformed-properties"] {
        for route in [Route::Single, Route::Atomic, Route::PerMember] {
            let fixture = Fixture::new().await;
            let before = fixture.snapshot().await;
            let mut malformed = spec("invalid", true);
            malformed.record["mode"] = json!(mode);
            let specs = if matches!(route, Route::Single) {
                vec![malformed]
            } else {
                vec![spec("prepared-first", true), malformed]
            };
            let error = route.append(&fixture, specs).await.unwrap_err();
            assert!(
                matches!(error, RuntimeError::InvalidInput(ref message)
                if match mode {
                    "malformed-embed" => message.starts_with("stream append fields:")
                        && message.contains("boolean"),
                    "malformed-properties" => message == "note tags require object properties",
                    _ => unreachable!(),
                }),
                "{route:?}: {error:?}"
            );
            assert_eq!(fixture.snapshot().await, before, "{route:?}: {mode}");
            assert_eq!(fixture.vector_count().await, 0);
            assert!(fixture.embeddings.lock().unwrap().is_empty());
            assert!(fixture.hook.completed.lock().unwrap().is_empty());
        }
    }
}

#[tokio::test]
async fn unhooked_append_keeps_record_fields_opaque_and_normalizes_outer_tags() {
    let record = json!({
        "name": "opaque name", "content": "opaque body", "salience": 0.875,
        "decay_factor": 0.25, "embed": true,
        "properties": {"marker": "opaque property", "tags": ["inner-tag"]},
        "tags": ["record-tag"],
    });
    let mut baseline = None;
    for route in [Route::Single, Route::Atomic, Route::PerMember] {
        let fixture = Fixture::new().await;
        let mut append = spec("unused", false);
        append.note_kind = "observation".into();
        append.record = record.clone();
        append.embed = Some(false);
        append.embedding_model = None;
        let results = route.append(&fixture, vec![append]).await.unwrap();
        let note = fixture.note(&results[0]).await;
        assert_eq!(note.content, record.to_string(), "{route:?}");
        assert_eq!(note.name, None);
        assert_eq!(note.salience, None);
        assert_eq!(note.decay_factor, None);
        assert_eq!(note.properties, Some(json!({"tags": ["caller-tag"]})));
        let actual = projection(&note);
        if let Some(expected) = &baseline {
            assert_eq!(&actual, expected, "{route:?}");
        } else {
            baseline = Some(actual);
        }
        assert!(fixture.hook.prepared.lock().unwrap().is_empty());
        assert!(fixture.hook.completed.lock().unwrap().is_empty());
        assert!(fixture.embeddings.lock().unwrap().is_empty());
        assert_eq!(fixture.vector_count().await, 0);
    }
}
