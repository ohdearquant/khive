//! End-to-end knowledge-graph reads and writes through a runtime bound to a live Postgres project
//! (ADR-228).
//!
//! Each test reads the database URL from `KHIVE_TEST_POSTGRES_URL`. When unset, the test prints a
//! skip line and returns, unless `KHIVE_TEST_POSTGRES_REQUIRED=1` is set, which fails the test.
//! Each test runs in its own uniquely named schema and drops it even when an assertion fails.
//!
//! The read tests seed their fixtures with plain SQL through a read-write `PostgresStore`
//! transaction; the write test writes through the bound runtime's kg verbs.

#![cfg(feature = "postgres")]

use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chrono::{TimeZone, Utc};
use khive_db_postgres::{OpenMode, PostgresStore, PostgresStores, LEDGER_TABLE, MIGRATIONS};
use khive_pack_kg as _;
use khive_runtime::{
    KhiveRuntime, Namespace, PackRegistry, PostgresProject, RuntimeConfig, RuntimeError,
    VerbRegistry, VerbRegistryBuilder,
};
use khive_storage::types::{Edge, LinkId, TextDocument};
use khive_storage::{
    EdgeRelation, Entity, Note, PostgresUrl, SqlDialect, SqlStatement, SqlValue, StorageError,
    SubstrateKind, TextSearch,
};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use uuid::Uuid;

fn live_url(test_name: &str) -> Option<PostgresUrl> {
    match std::env::var("KHIVE_TEST_POSTGRES_URL") {
        Ok(text) if !text.is_empty() => {
            Some(PostgresUrl::parse(&text).expect("KHIVE_TEST_POSTGRES_URL is a Postgres URL"))
        }
        _ => {
            assert!(
                std::env::var("KHIVE_TEST_POSTGRES_REQUIRED").as_deref() != Ok("1"),
                "KHIVE_TEST_POSTGRES_REQUIRED=1 is set and KHIVE_TEST_POSTGRES_URL is not"
            );
            eprintln!("skipping {test_name}: KHIVE_TEST_POSTGRES_URL is not set");
            None
        }
    }
}

/// A schema name no other test or run uses.
fn fresh_schema(label: &str) -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.subsec_nanos())
        .unwrap_or(0);
    format!(
        "khive_test_kg_{label}_{}_{nanos}_{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

async fn drop_schema(store: &mut PostgresStore) {
    let statement = format!("DROP SCHEMA IF EXISTS \"{}\" CASCADE", store.schema());
    let transaction = store
        .write_transaction("test_cleanup")
        .await
        .expect("cleanup transaction");
    transaction
        .batch_execute(&statement)
        .await
        .expect("drop schema");
    transaction.commit().await.expect("commit schema drop");
}

/// Run `body` against a freshly named schema and drop that schema afterward even if `body` panics.
/// When `pre_migrate` is true, the schema is created and migrated before `body` runs.
async fn run_in_schema<F, Fut>(url: PostgresUrl, label: &str, pre_migrate: bool, body: F)
where
    F: FnOnce(PostgresUrl, String) -> Fut,
    Fut: Future<Output = ()> + Send + 'static,
{
    let schema = fresh_schema(label);
    let mut pre_opened = if pre_migrate {
        Some(
            PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
                .await
                .expect("open read-write schema"),
        )
    } else {
        None
    };

    let outcome = tokio::spawn(body(url.clone(), schema.clone())).await;

    if let Some(mut admin) = pre_opened.take() {
        drop_schema(&mut admin).await;
    } else {
        match PostgresStore::open(&url, &schema, OpenMode::ReadWrite).await {
            Ok(mut admin) => drop_schema(&mut admin).await,
            Err(cleanup_error) if outcome.is_ok() => {
                panic!("cleanup open for schema {schema} failed: {cleanup_error}");
            }
            Err(_) => {}
        }
    }

    if let Err(join_error) = outcome {
        if join_error.is_panic() {
            std::panic::resume_unwind(join_error.into_panic());
        }
        panic!("test task failed: {join_error}");
    }
}

/// Every entry under `dir`, as paths relative to it, sorted.
fn entries_under(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(next) = pending.pop() {
        for entry in std::fs::read_dir(&next).expect("list data directory") {
            let path = entry.expect("directory entry").path();
            if path.is_dir() {
                pending.push(path.clone());
            }
            found.push(
                path.strip_prefix(dir)
                    .expect("under data directory")
                    .to_path_buf(),
            );
        }
    }
    found.sort();
    found
}

/// A runtime whose configured paths all lie under `data`, with an in-memory SQLite backend.
fn runtime_under(data: &Path) -> KhiveRuntime {
    KhiveRuntime::new(RuntimeConfig {
        db_path: None,
        volume_lock_dir: Some(data.join("locks")),
        code_map_root: Some(data.join("maps").to_string_lossy().into_owned()),
        ..RuntimeConfig::no_embeddings()
    })
    .expect("runtime")
}

/// Build a registry over `runtime`. Registration gives `kg` the runtime's core-store binding when
/// it has one.
fn registry_over(runtime: &KhiveRuntime) -> VerbRegistry {
    let mut builder = VerbRegistryBuilder::new();
    builder
        .with_default_namespace(Namespace::local().as_str())
        .with_visible_namespaces(Vec::new())
        .with_read_only_audit_store();
    PackRegistry::register_packs(&["kg".to_owned()], runtime.clone(), &mut builder)
        .expect("register kg");
    let registry = builder.build().expect("registry");
    runtime.install_edge_rules(registry.all_edge_rules());
    registry.call_register_entity_type_validators(runtime);
    registry
}

#[derive(Clone, Debug)]
struct Seeded {
    entity_a: Uuid,
    entity_b: Uuid,
    edge_ab: Uuid,
    note_a: Uuid,
    annotates_edge: Uuid,
    other_ns_entity: Uuid,
    created_at_micros: i64,
}

/// Generate six UUIDs whose 8-character hex prefixes are pairwise distinct.
fn distinct_prefix_ids() -> [Uuid; 6] {
    let mut ids = Vec::with_capacity(6);
    while ids.len() < 6 {
        let candidate = Uuid::new_v4();
        let prefix = candidate.to_string()[..8].to_owned();
        if ids
            .iter()
            .all(|existing: &Uuid| existing.to_string()[..8] != prefix)
        {
            ids.push(candidate);
        }
    }
    ids.try_into().expect("six ids")
}

/// Seed two entities in `local` joined by one edge, one note annotating the first entity, and one
/// entity in namespace `other`. Uses plain SQL because `PostgresStores` write methods are unserved.
async fn seed_postgres(url: &PostgresUrl, schema: &str) -> Seeded {
    let [entity_a, entity_b, edge_ab, note_a, annotates_edge, other_ns_entity] =
        distinct_prefix_ids();
    let created_at_micros = Utc::now().timestamp_micros();
    let seeded = Seeded {
        entity_a,
        entity_b,
        edge_ab,
        note_a,
        annotates_edge,
        other_ns_entity,
        created_at_micros,
    };
    seed_rows(url, schema, &seeded).await;
    seeded
}

/// Write the rows `seed_postgres` describes for `seeded` into `schema`.
async fn seed_rows(url: &PostgresUrl, schema: &str, seeded: &Seeded) {
    let Seeded {
        entity_a,
        entity_b,
        edge_ab,
        note_a,
        annotates_edge,
        other_ns_entity,
        ..
    } = seeded.clone();
    let mut writer = PostgresStore::open(url, schema, OpenMode::ReadWrite)
        .await
        .expect("open read-write store for seeding");
    let ts = seeded.created_at_micros;
    let sql = format!(
        r#"INSERT INTO "{schema}".entities
             (id, namespace, kind, name, description, created_at, updated_at)
           VALUES
             ('{entity_a}', 'local', 'concept', 'Alpha', 'First concept', {ts}, {ts}),
             ('{entity_b}', 'local', 'concept', 'Beta', 'Second concept', {ts}, {ts}),
             ('{other_ns_entity}', 'other', 'concept', 'Foreign', 'Other namespace concept', {ts}, {ts});
           INSERT INTO "{schema}".notes
             (id, namespace, kind, status, name, content, key, created_at, updated_at)
           VALUES
             ('{note_a}', 'local', 'observation', 'active', 'Alpha note', 'Observed on Alpha', 'alpha-note', {ts}, {ts});
           INSERT INTO "{schema}".graph_edges
             (namespace, id, source_id, target_id, relation, weight, created_at, updated_at)
           VALUES
             ('local', '{edge_ab}', '{entity_a}', '{entity_b}', 'extends', 0.9, {ts}, {ts}),
             ('local', '{annotates_edge}', '{note_a}', '{entity_a}', 'annotates', 1.0, {ts}, {ts});"#
    );
    let transaction = writer
        .write_transaction("test_seed")
        .await
        .expect("seed tx");
    transaction.batch_execute(&sql).await.expect("seed rows");
    transaction.commit().await.expect("commit seed");
}

/// Seed an in-memory SQLite runtime with the exact same rows as `seed_postgres`.
async fn seed_sqlite(runtime: &KhiveRuntime, seeded: &Seeded) {
    let local = runtime.authorize(Namespace::local()).expect("local token");
    let other_ns = runtime
        .authorize(Namespace::parse("other").expect("other namespace"))
        .expect("other token");

    let mut a = Entity::new("local", "concept", "Alpha");
    a.id = seeded.entity_a;
    a.description = Some("First concept".into());
    a.created_at = seeded.created_at_micros;
    a.updated_at = seeded.created_at_micros;

    let mut b = Entity::new("local", "concept", "Beta");
    b.id = seeded.entity_b;
    b.description = Some("Second concept".into());
    b.created_at = seeded.created_at_micros;
    b.updated_at = seeded.created_at_micros;

    let mut foreign = Entity::new("other", "concept", "Foreign");
    foreign.id = seeded.other_ns_entity;
    foreign.description = Some("Other namespace concept".into());
    foreign.created_at = seeded.created_at_micros;
    foreign.updated_at = seeded.created_at_micros;

    let local_entities = runtime.entities(&local).expect("local entities");
    local_entities.upsert_entity(a).await.expect("entity a");
    local_entities.upsert_entity(b).await.expect("entity b");
    runtime
        .entities(&other_ns)
        .expect("other entities")
        .upsert_entity(foreign)
        .await
        .expect("foreign entity");

    let mut note = Note::new("local", "observation", "Observed on Alpha").with_name("Alpha note");
    note.id = seeded.note_a;
    note.key = Some("alpha-note".into());
    note.created_at = seeded.created_at_micros;
    note.updated_at = seeded.created_at_micros;
    runtime
        .notes(&local)
        .expect("local notes")
        .upsert_note(note)
        .await
        .expect("note a");

    let timestamp = Utc.timestamp_micros(seeded.created_at_micros).unwrap();
    let graph = runtime.graph(&local).expect("local graph");
    graph
        .upsert_edge(Edge {
            id: LinkId(seeded.edge_ab),
            namespace: "local".into(),
            source_id: seeded.entity_a,
            target_id: seeded.entity_b,
            relation: EdgeRelation::Extends,
            weight: 0.9,
            created_at: timestamp,
            updated_at: timestamp,
            deleted_at: None,
            metadata: None,
            target_backend: None,
        })
        .await
        .expect("edge ab");
    graph
        .upsert_edge(Edge {
            id: LinkId(seeded.annotates_edge),
            namespace: "local".into(),
            source_id: seeded.note_a,
            target_id: seeded.entity_a,
            relation: EdgeRelation::Annotates,
            weight: 1.0,
            created_at: timestamp,
            updated_at: timestamp,
            deleted_at: None,
            metadata: None,
            target_backend: None,
        })
        .await
        .expect("annotates edge");
}

async fn schema_tables(url: &PostgresUrl, schema: &str) -> Vec<String> {
    let mut store = PostgresStore::open(url, schema, OpenMode::ReadOnly)
        .await
        .expect("open read-only for table list");
    let query = format!(
        "SELECT table_name::text FROM information_schema.tables \
         WHERE table_schema = '{schema}' ORDER BY table_name"
    );
    let transaction = store.read_transaction().await.expect("tables read tx");
    let rows = transaction
        .query_typed(&query, &[])
        .await
        .expect("tables query");
    let tables = rows
        .into_iter()
        .map(|row| row.get::<_, String>(0))
        .collect();
    transaction.commit().await.expect("commit tables read");
    tables
}

async fn ledger_rows(url: &PostgresUrl, schema: &str) -> Vec<(i64, String, String, String)> {
    let mut store = PostgresStore::open(url, schema, OpenMode::ReadOnly)
        .await
        .expect("open read-only for ledger");
    let query = format!(
        "SELECT version, name, checksum, applied_at::text \
         FROM \"{schema}\".{LEDGER_TABLE} ORDER BY version"
    );
    let transaction = store.read_transaction().await.expect("ledger read tx");
    let rows = transaction
        .query_typed(&query, &[])
        .await
        .expect("ledger query");
    let entries = rows
        .into_iter()
        .map(|row| (row.get(0), row.get(1), row.get(2), row.get(3)))
        .collect();
    transaction.commit().await.expect("commit ledger read");
    entries
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn read_only_binding_serves_kg_reads_without_ddl_or_local_files() {
    let Some(url) = live_url("read_only_binding_serves_kg_reads_without_ddl_or_local_files") else {
        return;
    };

    run_in_schema(url, "ro_reads", true, |url, schema| async move {
        let seeded = seed_postgres(&url, &schema).await;

        let tables_before = schema_tables(&url, &schema).await;
        let ledger_before = ledger_rows(&url, &schema).await;
        assert!(!tables_before.is_empty());
        assert_eq!(ledger_before.len(), MIGRATIONS.len());

        let data = tempfile::tempdir().expect("data directory");
        assert!(entries_under(data.path()).is_empty());

        let base = runtime_under(data.path());
        let own = base.backend();
        let bound = base
            .bind_postgres_project(
                &["kg"],
                PostgresProject::new(url.clone(), schema.clone(), OpenMode::ReadOnly),
            )
            .await
            .expect("bind read-only Postgres project");
        assert!(bound.is_read_only());
        let registry = registry_over(&bound);

        let readers_before = own.pool().reader_acquisition_snapshot();
        let writers_before = own.pool().writer_acquisition_snapshot();

        // get by full id: entity
        let entity = registry
            .dispatch("get", json!({"id": seeded.entity_a}))
            .await
            .expect("get entity");
        assert_eq!(entity["id"], json!(seeded.entity_a));
        assert_eq!(entity["name"], "Alpha");
        assert_eq!(entity["kind"], "concept");
        assert_eq!(entity["namespace"], "local");
        assert_eq!(entity["description"], "First concept");
        assert!(entity.get("attachments").is_none(), "{entity}");

        // get by full id: note
        let note = registry
            .dispatch("get", json!({"id": seeded.note_a}))
            .await
            .expect("get note");
        assert_eq!(note["id"], json!(seeded.note_a));
        assert_eq!(note["name"], "Alpha note");
        assert_eq!(note["kind"], "observation");
        assert_eq!(note["content"], "Observed on Alpha");
        assert_eq!(note["namespace"], "local");

        // get by full id: edge
        let edge = registry
            .dispatch("get", json!({"id": seeded.edge_ab}))
            .await
            .expect("get edge");
        assert_eq!(edge["id"], json!(seeded.edge_ab));
        assert_eq!(edge["source_id"], json!(seeded.entity_a));
        assert_eq!(edge["target_id"], json!(seeded.entity_b));
        assert_eq!(edge["relation"], "extends");

        // get by 8-character id prefix
        let prefix = &seeded.entity_a.to_string()[..8];
        let by_prefix = registry
            .dispatch("get", json!({"id": prefix}))
            .await
            .expect("get entity by 8-char prefix");
        assert_eq!(by_prefix["id"], json!(seeded.entity_a));
        assert_eq!(by_prefix["name"], "Alpha");
        assert_eq!(by_prefix["kind"], "concept");

        // neighbors of the first entity: second entity comes back with name, kind, id
        let neighbors = registry
            .dispatch("neighbors", json!({"id": seeded.entity_a}))
            .await
            .expect("neighbors of entity a");
        let neighbor_list = neighbors
            .as_array()
            .expect("unbounded neighbors returns an array");
        let beta = neighbor_list
            .iter()
            .find(|hit| hit["id"] == json!(seeded.entity_b))
            .unwrap_or_else(|| panic!("expected Beta in neighbors: {neighbors}"));
        assert_eq!(beta["name"], "Beta");
        assert_eq!(beta["kind"], "concept");
        assert_eq!(beta["edge_id"], json!(seeded.edge_ab));
        assert_eq!(beta["relation"], "extends");

        let note_neighbor = neighbor_list
            .iter()
            .find(|hit| hit["id"] == json!(seeded.note_a))
            .unwrap_or_else(|| panic!("expected Alpha note in neighbors: {neighbors}"));
        assert_eq!(note_neighbor["name"], "Alpha note");
        assert_eq!(note_neighbor["kind"], "observation");
        assert_eq!(note_neighbor["edge_id"], json!(seeded.annotates_edge));
        assert_eq!(note_neighbor["relation"], "annotates");

        // context in the served entity_ids form
        let ctx = registry
            .dispatch("context", json!({"entity_ids": [seeded.entity_a]}))
            .await
            .expect("context by entity_ids");
        let anchors = ctx["anchors"].as_array().expect("context anchors");
        assert_eq!(anchors.len(), 1, "{ctx}");
        let anchor_entity = &anchors[0]["entity"];
        assert_eq!(anchor_entity["id"], json!(seeded.entity_a));
        assert_eq!(anchor_entity["name"], "Alpha");
        assert_eq!(anchor_entity["kind"], "concept");
        let ctx_neighbors = anchors[0]["neighbors"]
            .as_array()
            .expect("context anchor neighbors");
        let ctx_beta = ctx_neighbors
            .iter()
            .find(|node| node["id"] == json!(seeded.entity_b))
            .unwrap_or_else(|| panic!("expected Beta in context neighbors: {ctx}"));
        assert_eq!(ctx_beta["name"], "Beta");
        assert_eq!(ctx_beta["kind"], "concept");
        let ctx_edges = ctx["edges"].as_array().expect("context edges");
        assert!(
            ctx_edges.iter().any(|e| {
                e["source_id"] == json!(seeded.entity_a)
                    && e["target_id"] == json!(seeded.entity_b)
                    && e["relation"] == "extends"
            }),
            "expected Alpha -> Beta edge in context: {ctx}"
        );

        // SQL through the bound runtime reads the project schema; on a read-only binding its
        // writer refuses by name.
        let sql = bound.sql();
        assert_eq!(sql.dialect(), SqlDialect::Postgres);
        {
            let mut reader = sql.reader().await.expect("bound SQL reader");
            let local_entities = reader
                .count(SqlStatement::new(
                    "SELECT count(*) FROM {schema}.entities WHERE namespace = ?1",
                    vec![SqlValue::Text("local".into())],
                ))
                .await
                .expect("count entities over bound SQL");
            assert_eq!(local_entities, 2);
        }
        match sql.writer().await {
            Err(StorageError::Unsupported { operation, .. }) => assert_eq!(operation, "writer"),
            Ok(_) => panic!("a read-only binding must not hand out a SQL writer"),
            Err(other) => panic!("expected the writer refusal, got {other:?}"),
        }

        assert_eq!(
            own.pool().reader_acquisition_snapshot(),
            readers_before,
            "bound reads must not touch the own SQLite reader pool"
        );
        assert_eq!(
            own.pool().writer_acquisition_snapshot(),
            writers_before,
            "bound reads must not touch the own SQLite writer pool"
        );

        // Read-only binding ran no DDL.
        let tables_after = schema_tables(&url, &schema).await;
        let ledger_after = ledger_rows(&url, &schema).await;
        assert_eq!(tables_after, tables_before);
        assert_eq!(ledger_after, ledger_before);

        // No file created under the runtime's data directory.
        assert!(
            entries_under(data.path()).is_empty(),
            "bound runtime created files: {:?}",
            entries_under(data.path())
        );
    })
    .await;
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn read_only_binding_refuses_unserved_verbs_and_shapes_and_unknown_ids() {
    let Some(url) = live_url("read_only_binding_refuses_unserved_verbs_and_shapes_and_unknown_ids")
    else {
        return;
    };

    run_in_schema(url, "ro_refusals", true, |url, schema| async move {
        let seeded = seed_postgres(&url, &schema).await;
        let data = tempfile::tempdir().expect("data directory");
        let bound = runtime_under(data.path())
            .bind_postgres_project(
                &["kg"],
                PostgresProject::new(url.clone(), schema.clone(), OpenMode::ReadOnly),
            )
            .await
            .expect("bind read-only Postgres project");
        let registry = registry_over(&bound);

        // Unknown id -> NotFound.
        let unknown = registry
            .dispatch("get", json!({"id": Uuid::new_v4()}))
            .await;
        assert!(
            matches!(&unknown, Err(RuntimeError::NotFound(_))),
            "expected NotFound for unknown id, got {unknown:?}"
        );

        // merge -> BackendUnserved naming the verb and backend.
        let refused_merge = registry
            .dispatch(
                "merge",
                json!({"source_id": seeded.entity_b, "target_id": seeded.entity_a}),
            )
            .await;
        assert!(
            matches!(
                &refused_merge,
                Err(RuntimeError::BackendUnserved { backend, verb, .. })
                if backend == "postgres" && verb == "merge"
            ),
            "expected BackendUnserved for merge, got {refused_merge:?}"
        );

        // create is not served on a Postgres backend and refuses by name.
        let refused_create = registry
            .dispatch("create", json!({"kind": "concept", "name": "Gamma"}))
            .await;
        assert!(
            matches!(
                &refused_create,
                Err(RuntimeError::BackendUnserved { backend, verb })
                if backend == "postgres" && verb == "create"
            ),
            "expected BackendUnserved for create, got {refused_create:?}"
        );

        // context shapes that need text search -> ShapeUnserved naming `query`.
        for args in [
            json!({"query": "Alpha"}),
            json!({"query": "Alpha", "entity_ids": [seeded.entity_a]}),
        ] {
            let refused_context = registry.dispatch("context", args.clone()).await;
            assert!(
                matches!(
                    &refused_context,
                    Err(RuntimeError::ShapeUnserved {
                        backend,
                        verb,
                        shape,
                        ..
                    }) if backend == "postgres" && *verb == "context" && *shape == "query"
                ),
                "expected ShapeUnserved(query) for {args}, got {refused_context:?}"
            );
        }

        // get hydrate shape -> ShapeUnserved naming `hydrate`.
        let refused_hydrate = registry
            .dispatch("get", json!({"id": seeded.entity_a, "hydrate": ["source"]}))
            .await;
        assert!(
            matches!(
                &refused_hydrate,
                Err(RuntimeError::ShapeUnserved {
                    backend,
                    verb,
                    shape,
                    ..
                }) if backend == "postgres" && *verb == "get" && *shape == "hydrate"
            ),
            "expected ShapeUnserved(hydrate), got {refused_hydrate:?}"
        );

        assert!(
            entries_under(data.path()).is_empty(),
            "bound runtime created files: {:?}",
            entries_under(data.path())
        );
    })
    .await;
}

/// Index the seeded rows in the project's text index, as the write verbs do: each entity and the
/// note under its own substrate. Takes the schema's writer claim to write.
async fn seed_text(url: &PostgresUrl, schema: &str, seeded: &Seeded) {
    let stores = PostgresStores::new(
        PostgresStore::open(url, schema, OpenMode::ReadWrite)
            .await
            .expect("open read-write store for text seeding"),
    );
    stores
        .take_writer_claim(schema, "text-seed:1", Duration::from_secs(60))
        .await
        .expect("seeding takes the writer claim");
    let document =
        |subject_id, kind, record_kind: &str, namespace: &str, title: &str, body: &str| {
            TextDocument {
                subject_id,
                kind,
                record_kind: Some(record_kind.to_owned()),
                namespace: namespace.to_owned(),
                title: Some(title.to_owned()),
                body: body.to_owned(),
                tags: Vec::new(),
                metadata: None,
                updated_at: Utc.timestamp_micros(seeded.created_at_micros).unwrap(),
            }
        };
    let summary = stores
        .upsert_documents(vec![
            document(
                seeded.entity_a,
                SubstrateKind::Entity,
                "concept",
                "local",
                "Alpha",
                "First concept",
            ),
            document(
                seeded.entity_b,
                SubstrateKind::Entity,
                "concept",
                "local",
                "Beta",
                "Second concept",
            ),
            document(
                seeded.other_ns_entity,
                SubstrateKind::Entity,
                "concept",
                "other",
                "Foreign Alpha",
                "Other namespace concept",
            ),
            document(
                seeded.note_a,
                SubstrateKind::Note,
                "observation",
                "local",
                "Alpha note",
                "Observed on Alpha",
            ),
        ])
        .await
        .expect("index the seeded rows");
    assert_eq!(summary.affected, 4, "{summary:?}");
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn read_only_binding_serves_search_from_the_project_text_index() {
    let Some(url) = live_url("read_only_binding_serves_search_from_the_project_text_index") else {
        return;
    };

    run_in_schema(url, "ro_search", true, |url, schema| async move {
        let seeded = seed_postgres(&url, &schema).await;
        seed_text(&url, &schema, &seeded).await;

        let data = tempfile::tempdir().expect("data directory");
        let base = runtime_under(data.path());
        let own = base.backend();
        let bound = base
            .bind_postgres_project(
                &["kg"],
                PostgresProject::new(url.clone(), schema.clone(), OpenMode::ReadOnly),
            )
            .await
            .expect("bind read-only Postgres project");
        let registry = registry_over(&bound);
        let readers_before = own.pool().reader_acquisition_snapshot();
        let writers_before = own.pool().writer_acquisition_snapshot();

        // An entity search answers from the project's entity corpus: the matching entity of the
        // caller's namespace, never the note that also matches, nor the other namespace's entity.
        let entities = registry
            .dispatch("search", json!({"query": "Alpha", "kind": "entity"}))
            .await
            .expect("entity search");
        let entity_ids: Vec<&Value> = entities
            .as_array()
            .expect("entity search returns an array")
            .iter()
            .map(|hit| &hit["id"])
            .collect();
        assert_eq!(entity_ids, [&json!(seeded.entity_a)], "{entities}");
        assert_eq!(entities[0]["name"], "Alpha");
        assert_eq!(entities[0]["kind"], "concept");

        // A note search answers from the note corpus alone.
        let notes = registry
            .dispatch("search", json!({"query": "Alpha", "kind": "note"}))
            .await
            .expect("note search");
        let note_ids: Vec<&Value> = notes
            .as_array()
            .expect("note search returns an array")
            .iter()
            .map(|hit| &hit["id"])
            .collect();
        assert_eq!(note_ids, [&json!(seeded.note_a)], "{notes}");

        // A query nothing in the project matches finds nothing.
        let none = registry
            .dispatch("search", json!({"query": "Gamma", "kind": "entity"}))
            .await
            .expect("search with no match");
        assert_eq!(none, json!([]));

        // Each corpus reads and deletes only its own substrate's documents: through the note
        // corpus the entity's document is absent and deleting it removes nothing.
        let token = bound.authorize(Namespace::local()).expect("local token");
        let entity_text = bound.text(&token).expect("entity corpus");
        let note_text = bound.text_for_notes(&token).expect("note corpus");
        assert!(note_text
            .get_document("local", seeded.entity_a)
            .await
            .expect("note corpus get")
            .is_none());
        assert!(!note_text
            .delete_document("local", seeded.entity_a)
            .await
            .expect("note corpus delete"));
        assert!(entity_text
            .get_document("local", seeded.entity_a)
            .await
            .expect("entity corpus get")
            .is_some());

        assert_eq!(
            own.pool().reader_acquisition_snapshot(),
            readers_before,
            "a bound search must not touch the own SQLite reader pool"
        );
        assert_eq!(
            own.pool().writer_acquisition_snapshot(),
            writers_before,
            "a bound search must not touch the own SQLite writer pool"
        );
        assert!(
            entries_under(data.path()).is_empty(),
            "bound runtime created files: {:?}",
            entries_under(data.path())
        );
    })
    .await;
}

fn summarize_outcome(result: &Result<Value, RuntimeError>) -> Result<&Value, String> {
    match result {
        Ok(value) => Ok(value),
        Err(RuntimeError::NotFound(_)) => Err("NotFound".into()),
        Err(RuntimeError::PermissionDenied { .. }) => Err("PermissionDenied".into()),
        Err(other) => Err(format!("{other:?}")),
    }
}

#[tokio::test]
async fn read_only_binding_matches_sqlite_on_cross_namespace_get() {
    let Some(url) = live_url("read_only_binding_matches_sqlite_on_cross_namespace_get") else {
        return;
    };

    run_in_schema(url, "ns_parity", true, |url, schema| async move {
        let seeded = seed_postgres(&url, &schema).await;

        let pg_data = tempfile::tempdir().expect("pg data directory");
        let bound = runtime_under(pg_data.path())
            .bind_postgres_project(
                &["kg"],
                PostgresProject::new(url.clone(), schema.clone(), OpenMode::ReadOnly),
            )
            .await
            .expect("bind read-only Postgres project");
        let pg_registry = registry_over(&bound);
        let pg_local_token = bound.authorize(Namespace::local()).expect("pg local token");
        assert_eq!(pg_local_token.visible_namespaces(), &[Namespace::local()]);

        let sqlite_data = tempfile::tempdir().expect("sqlite data directory");
        let sqlite = runtime_under(sqlite_data.path());
        seed_sqlite(&sqlite, &seeded).await;
        let sqlite_registry = registry_over(&sqlite);
        let sqlite_local_token = sqlite
            .authorize(Namespace::local())
            .expect("sqlite local token");
        assert_eq!(
            sqlite_local_token.visible_namespaces(),
            &[Namespace::local()]
        );

        let args = json!({"id": seeded.other_ns_entity});
        let pg_outcome = pg_registry
            .dispatch_in_scope("get", args.clone(), &pg_local_token)
            .await;
        let sqlite_outcome = sqlite_registry
            .dispatch_in_scope("get", args, &sqlite_local_token)
            .await;

        let pg_summary = summarize_outcome(&pg_outcome);
        let sqlite_summary = summarize_outcome(&sqlite_outcome);
        assert_eq!(
            pg_summary, sqlite_summary,
            "Postgres and SQLite disagreed on cross-namespace get:\npg={pg_outcome:?}\nsqlite={sqlite_outcome:?}"
        );
        eprintln!("cross-namespace get parity outcome: {pg_summary:?}");

        assert!(
            entries_under(pg_data.path()).is_empty(),
            "bound runtime created files: {:?}",
            entries_under(pg_data.path())
        );
    })
    .await;
}

#[tokio::test]
async fn read_write_binding_migrates_fresh_schema_and_serves_reads() {
    let Some(url) = live_url("read_write_binding_migrates_fresh_schema_and_serves_reads") else {
        return;
    };

    run_in_schema(url, "rw_migrate", false, |url, schema| async move {
        // Confirm the fresh schema holds no migration before binding read-write.
        match PostgresStore::open(&url, &schema, OpenMode::ReadOnly).await {
            Err(StorageError::Conflict { operation, .. }) => {
                assert_eq!(operation, "postgres_schema_version");
            }
            other => panic!("expected schema version refusal on fresh schema, got {other:?}"),
        }

        let data = tempfile::tempdir().expect("data directory");
        let bound = runtime_under(data.path())
            .bind_postgres_project(
                &["kg"],
                PostgresProject::new(url.clone(), schema.clone(), OpenMode::ReadWrite),
            )
            .await
            .expect("bind read-write Postgres project on fresh schema");
        assert!(!bound.is_read_only());

        // Core migrations were applied and recorded in the ledger.
        let mut inspector = PostgresStore::open(&url, &schema, OpenMode::ReadOnly)
            .await
            .expect("open migrated schema read-only");
        let applied = inspector.applied_migrations().await.expect("ledger");
        let expected: Vec<(i64, String)> = MIGRATIONS
            .iter()
            .map(|migration| (migration.version, migration.checksum()))
            .collect();
        assert!(!applied.is_empty());
        assert_eq!(applied, expected);
        drop(inspector);

        // Seed rows and verify get serves them through the read-write bound runtime.
        let seeded = seed_postgres(&url, &schema).await;
        let registry = registry_over(&bound);

        let entity = registry
            .dispatch("get", json!({"id": seeded.entity_a}))
            .await
            .expect("get entity on rw binding");
        assert_eq!(entity["id"], json!(seeded.entity_a));
        assert_eq!(entity["name"], "Alpha");
        assert_eq!(entity["kind"], "concept");

        let note = registry
            .dispatch("get", json!({"id": seeded.note_a}))
            .await
            .expect("get note on rw binding");
        assert_eq!(note["id"], json!(seeded.note_a));
        assert_eq!(note["name"], "Alpha note");
        assert_eq!(note["kind"], "observation");

        let edge = registry
            .dispatch("get", json!({"id": seeded.edge_ab}))
            .await
            .expect("get edge on rw binding");
        assert_eq!(edge["id"], json!(seeded.edge_ab));
        assert_eq!(edge["relation"], "extends");

        let prefix = &seeded.entity_a.to_string()[..8];
        let by_prefix = registry
            .dispatch("get", json!({"id": prefix}))
            .await
            .expect("get by prefix on rw binding");
        assert_eq!(by_prefix["id"], json!(seeded.entity_a));
        assert_eq!(by_prefix["name"], "Alpha");

        assert!(
            entries_under(data.path()).is_empty(),
            "bound runtime created files: {:?}",
            entries_under(data.path())
        );
    })
    .await;
}

/// On a read-write binding `link` writes the edge and its event to the project and opens no
/// local file. `create`, `update`, `delete` and `apply_changeset` are not served on a Postgres
/// backend and refuse by name, leaving the project as it was.
#[tokio::test]
async fn read_write_binding_serves_link_without_local_files() {
    let Some(url) = live_url("read_write_binding_serves_link_without_local_files") else {
        return;
    };

    run_in_schema(url, "rw_link", false, |url, schema| async move {
        let data = tempfile::tempdir().expect("data directory");
        let base = runtime_under(data.path());
        let own = base.backend();
        let bound = base
            .bind_postgres_project(
                &["kg"],
                PostgresProject::new(url.clone(), schema.clone(), OpenMode::ReadWrite),
            )
            .await
            .expect("bind read-write Postgres project");
        let seeded = seed_postgres(&url, &schema).await;
        let registry = registry_over(&bound);
        let readers_before = own.pool().reader_acquisition_snapshot();
        let writers_before = own.pool().writer_acquisition_snapshot();

        let edge = registry
            .dispatch(
                "link",
                json!({"source_id": seeded.note_a, "target_id": seeded.entity_b, "relation": "annotates"}),
            )
            .await
            .expect("link");
        let edge_id = edge["id"].clone();
        let fetched = registry
            .dispatch("get", json!({"id": edge_id}))
            .await
            .expect("get the new edge");
        assert_eq!(fetched["relation"], "annotates");
        assert_eq!(fetched["source_id"], json!(seeded.note_a));
        assert_eq!(fetched["target_id"], json!(seeded.entity_b));

        let mut delta = serde_json::to_string(&khive_changeset::Envelope::new(
            "producer",
            "family",
            khive_types::Timestamp::from_secs(1),
        ))
        .expect("envelope");
        delta.push('\n');
        delta.push_str(
            &json!({"op": "create", "id": Uuid::new_v4(), "namespace": "local",
                "target": {"kind": "entity", "entity_kind": "concept", "name": "Changeset"}})
            .to_string(),
        );
        delta.push('\n');
        for (refused_verb, args) in [
            ("create", json!({"kind": "concept", "name": "Gamma"})),
            (
                "update",
                json!({"id": seeded.entity_a, "description": "renamed"}),
            ),
            ("delete", json!({"id": seeded.edge_ab})),
            ("apply_changeset", json!({"delta": delta})),
        ] {
            let refused = registry.dispatch(refused_verb, args).await;
            assert!(
                matches!(
                    &refused,
                    Err(RuntimeError::BackendUnserved { backend, verb })
                    if backend == "postgres" && verb == refused_verb
                ),
                "expected BackendUnserved for {refused_verb}, got {refused:?}"
            );
        }

        // The link is in the project with its event; the refused verbs changed nothing.
        let token = bound.authorize(Namespace::local()).expect("local token");
        let entities = bound.entities(&token).expect("bound entities");
        let alpha = entities
            .get_entity(seeded.entity_a)
            .await
            .expect("read alpha")
            .expect("alpha in the project");
        assert_eq!(alpha.description.as_deref(), Some("First concept"));
        let seeded_edge = registry
            .dispatch("get", json!({"id": seeded.edge_ab}))
            .await
            .expect("the seeded edge is still live");
        assert_eq!(seeded_edge["relation"], "extends");
        let edge_uuid: Uuid = serde_json::from_value(edge_id).expect("edge id");
        let link_events = bound
            .events(&token)
            .expect("bound events")
            .query_events(
                khive_storage::EventFilter {
                    target_id: Some(edge_uuid),
                    kinds: vec![khive_types::EventKind::LinkCreated],
                    ..khive_storage::EventFilter::default()
                },
                khive_storage::PageRequest {
                    offset: 0,
                    limit: 10,
                },
            )
            .await
            .expect("read link events");
        assert_eq!(link_events.items.len(), 1, "one link event in the project");

        assert_eq!(
            own.pool().reader_acquisition_snapshot(),
            readers_before,
            "a bound link must not touch the own SQLite reader pool"
        );
        assert_eq!(
            own.pool().writer_acquisition_snapshot(),
            writers_before,
            "a bound link must not touch the own SQLite writer pool"
        );
        assert!(
            entries_under(data.path()).is_empty(),
            "bound runtime created files: {:?}",
            entries_under(data.path())
        );
    })
    .await;
}

/// `link` to an endpoint in a namespace the caller cannot see gives the same outcome on a
/// read-write Postgres binding as on SQLite, and a link between visible endpoints succeeds on both.
#[tokio::test]
async fn read_write_binding_matches_sqlite_on_cross_namespace_link() {
    let Some(url) = live_url("read_write_binding_matches_sqlite_on_cross_namespace_link") else {
        return;
    };

    run_in_schema(url, "ns_link", false, |url, schema| async move {
        let pg_data = tempfile::tempdir().expect("pg data directory");
        let bound = runtime_under(pg_data.path())
            .bind_postgres_project(
                &["kg"],
                PostgresProject::new(url.clone(), schema.clone(), OpenMode::ReadWrite),
            )
            .await
            .expect("bind read-write Postgres project");
        let seeded = seed_postgres(&url, &schema).await;
        let pg_registry = registry_over(&bound);
        let pg_token = bound.authorize(Namespace::local()).expect("pg local token");
        assert_eq!(pg_token.visible_namespaces(), &[Namespace::local()]);

        let sqlite_data = tempfile::tempdir().expect("sqlite data directory");
        let sqlite = runtime_under(sqlite_data.path());
        seed_sqlite(&sqlite, &seeded).await;
        let sqlite_registry = registry_over(&sqlite);
        let sqlite_token = sqlite
            .authorize(Namespace::local())
            .expect("sqlite local token");
        assert_eq!(sqlite_token.visible_namespaces(), &[Namespace::local()]);

        let visible =
            json!({"source_id": seeded.note_a, "target_id": seeded.entity_b, "relation": "annotates"});
        let hidden = json!({"source_id": seeded.entity_a, "target_id": seeded.other_ns_entity, "relation": "extends"});
        for (label, args) in [("visible", visible), ("hidden", hidden)] {
            let pg_outcome = pg_registry
                .dispatch_in_scope("link", args.clone(), &pg_token)
                .await;
            let sqlite_outcome = sqlite_registry
                .dispatch_in_scope("link", args, &sqlite_token)
                .await;
            let pg_summary = summarize_outcome(&pg_outcome).map(|_| ());
            let sqlite_summary = summarize_outcome(&sqlite_outcome).map(|_| ());
            assert_eq!(
                pg_summary, sqlite_summary,
                "Postgres and SQLite disagreed on the {label} link:\npg={pg_outcome:?}\nsqlite={sqlite_outcome:?}"
            );
            if label == "visible" {
                assert!(pg_summary.is_ok(), "the visible link failed: {pg_outcome:?}");
            }
            eprintln!("{label} link parity outcome: {pg_summary:?}");
        }

        assert!(
            entries_under(pg_data.path()).is_empty(),
            "bound runtime created files: {:?}",
            entries_under(pg_data.path())
        );
    })
    .await;
}

/// A read-write bind waits out a claim whose holder stopped renewing it, then holds the claim
/// under this process's `hostname:pid` label; a read-only bind takes no claim and opens beside it.
#[tokio::test]
async fn read_write_binding_waits_out_a_stopped_holders_claim() {
    let Some(url) = live_url("read_write_binding_waits_out_a_stopped_holders_claim") else {
        return;
    };

    run_in_schema(url, "rw_claim_wait", true, |url, schema| async move {
        // A holder that takes the claim with a short lease and stops without renewing or
        // releasing it, as a process that crashed would.
        let stopped = PostgresStores::new(
            PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
                .await
                .expect("open the stopped holder"),
        );
        stopped
            .take_writer_claim(&schema, "stopped-host:1", Duration::from_secs(2))
            .await
            .expect("the stopped holder takes the claim");
        drop(stopped);

        let data = tempfile::tempdir().expect("data directory");
        let started = Instant::now();
        let bound = runtime_under(data.path())
            .bind_postgres_project(
                &["kg"],
                PostgresProject::new(url.clone(), schema.clone(), OpenMode::ReadWrite),
            )
            .await
            .expect("the bind takes the claim once the stopped holder's lease runs out");
        let waited = started.elapsed();
        assert!(
            waited >= Duration::from_secs(1) && waited < Duration::from_secs(30),
            "the bind waited {waited:?} on a 2 s lease"
        );
        assert!(!bound.is_read_only());

        // The claim is the bind's now, under this process's label.
        let contender = PostgresStores::new(
            PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
                .await
                .expect("open a contender"),
        );
        match contender
            .take_writer_claim(&schema, "contender:2", Duration::from_secs(10))
            .await
        {
            Err(StorageError::Conflict {
                operation, message, ..
            }) => {
                assert_eq!(operation, "take_writer_claim");
                assert!(
                    message.contains(&format!(":{}'", std::process::id())),
                    "the claim names this process: {message}"
                );
            }
            other => panic!("expected the bind's claim to refuse the contender, got {other:?}"),
        }
        drop(contender);

        let reader = runtime_under(data.path())
            .bind_postgres_project(
                &["kg"],
                PostgresProject::new(url.clone(), schema.clone(), OpenMode::ReadOnly),
            )
            .await
            .expect("a read-only bind opens beside the writer");
        assert!(reader.is_read_only());
        drop(reader);
        drop(bound);

        assert!(
            entries_under(data.path()).is_empty(),
            "bound runtime created files: {:?}",
            entries_under(data.path())
        );
    })
    .await;
}

// One transaction for a bound `link` (ADR-228 Amendment 6).

fn link_args(source: Uuid, target: Uuid, relation: &str) -> Value {
    json!({"source_id": source, "target_id": target, "relation": relation})
}

async fn bind_read_write(
    url: &PostgresUrl,
    schema: &str,
    data: &Path,
) -> (KhiveRuntime, VerbRegistry) {
    let bound = runtime_under(data)
        .bind_postgres_project(
            &["kg"],
            PostgresProject::new(url.clone(), schema.to_owned(), OpenMode::ReadWrite),
        )
        .await
        .expect("bind read-write Postgres project");
    let registry = registry_over(&bound);
    (bound, registry)
}

/// Run `statements` in one committed transaction on a connection of their own.
async fn run_setup_sql(url: &PostgresUrl, schema: &str, statements: &str) {
    let mut admin = PostgresStore::open(url, schema, OpenMode::ReadWrite)
        .await
        .expect("open read-write store for setup");
    let transaction = admin
        .write_transaction("test_setup")
        .await
        .expect("setup tx");
    transaction
        .batch_execute(statements)
        .await
        .expect("setup statements");
    transaction.commit().await.expect("commit setup");
}

/// The rows in `local` with this natural key, read on a fresh connection: `(id, weight, deleted)`.
async fn edges_with_key(
    url: &PostgresUrl,
    schema: &str,
    source: Uuid,
    target: Uuid,
    relation: &str,
) -> Vec<(String, f64, bool)> {
    let mut store = PostgresStore::open(url, schema, OpenMode::ReadOnly)
        .await
        .expect("open read-only for edges");
    let query = format!(
        "SELECT id, weight, deleted_at IS NOT NULL FROM \"{schema}\".graph_edges \
         WHERE namespace = 'local' AND source_id = '{source}' AND target_id = '{target}' \
         AND relation = '{relation}' ORDER BY id"
    );
    let transaction = store.read_transaction().await.expect("edges read tx");
    let rows = transaction
        .query_typed(&query, &[])
        .await
        .expect("edges query");
    let edges = rows
        .into_iter()
        .map(|row| (row.get(0), row.get(1), row.get(2)))
        .collect();
    transaction.commit().await.expect("commit edges read");
    edges
}

/// The link events of edges from `source` to `target`, read on a fresh connection in write
/// order: `(kind, mutation, carries a preimage)`.
async fn link_events_between(
    url: &PostgresUrl,
    schema: &str,
    source: Uuid,
    target: Uuid,
) -> Vec<(String, String, bool)> {
    let mut store = PostgresStore::open(url, schema, OpenMode::ReadOnly)
        .await
        .expect("open read-only for events");
    let query = format!(
        "SELECT kind, COALESCE((payload::jsonb)->>'mutation', ''), \
         COALESCE(jsonb_typeof((payload::jsonb)->'previous') = 'object', false) \
         FROM \"{schema}\".events \
         WHERE kind IN ('link_created', 'edge_updated') \
         AND (payload::jsonb)->>'source_id' = '{source}' \
         AND (payload::jsonb)->>'target_id' = '{target}' \
         ORDER BY created_at, id"
    );
    let transaction = store.read_transaction().await.expect("events read tx");
    let rows = transaction
        .query_typed(&query, &[])
        .await
        .expect("events query");
    let events = rows
        .into_iter()
        .map(|row| (row.get(0), row.get(1), row.get(2)))
        .collect();
    transaction.commit().await.expect("commit events read");
    events
}

fn created_event() -> Vec<(String, String, bool)> {
    vec![("link_created".to_owned(), "created".to_owned(), false)]
}

/// Whether `error` is, or is caused by, `StorageError::WriteOutcomeUnknown`.
fn outcome_unknown(error: &RuntimeError) -> bool {
    let mut current: Option<&(dyn std::error::Error + 'static)> = Some(error);
    while let Some(cause) = current {
        if matches!(
            cause.downcast_ref::<StorageError>(),
            Some(StorageError::WriteOutcomeUnknown { .. })
        ) {
            return true;
        }
        current = cause.source();
    }
    false
}

/// On a read-write binding a create, a live replacement and a resurrection each commit one edge
/// and one event of the matching kind, with the disposition and the preimage. A tombstone without
/// `resurrect` and a missing endpoint change nothing and write no event.
#[tokio::test]
async fn bound_link_commits_one_edge_and_one_event_per_write() {
    let Some(url) = live_url("bound_link_commits_one_edge_and_one_event_per_write") else {
        return;
    };

    run_in_schema(url, "link_unit", false, |url, schema| async move {
        let data = tempfile::tempdir().expect("data directory");
        let (_bound, registry) = bind_read_write(&url, &schema, data.path()).await;
        let seeded = seed_postgres(&url, &schema).await;
        let (note_b, tombstoned) = (Uuid::new_v4(), Uuid::new_v4());
        let (entity_a, ts) = (seeded.entity_a, seeded.created_at_micros);
        run_setup_sql(
            &url,
            &schema,
            &format!(
                "INSERT INTO \"{schema}\".notes \
                   (id, namespace, kind, status, name, content, key, created_at, updated_at) \
                 VALUES ('{note_b}', 'local', 'observation', 'active', 'Beta note', \
                   'Observed on Beta', 'beta-note', {ts}, {ts}); \
                 INSERT INTO \"{schema}\".graph_edges \
                   (namespace, id, source_id, target_id, relation, weight, created_at, updated_at, \
                    deleted_at) \
                 VALUES ('local', '{tombstoned}', '{note_b}', '{entity_a}', 'annotates', 1.0, \
                   {ts}, {ts}, {ts});"
            ),
        )
        .await;

        // A create.
        registry
            .dispatch(
                "link",
                link_args(seeded.note_a, seeded.entity_b, "annotates"),
            )
            .await
            .expect("create link");
        let created =
            edges_with_key(&url, &schema, seeded.note_a, seeded.entity_b, "annotates").await;
        assert_eq!(created.len(), 1, "one edge for the create: {created:?}");
        assert!(!created[0].2, "the created edge is live");
        assert_eq!(
            link_events_between(&url, &schema, seeded.note_a, seeded.entity_b).await,
            created_event()
        );

        // A live replacement.
        let mut replace = link_args(seeded.entity_a, seeded.entity_b, "extends");
        replace["weight"] = json!(0.5);
        registry
            .dispatch("link", replace)
            .await
            .expect("replace link");
        let replaced =
            edges_with_key(&url, &schema, seeded.entity_a, seeded.entity_b, "extends").await;
        assert_eq!(
            replaced.len(),
            1,
            "one edge after the replacement: {replaced:?}"
        );
        assert_eq!(replaced[0].1, 0.5, "the replacement wrote its weight");
        assert!(!replaced[0].2, "the replaced edge is live");
        assert_eq!(
            link_events_between(&url, &schema, seeded.entity_a, seeded.entity_b).await,
            vec![("edge_updated".to_owned(), "updated".to_owned(), true)]
        );

        // A tombstone without `resurrect` is refused and left as it was.
        let refused = registry
            .dispatch("link", link_args(note_b, entity_a, "annotates"))
            .await;
        assert!(
            refused.is_err(),
            "a tombstone without resurrect must refuse: {refused:?}"
        );
        assert_eq!(
            edges_with_key(&url, &schema, note_b, entity_a, "annotates").await,
            vec![(tombstoned.to_string(), 1.0, true)]
        );
        assert!(link_events_between(&url, &schema, note_b, entity_a)
            .await
            .is_empty());

        // With `resurrect` the row comes back live, with its preimage.
        let mut resurrect = link_args(note_b, entity_a, "annotates");
        resurrect["resurrect"] = json!(true);
        registry
            .dispatch("link", resurrect)
            .await
            .expect("resurrect link");
        let restored = edges_with_key(&url, &schema, note_b, entity_a, "annotates").await;
        assert_eq!(
            restored.len(),
            1,
            "one edge after the resurrection: {restored:?}"
        );
        assert!(!restored[0].2, "the resurrected edge is live");
        assert_eq!(
            link_events_between(&url, &schema, note_b, entity_a).await,
            vec![("edge_updated".to_owned(), "resurrected".to_owned(), true)]
        );

        // A missing endpoint changes nothing and writes no event.
        let absent = Uuid::new_v4();
        let missing = registry
            .dispatch("link", link_args(seeded.note_a, absent, "annotates"))
            .await;
        assert!(
            missing.is_err(),
            "a missing endpoint must refuse: {missing:?}"
        );
        assert!(
            edges_with_key(&url, &schema, seeded.note_a, absent, "annotates")
                .await
                .is_empty()
        );
        assert!(link_events_between(&url, &schema, seeded.note_a, absent)
            .await
            .is_empty());
    })
    .await;
}

/// When the event append fails the edge does not survive it: a create leaves no row and a
/// replacement leaves the prior row, both read on a fresh connection. With the fault removed
/// the same link commits.
#[tokio::test]
async fn bound_link_rolls_the_edge_back_when_its_event_append_fails() {
    let Some(url) = live_url("bound_link_rolls_the_edge_back_when_its_event_append_fails") else {
        return;
    };

    run_in_schema(url, "link_append_fault", false, |url, schema| async move {
        let data = tempfile::tempdir().expect("data directory");
        let (_bound, registry) = bind_read_write(&url, &schema, data.path()).await;
        let seeded = seed_postgres(&url, &schema).await;
        run_setup_sql(
            &url,
            &schema,
            &format!(
                "CREATE FUNCTION \"{schema}\".refuse_link_event() RETURNS trigger \
                 LANGUAGE plpgsql AS $$ BEGIN \
                   IF NEW.kind IN ('link_created', 'edge_updated') THEN \
                     RAISE EXCEPTION 'injected event append failure'; \
                   END IF; \
                   RETURN NEW; \
                 END $$; \
                 CREATE TRIGGER refuse_link_event BEFORE INSERT ON \"{schema}\".events \
                 FOR EACH ROW EXECUTE FUNCTION \"{schema}\".refuse_link_event();"
            ),
        )
        .await;

        let create = registry
            .dispatch(
                "link",
                link_args(seeded.note_a, seeded.entity_b, "annotates"),
            )
            .await;
        assert!(
            create.is_err(),
            "the create must fail with its append: {create:?}"
        );
        assert!(
            edges_with_key(&url, &schema, seeded.note_a, seeded.entity_b, "annotates")
                .await
                .is_empty(),
            "no edge row survives a failed append"
        );

        let mut replace = link_args(seeded.entity_a, seeded.entity_b, "extends");
        replace["weight"] = json!(0.5);
        let replaced = registry.dispatch("link", replace).await;
        assert!(
            replaced.is_err(),
            "the replacement must fail with its append: {replaced:?}"
        );
        assert_eq!(
            edges_with_key(&url, &schema, seeded.entity_a, seeded.entity_b, "extends").await,
            vec![(seeded.edge_ab.to_string(), 0.9, false)],
            "a failed replacement keeps the prior row"
        );
        assert!(
            link_events_between(&url, &schema, seeded.note_a, seeded.entity_b)
                .await
                .is_empty()
        );
        assert!(
            link_events_between(&url, &schema, seeded.entity_a, seeded.entity_b)
                .await
                .is_empty()
        );

        run_setup_sql(
            &url,
            &schema,
            &format!("DROP TRIGGER refuse_link_event ON \"{schema}\".events;"),
        )
        .await;
        registry
            .dispatch(
                "link",
                link_args(seeded.note_a, seeded.entity_b, "annotates"),
            )
            .await
            .expect("the same link commits once the fault is gone");
        assert_eq!(
            edges_with_key(&url, &schema, seeded.note_a, seeded.entity_b, "annotates")
                .await
                .len(),
            1
        );
        assert_eq!(
            link_events_between(&url, &schema, seeded.note_a, seeded.entity_b).await,
            created_event()
        );
    })
    .await;
}

/// A `COMMIT` the server refuses is a confirmed rollback: the call fails with that refusal, not an
/// unknown outcome, and neither the edge nor its event is there.
#[tokio::test]
async fn bound_link_leaves_nothing_when_the_server_refuses_its_commit() {
    let Some(url) = live_url("bound_link_leaves_nothing_when_the_server_refuses_its_commit") else {
        return;
    };

    run_in_schema(url, "link_commit_refused", false, |url, schema| async move {
        let data = tempfile::tempdir().expect("data directory");
        let (_bound, registry) = bind_read_write(&url, &schema, data.path()).await;
        let seeded = seed_postgres(&url, &schema).await;
        run_setup_sql(
            &url,
            &schema,
            &format!(
                "CREATE FUNCTION \"{schema}\".refuse_at_commit() RETURNS trigger \
                 LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'injected commit refusal'; END $$; \
                 CREATE CONSTRAINT TRIGGER refuse_at_commit AFTER INSERT ON \"{schema}\".graph_edges \
                 DEFERRABLE INITIALLY DEFERRED FOR EACH ROW \
                 EXECUTE FUNCTION \"{schema}\".refuse_at_commit();"
            ),
        )
        .await;

        let refused = registry
            .dispatch(
                "link",
                link_args(seeded.note_a, seeded.entity_b, "annotates"),
            )
            .await;
        match &refused {
            Err(error) => assert!(
                !outcome_unknown(error),
                "a COMMIT the server answers with ERROR is a confirmed rollback, got {error:?}"
            ),
            Ok(value) => panic!("the refused COMMIT must fail the link, got {value}"),
        }
        assert!(
            edges_with_key(&url, &schema, seeded.note_a, seeded.entity_b, "annotates")
                .await
                .is_empty()
        );
        assert!(link_events_between(&url, &schema, seeded.note_a, seeded.entity_b)
            .await
            .is_empty());

        run_setup_sql(
            &url,
            &schema,
            &format!("DROP TRIGGER refuse_at_commit ON \"{schema}\".graph_edges;"),
        )
        .await;
        registry
            .dispatch(
                "link",
                link_args(seeded.note_a, seeded.entity_b, "annotates"),
            )
            .await
            .expect("the same link commits once the refusal is gone");
        assert_eq!(
            link_events_between(&url, &schema, seeded.note_a, seeded.entity_b).await,
            created_event()
        );
    })
    .await;
}

/// A read-only binding and a binding whose writer claim is gone refuse `link` and write nothing.
#[tokio::test]
async fn bound_link_refuses_on_a_read_only_binding_and_a_lost_claim() {
    let Some(url) = live_url("bound_link_refuses_on_a_read_only_binding_and_a_lost_claim") else {
        return;
    };

    run_in_schema(url, "link_refusals", false, |url, schema| async move {
        let data = tempfile::tempdir().expect("data directory");
        let (_bound, registry) = bind_read_write(&url, &schema, data.path()).await;
        let seeded = seed_postgres(&url, &schema).await;
        let reader = runtime_under(data.path())
            .bind_postgres_project(
                &["kg"],
                PostgresProject::new(url.clone(), schema.clone(), OpenMode::ReadOnly),
            )
            .await
            .expect("bind read-only Postgres project");
        let read_only = registry_over(&reader);
        let refused = read_only
            .dispatch(
                "link",
                link_args(seeded.note_a, seeded.entity_b, "annotates"),
            )
            .await;
        assert!(
            refused.is_err(),
            "a read-only binding must refuse link: {refused:?}"
        );

        run_setup_sql(
            &url,
            &schema,
            &format!("DELETE FROM \"{schema}\".khive_writer_claim;"),
        )
        .await;
        for attempt in ["first", "second"] {
            let refused = registry
                .dispatch(
                    "link",
                    link_args(seeded.note_a, seeded.entity_b, "annotates"),
                )
                .await;
            assert!(
                refused.is_err(),
                "the {attempt} link after the claim is gone must refuse: {refused:?}"
            );
        }
        assert!(
            edges_with_key(&url, &schema, seeded.note_a, seeded.entity_b, "annotates")
                .await
                .is_empty()
        );
        assert!(
            link_events_between(&url, &schema, seeded.note_a, seeded.entity_b)
                .await
                .is_empty()
        );
    })
    .await;
}

/// A second tenant in the same database, holding the same record ids in its own schema, sees
/// nothing of the links written in the first.
#[tokio::test]
async fn bound_link_writes_only_its_own_tenant() {
    let Some(url) = live_url("bound_link_writes_only_its_own_tenant") else {
        return;
    };

    run_in_schema(url, "link_tenant_a", false, |url, schema| async move {
        let data = tempfile::tempdir().expect("data directory");
        let (_bound, registry) = bind_read_write(&url, &schema, data.path()).await;
        let seeded = seed_postgres(&url, &schema).await;
        let other_schema = fresh_schema("link_tenant_b");
        let mut other = PostgresStore::open(&url, &other_schema, OpenMode::ReadWrite)
            .await
            .expect("open and migrate the second tenant");
        seed_rows(&url, &other_schema, &seeded).await;

        registry
            .dispatch(
                "link",
                link_args(seeded.note_a, seeded.entity_b, "annotates"),
            )
            .await
            .expect("link in the first tenant");
        let mut replace = link_args(seeded.entity_a, seeded.entity_b, "extends");
        replace["weight"] = json!(0.5);
        registry
            .dispatch("link", replace)
            .await
            .expect("replace in the first tenant");

        let own = link_events_between(&url, &schema, seeded.note_a, seeded.entity_b).await;
        let their_new = edges_with_key(
            &url,
            &other_schema,
            seeded.note_a,
            seeded.entity_b,
            "annotates",
        )
        .await;
        let their_seeded = edges_with_key(
            &url,
            &other_schema,
            seeded.entity_a,
            seeded.entity_b,
            "extends",
        )
        .await;
        let mut their_events =
            link_events_between(&url, &other_schema, seeded.note_a, seeded.entity_b).await;
        their_events.extend(
            link_events_between(&url, &other_schema, seeded.entity_a, seeded.entity_b).await,
        );
        drop_schema(&mut other).await;

        assert_eq!(
            own,
            created_event(),
            "the first tenant holds its link event"
        );
        assert!(
            their_new.is_empty(),
            "the second tenant gained an edge: {their_new:?}"
        );
        assert_eq!(
            their_seeded,
            vec![(seeded.edge_ab.to_string(), 0.9, false)],
            "the second tenant's edge changed"
        );
        assert!(
            their_events.is_empty(),
            "the second tenant gained events: {their_events:?}"
        );
    })
    .await;
}

/// Where a relay cuts the `COMMIT` it is armed for.
#[derive(Clone, Copy, Debug)]
enum CommitCut {
    /// The `COMMIT` reaches the server, which commits; its reply never reaches the client.
    AfterTheServerCommits,
    /// The `COMMIT` never reaches the server, which rolls back when the connection closes.
    BeforeTheServerSeesIt,
    /// The `COMMIT` reaches the server, which commits; the client gets a `FATAL` reply in place of
    /// the server's, as when the backend is terminated after its commit record is durable.
    FatalAfterTheServerCommits,
}

/// The simple-query message `batch_execute("COMMIT")` sends.
const COMMIT_QUERY: &[u8] = b"Q\0\0\0\x0bCOMMIT\0";
const INSERT_STATEMENT: &[u8] = b"INSERT INTO";

/// A TCP relay in front of the test server. While armed, it cuts the first `COMMIT` sent on a
/// connection that sent an `INSERT` since arming, then closes that connection with no reply that
/// settles the outcome.
struct CommitCutRelay {
    addr: std::net::SocketAddr,
    armed: Arc<AtomicBool>,
    cuts: Arc<AtomicU32>,
}

impl CommitCutRelay {
    async fn start(host: String, port: u16, cut: CommitCut) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind the relay");
        let addr = listener.local_addr().expect("relay address");
        let armed = Arc::new(AtomicBool::new(false));
        let cuts = Arc::new(AtomicU32::new(0));
        let (relay_armed, relay_cuts) = (Arc::clone(&armed), Arc::clone(&cuts));
        tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                let Ok(server) = TcpStream::connect((host.as_str(), port)).await else {
                    continue;
                };
                tokio::spawn(relay_connection(
                    client,
                    server,
                    cut,
                    Arc::clone(&relay_armed),
                    Arc::clone(&relay_cuts),
                ));
            }
        });
        Self { addr, armed, cuts }
    }
}

/// A `FATAL` error reply with the code an administrator's termination carries.
fn fatal_reply() -> Vec<u8> {
    let mut fields = Vec::new();
    for (tag, value) in [
        (b'S', "FATAL"),
        (b'V', "FATAL"),
        (b'C', "57P01"),
        (b'M', "terminating connection due to administrator command"),
    ] {
        fields.push(tag);
        fields.extend_from_slice(value.as_bytes());
        fields.push(0);
    }
    fields.push(0);
    let length = u32::try_from(fields.len() + 4).expect("reply length");
    let mut reply = vec![b'E'];
    reply.extend_from_slice(&length.to_be_bytes());
    reply.extend_from_slice(&fields);
    reply
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

async fn relay_connection(
    client: TcpStream,
    server: TcpStream,
    cut: CommitCut,
    armed: Arc<AtomicBool>,
    cuts: Arc<AtomicU32>,
) {
    let (mut from_client, mut to_client) = client.into_split();
    let (mut from_server, mut to_server) = server.into_split();
    let cutting = Arc::new(AtomicBool::new(false));
    let replied = Arc::new(AtomicBool::new(false));
    let (pump_cutting, pump_replied) = (Arc::clone(&cutting), Arc::clone(&replied));
    let server_pump = tokio::spawn(async move {
        let mut buffer = vec![0_u8; 16 * 1024];
        loop {
            let read = match from_server.read(&mut buffer).await {
                Ok(0) | Err(_) => return,
                Ok(read) => read,
            };
            if pump_cutting.load(Ordering::SeqCst) {
                // The reply to the cut COMMIT: it never reaches the client. A FATAL cut sends a
                // FATAL reply in its place before the connection closes.
                if matches!(cut, CommitCut::FatalAfterTheServerCommits) {
                    let _ = to_client.write_all(&fatal_reply()).await;
                }
                pump_replied.store(true, Ordering::SeqCst);
                return;
            }
            if to_client.write_all(&buffer[..read]).await.is_err() {
                return;
            }
        }
    });

    let keep = COMMIT_QUERY.len().max(INSERT_STATEMENT.len());
    let mut buffer = vec![0_u8; 16 * 1024];
    let mut tail: Vec<u8> = Vec::new();
    let mut inserted = false;
    loop {
        let read = match from_client.read(&mut buffer).await {
            Ok(0) | Err(_) => break,
            Ok(read) => read,
        };
        let chunk = &buffer[..read];
        let mut window = std::mem::take(&mut tail);
        let carried = window.len();
        window.extend_from_slice(chunk);
        if armed.load(Ordering::SeqCst) {
            inserted |= find(&window, INSERT_STATEMENT).is_some();
            if let (true, Some(at)) = (inserted, find(&window, COMMIT_QUERY)) {
                if armed.swap(false, Ordering::SeqCst) {
                    cuts.fetch_add(1, Ordering::SeqCst);
                    cutting.store(true, Ordering::SeqCst);
                    match cut {
                        CommitCut::AfterTheServerCommits
                        | CommitCut::FatalAfterTheServerCommits => {
                            let _ = to_server.write_all(chunk).await;
                            let deadline = Instant::now() + Duration::from_secs(10);
                            while !replied.load(Ordering::SeqCst) && Instant::now() < deadline {
                                tokio::time::sleep(Duration::from_millis(10)).await;
                            }
                        }
                        CommitCut::BeforeTheServerSeesIt => {
                            let ahead = at.saturating_sub(carried);
                            let _ = to_server.write_all(&chunk[..ahead]).await;
                        }
                    }
                    break;
                }
            }
        }
        if to_server.write_all(chunk).await.is_err() {
            break;
        }
        let start = window.len().saturating_sub(keep);
        tail = window[start..].to_vec();
    }
    server_pump.abort();
    let _ = server_pump.await;
}

/// Bind through a relay that cuts the link's `COMMIT`, then read the project on a fresh
/// connection to the server itself.
async fn link_with_commit_cut(test_name: &str, label: &str, cut: CommitCut) {
    let Some(url) = live_url(test_name) else {
        return;
    };
    if !url
        .params()
        .iter()
        .any(|(key, value)| key == "sslmode" && value == "disable")
    {
        eprintln!(
            "skipping {test_name}: the relay reads the wire protocol and needs sslmode=disable"
        );
        return;
    }
    let text = std::env::var("KHIVE_TEST_POSTGRES_URL").expect("the URL live_url read");
    let (host, port) = (url.host().to_owned(), url.port());
    let authority = format!("@{host}:{port}");
    assert!(
        text.contains(&authority),
        "the relay rewrites a URL of the form user@host:port"
    );
    let relay = CommitCutRelay::start(host, port, cut).await;
    let relayed = PostgresUrl::parse(&text.replacen(&authority, &format!("@{}", relay.addr), 1))
        .expect("relay URL");

    run_in_schema(url, label, false, move |url, schema| async move {
        let data = tempfile::tempdir().expect("data directory");
        let (_bound, registry) = bind_read_write(&relayed, &schema, data.path()).await;
        let seeded = seed_postgres(&url, &schema).await;

        relay.armed.store(true, Ordering::SeqCst);
        let outcome = registry
            .dispatch(
                "link",
                link_args(seeded.note_a, seeded.entity_b, "annotates"),
            )
            .await;
        assert_eq!(
            relay.cuts.load(Ordering::SeqCst),
            1,
            "the relay cut one COMMIT"
        );
        match &outcome {
            Err(error) => assert!(
                outcome_unknown(error),
                "a COMMIT with no reply that settles it is an unknown outcome, got {error:?}"
            ),
            Ok(value) => panic!(
                "a COMMIT with no reply that settles it must not report success, got {value}"
            ),
        }

        // Both rows or neither, and at most one event, since the call did not send the write
        // again.
        let edges =
            edges_with_key(&url, &schema, seeded.note_a, seeded.entity_b, "annotates").await;
        let events = link_events_between(&url, &schema, seeded.note_a, seeded.entity_b).await;
        match cut {
            CommitCut::AfterTheServerCommits | CommitCut::FatalAfterTheServerCommits => {
                assert_eq!(edges.len(), 1, "the commit landed: {edges:?}");
                assert_eq!(events, created_event(), "one event, with the edge");
            }
            CommitCut::BeforeTheServerSeesIt => {
                assert!(edges.is_empty(), "the commit did not land: {edges:?}");
                assert!(events.is_empty(), "no event without the edge: {events:?}");
            }
        }
    })
    .await;
}

/// `COMMIT` reaches the server and its reply is lost: the call reports an unknown outcome, and
/// the edge and its event are both there.
#[tokio::test]
async fn bound_link_reports_an_unknown_outcome_when_a_landed_commit_loses_its_reply() {
    link_with_commit_cut(
        "bound_link_reports_an_unknown_outcome_when_a_landed_commit_loses_its_reply",
        "link_cut_landed",
        CommitCut::AfterTheServerCommits,
    )
    .await;
}

/// `COMMIT` never reaches the server: the call reports an unknown outcome, and neither the edge
/// nor its event is there.
#[tokio::test]
async fn bound_link_reports_an_unknown_outcome_when_its_commit_never_arrives() {
    link_with_commit_cut(
        "bound_link_reports_an_unknown_outcome_when_its_commit_never_arrives",
        "link_cut_lost",
        CommitCut::BeforeTheServerSeesIt,
    )
    .await;
}

/// `COMMIT` lands and the client gets a `FATAL` reply: the call reports an unknown outcome, not a
/// rollback, and the edge and its event are both there.
#[tokio::test]
async fn bound_link_reports_an_unknown_outcome_when_a_landed_commit_gets_a_fatal_reply() {
    link_with_commit_cut(
        "bound_link_reports_an_unknown_outcome_when_a_landed_commit_gets_a_fatal_reply",
        "link_cut_fatal",
        CommitCut::FatalAfterTheServerCommits,
    )
    .await;
}
