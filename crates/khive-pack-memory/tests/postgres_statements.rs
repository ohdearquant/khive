//! Live Postgres and SQLite parity tests for every cross-backend runtime statement of the memory
//! pack.

#![cfg(feature = "postgres")]

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use khive_db_postgres::{OpenMode, PostgresStore, PostgresStores, WriterClaimStatus};
use khive_pack_kg as _;
use khive_pack_memory::queries::{select_by_name, statement as query_stmt, Query};
use khive_pack_memory::{
    bump_memory_ann_epoch_on, durable_memory_ann_epoch_on, ensure_ann_epoch_schema_on, MemoryPack,
};
use khive_runtime::pack::PackRuntime;
use khive_runtime::{
    KhiveRuntime, Namespace, PackRegistry, RequestIdentity, RuntimeConfig, RuntimeError,
    VerbRegistry, VerbRegistryBuilder,
};
use khive_storage::{
    render_sql, Entity, EntityStore, Note, NoteStore, PackPostgresMigration, PostgresUrl,
    SqlAccess, SqlDialect, SqlStatement, SqlValue, StorageCapability, StorageError,
};
use khive_types::Pack;
use serde_json::{json, Value};
use uuid::Uuid;

fn memory_postgres_migrations() -> &'static [PackPostgresMigration] {
    MemoryPack::SCHEMA_PLAN
        .expect("memory pack declares a schema plan")
        .postgres
}

fn live_url() -> Option<PostgresUrl> {
    match std::env::var("KHIVE_TEST_POSTGRES_URL") {
        Ok(text) if !text.is_empty() => {
            Some(PostgresUrl::parse(&text).expect("KHIVE_TEST_POSTGRES_URL is a Postgres URL"))
        }
        _ => {
            assert!(
                std::env::var("KHIVE_TEST_POSTGRES_REQUIRED").as_deref() != Ok("1"),
                "KHIVE_TEST_POSTGRES_REQUIRED=1 is set and KHIVE_TEST_POSTGRES_URL is not"
            );
            None
        }
    }
}

fn fresh_schema(label: &str) -> String {
    let suffix = Uuid::new_v4().simple().to_string();
    let short_label: String = label
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        .take(18)
        .collect::<String>()
        .to_ascii_lowercase();
    format!("khive_mems_{short_label}_{}", &suffix[..12])
}

async fn take_test_claim(stores: &PostgresStores, project: &str, label: &str) {
    stores
        .take_writer_claim(project, label, Duration::from_secs(60))
        .await
        .expect("take test writer claim");
}

async fn drop_schema(url: &PostgresUrl, schema: &str) {
    let mut store = PostgresStore::open(url, schema, OpenMode::ReadWrite)
        .await
        .expect("open cleanup store");
    let statement = format!("DROP SCHEMA IF EXISTS \"{schema}\" CASCADE");
    let tx = store
        .write_transaction("test_cleanup")
        .await
        .expect("cleanup transaction");
    tx.batch_execute(&statement).await.expect("drop schema");
    tx.commit().await.expect("commit schema drop");
}

fn caller_identity(namespace: &str) -> RequestIdentity {
    RequestIdentity {
        namespace: namespace.to_owned(),
        actor_id: Some("memory-tester".to_owned()),
        ..Default::default()
    }
}

struct BackendInstance {
    sql: Arc<dyn SqlAccess>,
    pg_stores: Option<PostgresStores>,
    runtime: KhiveRuntime,
    registry: VerbRegistry,
}

impl BackendInstance {
    fn new_sqlite() -> Self {
        let packs = vec!["kg".to_owned(), MemoryPack::NAME.to_owned()];
        let runtime = KhiveRuntime::new(RuntimeConfig {
            db_path: None,
            packs: packs.clone(),
            actor_id: Some("memory-tester".to_owned()),
            ..RuntimeConfig::no_embeddings()
        })
        .expect("in-memory SQLite runtime");
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some("memory-tester".to_owned()));
        PackRegistry::register_packs(&packs, runtime.clone(), &mut builder)
            .expect("register kg and memory on SQLite");
        let registry = builder.build().expect("SQLite memory registry");
        registry
            .apply_schema_plans_with_map(&Default::default(), runtime.backend())
            .expect("apply SQLite schema plans");
        Self {
            sql: runtime.sql(),
            pg_stores: None,
            runtime,
            registry,
        }
    }

    async fn new_postgres(url: &PostgresUrl, schema: &str) -> Self {
        let mut store = PostgresStore::open(url, schema, OpenMode::ReadWrite)
            .await
            .expect("open Postgres store");
        store
            .apply_pack_migrations(MemoryPack::NAME, memory_postgres_migrations())
            .await
            .expect("apply memory Postgres migrations");
        let stores = PostgresStores::new(store);
        take_test_claim(&stores, schema, "memory-test").await;
        let sql = stores.sql_access();
        assert_eq!(sql.dialect(), SqlDialect::Postgres);

        let companion_packs = vec!["kg".to_owned()];
        let runtime = KhiveRuntime::new(RuntimeConfig {
            db_path: None,
            packs: companion_packs.clone(),
            actor_id: Some("memory-tester".to_owned()),
            ..RuntimeConfig::no_embeddings()
        })
        .expect("in-memory companion runtime");
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some("memory-tester".to_owned()));
        PackRegistry::register_packs(&companion_packs, runtime.clone(), &mut builder)
            .expect("register companion kg pack");
        builder.register(MemoryPack::with_sql(runtime.clone(), Arc::clone(&sql)));
        let registry = builder.build().expect("Postgres memory registry");
        registry
            .apply_schema_plans_with_map(&Default::default(), runtime.backend())
            .expect("apply companion SQLite schema plans");
        Self {
            sql,
            pg_stores: Some(stores),
            runtime,
            registry,
        }
    }

    async fn seed_note(&self, note: Note) {
        if let Some(stores) = &self.pg_stores {
            stores
                .upsert_note(note)
                .await
                .expect("seed note on Postgres");
        } else {
            let token = self
                .runtime
                .authorize(Namespace::parse(&note.namespace).expect("valid namespace"))
                .expect("authorize sqlite namespace");
            self.runtime
                .notes(&token)
                .expect("sqlite note store")
                .upsert_note(note)
                .await
                .expect("seed note on SQLite");
        }
    }

    async fn seed_entity(&self, entity: Entity) {
        if let Some(stores) = &self.pg_stores {
            stores
                .upsert_entity(entity)
                .await
                .expect("seed entity on Postgres");
        } else {
            let token = self
                .runtime
                .authorize(Namespace::parse(&entity.namespace).expect("valid namespace"))
                .expect("authorize sqlite namespace");
            self.runtime
                .entities(&token)
                .expect("sqlite entity store")
                .upsert_entity(entity)
                .await
                .expect("seed entity on SQLite");
        }
    }

    async fn seed_recallable_note(&self, note: Note) {
        self.seed_note(note.clone()).await;
        if self.pg_stores.is_none() {
            let token = self
                .runtime
                .authorize(Namespace::parse(&note.namespace).expect("valid namespace"))
                .expect("authorize sqlite namespace");
            self.runtime
                .text_for_notes(&token)
                .expect("sqlite note text index")
                .upsert_document(khive_runtime::note_fts_document(&note))
                .await
                .expect("index note for SQLite recall");
        }
    }

    async fn runtime_table_count(&self, table: &str) -> i64 {
        let sql = self.runtime.sql();
        let mut reader = sql.reader().await.expect("companion reader");
        let row = reader
            .query_row(SqlStatement::new(
                format!("SELECT COUNT(*) AS cnt FROM {table}"),
                vec![],
            ))
            .await
            .expect("companion table count query")
            .expect("companion table count row");
        row.i64_or_none("cnt").expect("integer count")
    }

    async fn call(&self, namespace: &str, verb: &str, params: Value) -> Value {
        self.registry
            .dispatch_with_identity(verb, params.clone(), Some(caller_identity(namespace)))
            .await
            .unwrap_or_else(|e| panic!("[{:?}] {verb} {params}: {e}", self.sql.dialect()))
    }

    async fn dispatch_result(
        &self,
        namespace: &str,
        verb: &str,
        params: Value,
    ) -> Result<Value, RuntimeError> {
        self.registry
            .dispatch_with_identity(verb, params, Some(caller_identity(namespace)))
            .await
    }
}

struct ParityFixture {
    sqlite: BackendInstance,
    pg: BackendInstance,
    url: PostgresUrl,
    schema: String,
}

impl ParityFixture {
    async fn open(label: &str) -> Option<Self> {
        let url = live_url()?;
        let schema = fresh_schema(label);
        let pg = BackendInstance::new_postgres(&url, &schema).await;
        let sqlite = BackendInstance::new_sqlite();
        Some(Self {
            sqlite,
            pg,
            url,
            schema,
        })
    }

    async fn seed_note_both(&self, note: Note) {
        self.sqlite.seed_note(note.clone()).await;
        self.pg.seed_note(note).await;
    }

    async fn seed_recallable_note_both(&self, note: Note) {
        self.sqlite.seed_recallable_note(note.clone()).await;
        self.pg.seed_note(note).await;
    }

    async fn seed_entity_both(&self, entity: Entity) {
        self.sqlite.seed_entity(entity.clone()).await;
        self.pg.seed_entity(entity).await;
    }

    async fn call_both(&self, namespace: &str, verb: &str, params: Value) -> (Value, Value) {
        let sq = self.sqlite.call(namespace, verb, params.clone()).await;
        let pg = self.pg.call(namespace, verb, params).await;
        (sq, pg)
    }

    async fn cleanup(self) {
        let url = self.url;
        let schema = self.schema;
        drop(self.pg);
        drop(self.sqlite);
        drop_schema(&url, &schema).await;
    }
}

#[allow(clippy::too_many_arguments)]
fn make_note(
    namespace: &str,
    kind: &str,
    content: &str,
    salience: Option<f64>,
    decay_factor: Option<f64>,
    expires_at: Option<i64>,
    created_at: i64,
    deleted_at: Option<i64>,
    properties: Option<Value>,
) -> Note {
    Note {
        id: Uuid::now_v7(),
        namespace: namespace.to_owned(),
        kind: kind.to_owned(),
        status: "active".to_owned(),
        name: None,
        content: content.to_owned(),
        salience,
        decay_factor,
        expires_at,
        properties,
        created_at,
        updated_at: created_at,
        deleted_at,
        key: None,
        version: 1,
    }
}

fn make_entity(namespace: &str, name: &str, created_at: i64, deleted_at: Option<i64>) -> Entity {
    Entity {
        id: Uuid::now_v7(),
        namespace: namespace.to_owned(),
        kind: "concept".to_owned(),
        entity_type: None,
        name: name.to_owned(),
        description: None,
        properties: None,
        tags: vec![],
        aliases: vec![],
        created_at,
        updated_at: created_at,
        version: 1,
        deleted_at,
        merged_into: None,
        merge_event_id: None,
        content_ref: None,
    }
}

fn sample_params_for(query: Query) -> Vec<Vec<SqlValue>> {
    match query {
        Query::FtsGuardLiveEntitiesCount
        | Query::FtsGuardLiveNotesCount
        | Query::MemoryAnnEpochCreate
        | Query::MemoryAnnEpochIncrement
        | Query::MemoryAnnEpochSelect => vec![vec![]],
        Query::PruneCandidatesBasic | Query::PruneCandidatesEffective => {
            vec![vec![SqlValue::Text("local".to_owned())]]
        }
    }
}

#[tokio::test]
async fn every_statement_selects_for_both_dialects_and_prepares_on_live_postgres() {
    let Some(f) = ParityFixture::open("prepare_all").await else {
        return;
    };

    // Confirm Query::ALL covers every runtime .sql file under sql/.
    let sql_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("sql");
    let mut disk_names = BTreeSet::new();
    for entry in std::fs::read_dir(&sql_dir).expect("read sql directory") {
        let path = entry.expect("dir entry").path();
        if path.extension().and_then(|s| s.to_str()) != Some("sql") {
            continue;
        }
        let stem = path.file_stem().and_then(|s| s.to_str()).expect("stem");
        disk_names.insert(stem.to_owned());
    }
    let registered_names: BTreeSet<String> = Query::ALL
        .iter()
        .map(|query| query.name().to_owned())
        .collect();
    assert_eq!(
        disk_names, registered_names,
        "Query::ALL must cover every runtime statement file under sql/"
    );
    assert_eq!(registered_names.len(), 7);

    let mut sqlite_writer = f.sqlite.sql.writer().await.expect("sqlite writer");
    let mut pg_writer = f.pg.sql.writer().await.expect("pg writer");
    pg_writer
        .execute(SqlStatement::new("BEGIN", vec![]))
        .await
        .expect("begin pg prepare tx");

    for &query in Query::ALL {
        let name = query.name();
        let sqlite_sql = select_by_name(name, SqlDialect::Sqlite)
            .unwrap_or_else(|| panic!("missing SQLite selection for {name}"));
        let pg_sql = select_by_name(name, SqlDialect::Postgres)
            .unwrap_or_else(|| panic!("missing Postgres selection for {name}"));

        let rendered_pg = render_sql(&pg_sql, SqlDialect::Postgres, Some(&f.schema))
            .unwrap_or_else(|err| panic!("render_sql failed for {name}: {err}"));
        assert!(
            rendered_pg.contains(&format!("\"{}\".", f.schema)),
            "rendered Postgres SQL for {name} does not qualify schema: {rendered_pg}"
        );

        if query == Query::MemoryAnnEpochCreate {
            // Postgres EXPLAIN does not accept CREATE TABLE DDL; execute inside the rolled-back
            // transaction to prove the statement parses and executes on live Postgres and SQLite.
            sqlite_writer
                .execute(SqlStatement::new(sqlite_sql.as_ref(), vec![]))
                .await
                .unwrap_or_else(|err| panic!("SQLite DDL execution failed for {name}: {err}"));
            pg_writer
                .execute(SqlStatement::new(pg_sql.as_ref(), vec![]))
                .await
                .unwrap_or_else(|err| panic!("Postgres DDL execution failed for {name}: {err}"));
            continue;
        }

        for params in sample_params_for(query) {
            sqlite_writer
                .explain(SqlStatement::new(sqlite_sql.as_ref(), params.clone()))
                .await
                .unwrap_or_else(|err| {
                    panic!("SQLite explain failed for {name} with {params:?}: {err}")
                });

            let pg_plan = pg_writer
                .explain(SqlStatement::new(pg_sql.as_ref(), params.clone()))
                .await
                .unwrap_or_else(|err| {
                    panic!("Postgres explain/prepare failed for {name} with {params:?}: {err}")
                });
            assert!(
                !pg_plan.is_empty(),
                "Postgres explain returned empty plan for {name}"
            );
        }
    }

    pg_writer
        .execute(SqlStatement::new("ROLLBACK", vec![]))
        .await
        .expect("rollback pg prepare tx");
    drop(pg_writer);
    drop(sqlite_writer);

    f.cleanup().await;
}

#[tokio::test]
async fn write_without_writer_claim_is_refused_and_writes_nothing() {
    let Some(url) = live_url() else {
        return;
    };
    let schema = fresh_schema("writer_claim");

    let mut store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open Postgres store");
    store
        .apply_pack_migrations(MemoryPack::NAME, memory_postgres_migrations())
        .await
        .expect("apply memory Postgres migrations");
    let stores = PostgresStores::new(store);
    assert_eq!(stores.writer_claim_status(), WriterClaimStatus::None);
    let sql = stores.sql_access();

    // Unclaimed epoch bump is refused by name and writes nothing.
    let err = bump_memory_ann_epoch_on(sql.as_ref())
        .await
        .expect_err("unclaimed handle must refuse bump_memory_ann_epoch_on");
    match err {
        RuntimeError::Storage(StorageError::Conflict {
            capability: StorageCapability::Sql,
            message,
            ..
        }) => {
            assert!(
                message.contains("writer claim"),
                "expected writer claim conflict message, got: {message}"
            );
        }
        other => panic!("expected StorageError::Conflict for untaken claim, got: {other:?}"),
    }
    assert_eq!(durable_memory_ann_epoch_on(sql.as_ref()).await, 0);

    // Unclaimed ensure_ann_epoch_schema_on is also refused.
    let ddl_err = ensure_ann_epoch_schema_on(sql.as_ref())
        .await
        .expect_err("unclaimed handle must refuse ensure_ann_epoch_schema_on");
    assert!(
        matches!(
            ddl_err,
            RuntimeError::Storage(StorageError::Conflict {
                capability: StorageCapability::Sql,
                ..
            })
        ),
        "expected StorageError::Conflict for unclaimed DDL, got: {ddl_err:?}"
    );

    // Unclaimed memory.vacuum is refused before reaching maintenance refusal.
    let companion_runtime = KhiveRuntime::new(RuntimeConfig {
        db_path: None,
        packs: vec!["kg".to_owned()],
        actor_id: Some("memory-tester".to_owned()),
        ..RuntimeConfig::no_embeddings()
    })
    .expect("companion runtime");
    let mut builder = VerbRegistryBuilder::new();
    builder.with_actor_id(Some("memory-tester".to_owned()));
    PackRegistry::register_packs(&["kg".to_owned()], companion_runtime.clone(), &mut builder)
        .expect("register kg");
    builder.register(MemoryPack::with_sql(companion_runtime, Arc::clone(&sql)));
    let registry = builder.build().expect("registry");
    let vac_err = registry
        .dispatch_with_identity("memory.vacuum", json!({}), Some(caller_identity("local")))
        .await
        .expect_err("unclaimed handle must refuse memory.vacuum");
    assert!(
        matches!(
            vac_err,
            RuntimeError::Storage(StorageError::Conflict {
                capability: StorageCapability::Sql,
                ..
            })
        ),
        "expected StorageError::Conflict for unclaimed memory.vacuum, got: {vac_err:?}"
    );

    // Taking the writer claim permits the epoch write.
    take_test_claim(&stores, &schema, "memory-claim-test").await;
    assert!(stores.writer_claim_status().is_held());
    assert_eq!(
        bump_memory_ann_epoch_on(sql.as_ref())
            .await
            .expect("bump after claim"),
        1
    );
    assert_eq!(durable_memory_ann_epoch_on(sql.as_ref()).await, 1);

    drop(registry);
    drop(sql);
    drop(stores);
    drop_schema(&url, &schema).await;
}

#[tokio::test]
async fn durable_ann_epoch_lifecycle_parity() {
    let Some(url) = live_url() else {
        return;
    };
    let schema = fresh_schema("epoch_life");

    // Open a raw schema WITHOUT applying pack migrations so ensure_ann_epoch_schema_on creates the
    // table itself, mirroring raw-runtime reindex callers.
    let pg_store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open Postgres store");
    let pg_stores = PostgresStores::new(pg_store);
    take_test_claim(&pg_stores, &schema, "memory-epoch-test").await;
    let pg_sql = pg_stores.sql_access();

    let sq_runtime = KhiveRuntime::new(RuntimeConfig {
        db_path: None,
        packs: vec![],
        ..RuntimeConfig::no_embeddings()
    })
    .expect("raw SQLite runtime");
    let sq_sql = sq_runtime.sql();

    // Before the table exists, durable epoch reads as 0 on both backends.
    assert_eq!(durable_memory_ann_epoch_on(sq_sql.as_ref()).await, 0);
    assert_eq!(durable_memory_ann_epoch_on(pg_sql.as_ref()).await, 0);

    // Idempotent schema creation succeeds twice on both backends.
    ensure_ann_epoch_schema_on(sq_sql.as_ref())
        .await
        .expect("sqlite first ensure");
    ensure_ann_epoch_schema_on(sq_sql.as_ref())
        .await
        .expect("sqlite second ensure");
    ensure_ann_epoch_schema_on(pg_sql.as_ref())
        .await
        .expect("postgres first ensure");
    ensure_ann_epoch_schema_on(pg_sql.as_ref())
        .await
        .expect("postgres second ensure");

    // Empty table still reads as 0 on both backends.
    assert_eq!(durable_memory_ann_epoch_on(sq_sql.as_ref()).await, 0);
    assert_eq!(durable_memory_ann_epoch_on(pg_sql.as_ref()).await, 0);

    // Repeated bumps advance 1, 2, 3 in lockstep on both backends.
    for expected in 1..=3_u64 {
        let sq = bump_memory_ann_epoch_on(sq_sql.as_ref())
            .await
            .expect("sqlite bump");
        let pg = bump_memory_ann_epoch_on(pg_sql.as_ref())
            .await
            .expect("postgres bump");
        assert_eq!(sq, expected);
        assert_eq!(pg, expected);
        assert_eq!(durable_memory_ann_epoch_on(sq_sql.as_ref()).await, expected);
        assert_eq!(durable_memory_ann_epoch_on(pg_sql.as_ref()).await, expected);
    }

    drop(pg_sql);
    drop(pg_stores);
    drop(sq_sql);
    drop(sq_runtime);
    drop_schema(&url, &schema).await;
}

#[tokio::test]
async fn prune_basic_salience_and_expiry_parity() {
    let Some(f) = ParityFixture::open("prune_basic").await else {
        return;
    };

    let now = chrono::Utc::now().timestamp_micros();
    let past = now - 60_000_000;
    let future = now + 3_600_000_000;

    // Seed identical corpus on both backends.
    let notes = vec![
        // 1. Low salience, no expiry -> matches min_salience < 0.5.
        make_note(
            "local",
            "memory",
            "low salience",
            Some(0.1),
            Some(0.02),
            None,
            now,
            None,
            None,
        ),
        // 2. Exact boundary salience (0.5) -> strictly `< 0.5` is false, so kept.
        make_note(
            "local",
            "memory",
            "boundary salience",
            Some(0.5),
            Some(0.02),
            None,
            now,
            None,
            None,
        ),
        // 3. High salience, no expiry -> kept.
        make_note(
            "local",
            "memory",
            "high salience",
            Some(0.9),
            Some(0.02),
            None,
            now,
            None,
            None,
        ),
        // 4. NULL salience -> treated as 0.0 -> matches min_salience < 0.5.
        make_note(
            "local",
            "memory",
            "null salience",
            None,
            None,
            None,
            now,
            None,
            None,
        ),
        // 5. High salience, expired (exact `past` boundary) -> matches `expires_at <= before`.
        make_note(
            "local",
            "memory",
            "expired memory",
            Some(0.9),
            Some(0.02),
            Some(past),
            now,
            None,
            None,
        ),
        // 6. High salience, future expiry -> kept.
        make_note(
            "local",
            "memory",
            "future expiry",
            Some(0.9),
            Some(0.02),
            Some(future),
            now,
            None,
            None,
        ),
        // 7. Already soft-deleted low-salience memory -> ignored.
        make_note(
            "local",
            "memory",
            "deleted memory",
            Some(0.05),
            Some(0.02),
            Some(past),
            now,
            Some(past),
            None,
        ),
        // 8. Non-memory note -> ignored.
        make_note(
            "local",
            "observation",
            "observation note",
            Some(0.05),
            None,
            Some(past),
            now,
            None,
            None,
        ),
        // 9. Low-salience memory in another namespace -> isolated from "local".
        make_note(
            "other-ns",
            "memory",
            "other namespace low",
            Some(0.1),
            Some(0.02),
            None,
            now,
            None,
            None,
        ),
    ];
    for note in notes {
        f.seed_note_both(note).await;
    }

    // Salience filter only (before = 0 skips expiry).
    let (sq, pg) = f
        .call_both(
            "local",
            "memory.prune",
            json!({
                "min_salience": 0.5,
                "before": 0,
                "dry_run": true
            }),
        )
        .await;
    assert_eq!(sq, pg);
    assert_eq!(pg["would_prune"], 2);
    assert_eq!(pg["dry_run"], true);

    // Expiry filter at exact `past` boundary (inclusive <=) and default before = now.
    let (sq, pg) = f
        .call_both(
            "local",
            "memory.prune",
            json!({
                "before": past,
                "dry_run": true
            }),
        )
        .await;
    assert_eq!(sq, pg);
    assert_eq!(pg["would_prune"], 1);

    let (sq, pg) = f
        .call_both(
            "local",
            "memory.prune",
            json!({
                "before": past - 1,
                "dry_run": true
            }),
        )
        .await;
    assert_eq!(sq, pg);
    assert_eq!(pg["would_prune"], 0);

    // Expiry filter only (default before = now).
    let (sq, pg) = f
        .call_both(
            "local",
            "memory.prune",
            json!({
                "dry_run": true
            }),
        )
        .await;
    assert_eq!(sq, pg);
    assert_eq!(pg["would_prune"], 1);

    // Union of salience and expiry filters.
    let (sq, pg) = f
        .call_both(
            "local",
            "memory.prune",
            json!({
                "min_salience": 0.5,
                "dry_run": true
            }),
        )
        .await;
    assert_eq!(sq, pg);
    assert_eq!(pg["would_prune"], 3);

    // Explicit namespace filter (?1 binding).
    let (sq, pg) = f
        .call_both(
            "other-ns",
            "memory.prune",
            json!({
                "namespace": "other-ns",
                "min_salience": 0.5,
                "before": 0,
                "dry_run": true
            }),
        )
        .await;
    assert_eq!(sq, pg);
    assert_eq!(pg["would_prune"], 1);
    assert_eq!(pg["namespace"], "other-ns");

    // Non-dry-run with zero matching candidates returns exact parity without runtime deletion.
    let (sq, pg) = f
        .call_both(
            "empty-ns",
            "memory.prune",
            json!({
                "namespace": "empty-ns",
                "min_salience": 0.5,
                "before": 0,
                "dry_run": false
            }),
        )
        .await;
    assert_eq!(sq, pg);
    assert_eq!(pg["pruned"], 0);
    assert_eq!(pg["dry_run"], false);

    f.cleanup().await;
}

#[tokio::test]
async fn prune_effective_salience_parity() {
    let Some(f) = ParityFixture::open("prune_eff").await else {
        return;
    };

    let now = chrono::Utc::now().timestamp_micros();
    let micros_per_day: i64 = 1_000_000 * 86_400;
    let old_180d = now - 180 * micros_per_day;

    let notes = vec![
        // Old episodic memory: raw salience 0.8, decay 0.02 over 180 days -> exp(-3.6) * 0.8 ≈ 0.022.
        make_note(
            "local",
            "memory",
            "old episodic",
            Some(0.8),
            Some(0.02),
            None,
            old_180d,
            None,
            Some(json!({"memory_type": "episodic"})),
        ),
        // Old semantic memory: raw salience 0.8, decay 0.005 over 180 days -> exp(-0.9) * 0.8 ≈ 0.325.
        make_note(
            "local",
            "memory",
            "old semantic",
            Some(0.8),
            Some(0.005),
            None,
            old_180d,
            None,
            Some(json!({"memory_type": "semantic"})),
        ),
        // Fresh episodic memory: raw salience 0.8, age ~0 -> ~0.8.
        make_note(
            "local",
            "memory",
            "fresh episodic",
            Some(0.8),
            Some(0.02),
            None,
            now,
            None,
            Some(json!({"memory_type": "episodic"})),
        ),
        // Fresh semantic memory with NULL salience & decay_factor -> defaults (0.5, 0.005) -> ~0.5.
        make_note(
            "local",
            "memory",
            "fresh semantic defaults",
            None,
            None,
            None,
            now,
            None,
            Some(json!({"memory_type": "semantic"})),
        ),
        // Old episodic memory with NULL properties/salience/decay -> defaults (0.3, 0.02) -> ~0.008.
        make_note(
            "local",
            "memory",
            "old episodic defaults",
            None,
            None,
            None,
            old_180d,
            None,
            None,
        ),
    ];
    for note in notes {
        f.seed_note_both(note).await;
    }

    // Threshold 0.30 selects the two old episodic rows only.
    let (sq, pg) = f
        .call_both(
            "local",
            "memory.prune",
            json!({
                "min_effective_salience": 0.30,
                "before": 0,
                "dry_run": true
            }),
        )
        .await;
    assert_eq!(sq, pg);
    assert_eq!(pg["would_prune"], 2);

    // Threshold 0.60 selects old episodic (2), old semantic (1), and fresh semantic default (1) = 4.
    let (sq, pg) = f
        .call_both(
            "local",
            "memory.prune",
            json!({
                "min_effective_salience": 0.60,
                "before": 0,
                "dry_run": true
            }),
        )
        .await;
    assert_eq!(sq, pg);
    assert_eq!(pg["would_prune"], 4);

    f.cleanup().await;
}

#[tokio::test]
async fn vacuum_succeeds_on_sqlite_and_refuses_by_name_on_postgres() {
    let Some(f) = ParityFixture::open("vacuum").await else {
        return;
    };

    // Unknown parameter fails validation identically on both backends before reaching SQL.
    let sq_invalid = f
        .sqlite
        .dispatch_result("local", "memory.vacuum", json!({"unexpected": true}))
        .await
        .expect_err("sqlite must refuse unknown vacuum param");
    let pg_invalid =
        f.pg.dispatch_result("local", "memory.vacuum", json!({"unexpected": true}))
            .await
            .expect_err("postgres must refuse unknown vacuum param");
    assert_eq!(sq_invalid.to_string(), pg_invalid.to_string());

    // Valid call: SQLite runs VACUUM; Postgres refuses by name (ADR-228 R13).
    let sq_ok = f.sqlite.call("local", "memory.vacuum", json!({})).await;
    assert_eq!(sq_ok, json!({"ok": true}));

    let pg_err =
        f.pg.dispatch_result("local", "memory.vacuum", json!({}))
            .await
            .expect_err("postgres must refuse memory.vacuum by name");
    match pg_err {
        RuntimeError::Storage(StorageError::Unsupported {
            capability: StorageCapability::Sql,
            operation,
            ..
        }) => {
            assert_eq!(operation, "vacuum_capacity");
        }
        other => panic!("expected Unsupported(vacuum_capacity) on Postgres, got: {other:?}"),
    }

    f.cleanup().await;
}

#[tokio::test]
async fn fts_guard_counts_and_warm_parity() {
    let Some(f) = ParityFixture::open("fts_guard").await else {
        return;
    };

    let now = chrono::Utc::now().timestamp_micros();

    // Seed live and soft-deleted notes and entities on both backends.
    for i in 0..3 {
        f.seed_note_both(make_note(
            "local",
            "memory",
            &format!("live note {i}"),
            Some(0.5),
            None,
            None,
            now + i,
            None,
            None,
        ))
        .await;
    }
    f.seed_note_both(make_note(
        "local",
        "memory",
        "deleted note",
        Some(0.5),
        None,
        None,
        now + 10,
        Some(now + 20),
        None,
    ))
    .await;

    for i in 0..2 {
        f.seed_entity_both(make_entity(
            "local",
            &format!("live entity {i}"),
            now + i,
            None,
        ))
        .await;
    }
    f.seed_entity_both(make_entity(
        "local",
        "deleted entity",
        now + 10,
        Some(now + 20),
    ))
    .await;

    for (query, expected) in [
        (Query::FtsGuardLiveNotesCount, 3_i64),
        (Query::FtsGuardLiveEntitiesCount, 2_i64),
    ] {
        let mut sq_r = f.sqlite.sql.reader().await.expect("sqlite reader");
        let sq_row = sq_r
            .query_row(query_stmt(query, SqlDialect::Sqlite, vec![]))
            .await
            .expect("sqlite guard count")
            .expect("count row");
        drop(sq_r);

        let mut pg_r = f.pg.sql.reader().await.expect("pg reader");
        let pg_row = pg_r
            .query_row(query_stmt(query, SqlDialect::Postgres, vec![]))
            .await
            .expect("pg guard count")
            .expect("count row");
        drop(pg_r);

        assert_eq!(sq_row.i64_or_none("cnt"), Some(expected));
        assert_eq!(pg_row.i64_or_none("cnt"), Some(expected));
    }

    // Seed >100 live notes (to cross the FTS population guard's 100-row threshold) plus one
    // soft-deleted note on Postgres via batch upsert, and run `warm()`.
    let extra_notes: Vec<Note> = (0..102)
        .map(|i| {
            make_note(
                "local",
                "memory",
                &format!("warm threshold note {i}"),
                Some(0.5),
                None,
                None,
                now + 100 + i,
                None,
                None,
            )
        })
        .collect();
    f.pg.pg_stores
        .as_ref()
        .expect("pg stores")
        .upsert_notes(extra_notes)
        .await
        .expect("batch seed notes on Postgres");

    let mut pg_r = f.pg.sql.reader().await.expect("pg reader");
    let pg_after = pg_r
        .query_row(query_stmt(
            Query::FtsGuardLiveNotesCount,
            SqlDialect::Postgres,
            vec![],
        ))
        .await
        .expect("pg guard count after batch")
        .expect("count row");
    drop(pg_r);
    assert_eq!(pg_after.i64_or_none("cnt"), Some(105));

    // Calling PackRuntime::warm() on a Postgres-backed MemoryPack must succeed cleanly without
    // issuing SQLite FTS5 or ANN write-log statements even above the 100-row threshold.
    let pg_pack = MemoryPack::with_sql(f.pg.runtime.clone(), Arc::clone(&f.pg.sql));
    pg_pack.warm().await;

    f.cleanup().await;
}

#[tokio::test]
async fn read_only_postgres_store_serves_reads_and_refuses_writes() {
    let Some(url) = live_url() else {
        return;
    };
    let schema = fresh_schema("readonly");

    let mut rw_store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open rw store");
    rw_store
        .apply_pack_migrations(MemoryPack::NAME, memory_postgres_migrations())
        .await
        .expect("apply memory migrations");
    let rw_stores = PostgresStores::new(rw_store);
    take_test_claim(&rw_stores, &schema, "memory-ro-seed").await;
    let rw_sql = rw_stores.sql_access();

    assert_eq!(
        bump_memory_ann_epoch_on(rw_sql.as_ref())
            .await
            .expect("seed epoch"),
        1
    );
    let now = chrono::Utc::now().timestamp_micros();
    rw_stores
        .upsert_note(make_note(
            "local",
            "memory",
            "ro low salience",
            Some(0.1),
            Some(0.02),
            None,
            now,
            None,
            None,
        ))
        .await
        .expect("seed note");
    drop(rw_sql);
    drop(rw_stores);

    // Open a read-only handle on the same schema.
    let ro_store = PostgresStore::open(&url, &schema, OpenMode::ReadOnly)
        .await
        .expect("open ro store");
    let ro_stores = PostgresStores::new(ro_store);
    let ro_sql = ro_stores.sql_access();

    // Reads succeed on ReadOnly.
    assert_eq!(durable_memory_ann_epoch_on(ro_sql.as_ref()).await, 1);

    let companion = KhiveRuntime::new(RuntimeConfig {
        db_path: None,
        packs: vec!["kg".to_owned()],
        actor_id: Some("memory-tester".to_owned()),
        ..RuntimeConfig::no_embeddings()
    })
    .expect("companion runtime");
    let mut builder = VerbRegistryBuilder::new();
    builder.with_actor_id(Some("memory-tester".to_owned()));
    PackRegistry::register_packs(&["kg".to_owned()], companion.clone(), &mut builder)
        .expect("register kg");
    builder.register(MemoryPack::with_sql(companion, Arc::clone(&ro_sql)));
    let registry = builder.build().expect("ro registry");

    let dry_prune = registry
        .dispatch_with_identity(
            "memory.prune",
            json!({"min_salience": 0.5, "before": 0, "dry_run": true}),
            Some(caller_identity("local")),
        )
        .await
        .expect("dry_run prune on ReadOnly");
    assert_eq!(dry_prune["would_prune"], 1);

    // Writes refuse by name on ReadOnly.
    let bump_err = bump_memory_ann_epoch_on(ro_sql.as_ref())
        .await
        .expect_err("ReadOnly must refuse bump");
    assert!(
        matches!(
            bump_err,
            RuntimeError::Storage(StorageError::Unsupported {
                capability: StorageCapability::Sql,
                ..
            })
        ),
        "expected Unsupported on ReadOnly bump, got: {bump_err:?}"
    );
    let ddl_err = ensure_ann_epoch_schema_on(ro_sql.as_ref())
        .await
        .expect_err("ReadOnly must refuse ensure_ann_epoch_schema_on");
    assert!(
        matches!(
            ddl_err,
            RuntimeError::Storage(StorageError::Unsupported {
                capability: StorageCapability::Sql,
                ..
            })
        ),
        "expected Unsupported on ReadOnly DDL, got: {ddl_err:?}"
    );

    drop(registry);
    drop(ro_sql);
    drop(ro_stores);
    drop_schema(&url, &schema).await;
}

#[tokio::test]
async fn prune_non_dry_run_with_candidates_refuses_on_split_postgres_and_prunes_on_sqlite() {
    let Some(f) = ParityFixture::open("prune_split").await else {
        return;
    };

    let now = chrono::Utc::now().timestamp_micros();
    let past = now - 60_000_000;
    let future = now + 3_600_000_000;

    let low_salience = make_note(
        "local",
        "memory",
        "splitprunealpha low salience candidate",
        Some(0.1),
        Some(0.02),
        None,
        now,
        None,
        Some(json!({"memory_type": "semantic"})),
    );
    let expired = make_note(
        "local",
        "memory",
        "splitprunebeta expired candidate",
        Some(0.9),
        Some(0.02),
        Some(past),
        now,
        None,
        Some(json!({"memory_type": "semantic"})),
    );
    let survivor = make_note(
        "local",
        "memory",
        "splitprunegamma surviving memory",
        Some(0.9),
        Some(0.02),
        Some(future),
        now,
        None,
        Some(json!({"memory_type": "semantic"})),
    );

    for note in [&low_salience, &expired, &survivor] {
        f.seed_recallable_note_both(note.clone()).await;
    }

    // Sanity: on SQLite, the non-expired notes are recallable before pruning (expired notes are
    // already hidden by recall's view-layer expiry filter, so verify the expired note is live in
    // notes and indexed in FTS before prune) so the post-prune absence checks are non-vacuous.
    for (label, query_term, id) in [
        ("low_salience", "splitprunealpha", low_salience.id),
        ("survivor", "splitprunegamma", survivor.id),
    ] {
        let hits = f
            .sqlite
            .call(
                "local",
                "memory.recall",
                json!({
                    "query": query_term,
                    "limit": 10,
                    "fusion_strategy": "keyword_only"
                }),
            )
            .await;
        let ids: Vec<&str> = hits
            .as_array()
            .expect("recall returns array")
            .iter()
            .filter_map(|row| row["id"].as_str())
            .collect();
        assert!(
            ids.contains(&id.to_string().as_str()),
            "SQLite recall must find {label} before prune, got {hits:?}"
        );
    }
    let sq_token = f
        .sqlite
        .runtime
        .authorize(Namespace::parse("local").expect("local"))
        .expect("authorize local");
    let sq_notes = f.sqlite.runtime.notes(&sq_token).expect("sqlite notes");
    let sq_text = f
        .sqlite
        .runtime
        .text_for_notes(&sq_token)
        .expect("sqlite text index");
    assert!(
        sq_notes
            .get_note(expired.id)
            .await
            .expect("get expired before prune")
            .is_some(),
        "SQLite expired note must be live before prune"
    );
    assert!(
        sq_text
            .get_document("local", expired.id)
            .await
            .expect("get expired fts before prune")
            .is_some(),
        "SQLite expired note must have an FTS document before prune"
    );

    // Companion SQLite store attached to the Postgres pack starts empty.
    assert_eq!(f.pg.runtime_table_count("notes").await, 0);
    assert_eq!(f.pg.runtime_table_count("events").await, 0);

    // Dry run sees the two candidates identically on both backends.
    let (sq_dry, pg_dry) = f
        .call_both(
            "local",
            "memory.prune",
            json!({
                "min_salience": 0.5,
                "dry_run": true
            }),
        )
        .await;
    assert_eq!(sq_dry, pg_dry);
    assert_eq!(pg_dry["would_prune"], 2);

    // Non-dry-run with zero matching candidates still answers pruned: 0 on both backends.
    let (sq_zero, pg_zero) = f
        .call_both(
            "empty-ns",
            "memory.prune",
            json!({
                "namespace": "empty-ns",
                "min_salience": 0.5,
                "before": 0,
                "dry_run": false
            }),
        )
        .await;
    assert_eq!(sq_zero, pg_zero);
    assert_eq!(pg_zero["pruned"], 0);
    assert_eq!(pg_zero["dry_run"], false);

    // Non-dry-run with real candidates on the split Postgres harness must refuse by name
    // before deleting anything.
    let pg_err =
        f.pg.dispatch_result(
            "local",
            "memory.prune",
            json!({
                "min_salience": 0.5,
                "dry_run": false
            }),
        )
        .await
        .expect_err("split Postgres prune with candidates must be refused by name");
    match pg_err {
        RuntimeError::Storage(StorageError::Unsupported {
            capability: StorageCapability::Sql,
            operation,
            message,
        }) => {
            assert_eq!(operation, "memory_prune_delete");
            assert!(
                message.contains("differ"),
                "expected refusal message explaining that stores differ, got: {message}"
            );
        }
        other => {
            panic!("expected StorageError::Unsupported(Sql, memory_prune_delete), got: {other:?}")
        }
    }

    // Every seeded row in Postgres must still be present and live.
    let mut pg_reader = f.pg.sql.reader().await.expect("pg reader");
    for (label, id) in [
        ("low_salience", low_salience.id),
        ("expired", expired.id),
        ("survivor", survivor.id),
    ] {
        let row = pg_reader
            .query_row(SqlStatement::new(
                "SELECT id, deleted_at FROM {schema}.notes WHERE id = ?1",
                vec![SqlValue::Text(id.to_string())],
            ))
            .await
            .expect("pg note lookup")
            .unwrap_or_else(|| panic!("Postgres {label} note must remain present after refusal"));
        assert!(
            matches!(row.get("deleted_at"), Some(SqlValue::Null)),
            "Postgres {label} note must remain live (deleted_at IS NULL), got {:?}",
            row.get("deleted_at")
        );
    }
    drop(pg_reader);

    // Nothing was written to the companion SQLite store.
    assert_eq!(f.pg.runtime_table_count("notes").await, 0);
    assert_eq!(f.pg.runtime_table_count("events").await, 0);

    // On SQLite, where pack and runtime share one store, the same seeded rows are pruned and
    // disappear from recall while the survivor remains.
    let sq_pruned = f
        .sqlite
        .call(
            "local",
            "memory.prune",
            json!({
                "min_salience": 0.5,
                "dry_run": false
            }),
        )
        .await;
    assert_eq!(
        sq_pruned,
        json!({
            "pruned": 2,
            "dry_run": false,
            "namespace": "local"
        })
    );

    for (label, id) in [("low_salience", low_salience.id), ("expired", expired.id)] {
        assert!(
            sq_notes.get_note(id).await.expect("get_note").is_none(),
            "SQLite {label} note must be soft-deleted after prune"
        );
        assert!(
            sq_text
                .get_document("local", id)
                .await
                .expect("get_document after prune")
                .is_none(),
            "SQLite {label} FTS document must be removed after prune"
        );
        let deleted = sq_notes
            .get_note_including_deleted(id)
            .await
            .expect("get_note_including_deleted")
            .unwrap_or_else(|| panic!("SQLite {label} row must remain soft-deleted"));
        assert!(deleted.deleted_at.is_some());
    }
    let sq_survivor = sq_notes
        .get_note(survivor.id)
        .await
        .expect("get_note survivor")
        .expect("SQLite survivor must remain live");
    assert!(sq_survivor.deleted_at.is_none());

    for (label, query_term, id) in [
        ("low_salience", "splitprunealpha", low_salience.id),
        ("expired", "splitprunebeta", expired.id),
    ] {
        let hits = f
            .sqlite
            .call(
                "local",
                "memory.recall",
                json!({
                    "query": query_term,
                    "limit": 10,
                    "fusion_strategy": "keyword_only"
                }),
            )
            .await;
        let ids: Vec<&str> = hits
            .as_array()
            .expect("recall returns array")
            .iter()
            .filter_map(|row| row["id"].as_str())
            .collect();
        assert!(
            !ids.contains(&id.to_string().as_str()),
            "SQLite recall must not return pruned {label} note, got {hits:?}"
        );
    }

    let survivor_hits = f
        .sqlite
        .call(
            "local",
            "memory.recall",
            json!({
                "query": "splitprunegamma",
                "limit": 10,
                "fusion_strategy": "keyword_only"
            }),
        )
        .await;
    let survivor_ids: Vec<&str> = survivor_hits
        .as_array()
        .expect("recall returns array")
        .iter()
        .filter_map(|row| row["id"].as_str())
        .collect();
    assert!(
        survivor_ids.contains(&survivor.id.to_string().as_str()),
        "SQLite recall must still return surviving note, got {survivor_hits:?}"
    );

    f.cleanup().await;
}
