//! kg reads served from a bound core store never reach the runtime's own SQLite backend.
//!
//! Each documented argument shape of `get`, `neighbors` and `context` runs against a runtime
//! whose core stores are bound to a second backend. Two instruments watch the runtime's own
//! backend: the binding's touch count (a touching verb refuses with `BackendTouched`) and the
//! own backend's pool acquisition counters, which must not move. A positive control shows the
//! counters move when the same read runs on an unbound runtime.
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use chrono::Utc;
use khive_db::StorageBackend;
use khive_pack_kg::KgPack;
use khive_runtime::{
    CoreStoreBinding, CoreStores, KhiveRuntime, Namespace, RecordRow, RuntimeConfig, RuntimeError,
    VerbRegistry, VerbRegistryBuilder,
};
use khive_storage::types::{Edge, LinkId, SqlStatement, SqlValue};
use khive_storage::{
    Direction, EdgeRelation, Entity, EntityStore, EventStore, GraphStore, NeighborHit,
    NeighborQuery, Note, NoteStore, SqlAccess, StorageResult,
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

/// SQL access that refuses every reader, writer and atomic unit, counting each attempt.
struct RefusingSql(Arc<AtomicUsize>);

fn refused(operation: &'static str) -> khive_storage::StorageError {
    khive_storage::StorageError::Unsupported {
        capability: khive_storage::StorageCapability::Sql,
        operation: operation.into(),
        message: "this binding serves no SQL access".into(),
    }
}

#[async_trait::async_trait]
impl SqlAccess for RefusingSql {
    fn dialect(&self) -> khive_storage::SqlDialect {
        khive_storage::SqlDialect::Postgres
    }

    async fn reader(&self) -> StorageResult<Box<dyn khive_storage::SqlReader>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Err(refused("reader"))
    }

    async fn writer(&self) -> StorageResult<Box<dyn khive_storage::SqlWriter>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Err(refused("writer"))
    }

    async fn atomic_unit(
        &self,
        _op: khive_storage::AtomicUnitOp,
    ) -> StorageResult<Box<dyn std::any::Any + Send>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Err(refused("atomic_unit"))
    }
}

/// A second backend bound with no SQL access, as a Postgres project is: the id-only reads come
/// from its stores, and its `sql()` refuses and counts.
struct StoresOnly {
    backend: Arc<StorageBackend>,
    sql_attempts: Arc<AtomicUsize>,
}

#[async_trait::async_trait]
impl CoreStores for StoresOnly {
    fn entities(&self, namespace: &str) -> StorageResult<Arc<dyn EntityStore>> {
        SecondBackend(Arc::clone(&self.backend)).entities(namespace)
    }

    fn graph(&self, namespace: &str) -> StorageResult<Arc<dyn GraphStore>> {
        SecondBackend(Arc::clone(&self.backend)).graph(namespace)
    }

    fn notes(&self, namespace: &str) -> StorageResult<Arc<dyn NoteStore>> {
        SecondBackend(Arc::clone(&self.backend)).notes(namespace)
    }

    fn events(&self, namespace: &str) -> StorageResult<Arc<dyn EventStore>> {
        SecondBackend(Arc::clone(&self.backend)).events(namespace)
    }

    fn sql(&self) -> Arc<dyn SqlAccess> {
        Arc::new(RefusingSql(Arc::clone(&self.sql_attempts)))
    }

    fn read_only(&self) -> bool {
        self.backend.is_read_only()
    }

    async fn records_by_id(&self, ids: &[Uuid]) -> StorageResult<Vec<RecordRow>> {
        let entities = self.entities("local")?;
        let mut records = Vec::new();
        for id in ids {
            if let Some(entity) = entities.get_entity_including_deleted(*id).await? {
                records.push(RecordRow {
                    id: entity.id,
                    entity_kind: Some(entity.kind.to_string()),
                    namespace: entity.namespace.to_string(),
                    deleted: entity.deleted_at.is_some(),
                });
            }
        }
        for note in self.notes("local")?.get_note_visibility_batch(ids).await? {
            records.push(RecordRow {
                id: note.id,
                entity_kind: None,
                namespace: note.namespace,
                deleted: note.deleted_at.is_some(),
            });
        }
        Ok(records)
    }

    async fn ids_in_range(
        &self,
        _namespaces: Option<&[String]>,
        lower: &str,
        upper: &str,
        _include_deleted: bool,
        _tables_required: bool,
    ) -> StorageResult<Vec<String>> {
        // The second backend's own read, standing in for a store that answers it natively.
        let sql = self.backend.sql();
        let mut reader = sql.reader().await?;
        let rows = reader
            .query_all(SqlStatement {
                sql: "SELECT id FROM entities WHERE id >= ?1 AND id < ?2 \
                      UNION SELECT id FROM notes WHERE id >= ?1 AND id < ?2 \
                      UNION SELECT id FROM graph_edges WHERE id >= ?1 AND id < ?2 LIMIT 2"
                    .into(),
                params: vec![SqlValue::Text(lower.into()), SqlValue::Text(upper.into())],
                label: None,
            })
            .await?;
        Ok(rows
            .iter()
            .filter_map(
                |row| match row.columns.first().map(|column| &column.value) {
                    Some(SqlValue::Text(id)) => Some(id.clone()),
                    _ => None,
                },
            )
            .collect())
    }

    async fn annotating_edges(&self, target_id: Uuid) -> StorageResult<Vec<NeighborHit>> {
        self.graph("local")?
            .neighbors(
                target_id,
                NeighborQuery {
                    direction: Direction::In,
                    relations: Some(vec![EdgeRelation::Annotates]),
                    limit: None,
                    min_weight: None,
                },
            )
            .await
    }
}

#[tokio::test]
async fn every_served_shape_answers_on_a_binding_with_no_sql_access() {
    let runtime = own_runtime();
    let second = Arc::new(StorageBackend::memory().expect("second backend"));
    second.prepare_core_schema().expect("core schema");
    let sql_attempts = Arc::new(AtomicUsize::new(0));
    let bound = runtime.clone().with_core_stores(CoreStoreBinding::new(
        "second",
        Arc::new(StoresOnly {
            backend: Arc::clone(&second),
            sql_attempts: Arc::clone(&sql_attempts),
        }),
        SERVED,
    ));
    let registry = registry_over(&bound);
    let seeded = seed(&bound).await;

    let mut mismatches = Vec::new();
    for (verb, label, args) in shapes(&seeded) {
        let before = sql_attempts.load(Ordering::SeqCst);
        let outcome = outcome(&registry.dispatch(verb, args).await);
        let attempts = sql_attempts.load(Ordering::SeqCst) - before;
        let expected = match label.strip_prefix("refused:") {
            Some(shape) => outcome.starts_with(&format!("refused:{shape} ({verb} on second")),
            None => outcome == "ok",
        };
        if !expected || attempts > 0 {
            mismatches.push(format!(
                "{verb:9} {label:28} {outcome} sql_attempts={attempts}"
            ));
        }
    }
    assert!(
        mismatches.is_empty(),
        "shapes that reached the binding's SQL access or failed:\n{}",
        mismatches.join("\n")
    );
    assert_eq!(sql_attempts.load(Ordering::SeqCst), 0);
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

/// Every entry under `dir`, as paths relative to it, sorted.
fn entries_under(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(next) = pending.pop() {
        for entry in std::fs::read_dir(&next).expect("list the data directory") {
            let path = entry.expect("directory entry").path();
            if path.is_dir() {
                pending.push(path.clone());
            }
            found.push(
                path.strip_prefix(dir)
                    .expect("under the data directory")
                    .to_path_buf(),
            );
        }
    }
    found.sort();
    found
}

/// A runtime whose configured paths all lie under `data`; with `db_file` its own backend is
/// a database file there, without it the backend is in memory.
fn runtime_under(data: &std::path::Path, db_file: bool) -> KhiveRuntime {
    KhiveRuntime::new(RuntimeConfig {
        db_path: db_file.then(|| data.join("khive.db")),
        volume_lock_dir: Some(data.join("locks")),
        code_map_root: Some(data.join("maps").to_string_lossy().into_owned()),
        ..RuntimeConfig::no_embeddings()
    })
    .expect("runtime")
}

#[tokio::test]
async fn a_bound_runtime_creates_no_file_under_its_data_directory() {
    // Control: the same configuration with a database file writes it, so the listing sees
    // what a runtime creates there.
    let control = tempfile::tempdir().expect("control directory");
    let unbound = runtime_under(control.path(), true);
    let registry = registry_over(&unbound);
    let unknown = registry
        .dispatch("get", json!({"id": Uuid::new_v4()}))
        .await;
    assert!(
        matches!(&unknown, Err(RuntimeError::NotFound(_))),
        "{unknown:?}"
    );
    assert!(
        entries_under(control.path()).contains(&std::path::PathBuf::from("khive.db")),
        "the control runtime writes its database file: {:?}",
        entries_under(control.path())
    );

    let data = tempfile::tempdir().expect("data directory");
    assert!(entries_under(data.path()).is_empty());
    let second = Arc::new(StorageBackend::memory().expect("second backend"));
    second.prepare_core_schema().expect("core schema");
    let bound = runtime_under(data.path(), false).with_core_stores(CoreStoreBinding::new(
        "second",
        Arc::new(SecondBackend(Arc::clone(&second))),
        SERVED,
    ));
    let registry = registry_over(&bound);
    let seeded = seed(&bound).await;
    assert!(entries_under(data.path()).is_empty());

    registry
        .dispatch("get", json!({"id": seeded.a}))
        .await
        .expect("served read");
    assert!(entries_under(data.path()).is_empty());

    let refused = registry
        .dispatch("create", json!({"kind": "concept", "name": "Delta"}))
        .await;
    assert!(
        matches!(&refused, Err(RuntimeError::BackendUnserved { verb, .. }) if verb == "create"),
        "{refused:?}"
    );
    assert!(
        entries_under(data.path()).is_empty(),
        "a bound runtime created {:?}",
        entries_under(data.path())
    );
}

fn median(samples: &mut [std::time::Duration]) -> std::time::Duration {
    samples.sort_unstable();
    samples[samples.len() / 2]
}

/// The cold open of a bound runtime, from constructing its runtime to its first served read.
/// The bound store is a second in-memory backend, so no Postgres connection is timed. Run with
/// `cargo test --release -p khive-pack-kg --test bound_core_store_reads -- --ignored --nocapture`.
#[tokio::test]
#[ignore = "measurement; prints timings"]
async fn measure_the_cold_open_of_a_bound_runtime() {
    const ROUNDS: usize = 25;
    let mut core_ddl = Vec::new();
    let mut runtime_new = Vec::new();
    let mut registry_build = Vec::new();
    let mut first_read = Vec::new();
    let mut total = Vec::new();
    for _ in 0..ROUNDS {
        // The SQLite part alone: an in-memory backend and its core schema DDL.
        let start = std::time::Instant::now();
        let probe = StorageBackend::memory().expect("memory backend");
        probe.prepare_core_schema().expect("core schema");
        core_ddl.push(start.elapsed());
        drop(probe);

        let second = Arc::new(StorageBackend::memory().expect("second backend"));
        second.prepare_core_schema().expect("core schema");
        let binding = || {
            CoreStoreBinding::new(
                "second",
                Arc::new(SecondBackend(Arc::clone(&second))),
                SERVED,
            )
        };
        let seeded = seed(&own_runtime().with_core_stores(binding())).await;

        let start = std::time::Instant::now();
        let own = own_runtime();
        let after_runtime = start.elapsed();
        let bound = own.with_core_stores(binding());
        let registry = registry_over(&bound);
        let after_registry = start.elapsed();
        registry
            .dispatch("get", json!({"id": seeded.a}))
            .await
            .expect("served read");
        let after_read = start.elapsed();
        runtime_new.push(after_runtime);
        registry_build.push(after_registry - after_runtime);
        first_read.push(after_read - after_registry);
        total.push(after_read);
    }
    eprintln!(
        "cold open over {ROUNDS} rounds (median): runtime construction {:?} (of which core schema DDL on an in-memory backend {:?}), registry build {:?}, first served read {:?}, total {:?}",
        median(&mut runtime_new),
        median(&mut core_ddl),
        median(&mut registry_build),
        median(&mut first_read),
        median(&mut total),
    );
}
