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
use std::sync::atomic::{AtomicU32, Ordering};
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

#[path = "postgres_bound_reads/bound_link.rs"]
mod bound_link;
