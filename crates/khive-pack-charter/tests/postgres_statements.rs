//! Live Postgres and SQLite parity tests for every runtime statement of the charter pack.

#![cfg(feature = "postgres")]

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use khive_db_postgres::{OpenMode, PostgresStore, PostgresStores, WriterClaimStatus};
use khive_pack_charter::queries::{select_by_name, Query};
use khive_pack_charter::transition::{
    transition_phase_in_transaction_for_dialect, transition_run_in_transaction_for_dialect,
    PhaseState, PhaseTransition, RunState, RunTransition, TransitionError,
};
use khive_pack_charter::CharterPack;
use khive_runtime::{
    KhiveRuntime, PackRegistry, RequestIdentity, RuntimeConfig, RuntimeError, VerbRegistry,
    VerbRegistryBuilder,
};
use khive_storage::{
    render_sql, PackPostgresMigration, PostgresUrl, SqlAccess, SqlDialect, SqlStatement, SqlValue,
    StorageCapability, StorageError,
};
use khive_types::Pack;
use serde_json::{json, Value};
use uuid::Uuid;

const PR_REVIEW: &str = include_str!("fixtures/pr_review.charter");
const PR_FIX: &str = include_str!("fixtures/pr_fix.charter");
const PR_SPLIT: &str = include_str!("fixtures/pr_split.charter");
const PR: &str = "acme/widgets#42";

fn charter_postgres_migrations() -> &'static [PackPostgresMigration] {
    CharterPack::SCHEMA_PLAN
        .expect("charter declares a schema plan")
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
        .collect();
    format!("khive_chs_{short_label}_{}", &suffix[..12])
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

fn error_text(err: &RuntimeError) -> String {
    match err {
        RuntimeError::Storage(StorageError::InvalidInput { message, .. })
        | RuntimeError::Storage(StorageError::Conflict { message, .. }) => message.clone(),
        other => other.to_string(),
    }
}

fn identity_for(namespace: &str, actor: &str) -> RequestIdentity {
    RequestIdentity {
        namespace: namespace.to_owned(),
        actor_id: Some(actor.to_owned()),
        ..Default::default()
    }
}

struct BackendInstance {
    sql: Arc<dyn SqlAccess>,
    registry: VerbRegistry,
}

impl BackendInstance {
    fn new_sqlite() -> Self {
        let runtime = KhiveRuntime::new(RuntimeConfig {
            db_path: None,
            packs: vec![CharterPack::NAME.to_owned()],
            actor_id: Some("tester".to_owned()),
            ..RuntimeConfig::no_embeddings()
        })
        .expect("in-memory SQLite runtime");
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some("tester".to_owned()));
        PackRegistry::register_packs(
            &[CharterPack::NAME.to_owned()],
            runtime.clone(),
            &mut builder,
        )
        .expect("register charter pack on SQLite");
        let registry = builder.build().expect("SQLite charter registry");
        registry
            .apply_schema_plans_with_map(&Default::default(), runtime.backend())
            .expect("apply charter SQLite schema");
        Self {
            sql: runtime.sql(),
            registry,
        }
    }

    async fn new_postgres(url: &PostgresUrl, schema: &str) -> Self {
        let mut store = PostgresStore::open(url, schema, OpenMode::ReadWrite)
            .await
            .expect("open Postgres store");
        store
            .apply_pack_migrations(CharterPack::NAME, charter_postgres_migrations())
            .await
            .expect("apply charter Postgres migrations");
        let stores = PostgresStores::new(store);
        take_test_claim(&stores, schema, "charter-test").await;
        let sql = stores.sql_access();
        assert_eq!(sql.dialect(), SqlDialect::Postgres);

        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some("tester".to_owned()));
        builder.register(CharterPack::from_sql(Arc::clone(&sql)));
        let registry = builder.build().expect("Postgres charter registry");
        Self { sql, registry }
    }

    async fn call(&self, verb: &str, params: Value) -> Value {
        self.registry
            .dispatch(verb, params.clone())
            .await
            .unwrap_or_else(|e| panic!("[{:?}] {verb} {params}: {e}", self.sql.dialect()))
    }

    async fn call_as(&self, actor: &str, namespace: &str, verb: &str, params: Value) -> Value {
        self.call_as_visible(actor, namespace, &[], verb, params)
            .await
    }

    async fn call_as_visible(
        &self,
        actor: &str,
        namespace: &str,
        extra_visible: &[&str],
        verb: &str,
        mut params: Value,
    ) -> Value {
        let mut identity = identity_for(namespace, actor);
        if extra_visible.is_empty() {
            if namespace != "local" {
                params
                    .as_object_mut()
                    .expect("verb params must be an object")
                    .insert("namespace".to_owned(), json!(namespace));
            }
        } else {
            identity.visible_namespaces = std::iter::once(namespace)
                .chain(extra_visible.iter().copied())
                .map(str::to_owned)
                .collect();
        }
        self.registry
            .dispatch_with_identity(verb, params.clone(), Some(identity))
            .await
            .unwrap_or_else(|e| {
                panic!(
                    "[{:?}] ({actor}@{namespace}) {verb} {params}: {e}",
                    self.sql.dialect()
                )
            })
    }

    async fn refused(&self, verb: &str, params: Value) -> String {
        match self.registry.dispatch(verb, params.clone()).await {
            Ok(v) => panic!(
                "[{:?}] {verb} {params} unexpectedly succeeded: {v}",
                self.sql.dialect()
            ),
            Err(e) => error_text(&e),
        }
    }

    async fn refused_as_visible(
        &self,
        actor: &str,
        namespace: &str,
        extra_visible: &[&str],
        verb: &str,
        mut params: Value,
    ) -> String {
        let mut identity = identity_for(namespace, actor);
        if extra_visible.is_empty() {
            if namespace != "local" {
                params
                    .as_object_mut()
                    .expect("verb params must be an object")
                    .insert("namespace".to_owned(), json!(namespace));
            }
        } else {
            identity.visible_namespaces = std::iter::once(namespace)
                .chain(extra_visible.iter().copied())
                .map(str::to_owned)
                .collect();
        }
        match self
            .registry
            .dispatch_with_identity(verb, params.clone(), Some(identity))
            .await
        {
            Ok(v) => panic!(
                "[{:?}] ({actor}@{namespace}+{extra_visible:?}) {verb} {params} unexpectedly succeeded: {v}",
                self.sql.dialect()
            ),
            Err(e) => error_text(&e),
        }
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

    async fn cleanup(self) {
        let url = self.url;
        let schema = self.schema;
        drop(self.pg);
        drop(self.sqlite);
        drop_schema(&url, &schema).await;
    }

    async fn call_both(&self, verb: &str, params: Value) -> (Value, Value) {
        let sq = self.sqlite.call(verb, params.clone()).await;
        let pg = self.pg.call(verb, params).await;
        (sq, pg)
    }

    async fn call_both_as(
        &self,
        actor: &str,
        namespace: &str,
        verb: &str,
        params: Value,
    ) -> (Value, Value) {
        let sq = self
            .sqlite
            .call_as(actor, namespace, verb, params.clone())
            .await;
        let pg = self.pg.call_as(actor, namespace, verb, params).await;
        (sq, pg)
    }

    async fn call_both_as_visible(
        &self,
        actor: &str,
        namespace: &str,
        extra_visible: &[&str],
        verb: &str,
        params: Value,
    ) -> (Value, Value) {
        let sq = self
            .sqlite
            .call_as_visible(actor, namespace, extra_visible, verb, params.clone())
            .await;
        let pg = self
            .pg
            .call_as_visible(actor, namespace, extra_visible, verb, params)
            .await;
        (sq, pg)
    }

    async fn refused_both(&self, verb: &str, params: Value) -> (String, String) {
        let sq = self.sqlite.refused(verb, params.clone()).await;
        let pg = self.pg.refused(verb, params).await;
        (sq, pg)
    }

    async fn refused_both_as(
        &self,
        actor: &str,
        namespace: &str,
        verb: &str,
        params: Value,
    ) -> (String, String) {
        self.refused_both_as_visible(actor, namespace, &[], verb, params)
            .await
    }

    async fn refused_both_as_visible(
        &self,
        actor: &str,
        namespace: &str,
        extra_visible: &[&str],
        verb: &str,
        params: Value,
    ) -> (String, String) {
        let sq = self
            .sqlite
            .refused_as_visible(actor, namespace, extra_visible, verb, params.clone())
            .await;
        let pg = self
            .pg
            .refused_as_visible(actor, namespace, extra_visible, verb, params)
            .await;
        (sq, pg)
    }
}

/// Normalize volatile fields (timestamps, generated UUIDs) so two JSON payloads can be compared
/// for structural parity across SQLite and Postgres.
fn normalize_volatile(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for (k, v) in map.iter_mut() {
                match k.as_str() {
                    "created_at_us" | "updated_at_us" | "received_at_us" | "since_us" => {
                        if v.is_i64() {
                            *v = json!("<ts>");
                        }
                    }
                    "run_id" | "parent_run_id" | "child_run_id" | "cancelled" => {
                        if v.is_string() {
                            *v = json!("<run_id>");
                        }
                    }
                    "event_id" => {
                        if let Some(s) = v.as_str() {
                            if Uuid::parse_str(s).is_ok() {
                                *v = json!("<uuid>");
                            } else if s.starts_with("perform-start:") {
                                *v = json!("<perform-start>");
                            }
                        }
                    }
                    "reason" => {
                        if let Some(s) = v.as_str() {
                            if let Some(rest) = s.strip_prefix("parent run ") {
                                if let Some((_, tail)) = rest.split_once(" ended ") {
                                    *v = json!(format!("parent run <run_id> ended {tail}"));
                                }
                            }
                        }
                    }
                    _ => normalize_volatile(v),
                }
            }
        }
        Value::Array(items) => {
            for item in items.iter_mut() {
                normalize_volatile(item);
            }
        }
        _ => {}
    }
}

fn assert_refusal_parity(label: &str, sq_err: &str, pg_err: &str, expected_fragment: &str) {
    assert!(
        sq_err.contains(expected_fragment),
        "[{label}] SQLite refusal missing {expected_fragment:?}: {sq_err}"
    );
    assert!(
        pg_err.contains(expected_fragment),
        "[{label}] Postgres refusal missing {expected_fragment:?}: {pg_err}"
    );
    // SQLite's in-memory atomic_unit wraps inner storage errors with a writer-task rollback prefix,
    // whereas Postgres's atomic_unit returns the inner StorageError directly; the core refusal text
    // at the tail must match identically.
    assert!(
        sq_err.ends_with(pg_err),
        "[{label}] refusal core mismatch\nSQLite:   {sq_err}\nPostgres: {pg_err}"
    );
}

fn assert_json_parity(label: &str, sq: &Value, pg: &Value) {
    let mut sq_norm = sq.clone();
    let mut pg_norm = pg.clone();
    normalize_volatile(&mut sq_norm);
    normalize_volatile(&mut pg_norm);
    assert_eq!(
        sq_norm, pg_norm,
        "parity mismatch for {label}\nSQLite:   {sq_norm}\nPostgres: {pg_norm}"
    );
}

// =============================================================================
// 1. Every statement selects for both dialects and prepares on live Postgres
// =============================================================================

/// Representative typed parameter vectors for every charter statement, including NULL variants
/// for optional parameters so Postgres parameter-type inference is checked on every branch.
fn sample_params_for(query: Query) -> Vec<Vec<SqlValue>> {
    let t = |s: &str| SqlValue::Text(s.to_owned());
    let i = SqlValue::Integer;
    let b = || SqlValue::Blob(b"{}".to_vec());
    let ns = || t("[\"local\"]");
    match query {
        Query::CommandGet => vec![
            vec![t("a"), t("r"), i(0), SqlValue::Null, SqlValue::Null],
            vec![t("a"), t("run-1"), i(1), t("default"), ns()],
        ],
        Query::CommandInsert => vec![
            vec![
                t("default"),
                t("a"),
                t("req-1"),
                t("local"),
                t("charter.start"),
                t("dig"),
                b(),
                SqlValue::Null,
                i(10),
            ],
            vec![
                t("default"),
                t("a"),
                t("req-2"),
                t("local"),
                t("charter.start"),
                t("dig"),
                b(),
                t("run-1"),
                i(10),
            ],
        ],
        Query::DefinitionGet => vec![
            vec![t("default"), t("c"), i(1), SqlValue::Null],
            vec![t("default"), t("c"), i(1), ns()],
        ],
        Query::DefinitionInsert => vec![vec![
            t("default"),
            t("c"),
            i(1),
            t("local"),
            t("tmpl"),
            t("dig"),
            b(),
            t("{}"),
            t("gdig"),
            i(10),
        ]],
        Query::DefinitionLatest => vec![vec![t("default"), t("c")]],
        Query::DefinitionSourceForRun => vec![vec![t("run-1")]],
        Query::DefinitionsList => vec![vec![t("default"), ns()]],
        Query::EntriesForRun => vec![vec![t("default"), t("run-1")]],
        Query::EvidenceFind => vec![vec![
            t("default"),
            t("run-1"),
            t("prod"),
            t("kind"),
            t("src"),
            t("evt"),
        ]],
        Query::EvidenceInsert => vec![vec![
            t("default"),
            t("run-1"),
            i(1),
            t("local"),
            t("kind"),
            t("prod"),
            t("src"),
            t("evt"),
            t("dig"),
            b(),
            i(10),
        ]],
        Query::EvidenceNext => vec![vec![t("default"), t("run-1")]],
        Query::EvidenceRecent => vec![vec![t("default"), t("run-1"), i(10)]],
        Query::EvidenceSince => vec![vec![t("default"), t("run-1"), i(0)]],
        Query::GenerationTriggerFind => vec![vec![t("default"), t("caller"), t("evt")]],
        Query::GenerationTriggerInsert => vec![vec![
            t("default"),
            t("caller"),
            t("evt"),
            t("local"),
            t("dig"),
            b(),
            i(10),
        ]],
        Query::PhaseEnter => vec![vec![t("default"), t("run-1"), t("p1"), i(1), i(10)]],
        Query::PhaseInsert => vec![vec![
            t("default"),
            t("run-1"),
            t("p1"),
            t("local"),
            i(1),
            t("role"),
            t("author"),
            i(10),
        ]],
        Query::PhaseState => vec![
            vec![
                t("default"),
                t("run-1"),
                t("p1"),
                t("waiting_gate"),
                t("{}"),
                i(10),
            ],
            vec![
                t("default"),
                t("run-1"),
                t("p1"),
                t("completed"),
                SqlValue::Null,
                i(10),
            ],
        ],
        Query::PhasesForRun => vec![vec![t("default"), t("run-1")]],
        Query::RunEnd => vec![vec![t("default"), t("run-1"), t("completed"), i(10)]],
        Query::RunGet => vec![vec![t("run-1")]],
        Query::RunInsert => vec![
            vec![
                t("default"),
                t("run-1"),
                t("local"),
                t("key-1"),
                t("sub-1"),
                i(0),
                t("c"),
                i(1),
                t("ddig"),
                t("cdig"),
                b(),
                SqlValue::Null,
                i(10),
            ],
            vec![
                t("default"),
                t("run-2"),
                t("local"),
                t("key-2"),
                t("sub-1"),
                i(0),
                t("c"),
                i(1),
                t("ddig"),
                t("cdig"),
                b(),
                t("run-1"),
                i(10),
            ],
        ],
        Query::RunOpenForCharter => vec![vec![t("default"), t("c"), t("sub-1")]],
        Query::RunSetPhase => vec![vec![t("default"), t("run-1"), t("p1"), i(10)]],
        Query::RunsList => vec![
            vec![
                t("default"),
                ns(),
                SqlValue::Null,
                SqlValue::Null,
                SqlValue::Null,
                SqlValue::Null,
                i(50),
            ],
            vec![
                t("default"),
                ns(),
                t("c"),
                t("pull_request"),
                t("pr-1"),
                t("open"),
                i(50),
            ],
        ],
        Query::RunsOpenChildren => vec![vec![t("default"), t("run-1")]],
        Query::RunsOpenForSubject => vec![vec![t("default"), t("sub-1")]],
        Query::SubjectGeneration => vec![vec![t("sub-1"), t("dig"), b(), i(10), i(0)]],
        Query::SubjectGet => vec![vec![t("pull_request"), t("pr-1")]],
        Query::SubjectInsert => vec![vec![
            t("default"),
            t("sub-1"),
            t("local"),
            t("pull_request"),
            t("pr-1"),
            t("dig"),
            b(),
            i(10),
        ]],
        Query::TransitionPhase => vec![vec![
            t("default"),
            t("run-1"),
            t("p1"),
            i(0),
            t("dormant"),
            t("waiting_gate"),
            i(10),
        ]],
        Query::TransitionRun => vec![vec![
            t("default"),
            t("run-1"),
            i(0),
            t("open"),
            t("completed"),
            i(10),
        ]],
        Query::VocabulariesList => vec![vec![t("default"), ns()]],
        Query::VocabularyInsert => vec![vec![
            t("default"),
            t("v"),
            i(1),
            t("local"),
            t("dig"),
            b(),
            i(10),
        ]],
        Query::Waiting => vec![
            vec![
                t("default"),
                ns(),
                SqlValue::Null,
                SqlValue::Null,
                SqlValue::Null,
            ],
            vec![t("default"), ns(), t("c"), t("pull_request"), i(0)],
        ],
    }
}

#[tokio::test]
async fn every_statement_selects_for_both_dialects_and_prepares_on_live_postgres() {
    let Some(f) = ParityFixture::open("prepare_all").await else {
        return;
    };

    // Confirm Query::ALL covers every non-migration .sql file in sql/.
    let sql_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("sql");
    let mut disk_names = BTreeSet::new();
    for entry in std::fs::read_dir(&sql_dir).expect("read sql directory") {
        let path = entry.expect("dir entry").path();
        if path.extension().and_then(|s| s.to_str()) != Some("sql") {
            continue;
        }
        let stem = path.file_stem().and_then(|s| s.to_str()).expect("stem");
        if stem.chars().next().is_some_and(|c| c.is_ascii_digit()) {
            continue;
        }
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

        // Verify Postgres template renders cleanly with render_sql as well.
        let rendered_pg = render_sql(&pg_sql, SqlDialect::Postgres, Some(&f.schema))
            .unwrap_or_else(|err| panic!("render_sql failed for {name}: {err}"));
        assert!(
            rendered_pg.contains(&format!("\"{}\".", f.schema)),
            "rendered Postgres SQL for {name} does not qualify schema: {rendered_pg}"
        );

        for params in sample_params_for(query) {
            let sqlite_plan = sqlite_writer
                .explain(SqlStatement::new(sqlite_sql.as_ref(), params.clone()))
                .await
                .unwrap_or_else(|err| {
                    panic!("SQLite explain failed for {name} with {params:?}: {err}")
                });
            let _ = sqlite_plan;

            // EXPLAIN on Postgres runs an unnamed typed query (pooler-safe) that parses,
            // binds, type-checks all parameters, and plans every SELECT/INSERT/UPDATE.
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

// =============================================================================
// 2. Define a charter and custom vocabularies (compile, vocabulary, publish, list)
// =============================================================================

#[tokio::test]
async fn define_charter_and_vocabulary_parity() {
    let Some(f) = ParityFixture::open("define").await else {
        return;
    };

    let vocab = "\
vocabulary release_ops v1

subject release_candidate \"a release candidate\":
    producer system
    new_generation release.tagged

trigger release.tagged \"a release tag was pushed\":
    producer platform

phrase release.signed \"the release tag is signed\":
    producer platform
    outcomes pass fail
    passes pass
";
    let charter_v1 = "\
charter release_ship v1
subject release_candidate

roles:
    lead

workflow:
    phase verify by lead:
        await release.tagged
        require release.signed advisory
        when release.signed is fail: terminate \"unsigned\"
        complete
";
    let charter_v1_conflict = "\
charter release_ship v1
subject release_candidate

roles:
    lead

workflow:
    phase verify by lead:
        await release.tagged
        require release.signed advisory
        when release.signed is fail: terminate \"unsigned-v2\"
        complete
";
    let charter_v2 = "\
charter release_ship v2
subject release_candidate

roles:
    lead

workflow:
    phase verify by lead:
        await release.tagged
        require release.signed advisory
        when release.signed is fail: terminate \"unsigned-v2\"
        complete
";

    let (sq, pg) = f
        .call_both("charter.vocabulary", json!({"source": vocab}))
        .await;
    assert_eq!(sq["published"], true);
    assert_json_parity("vocabulary publish", &sq, &pg);

    // Republishing identical vocabulary is an idempotent no-op.
    let (sq, pg) = f
        .call_both("charter.vocabulary", json!({"source": vocab}))
        .await;
    assert_eq!(sq["already_published"], true);
    assert_json_parity("vocabulary republish", &sq, &pg);

    // Compile against the stored custom vocabulary.
    let (sq, pg) = f
        .call_both("charter.compile", json!({"source": charter_v1}))
        .await;
    assert_eq!(sq["valid"], true);
    assert_json_parity("compile valid", &sq, &pg);

    // Publish v1, republish v1, refuse conflicting v1, publish v2.
    let (sq, pg) = f
        .call_both("charter.publish", json!({"source": charter_v1}))
        .await;
    assert_eq!(sq["published"], true);
    assert_json_parity("publish v1", &sq, &pg);

    let (sq, pg) = f
        .call_both("charter.publish", json!({"source": charter_v1}))
        .await;
    assert_eq!(sq["already_published"], true);
    assert_json_parity("republish v1", &sq, &pg);

    let (sq_err, pg_err) = f
        .refused_both("charter.publish", json!({"source": charter_v1_conflict}))
        .await;
    assert_refusal_parity(
        "publish version_conflict",
        &sq_err,
        &pg_err,
        "version_conflict",
    );

    let (sq, pg) = f
        .call_both("charter.publish", json!({"source": charter_v2}))
        .await;
    assert_eq!(sq["published"], true);
    assert_json_parity("publish v2", &sq, &pg);

    // List definitions and vocabularies in the domain (`core` is always listed first).
    let (sq, pg) = f.call_both("charter.list", json!({})).await;
    assert_eq!(sq["charters"].as_array().unwrap().len(), 2);
    assert_eq!(sq["vocabularies"].as_array().unwrap().len(), 2);
    assert_json_parity("charter.list", &sq, &pg);

    // Another namespace sees no published charters and only the built-in `core` vocabulary.
    let (sq, pg) = f
        .call_both("charter.list", json!({"namespace": "other_ns"}))
        .await;
    assert_eq!(sq["charters"], json!([]));
    assert_eq!(sq["vocabularies"].as_array().unwrap().len(), 1);
    assert_json_parity("charter.list isolated namespace", &sq, &pg);

    f.cleanup().await;
}

// =============================================================================
// 3. Start a run, version selection, bindings, generation pinning, charter.get
// =============================================================================

#[tokio::test]
async fn start_run_and_get_parity() {
    let Some(f) = ParityFixture::open("start_run").await else {
        return;
    };

    f.call_both("charter.publish", json!({"source": PR_FIX}))
        .await;

    let start_params = json!({
        "charter": "pr_fix",
        "subject_kind": "pull_request",
        "subject_ref": PR,
        "bindings": {"author": "alice"},
        "generation": "sha-1",
    });
    let (sq_start, pg_start) = f.call_both("charter.start", start_params.clone()).await;
    assert_eq!(sq_start["started"], true);
    assert_json_parity("charter.start", &sq_start, &pg_start);

    // Starting again while open returns the existing run id without creating a second run.
    let (sq_reuse, pg_reuse) = f.call_both("charter.start", start_params).await;
    assert_eq!(sq_reuse["started"], false);
    assert_eq!(sq_reuse["run_id"], sq_start["run_id"]);
    assert_eq!(pg_reuse["run_id"], pg_start["run_id"]);
    assert_json_parity("charter.start open reuse", &sq_reuse, &pg_reuse);

    // Wrong generation is refused identically.
    let (sq_err, pg_err) = f
        .refused_both(
            "charter.start",
            json!({
                "charter": "pr_fix",
                "subject_kind": "pull_request",
                "subject_ref": PR,
                "generation": "sha-wrong",
            }),
        )
        .await;
    assert_refusal_parity(
        "start generation_mismatch",
        &sq_err,
        &pg_err,
        "generation_mismatch",
    );

    // Explicit version lookup via definition-get with NULL namespace filter.
    let (sq_ver, pg_ver) = f
        .call_both(
            "charter.start",
            json!({
                "charter": "pr_fix",
                "version": 1,
                "subject_kind": "pull_request",
                "subject_ref": "acme/widgets#99",
                "bindings": {"author": "bob"},
            }),
        )
        .await;
    assert_eq!(sq_ver["started"], true);
    assert_json_parity("charter.start explicit version", &sq_ver, &pg_ver);

    // charter.get parity on the first run.
    let sq_run = f
        .sqlite
        .call("charter.get", json!({"run_id": sq_start["run_id"]}))
        .await;
    let pg_run =
        f.pg.call("charter.get", json!({"run_id": pg_start["run_id"]}))
            .await;
    assert_json_parity("charter.get", &sq_run, &pg_run);

    f.cleanup().await;
}

// =============================================================================
// 4. Enter & transition phases (revisit loop + direct CAS transition helpers)
// =============================================================================

#[tokio::test]
async fn enter_and_transition_phases_and_direct_cas_parity() {
    let Some(f) = ParityFixture::open("phases_cas").await else {
        return;
    };

    let loop_charter = "\
charter retry_loop v1
subject pull_request

roles:
    author

workflow:
    phase check by author:
        require gate.result(name=ci) hard
        when gate.result(name=ci) is fail: goto repair
        max_rounds 2 then give_up
        goto finish
    phase repair by author:
        action fix.push by author
        goto check
    phase finish by author:
        complete
    phase give_up by author:
        terminate \"too many retries\"
";

    f.call_both("charter.publish", json!({"source": loop_charter}))
        .await;
    let (sq_start, pg_start) = f
        .call_both(
            "charter.start",
            json!({
                "charter": "retry_loop",
                "subject_kind": "pull_request",
                "subject_ref": PR,
                "generation": "g1",
                "bindings": {"author": "alice"},
            }),
        )
        .await;
    let sq_id = sq_start["run_id"].as_str().unwrap().to_owned();
    let pg_id = pg_start["run_id"].as_str().unwrap().to_owned();

    // Round 1: fail -> repair -> push -> check (round 2)
    let obs = |kind: &str, outcome: &str, args: Value, event_id: &str| {
        json!({
            "subject_kind": "pull_request",
            "subject_ref": PR,
            "kind": kind,
            "outcome": outcome,
            "args": args,
            "generation": "g1",
            "event_id": event_id,
        })
    };
    let (sq, pg) = f
        .call_both(
            "charter.observe",
            obs("gate.result", "fail", json!({"name": "ci"}), "e1"),
        )
        .await;
    assert_json_parity("round 1 fail -> repair", &sq, &pg);

    let (sq, pg) = f
        .call_both("charter.observe", obs("fix.push", "done", json!({}), "e2"))
        .await;
    assert_json_parity("round 1 repair -> check round 2", &sq, &pg);

    // Revisit of check must not reuse e1; wait for fresh evidence, then fail -> repair -> push ->
    // max_rounds 2 routes to give_up and terminates.
    let sq_mid = f.sqlite.call("charter.get", json!({"run_id": sq_id})).await;
    let pg_mid = f.pg.call("charter.get", json!({"run_id": pg_id})).await;
    assert_eq!(sq_mid["current_phase"], "check");
    assert_json_parity("mid-loop charter.get", &sq_mid, &pg_mid);

    let (sq, pg) = f
        .call_both(
            "charter.observe",
            obs("gate.result", "fail", json!({"name": "ci"}), "e3"),
        )
        .await;
    assert_json_parity("round 2 fail -> repair", &sq, &pg);

    let (sq, pg) = f
        .call_both("charter.observe", obs("fix.push", "done", json!({}), "e4"))
        .await;
    assert_json_parity("round 2 max_rounds -> terminate", &sq, &pg);

    let sq_end = f.sqlite.call("charter.get", json!({"run_id": sq_id})).await;
    let pg_end = f.pg.call("charter.get", json!({"run_id": pg_id})).await;
    assert_eq!(sq_end["state"], "terminated");
    assert_json_parity("terminated loop charter.get", &sq_end, &pg_end);

    // Direct CAS helpers: transition_phase_in_transaction_for_dialect and
    // transition_run_in_transaction_for_dialect on both SQLite and Postgres.
    let (sq_cas_run, pg_cas_run) = f
        .call_both(
            "charter.start",
            json!({
                "charter": "retry_loop",
                "subject_kind": "pull_request",
                "subject_ref": "acme/widgets#43",
                "bindings": {"author": "alice"},
            }),
        )
        .await;
    let cas_targets = [
        (
            &f.sqlite.sql,
            sq_cas_run["run_id"].as_str().unwrap().to_owned(),
        ),
        (&f.pg.sql, pg_cas_run["run_id"].as_str().unwrap().to_owned()),
    ];
    for (sql, run_id) in cas_targets {
        let dialect = sql.dialect();
        let run_id_clone = run_id.clone();
        let (phase_rev, run_rev) = *sql
            .atomic_unit(Box::new(move |writer| {
                Box::pin(async move {
                    // Query actual revision directly from charter_phases/charter_runs.
                    let (phase_query, run_query) = match dialect {
                        SqlDialect::Sqlite => (
                            render_sql(
                                "SELECT revision, state FROM {schema}.charter_phases WHERE policy_domain = ?1 AND run_id = ?2 AND phase_id = ?3",
                                dialect,
                                None,
                            )
                            .expect("sqlite render"),
                            render_sql(
                                "SELECT revision FROM {schema}.charter_runs WHERE policy_domain = ?1 AND run_id = ?2",
                                dialect,
                                None,
                            )
                            .expect("sqlite render"),
                        ),
                        SqlDialect::Postgres => (
                            "SELECT revision, state FROM {schema}.charter_phases WHERE policy_domain = ?1 AND run_id = ?2 AND phase_id = ?3".to_owned(),
                            "SELECT revision FROM {schema}.charter_runs WHERE policy_domain = ?1 AND run_id = ?2".to_owned(),
                        ),
                    };
                    let p = writer
                        .query_row(SqlStatement::new(
                            phase_query,
                            vec![
                                SqlValue::Text("default".to_owned()),
                                SqlValue::Text(run_id_clone.clone()),
                                SqlValue::Text("check".to_owned()),
                            ],
                        ))
                        .await?
                        .expect("check phase");
                    let p_rev = p.i64("revision").unwrap();
                    let next_p_rev = transition_phase_in_transaction_for_dialect(
                        writer,
                        dialect,
                        PhaseTransition {
                            policy_domain: "default",
                            run_id: &run_id_clone,
                            phase_id: "check",
                            expected_revision: p_rev,
                            expected_state: PhaseState::WaitingGate,
                            next_state: PhaseState::Ready,
                            at_us: chrono::Utc::now().timestamp_micros(),
                        },
                    )
                    .await
                    .map_err(StorageError::from)?;

                    // Stale revision must fail with RevisionConflict.
                    let conflict = transition_phase_in_transaction_for_dialect(
                        writer,
                        dialect,
                        PhaseTransition {
                            policy_domain: "default",
                            run_id: &run_id_clone,
                            phase_id: "check",
                            expected_revision: p_rev,
                            expected_state: PhaseState::Ready,
                            next_state: PhaseState::Completed,
                            at_us: chrono::Utc::now().timestamp_micros(),
                        },
                    )
                    .await;
                    assert!(matches!(
                        conflict,
                        Err(TransitionError::RevisionConflict { .. })
                    ));

                    let r = writer
                        .query_row(SqlStatement::new(
                            run_query,
                            vec![
                                SqlValue::Text("default".to_owned()),
                                SqlValue::Text(run_id_clone.clone()),
                            ],
                        ))
                        .await?
                        .expect("run row");
                    let r_rev = r.i64("revision").unwrap();
                    let next_r_rev = transition_run_in_transaction_for_dialect(
                        writer,
                        dialect,
                        RunTransition {
                            policy_domain: "default",
                            run_id: &run_id_clone,
                            expected_revision: r_rev,
                            expected_state: RunState::Open,
                            next_state: RunState::Terminated,
                            at_us: chrono::Utc::now().timestamp_micros(),
                        },
                    )
                    .await
                    .map_err(StorageError::from)?;

                    Ok(Box::new((next_p_rev, next_r_rev)) as Box<dyn std::any::Any + Send>)
                })
            }))
            .await
            .expect("CAS atomic unit")
            .downcast::<(i64, i64)>()
            .expect("downcast revisions");
        assert!(phase_rev > 0);
        assert!(run_rev > 0);
    }

    let sq_cas_after = f
        .sqlite
        .call("charter.get", json!({"run_id": sq_cas_run["run_id"]}))
        .await;
    let pg_cas_after =
        f.pg.call("charter.get", json!({"run_id": pg_cas_run["run_id"]}))
            .await;
    assert_eq!(sq_cas_after["state"], "terminated");
    assert_json_parity("CAS transitioned run view", &sq_cas_after, &pg_cas_after);

    f.cleanup().await;
}

// =============================================================================
// 5. Record and read evidence, dedup/conflict, and generation trigger
// =============================================================================

#[tokio::test]
async fn record_and_read_evidence_and_generation_trigger_parity() {
    let Some(f) = ParityFixture::open("evidence").await else {
        return;
    };

    f.call_both("charter.publish", json!({"source": PR_FIX}))
        .await;
    let (sq_start, pg_start) = f
        .call_both(
            "charter.start",
            json!({
                "charter": "pr_fix",
                "subject_kind": "pull_request",
                "subject_ref": PR,
                "generation": "head-1",
                "bindings": {"author": "alice"},
            }),
        )
        .await;

    // Record an observation with an explicit event_id.
    let first_obs = json!({
        "subject_kind": "pull_request",
        "subject_ref": PR,
        "kind": "review.decision",
        "outcome": "approve",
        "generation": "head-1",
        "event_id": "rev-1",
        "detail": {"note": "nit"},
    });
    let (sq, pg) = f.call_both("charter.observe", first_obs.clone()).await;
    assert_eq!(sq["recorded"][0]["already_recorded"], false);
    assert_json_parity("observe fresh", &sq, &pg);

    // Exact replay with same event_id deduplicates without advancing sequence.
    let (sq, pg) = f.call_both("charter.observe", first_obs).await;
    assert_eq!(sq["recorded"][0]["already_recorded"], true);
    assert_json_parity("observe dedup", &sq, &pg);

    // Same event_id with different bytes is refused as EvidenceConflict.
    let (sq_err, pg_err) = f
        .refused_both(
            "charter.observe",
            json!({
                "subject_kind": "pull_request",
                "subject_ref": PR,
                "kind": "review.decision",
                "outcome": "blocked",
                "generation": "head-1",
                "event_id": "rev-1",
            }),
        )
        .await;
    assert_refusal_parity("evidence conflict", &sq_err, &pg_err, "different bytes");

    // Read bounded evidence_limit via charter.get (exercises evidence-recent).
    let sq_recent = f
        .sqlite
        .call(
            "charter.get",
            json!({"run_id": sq_start["run_id"], "evidence_limit": 1}),
        )
        .await;
    let pg_recent =
        f.pg.call(
            "charter.get",
            json!({"run_id": pg_start["run_id"], "evidence_limit": 1}),
        )
        .await;
    assert_eq!(sq_recent["evidence"].as_array().unwrap().len(), 1);
    assert_json_parity("charter.get evidence_limit=1", &sq_recent, &pg_recent);

    // Generation trigger advances subject epoch and supersedes the open run.
    let push_obs = json!({
        "subject_kind": "pull_request",
        "subject_ref": PR,
        "kind": "pull_request.head_moved",
        "generation": "head-2",
        "event_id": "push-2",
    });
    let (sq, pg) = f.call_both("charter.observe", push_obs.clone()).await;
    assert_json_parity("generation trigger advance", &sq, &pg);

    // Replaying the same generation trigger event_id is idempotent.
    let (sq, pg) = f.call_both("charter.observe", push_obs).await;
    assert_json_parity("generation trigger replay", &sq, &pg);

    // Reusing the same generation trigger event_id with different bytes is refused.
    let (sq_err, pg_err) = f
        .refused_both(
            "charter.observe",
            json!({
                "subject_kind": "pull_request",
                "subject_ref": PR,
                "kind": "pull_request.head_moved",
                "generation": "head-3",
                "event_id": "push-2",
            }),
        )
        .await;
    assert_refusal_parity(
        "generation trigger conflict",
        &sq_err,
        &pg_err,
        "different bytes",
    );

    let sq_after = f
        .sqlite
        .call("charter.get", json!({"run_id": sq_start["run_id"]}))
        .await;
    let pg_after =
        f.pg.call("charter.get", json!({"run_id": pg_start["run_id"]}))
            .await;
    assert_eq!(sq_after["state"], "superseded");
    assert_json_parity("superseded run view", &sq_after, &pg_after);

    f.cleanup().await;
}

// =============================================================================
// 6. Commands and their replay lookup (command-get modes 0 and 1, command-insert)
// =============================================================================

#[tokio::test]
async fn commands_and_replay_lookup_parity() {
    let Some(f) = ParityFixture::open("commands").await else {
        return;
    };

    // Publish with request_id and replay.
    let pub_req = json!({"source": PR_FIX, "request_id": "req-pub-1"});
    let (sq_first, pg_first) = f.call_both("charter.publish", pub_req.clone()).await;
    assert_eq!(sq_first["published"], true);
    assert_json_parity("publish with request_id", &sq_first, &pg_first);

    let (sq_replay, pg_replay) = f.call_both("charter.publish", pub_req).await;
    assert_eq!(sq_replay["replayed"], true);
    assert_json_parity("publish replay", &sq_replay, &pg_replay);

    // Start with request_id (exercises both command-get mode 0 and mode 1 run_view_for_start).
    let start_req = json!({
        "charter": "pr_fix",
        "subject_kind": "pull_request",
        "subject_ref": PR,
        "bindings": {"author": "alice"},
        "request_id": "req-start-1",
    });
    let (sq_start, pg_start) = f.call_both("charter.start", start_req.clone()).await;
    assert_eq!(sq_start["started"], true);
    assert!(sq_start["run"].is_object());
    assert_json_parity("start with request_id", &sq_start, &pg_start);

    let (sq_start_replay, pg_start_replay) = f.call_both("charter.start", start_req).await;
    assert_eq!(sq_start_replay["replayed"], true);
    assert_eq!(sq_start_replay["run_id"], sq_start["run_id"]);
    assert_eq!(pg_start_replay["run_id"], pg_start["run_id"]);
    assert_json_parity("start replay", &sq_start_replay, &pg_start_replay);

    // Reusing request_id with different parameters must refuse identically.
    let (sq_err, pg_err) = f
        .refused_both(
            "charter.start",
            json!({
                "charter": "pr_fix",
                "subject_kind": "pull_request",
                "subject_ref": "acme/widgets#other",
                "request_id": "req-start-1",
            }),
        )
        .await;
    assert_refusal_parity(
        "start request_id_reused",
        &sq_err,
        &pg_err,
        "request_id_reused",
    );

    f.cleanup().await;
}

// =============================================================================
// 7. Waiting view with filters and commit-order cursor
// =============================================================================

#[tokio::test]
async fn waiting_view_and_cursor_parity() {
    let Some(f) = ParityFixture::open("waiting").await else {
        return;
    };

    let gated = "\
charter gated_pr v1
subject pull_request

roles:
    author

workflow:
    phase verify by author:
        require gate.result(name=lint) hard
        complete
";
    f.call_both("charter.publish", json!({"source": gated}))
        .await;

    // Empty waiting view returns a sequence-0 cc2 cursor and count 0.
    let (sq_empty, pg_empty) = f
        .call_both_as("alice", "local", "charter.waiting", json!({}))
        .await;
    assert_eq!(sq_empty["count"], 0);
    assert_eq!(waiting_cursor_seq(sq_empty["cursor"].as_str().unwrap()), 0);
    assert_json_parity("waiting empty", &sq_empty, &pg_empty);

    let (sq_start, pg_start) = f
        .call_both(
            "charter.start",
            json!({
                "charter": "gated_pr",
                "subject_kind": "pull_request",
                "subject_ref": PR,
                "bindings": {"author": "alice"},
            }),
        )
        .await;

    // Waiting view owed to alice, with charter + subject_kind + role + actor filters.
    let (sq_w1, pg_w1) = f
        .call_both_as(
            "alice",
            "local",
            "charter.waiting",
            json!({
                "charter": "gated_pr",
                "subject_kind": "pull_request",
                "role": "author",
                "actor": "alice",
            }),
        )
        .await;
    assert_eq!(sq_w1["count"], 1);
    assert_json_parity("waiting filtered open", &sq_w1, &pg_w1);

    // Caller who is not owed the phase sees nothing.
    let (sq_other, pg_other) = f
        .call_both_as("bob", "local", "charter.waiting", json!({}))
        .await;
    assert_eq!(sq_other["count"], 0);
    assert_json_parity("waiting other actor", &sq_other, &pg_other);

    let sq_cursor = sq_w1["cursor"].as_str().unwrap().to_owned();
    let pg_cursor = pg_w1["cursor"].as_str().unwrap().to_owned();
    assert_eq!(sq_cursor, pg_cursor);

    // Unchanged since cursor returns empty waiting array.
    let (sq_same, pg_same) = f
        .call_both_as(
            "alice",
            "local",
            "charter.waiting",
            json!({"changed_since": sq_cursor}),
        )
        .await;
    assert_eq!(sq_same["waiting"], json!([]));
    assert_json_parity("waiting unchanged since cursor", &sq_same, &pg_same);

    // Record a failing hard requirement so waiting_on has `blocked` and evaluation.failing_gate_ids
    // is populated by the Postgres waiting snapshot view.
    f.call_both(
        "charter.observe",
        json!({
            "subject_kind": "pull_request",
            "subject_ref": PR,
            "kind": "gate.result",
            "outcome": "fail",
            "args": {"name": "lint"},
        }),
    )
    .await;
    let (sq_blocked, pg_blocked) = f
        .call_both_as(
            "alice",
            "local",
            "charter.waiting",
            json!({"changed_since": sq_cursor}),
        )
        .await;
    assert_eq!(sq_blocked["count"], 1);
    assert_eq!(
        sq_blocked["waiting"][0]["evaluation"]["failing_gate_ids"],
        json!(["gate.result"])
    );
    assert_json_parity("waiting blocked changed_since", &sq_blocked, &pg_blocked);

    // Cancel the run and verify changed_since reports the terminal state.
    let sq_cursor2 = sq_blocked["cursor"].as_str().unwrap().to_owned();
    let pg_cursor2 = pg_blocked["cursor"].as_str().unwrap().to_owned();
    f.sqlite
        .call("charter.cancel", json!({"run_id": sq_start["run_id"]}))
        .await;
    f.pg.call("charter.cancel", json!({"run_id": pg_start["run_id"]}))
        .await;

    let sq_cancelled = f
        .sqlite
        .call_as(
            "alice",
            "local",
            "charter.waiting",
            json!({"changed_since": sq_cursor2}),
        )
        .await;
    let pg_cancelled =
        f.pg.call_as(
            "alice",
            "local",
            "charter.waiting",
            json!({"changed_since": pg_cursor2}),
        )
        .await;
    assert_eq!(sq_cancelled["waiting"][0]["state"], "cancelled");
    assert_json_parity("waiting cancelled delta", &sq_cancelled, &pg_cancelled);

    // Future cursor is refused identically.
    let future = waiting_cursor_with_seq(&sq_cursor2, i64::MAX);
    let (sq_err, pg_err) = f
        .refused_both_as(
            "alice",
            "local",
            "charter.waiting",
            json!({"changed_since": future}),
        )
        .await;
    assert!(
        sq_err.contains("changed_since is not a cursor issued by this store"),
        "{sq_err}"
    );
    assert_eq!(sq_err, pg_err);

    f.cleanup().await;
}

fn waiting_cursor_parts(cursor: &str) -> (i64, &str) {
    let rest = cursor
        .strip_prefix("cc2:")
        .unwrap_or_else(|| panic!("expected cc2: cursor, got {cursor:?}"));
    let (hex, digest) = rest
        .split_once(':')
        .unwrap_or_else(|| panic!("expected cc2:<seq>:<digest> cursor, got {cursor:?}"));
    assert_eq!(
        digest.len(),
        16,
        "expected 16-hex-char digest in cursor {cursor:?}"
    );
    assert!(
        digest
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
        "expected lowercase hex digest in cursor {cursor:?}"
    );
    let seq = i64::from_str_radix(hex, 16)
        .unwrap_or_else(|e| panic!("expected hex sequence in cursor {cursor:?}: {e}"));
    (seq, digest)
}

fn waiting_cursor_seq(cursor: &str) -> i64 {
    waiting_cursor_parts(cursor).0
}

fn waiting_cursor_with_seq(cursor: &str, seq: i64) -> String {
    let (_, digest) = waiting_cursor_parts(cursor);
    format!("cc2:{seq:x}:{digest}")
}

#[tokio::test]
async fn waiting_cursor_is_scoped_to_visible_namespaces_parity() {
    let Some(f) = ParityFixture::open("wait_ns").await else {
        return;
    };

    let shared_charter = "\
charter shared_work v1
subject pull_request

roles:
    author

workflow:
    phase work by author:
        action fix.push by author
        complete
";
    f.call_both(
        "charter.publish",
        json!({"source": PR_FIX, "namespace": "team_a"}),
    )
    .await;
    f.call_both(
        "charter.publish",
        json!({"source": PR_SPLIT, "namespace": "team_b"}),
    )
    .await;
    f.call_both(
        "charter.publish",
        json!({"source": shared_charter, "namespace": "shared"}),
    )
    .await;

    let (sq_empty, pg_empty) = f
        .call_both_as("alice", "team_a", "charter.waiting", json!({}))
        .await;
    assert_eq!(sq_empty["count"], 0);
    let empty_cursor = sq_empty["cursor"].as_str().unwrap().to_owned();
    assert_eq!(waiting_cursor_seq(&empty_cursor), 0);
    assert_json_parity("waiting empty team_a", &sq_empty, &pg_empty);

    // A write in hidden namespace team_b leaves team_a's empty cursor at sequence 0.
    let (sq_hidden, pg_hidden) = f
        .call_both(
            "charter.start",
            json!({
                "charter": "pr_split",
                "subject_kind": "pull_request",
                "subject_ref": "acme/widgets#ns-b1",
                "bindings": {"author": "bob"},
                "namespace": "team_b",
            }),
        )
        .await;
    let (sq_b1, pg_b1) = f
        .call_both_as("bob", "team_b", "charter.waiting", json!({}))
        .await;
    assert!(waiting_cursor_seq(sq_b1["cursor"].as_str().unwrap()) > 0);
    assert_json_parity("waiting team_b after start", &sq_b1, &pg_b1);

    let (sq_still_empty, pg_still_empty) = f
        .call_both_as("alice", "team_a", "charter.waiting", json!({}))
        .await;
    assert_eq!(sq_still_empty["cursor"], empty_cursor, "{sq_still_empty}");
    assert_eq!(pg_still_empty["cursor"], empty_cursor, "{pg_still_empty}");
    assert_json_parity(
        "waiting team_a still empty after hidden write",
        &sq_still_empty,
        &pg_still_empty,
    );

    // A write in team_a advances team_a's cursor.
    let (sq_run_a, pg_run_a) = f
        .call_both(
            "charter.start",
            json!({
                "charter": "pr_fix",
                "subject_kind": "pull_request",
                "subject_ref": "acme/widgets#ns-a1",
                "bindings": {"author": "alice"},
                "namespace": "team_a",
            }),
        )
        .await;
    let (sq_a1, pg_a1) = f
        .call_both_as("alice", "team_a", "charter.waiting", json!({}))
        .await;
    assert_eq!(sq_a1["count"], 1);
    let cursor_a1 = sq_a1["cursor"].as_str().unwrap().to_owned();
    assert!(waiting_cursor_seq(&cursor_a1) > 0);
    assert_json_parity("waiting team_a after own start", &sq_a1, &pg_a1);

    // Optional charter and subject_kind filters narrow rows, not the cursor.
    let (sq_by_charter, pg_by_charter) = f
        .call_both_as(
            "alice",
            "team_a",
            "charter.waiting",
            json!({"charter": "pr_split"}),
        )
        .await;
    assert_eq!(sq_by_charter["count"], 0);
    assert_eq!(sq_by_charter["cursor"], cursor_a1);
    assert_json_parity(
        "waiting team_a filtered by charter",
        &sq_by_charter,
        &pg_by_charter,
    );
    let (sq_by_kind, pg_by_kind) = f
        .call_both_as(
            "alice",
            "team_a",
            "charter.waiting",
            json!({"subject_kind": "task"}),
        )
        .await;
    assert_eq!(sq_by_kind["count"], 0);
    assert_eq!(sq_by_kind["cursor"], cursor_a1);
    assert_json_parity(
        "waiting team_a filtered by subject_kind",
        &sq_by_kind,
        &pg_by_kind,
    );

    // Another write in hidden namespace team_b does not change team_a's cursor.
    f.sqlite
        .call(
            "charter.cancel",
            json!({"run_id": sq_hidden["run_id"], "namespace": "team_b"}),
        )
        .await;
    f.pg.call(
        "charter.cancel",
        json!({"run_id": pg_hidden["run_id"], "namespace": "team_b"}),
    )
    .await;
    let (sq_b2, pg_b2) = f
        .call_both_as("bob", "team_b", "charter.waiting", json!({}))
        .await;
    assert!(waiting_cursor_seq(sq_b2["cursor"].as_str().unwrap()) > waiting_cursor_seq(&cursor_a1));
    assert_json_parity("waiting team_b after cancel", &sq_b2, &pg_b2);

    let (sq_after_hidden, pg_after_hidden) = f
        .call_both_as("alice", "team_a", "charter.waiting", json!({}))
        .await;
    assert_eq!(sq_after_hidden["cursor"], cursor_a1, "{sq_after_hidden}");
    assert_eq!(pg_after_hidden["cursor"], cursor_a1, "{pg_after_hidden}");
    assert_json_parity(
        "waiting team_a unchanged after hidden cancel",
        &sq_after_hidden,
        &pg_after_hidden,
    );

    // Earlier cursor stays accepted as changed_since after hidden writes and returns nothing new.
    let (sq_unchanged, pg_unchanged) = f
        .call_both_as(
            "alice",
            "team_a",
            "charter.waiting",
            json!({"changed_since": cursor_a1}),
        )
        .await;
    assert_eq!(sq_unchanged["waiting"], json!([]));
    assert_eq!(sq_unchanged["cursor"], cursor_a1);
    assert_json_parity(
        "waiting team_a changed_since after hidden writes",
        &sq_unchanged,
        &pg_unchanged,
    );

    // Extra visible namespace advances a caller with visibility, not one without.
    f.call_both(
        "charter.start",
        json!({
            "charter": "shared_work",
            "subject_kind": "pull_request",
            "subject_ref": "acme/widgets#ns-shared",
            "bindings": {"author": "alice"},
            "namespace": "shared",
        }),
    )
    .await;
    let (sq_iso, pg_iso) = f
        .call_both_as("alice", "team_a", "charter.waiting", json!({}))
        .await;
    assert_eq!(sq_iso["cursor"], cursor_a1);
    assert_json_parity("waiting team_a ignores shared", &sq_iso, &pg_iso);

    let (mut sq_shared, mut pg_shared) = f
        .call_both_as_visible("alice", "team_a", &["shared"], "charter.waiting", json!({}))
        .await;
    assert_eq!(sq_shared["count"], 2);
    assert!(
        waiting_cursor_seq(sq_shared["cursor"].as_str().unwrap()) > waiting_cursor_seq(&cursor_a1)
    );
    // `waiting` has no outer ORDER BY and `run_id` is a random UUID per backend, so sort the
    // multi-run array by charter before checking structural parity.
    for payload in [&mut sq_shared, &mut pg_shared] {
        payload["waiting"]
            .as_array_mut()
            .unwrap()
            .sort_by(|a, b| a["charter"].as_str().cmp(&b["charter"].as_str()));
    }
    assert_json_parity("waiting team_a with visible shared", &sq_shared, &pg_shared);

    // A write in team_a itself advances team_a's cursor and surfaces under changed_since.
    f.sqlite
        .call(
            "charter.cancel",
            json!({"run_id": sq_run_a["run_id"], "namespace": "team_a"}),
        )
        .await;
    f.pg.call(
        "charter.cancel",
        json!({"run_id": pg_run_a["run_id"], "namespace": "team_a"}),
    )
    .await;
    let (sq_changed, pg_changed) = f
        .call_both_as(
            "alice",
            "team_a",
            "charter.waiting",
            json!({"changed_since": cursor_a1}),
        )
        .await;
    assert_eq!(sq_changed["count"], 1);
    assert_eq!(sq_changed["waiting"][0]["state"], "cancelled");
    assert!(
        waiting_cursor_seq(sq_changed["cursor"].as_str().unwrap()) > waiting_cursor_seq(&cursor_a1)
    );
    assert_json_parity(
        "waiting team_a changed_since after own cancel",
        &sq_changed,
        &pg_changed,
    );

    f.cleanup().await;
}

#[tokio::test]
async fn waiting_cursor_is_scoped_to_policy_domain_parity() {
    let Some(f) = ParityFixture::open("wait_dom").await else {
        return;
    };

    f.call_both(
        "charter.publish",
        json!({"source": PR_FIX, "domain": "alpha"}),
    )
    .await;
    f.call_both(
        "charter.publish",
        json!({"source": PR_FIX, "domain": "beta"}),
    )
    .await;

    let (sq_alpha_run, pg_alpha_run) = f
        .call_both(
            "charter.start",
            json!({
                "charter": "pr_fix",
                "subject_kind": "pull_request",
                "subject_ref": "acme/widgets#dom-alpha",
                "bindings": {"author": "alice"},
                "domain": "alpha",
            }),
        )
        .await;
    let (sq_alpha_1, pg_alpha_1) = f
        .call_both_as(
            "alice",
            "local",
            "charter.waiting",
            json!({"domain": "alpha"}),
        )
        .await;
    assert_eq!(sq_alpha_1["count"], 1);
    let cursor_alpha_1 = sq_alpha_1["cursor"].as_str().unwrap().to_owned();
    assert!(waiting_cursor_seq(&cursor_alpha_1) > 0);
    assert_json_parity("waiting alpha after start", &sq_alpha_1, &pg_alpha_1);

    // Another policy domain with no changes stays at sequence 0.
    let (sq_beta_empty, pg_beta_empty) = f
        .call_both_as(
            "alice",
            "local",
            "charter.waiting",
            json!({"domain": "beta"}),
        )
        .await;
    assert_eq!(sq_beta_empty["count"], 0);
    assert_eq!(
        waiting_cursor_seq(sq_beta_empty["cursor"].as_str().unwrap()),
        0,
        "{sq_beta_empty}"
    );
    assert_eq!(
        waiting_cursor_seq(pg_beta_empty["cursor"].as_str().unwrap()),
        0,
        "{pg_beta_empty}"
    );
    assert_json_parity("waiting beta empty", &sq_beta_empty, &pg_beta_empty);

    // A write in domain beta advances beta's cursor without changing alpha's cursor.
    f.call_both(
        "charter.start",
        json!({
            "charter": "pr_fix",
            "subject_kind": "pull_request",
            "subject_ref": "acme/widgets#dom-beta",
            "bindings": {"author": "alice"},
            "domain": "beta",
        }),
    )
    .await;
    let (sq_beta_1, pg_beta_1) = f
        .call_both_as(
            "alice",
            "local",
            "charter.waiting",
            json!({"domain": "beta"}),
        )
        .await;
    let cursor_beta_1 = sq_beta_1["cursor"].as_str().unwrap().to_owned();
    assert!(waiting_cursor_seq(&cursor_beta_1) > waiting_cursor_seq(&cursor_alpha_1));
    assert_json_parity("waiting beta after start", &sq_beta_1, &pg_beta_1);

    let (sq_alpha_after_beta, pg_alpha_after_beta) = f
        .call_both_as(
            "alice",
            "local",
            "charter.waiting",
            json!({"domain": "alpha"}),
        )
        .await;
    assert_eq!(
        sq_alpha_after_beta["cursor"], cursor_alpha_1,
        "{sq_alpha_after_beta}"
    );
    assert_eq!(
        pg_alpha_after_beta["cursor"], cursor_alpha_1,
        "{pg_alpha_after_beta}"
    );
    assert_json_parity(
        "waiting alpha unchanged after beta write",
        &sq_alpha_after_beta,
        &pg_alpha_after_beta,
    );

    let (sq_alpha_unchanged, pg_alpha_unchanged) = f
        .call_both_as(
            "alice",
            "local",
            "charter.waiting",
            json!({"domain": "alpha", "changed_since": cursor_alpha_1}),
        )
        .await;
    assert_eq!(sq_alpha_unchanged["waiting"], json!([]));
    assert_eq!(sq_alpha_unchanged["cursor"], cursor_alpha_1);
    assert_json_parity(
        "waiting alpha changed_since after beta write",
        &sq_alpha_unchanged,
        &pg_alpha_unchanged,
    );

    // A write in domain alpha advances alpha's cursor while leaving beta's cursor unchanged.
    f.sqlite
        .call(
            "charter.cancel",
            json!({"run_id": sq_alpha_run["run_id"], "domain": "alpha"}),
        )
        .await;
    f.pg.call(
        "charter.cancel",
        json!({"run_id": pg_alpha_run["run_id"], "domain": "alpha"}),
    )
    .await;
    let (sq_alpha_changed, pg_alpha_changed) = f
        .call_both_as(
            "alice",
            "local",
            "charter.waiting",
            json!({"domain": "alpha", "changed_since": cursor_alpha_1}),
        )
        .await;
    assert_eq!(sq_alpha_changed["count"], 1);
    assert_eq!(sq_alpha_changed["waiting"][0]["state"], "cancelled");
    assert!(
        waiting_cursor_seq(sq_alpha_changed["cursor"].as_str().unwrap())
            > waiting_cursor_seq(&cursor_alpha_1)
    );
    assert_json_parity(
        "waiting alpha changed_since after own cancel",
        &sq_alpha_changed,
        &pg_alpha_changed,
    );

    let (sq_beta_still, pg_beta_still) = f
        .call_both_as(
            "alice",
            "local",
            "charter.waiting",
            json!({"domain": "beta"}),
        )
        .await;
    assert_eq!(sq_beta_still["cursor"], cursor_beta_1);
    assert_json_parity(
        "waiting beta unchanged after alpha cancel",
        &sq_beta_still,
        &pg_beta_still,
    );

    f.cleanup().await;
}

#[tokio::test]
async fn waiting_refuses_changed_since_above_scoped_cursor_parity() {
    let Some(f) = ParityFixture::open("wait_probe").await else {
        return;
    };

    f.call_both(
        "charter.publish",
        json!({"source": PR_FIX, "namespace": "team_a"}),
    )
    .await;
    f.call_both(
        "charter.publish",
        json!({"source": PR_SPLIT, "namespace": "team_b"}),
    )
    .await;
    f.call_both(
        "charter.publish",
        json!({"source": PR_FIX, "namespace": "team_a", "domain": "other_domain"}),
    )
    .await;

    // Populate a hidden namespace so global max > 0 while team_a's scoped max is still 0.
    f.call_both(
        "charter.start",
        json!({
            "charter": "pr_split",
            "subject_kind": "pull_request",
            "subject_ref": "acme/widgets#probe-b1",
            "bindings": {"author": "bob"},
            "namespace": "team_b",
        }),
    )
    .await;
    let (sq_hidden_w, pg_hidden_w) = f
        .call_both_as("bob", "team_b", "charter.waiting", json!({}))
        .await;
    let hidden_cursor = sq_hidden_w["cursor"].as_str().unwrap().to_owned();
    assert!(waiting_cursor_seq(&hidden_cursor) > 0);
    assert_json_parity("waiting team_b probe setup", &sq_hidden_w, &pg_hidden_w);

    // team_a (empty scope) refuses same-scope probes above 0 even though global max > 0,
    // refuses another namespace's cursor by population mismatch, and accepts its own sequence-0 cursor.
    let (sq_empty_a, pg_empty_a) = f
        .call_both_as("alice", "team_a", "charter.waiting", json!({}))
        .await;
    let empty_cursor = sq_empty_a["cursor"].as_str().unwrap().to_owned();
    assert_eq!(waiting_cursor_seq(&empty_cursor), 0);
    assert_json_parity("waiting team_a empty baseline", &sq_empty_a, &pg_empty_a);

    let probe_one = waiting_cursor_with_seq(&empty_cursor, 1);
    let (sq_err_one, pg_err_one) = f
        .refused_both_as(
            "alice",
            "team_a",
            "charter.waiting",
            json!({"changed_since": probe_one}),
        )
        .await;
    assert_refusal_parity(
        "waiting probe seq 1 on empty scope",
        &sq_err_one,
        &pg_err_one,
        "changed_since is not a cursor issued by this store",
    );
    let (sq_err_hidden, pg_err_hidden) = f
        .refused_both_as(
            "alice",
            "team_a",
            "charter.waiting",
            json!({"changed_since": hidden_cursor}),
        )
        .await;
    assert_refusal_parity(
        "waiting probe hidden cursor on empty scope",
        &sq_err_hidden,
        &pg_err_hidden,
        "changed_since was issued for another visible set; read without it",
    );

    let (sq_zero, pg_zero) = f
        .call_both_as(
            "alice",
            "team_a",
            "charter.waiting",
            json!({"changed_since": empty_cursor}),
        )
        .await;
    assert_eq!(sq_zero["waiting"], json!([]));
    assert_eq!(sq_zero["cursor"], empty_cursor);
    assert_json_parity(
        "waiting team_a empty changed_since own sequence 0",
        &sq_zero,
        &pg_zero,
    );

    // Advance team_a's scope, then write in both another namespace and another domain so global
    // max exceeds team_a's scoped max.
    f.call_both(
        "charter.start",
        json!({
            "charter": "pr_fix",
            "subject_kind": "pull_request",
            "subject_ref": "acme/widgets#probe-a1",
            "bindings": {"author": "alice"},
            "namespace": "team_a",
        }),
    )
    .await;
    let (sq_scoped_w, pg_scoped_w) = f
        .call_both_as("alice", "team_a", "charter.waiting", json!({}))
        .await;
    let scoped_cursor = sq_scoped_w["cursor"].as_str().unwrap().to_owned();
    let scoped_seq = waiting_cursor_seq(&scoped_cursor);
    assert!(scoped_seq > 0);
    assert_json_parity("waiting team_a scoped baseline", &sq_scoped_w, &pg_scoped_w);

    f.call_both(
        "charter.start",
        json!({
            "charter": "pr_split",
            "subject_kind": "pull_request",
            "subject_ref": "acme/widgets#probe-b2",
            "bindings": {"author": "bob"},
            "namespace": "team_b",
        }),
    )
    .await;
    f.call_both(
        "charter.start",
        json!({
            "charter": "pr_fix",
            "subject_kind": "pull_request",
            "subject_ref": "acme/widgets#probe-dom",
            "bindings": {"author": "alice"},
            "namespace": "team_a",
            "domain": "other_domain",
        }),
    )
    .await;
    let (sq_other_dom, pg_other_dom) = f
        .call_both_as(
            "alice",
            "team_a",
            "charter.waiting",
            json!({"domain": "other_domain"}),
        )
        .await;
    let other_domain_cursor = sq_other_dom["cursor"].as_str().unwrap().to_owned();
    assert!(waiting_cursor_seq(&other_domain_cursor) > scoped_seq);
    assert_json_parity(
        "waiting other_domain higher cursor",
        &sq_other_dom,
        &pg_other_dom,
    );

    // team_a's own earlier cursor stays accepted.
    let (sq_ok, pg_ok) = f
        .call_both_as(
            "alice",
            "team_a",
            "charter.waiting",
            json!({"changed_since": scoped_cursor}),
        )
        .await;
    assert_eq!(sq_ok["waiting"], json!([]));
    assert_eq!(sq_ok["cursor"], scoped_cursor);
    assert_json_parity("waiting team_a own cursor accepted", &sq_ok, &pg_ok);

    // Probing scoped_seq + 1 or the higher global sequence with team_a's own digest is refused
    // as out-of-range; presenting another domain's cursor is refused by population mismatch.
    let probe_next = waiting_cursor_with_seq(&scoped_cursor, scoped_seq + 1);
    let (sq_err_next, pg_err_next) = f
        .refused_both_as(
            "alice",
            "team_a",
            "charter.waiting",
            json!({"changed_since": probe_next}),
        )
        .await;
    assert_refusal_parity(
        "waiting probe scoped_seq + 1",
        &sq_err_next,
        &pg_err_next,
        "changed_since is not a cursor issued by this store",
    );
    let probe_global_seq =
        waiting_cursor_with_seq(&scoped_cursor, waiting_cursor_seq(&other_domain_cursor));
    let (sq_err_global_seq, pg_err_global_seq) = f
        .refused_both_as(
            "alice",
            "team_a",
            "charter.waiting",
            json!({"changed_since": probe_global_seq}),
        )
        .await;
    assert_refusal_parity(
        "waiting probe global sequence with own digest",
        &sq_err_global_seq,
        &pg_err_global_seq,
        "changed_since is not a cursor issued by this store",
    );
    let (sq_err_other_domain, pg_err_other_domain) = f
        .refused_both_as(
            "alice",
            "team_a",
            "charter.waiting",
            json!({"changed_since": other_domain_cursor}),
        )
        .await;
    assert_refusal_parity(
        "waiting probe other domain cursor",
        &sq_err_other_domain,
        &pg_err_other_domain,
        "changed_since was issued for another visible set; read without it",
    );

    f.cleanup().await;
}

#[tokio::test]
async fn waiting_cursor_is_bound_to_visible_population_parity() {
    let Some(f) = ParityFixture::open("wait_pop").await else {
        return;
    };

    f.call_both(
        "charter.publish",
        json!({"source": PR_FIX, "namespace": "team_a"}),
    )
    .await;
    f.call_both(
        "charter.publish",
        json!({"source": PR_SPLIT, "namespace": "team_b"}),
    )
    .await;
    f.call_both(
        "charter.publish",
        json!({"source": PR_FIX, "namespace": "team_a", "domain": "alpha"}),
    )
    .await;
    f.call_both(
        "charter.publish",
        json!({"source": PR_FIX, "namespace": "team_a", "domain": "beta"}),
    )
    .await;

    // Seed team_b first (lower commit_order), then team_a (higher commit_order).
    let (sq_run_b, pg_run_b) = f
        .call_both(
            "charter.start",
            json!({
                "charter": "pr_split",
                "subject_kind": "pull_request",
                "subject_ref": "acme/widgets#pop-b1",
                "bindings": {"author": "alice"},
                "namespace": "team_b",
            }),
        )
        .await;
    let (sq_run_a, pg_run_a) = f
        .call_both(
            "charter.start",
            json!({
                "charter": "pr_fix",
                "subject_kind": "pull_request",
                "subject_ref": "acme/widgets#pop-a1",
                "bindings": {"author": "alice"},
                "namespace": "team_a",
            }),
        )
        .await;

    let (sq_only_a, pg_only_a) = f
        .call_both_as("alice", "team_a", "charter.waiting", json!({}))
        .await;
    let cursor_a = sq_only_a["cursor"].as_str().unwrap().to_owned();
    assert!(
        cursor_a.starts_with("cc2:"),
        "expected cc2 cursor: {cursor_a}"
    );
    assert_json_parity("waiting only team_a", &sq_only_a, &pg_only_a);

    // Growing the visible set ({team_a} -> {team_a, team_b}) refuses cursor_a by name.
    let (sq_grow, pg_grow) = f
        .refused_both_as_visible(
            "alice",
            "team_a",
            &["team_b"],
            "charter.waiting",
            json!({"changed_since": cursor_a}),
        )
        .await;
    assert_refusal_parity(
        "waiting grow visible set",
        &sq_grow,
        &pg_grow,
        "changed_since was issued for another visible set; read without it",
    );

    // Advance team_b so {team_a, team_b} has a higher cursor than {team_a}.
    f.sqlite
        .call(
            "charter.cancel",
            json!({"run_id": sq_run_b["run_id"], "namespace": "team_b"}),
        )
        .await;
    f.pg.call(
        "charter.cancel",
        json!({"run_id": pg_run_b["run_id"], "namespace": "team_b"}),
    )
    .await;

    let (sq_both_ab, pg_both_ab) = f
        .call_both_as_visible("alice", "team_a", &["team_b"], "charter.waiting", json!({}))
        .await;
    let cursor_ab = sq_both_ab["cursor"].as_str().unwrap().to_owned();
    assert!(
        cursor_ab.starts_with("cc2:"),
        "expected cc2 cursor: {cursor_ab}"
    );
    assert_json_parity("waiting team_a + team_b", &sq_both_ab, &pg_both_ab);

    // Shrinking ({team_a, team_b} -> {team_a}) refuses cursor_ab by name.
    let (sq_shrink, pg_shrink) = f
        .refused_both_as(
            "alice",
            "team_a",
            "charter.waiting",
            json!({"changed_since": cursor_ab}),
        )
        .await;
    assert_refusal_parity(
        "waiting shrink visible set",
        &sq_shrink,
        &pg_shrink,
        "changed_since was issued for another visible set; read without it",
    );

    // Same visible set (even in reversed order / with duplicates) accepts cursor_ab and returns
    // deltas after a change in scope.
    let (sq_same, pg_same) = f
        .call_both_as_visible(
            "alice",
            "team_b",
            &["team_a", "team_b"],
            "charter.waiting",
            json!({"changed_since": cursor_ab}),
        )
        .await;
    assert_eq!(sq_same["waiting"], json!([]));
    assert_eq!(sq_same["cursor"], cursor_ab);
    assert_json_parity("waiting same set reversed order", &sq_same, &pg_same);

    // Optional charter and subject_kind filters keep the exact cursor and digest.
    let (sq_filtered, pg_filtered) = f
        .call_both_as_visible(
            "alice",
            "team_a",
            &["team_b"],
            "charter.waiting",
            json!({"charter": "pr_split", "subject_kind": "task"}),
        )
        .await;
    assert_eq!(sq_filtered["cursor"], cursor_ab);
    assert_json_parity(
        "waiting optional filters keep digest",
        &sq_filtered,
        &pg_filtered,
    );

    f.sqlite
        .call(
            "charter.cancel",
            json!({"run_id": sq_run_a["run_id"], "namespace": "team_a"}),
        )
        .await;
    f.pg.call(
        "charter.cancel",
        json!({"run_id": pg_run_a["run_id"], "namespace": "team_a"}),
    )
    .await;
    let (sq_delta, pg_delta) = f
        .call_both_as_visible(
            "alice",
            "team_a",
            &["team_b"],
            "charter.waiting",
            json!({"changed_since": cursor_ab}),
        )
        .await;
    assert_eq!(sq_delta["count"], 1);
    assert_eq!(sq_delta["waiting"][0]["state"], "cancelled");
    assert_json_parity("waiting same set delta", &sq_delta, &pg_delta);

    // Shrinking after team_a advances above cursor_ab's commit_order still refuses by name.
    let (sq_shrink_after, pg_shrink_after) = f
        .refused_both_as(
            "alice",
            "team_a",
            "charter.waiting",
            json!({"changed_since": cursor_ab}),
        )
        .await;
    assert_refusal_parity(
        "waiting shrink after own advance",
        &sq_shrink_after,
        &pg_shrink_after,
        "changed_since was issued for another visible set; read without it",
    );

    // Legacy cc1 cursors are refused with the population-mismatch message.
    for legacy in ["cc1:0", "cc1:1"] {
        let (sq_cc1, pg_cc1) = f
            .refused_both_as(
                "alice",
                "team_a",
                "charter.waiting",
                json!({"changed_since": legacy}),
            )
            .await;
        assert_refusal_parity(
            &format!("waiting legacy {legacy}"),
            &sq_cc1,
            &pg_cc1,
            "changed_since was issued for another visible set; read without it",
        );
    }

    // Cursor issued in policy domain alpha is refused in policy domain beta.
    f.call_both(
        "charter.start",
        json!({
            "charter": "pr_fix",
            "subject_kind": "pull_request",
            "subject_ref": "acme/widgets#pop-alpha",
            "bindings": {"author": "alice"},
            "namespace": "team_a",
            "domain": "alpha",
        }),
    )
    .await;
    let (sq_alpha, pg_alpha) = f
        .call_both_as(
            "alice",
            "team_a",
            "charter.waiting",
            json!({"domain": "alpha"}),
        )
        .await;
    let cursor_alpha = sq_alpha["cursor"].as_str().unwrap().to_owned();
    assert_json_parity("waiting domain alpha cursor", &sq_alpha, &pg_alpha);

    f.call_both(
        "charter.start",
        json!({
            "charter": "pr_fix",
            "subject_kind": "pull_request",
            "subject_ref": "acme/widgets#pop-beta",
            "bindings": {"author": "alice"},
            "namespace": "team_a",
            "domain": "beta",
        }),
    )
    .await;
    let (sq_dom_err, pg_dom_err) = f
        .refused_both_as(
            "alice",
            "team_a",
            "charter.waiting",
            json!({"domain": "beta", "changed_since": cursor_alpha}),
        )
        .await;
    assert_refusal_parity(
        "waiting cross-domain cursor",
        &sq_dom_err,
        &pg_dom_err,
        "changed_since was issued for another visible set; read without it",
    );

    // Malformed cursors keep the syntax refusal identically on both backends.
    for malformed in [
        "not-a-cursor",
        "cc1:xyz",
        "cc2:0",
        "cc2:0:",
        "cc2:0:nothex0000000000",
        "cc2:01:0123456789abcdef",
        "cc2:0:0123456789ABCDEF",
        "cc2:0:0123456789abcde",
    ] {
        let (sq_bad, pg_bad) = f
            .refused_both_as(
                "alice",
                "team_a",
                "charter.waiting",
                json!({"changed_since": malformed}),
            )
            .await;
        assert_refusal_parity(
            &format!("waiting malformed {malformed}"),
            &sq_bad,
            &pg_bad,
            "changed_since must be a cursor returned by charter.waiting",
        );
    }

    f.cleanup().await;
}

#[tokio::test]
async fn postgres_waiting_changes_serialize_concurrent_commit_order() {
    let Some(url) = live_url() else {
        return;
    };
    let schema = fresh_schema("wait_ord");
    let pg = BackendInstance::new_postgres(&url, &schema).await;

    pg.call("charter.publish", json!({"source": PR_FIX})).await;
    let run_1 = pg
        .call(
            "charter.start",
            json!({
                "charter": "pr_fix",
                "subject_kind": "pull_request",
                "subject_ref": "acme/widgets#ord-1",
                "bindings": {"author": "alice"},
            }),
        )
        .await["run_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let run_2 = pg
        .call(
            "charter.start",
            json!({
                "charter": "pr_fix",
                "subject_kind": "pull_request",
                "subject_ref": "acme/widgets#ord-2",
                "bindings": {"author": "alice"},
            }),
        )
        .await["run_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let baseline = pg
        .call_as("alice", "local", "charter.waiting", json!({}))
        .await;
    assert_eq!(baseline["count"], 2, "{baseline}");
    let cursor_0 = baseline["cursor"].as_str().unwrap().to_owned();

    let mut conn1 = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open conn1");
    let mut conn2 = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open conn2");

    let update_run_sql = |run_id: &str| {
        format!(
            "UPDATE \"{schema}\".charter_runs \
             SET state = 'cancelled', terminal_outcome = 'cancelled', \
                 revision = revision + 1, updated_at_us = updated_at_us + 1 \
             WHERE policy_domain = 'default' AND run_id = '{run_id}'"
        )
    };
    let max_order_sql = |run_id: &str| {
        format!(
            "SELECT max(commit_order) FROM \"{schema}\".charter_waiting_changes \
             WHERE run_id = '{run_id}'"
        )
    };

    // Transaction 1 updates run_1 (inserting into charter_waiting_changes via trigger) and stays open.
    let tx1 = conn1
        .write_transaction("waiting_order_tx1")
        .await
        .expect("start tx1");
    tx1.batch_execute(&update_run_sql(&run_1))
        .await
        .expect("tx1 update run_1");
    let tx1_order: i64 = tx1
        .query_typed(&max_order_sql(&run_1), &[])
        .await
        .expect("read tx1 commit_order")[0]
        .get(0);

    // Transaction 2 on a separate connection must wait rather than take and commit a higher
    // commit_order while transaction 1 is still open.
    let tx2 = conn2
        .write_transaction("waiting_order_tx2_blocked")
        .await
        .expect("start tx2");
    tx2.batch_execute("SET LOCAL lock_timeout = '150ms'")
        .await
        .expect("set lock_timeout on tx2");
    let tx2_err = tx2
        .batch_execute(&update_run_sql(&run_2))
        .await
        .expect_err("tx2 must block on waiting-changes lock while tx1 is open");
    let db_err = tx2_err
        .as_db_error()
        .unwrap_or_else(|| panic!("expected Postgres lock timeout error, got {tx2_err}"));
    assert_eq!(
        db_err.code().code(),
        "55P03",
        "expected lock_not_available (55P03), got {db_err}"
    );
    assert!(
        db_err.message().contains("lock timeout"),
        "expected lock timeout message, got {db_err}"
    );
    tx2.rollback().await.expect("rollback timed-out tx2");

    // While tx1 is still open, a reader sees no change above cursor_0 and cannot receive a cursor
    // above tx1's uncommitted commit_order.
    let mid_read = pg
        .call_as(
            "alice",
            "local",
            "charter.waiting",
            json!({"changed_since": cursor_0}),
        )
        .await;
    assert_eq!(mid_read["count"], 0, "{mid_read}");
    assert_eq!(mid_read["cursor"], cursor_0, "{mid_read}");

    // Commit tx1; tx2 now succeeds and receives the next commit_order.
    tx1.commit().await.expect("commit tx1");

    let tx2_retry = conn2
        .write_transaction("waiting_order_tx2_retry")
        .await
        .expect("start tx2 retry");
    tx2_retry
        .batch_execute("SET LOCAL lock_timeout = '5s'")
        .await
        .expect("set lock_timeout on tx2 retry");
    tx2_retry
        .batch_execute(&update_run_sql(&run_2))
        .await
        .expect("tx2 retry update run_2 succeeds after tx1 commits");
    let tx2_order: i64 = tx2_retry
        .query_typed(&max_order_sql(&run_2), &[])
        .await
        .expect("read tx2 commit_order")[0]
        .get(0);
    tx2_retry.commit().await.expect("commit tx2 retry");

    assert_eq!(
        tx2_order,
        tx1_order + 1,
        "tx2 must allocate commit_order only after acquiring the lock (tx1={tx1_order}, tx2={tx2_order})"
    );

    // A delta read from cursor_0 after both commit sees both cancelled runs and advances to tx2_order.
    let after_both = pg
        .call_as(
            "alice",
            "local",
            "charter.waiting",
            json!({"changed_since": cursor_0}),
        )
        .await;
    assert_eq!(after_both["count"], 2, "{after_both}");
    let seen_ids: BTreeSet<String> = after_both["waiting"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            assert_eq!(row["state"], "cancelled", "{row}");
            row["run_id"].as_str().unwrap().to_owned()
        })
        .collect();
    assert_eq!(
        seen_ids,
        BTreeSet::from([run_1, run_2]),
        "reader after both commits must see both changes"
    );
    let final_cursor = after_both["cursor"].as_str().unwrap();
    let final_seq = waiting_cursor_seq(final_cursor);
    assert_eq!(final_seq, tx2_order, "{after_both}");

    drop(conn2);
    drop(conn1);
    drop(pg);
    drop_schema(&url, &schema).await;
}

// =============================================================================
// 8. List runs with every filter combination
// =============================================================================

#[tokio::test]
async fn list_runs_with_each_filter_parity() {
    let Some(f) = ParityFixture::open("runs_list").await else {
        return;
    };

    let task_charter = "\
charter task_done v1
subject task

workflow:
    phase finish:
        await message.arrived
        complete
";
    f.call_both("charter.publish", json!({"source": PR_FIX}))
        .await;
    f.call_both("charter.publish", json!({"source": task_charter}))
        .await;

    let (sq_r1, pg_r1) = f
        .call_both(
            "charter.start",
            json!({
                "charter": "pr_fix",
                "subject_kind": "pull_request",
                "subject_ref": "acme/widgets#1",
                "bindings": {"author": "alice"},
            }),
        )
        .await;
    let (sq_r2, pg_r2) = f
        .call_both(
            "charter.start",
            json!({
                "charter": "pr_fix",
                "subject_kind": "pull_request",
                "subject_ref": "acme/widgets#2",
                "bindings": {"author": "alice"},
            }),
        )
        .await;
    f.call_both(
        "charter.start",
        json!({
            "charter": "task_done",
            "subject_kind": "task",
            "subject_ref": "task-1",
        }),
    )
    .await;

    // Cancel r1 so we have both open and cancelled runs.
    f.sqlite
        .call("charter.cancel", json!({"run_id": sq_r1["run_id"]}))
        .await;
    f.pg.call("charter.cancel", json!({"run_id": pg_r1["run_id"]}))
        .await;
    let _ = (sq_r2, pg_r2);

    for (label, filter) in [
        ("unfiltered", json!({})),
        ("by charter", json!({"charter": "pr_fix"})),
        ("by subject_kind", json!({"subject_kind": "task"})),
        ("by subject_ref", json!({"subject_ref": "acme/widgets#2"})),
        ("by state open", json!({"state": "open"})),
        ("by state cancelled", json!({"state": "cancelled"})),
        (
            "combined filters",
            json!({
                "charter": "pr_fix",
                "subject_kind": "pull_request",
                "subject_ref": "acme/widgets#1",
                "state": "cancelled",
                "limit": 1,
            }),
        ),
        ("limit=2", json!({"limit": 2})),
    ] {
        let (sq, pg) = f.call_both("charter.runs", filter).await;
        assert_eq!(sq["count"], pg["count"], "count mismatch for {label}");
        assert_json_parity(label, &sq, &pg);
    }

    // Namespace isolation on charter.runs.
    let (sq_iso, pg_iso) = f
        .call_both("charter.runs", json!({"namespace": "other_ns"}))
        .await;
    assert_eq!(sq_iso["count"], 0);
    assert_json_parity("runs isolated namespace", &sq_iso, &pg_iso);

    f.cleanup().await;
}

// =============================================================================
// 9. End a run (complete, terminate, cancel, and invalid cancel refusals)
// =============================================================================

#[tokio::test]
async fn end_run_complete_terminate_and_cancel_parity() {
    let Some(f) = ParityFixture::open("end_run").await else {
        return;
    };

    let ender = "\
charter ender v1
subject pull_request

workflow:
    phase decide:
        require review.decision hard
        when review.decision is request_changes: terminate \"rejected\"
        complete
";
    f.call_both("charter.publish", json!({"source": ender}))
        .await;

    // 1) Complete path
    let (sq_c, pg_c) = f
        .call_both(
            "charter.start",
            json!({
                "charter": "ender",
                "subject_kind": "pull_request",
                "subject_ref": "acme/widgets#c1",
            }),
        )
        .await;
    f.call_both(
        "charter.observe",
        json!({
            "subject_kind": "pull_request",
            "subject_ref": "acme/widgets#c1",
            "kind": "review.decision",
            "outcome": "approve",
        }),
    )
    .await;
    let sq_c_view = f
        .sqlite
        .call("charter.get", json!({"run_id": sq_c["run_id"]}))
        .await;
    let pg_c_view =
        f.pg.call("charter.get", json!({"run_id": pg_c["run_id"]}))
            .await;
    assert_eq!(sq_c_view["state"], "completed");
    assert_json_parity("completed run", &sq_c_view, &pg_c_view);

    // 2) Terminate path
    let (sq_t, pg_t) = f
        .call_both(
            "charter.start",
            json!({
                "charter": "ender",
                "subject_kind": "pull_request",
                "subject_ref": "acme/widgets#t1",
            }),
        )
        .await;
    f.call_both(
        "charter.observe",
        json!({
            "subject_kind": "pull_request",
            "subject_ref": "acme/widgets#t1",
            "kind": "review.decision",
            "outcome": "request_changes",
        }),
    )
    .await;
    let sq_t_view = f
        .sqlite
        .call("charter.get", json!({"run_id": sq_t["run_id"]}))
        .await;
    let pg_t_view =
        f.pg.call("charter.get", json!({"run_id": pg_t["run_id"]}))
            .await;
    assert_eq!(sq_t_view["state"], "terminated");
    assert_json_parity("terminated run", &sq_t_view, &pg_t_view);

    // 3) Cancel path + refusing second cancel on closed run
    let (sq_x, pg_x) = f
        .call_both(
            "charter.start",
            json!({
                "charter": "ender",
                "subject_kind": "pull_request",
                "subject_ref": "acme/widgets#x1",
            }),
        )
        .await;
    let sq_cancel = f
        .sqlite
        .call(
            "charter.cancel",
            json!({"run_id": sq_x["run_id"], "reason": "no longer needed"}),
        )
        .await;
    let pg_cancel =
        f.pg.call(
            "charter.cancel",
            json!({"run_id": pg_x["run_id"], "reason": "no longer needed"}),
        )
        .await;
    assert_json_parity("cancel open run", &sq_cancel, &pg_cancel);

    let sq_err = f
        .sqlite
        .refused("charter.cancel", json!({"run_id": sq_x["run_id"]}))
        .await;
    let pg_err =
        f.pg.refused("charter.cancel", json!({"run_id": pg_x["run_id"]}))
            .await;
    assert!(sq_err.contains("not_open"), "{sq_err}");
    assert!(pg_err.contains("not_open"), "{pg_err}");

    f.cleanup().await;
}

// =============================================================================
// 10. Parent run with open children (perform, child completion, cascade cancel)
// =============================================================================

#[tokio::test]
async fn parent_run_with_open_children_parity() {
    let Some(f) = ParityFixture::open("children").await else {
        return;
    };

    for source in [PR_FIX, PR_SPLIT, PR_REVIEW] {
        let (sq, pg) = f
            .call_both("charter.publish", json!({"source": source}))
            .await;
        assert_eq!(sq["published"], true);
        assert_json_parity("publish review suite", &sq, &pg);
    }

    // Start pr_review -> review -> request_changes -> repair phase performs pr_fix (child run).
    let (sq_parent, pg_parent) = f
        .call_both(
            "charter.start",
            json!({
                "charter": "pr_review",
                "subject_kind": "pull_request",
                "subject_ref": PR,
                "bindings": {"author": "alice", "reviewer": "rita", "approver": "ann", "maintainer": "max"},
            }),
        )
        .await;
    let sq_parent_id = sq_parent["run_id"].as_str().unwrap().to_owned();
    let pg_parent_id = pg_parent["run_id"].as_str().unwrap().to_owned();

    // Advance pr_review through intake -> review -> fix so it spawns child pr_fix.
    for (kind, outcome, args) in [
        ("pull_request.opened", None, json!({})),
        ("pull_request.open", Some("pass"), json!({})),
        ("pull_request.base", Some("pass"), json!({"branch": "main"})),
        ("review.request", Some("done"), json!({})),
        ("review.posted", None, json!({})),
        ("review.verdict_present", Some("pass"), json!({})),
        ("review.reviewer_independent", Some("pass"), json!({})),
        ("review.decision", Some("request_changes"), json!({})),
    ] {
        let mut params = json!({
            "subject_kind": "pull_request",
            "subject_ref": PR,
            "kind": kind,
            "args": args,
        });
        if let Some(o) = outcome {
            params["outcome"] = json!(o);
        }
        f.call_both("charter.observe", params).await;
    }

    let (sq_children, pg_children) = f
        .call_both(
            "charter.runs",
            json!({"charter": "pr_fix", "subject_ref": PR, "state": "open"}),
        )
        .await;
    assert_eq!(sq_children["count"], 1);
    assert_eq!(sq_children["runs"][0]["parent_run_id"], sq_parent_id);
    assert_eq!(pg_children["runs"][0]["parent_run_id"], pg_parent_id);
    assert_json_parity("open child run spawned", &sq_children, &pg_children);

    // Cancelling the parent cascades cancellation to the open child run.
    let sq_cancel = f
        .sqlite
        .call(
            "charter.cancel",
            json!({"run_id": sq_parent_id, "reason": "abort review"}),
        )
        .await;
    let pg_cancel =
        f.pg.call(
            "charter.cancel",
            json!({"run_id": pg_parent_id, "reason": "abort review"}),
        )
        .await;
    assert_json_parity("parent cancel cascade", &sq_cancel, &pg_cancel);

    let (sq_open_after, pg_open_after) = f
        .call_both("charter.runs", json!({"subject_ref": PR, "state": "open"}))
        .await;
    assert_eq!(sq_open_after["count"], 0);
    assert_json_parity("no open runs after cascade", &sq_open_after, &pg_open_after);

    let sq_child_after = f
        .sqlite
        .call(
            "charter.get",
            json!({"run_id": sq_children["runs"][0]["run_id"]}),
        )
        .await;
    let pg_child_after =
        f.pg.call(
            "charter.get",
            json!({"run_id": pg_children["runs"][0]["run_id"]}),
        )
        .await;
    assert_eq!(sq_child_after["state"], "cancelled");
    assert_json_parity("cancelled child view", &sq_child_after, &pg_child_after);

    // Child completion routes the parent run forward as well (separate subject).
    let pr2 = "acme/widgets#43";
    let (sq_p2, pg_p2) = f
        .call_both(
            "charter.start",
            json!({
                "charter": "pr_review",
                "subject_kind": "pull_request",
                "subject_ref": pr2,
                "bindings": {"author": "alice", "reviewer": "rita", "approver": "ann", "maintainer": "max"},
            }),
        )
        .await;
    for (kind, outcome, args) in [
        ("pull_request.opened", None, json!({})),
        ("pull_request.open", Some("pass"), json!({})),
        ("pull_request.base", Some("pass"), json!({"branch": "main"})),
        ("review.request", Some("done"), json!({})),
        ("review.posted", None, json!({})),
        ("review.verdict_present", Some("pass"), json!({})),
        ("review.reviewer_independent", Some("pass"), json!({})),
        ("review.decision", Some("request_changes"), json!({})),
    ] {
        let mut params = json!({
            "subject_kind": "pull_request",
            "subject_ref": pr2,
            "kind": kind,
            "args": args,
        });
        if let Some(o) = outcome {
            params["outcome"] = json!(o);
        }
        f.call_both("charter.observe", params).await;
    }
    // Complete child `pr_fix` so parent `pr_review` routes back to `review` round 2.
    for (kind, outcome) in [
        ("fix.push", Some("done")),
        ("fix.pushed", None),
        ("pull_request.head_moved", None),
        ("findings.addressed", Some("pass")),
    ] {
        let mut params = json!({
            "subject_kind": "pull_request",
            "subject_ref": pr2,
            "kind": kind,
        });
        if let Some(o) = outcome {
            params["outcome"] = json!(o);
        }
        f.call_both("charter.observe", params).await;
    }
    let sq_p2_after = f
        .sqlite
        .call("charter.get", json!({"run_id": sq_p2["run_id"]}))
        .await;
    let pg_p2_after =
        f.pg.call("charter.get", json!({"run_id": pg_p2["run_id"]}))
            .await;
    assert_eq!(sq_p2_after["current_phase"], "review");
    assert_json_parity(
        "parent advanced after child completion",
        &sq_p2_after,
        &pg_p2_after,
    );

    f.cleanup().await;
}

// =============================================================================
// 11. Pin observable driver-error text difference across invisible namespaces
// =============================================================================

#[tokio::test]
async fn cross_namespace_unique_constraint_error_difference_is_pinned() {
    let Some(f) = ParityFixture::open("ns_uniq").await else {
        return;
    };

    // Publish PR_FIX in namespace `team_a`.
    f.call_both(
        "charter.publish",
        json!({"source": PR_FIX, "namespace": "team_a"}),
    )
    .await;

    // Namespace `team_b` cannot see `team_a`'s definition, so its insert fails on both backends
    // with backend-specific driver text: SQLite's BEFORE INSERT trigger raises
    // `charter definitions are immutable`, whereas Postgres enforces duplicate refusal via the
    // primary key (`UNIQUE constraint failed ... SQLSTATE 23505`).
    let (sq_err, pg_err) = f
        .refused_both(
            "charter.publish",
            json!({"source": PR_FIX, "namespace": "team_b"}),
        )
        .await;
    assert!(
        sq_err.contains("charter definitions are immutable"),
        "{sq_err}"
    );
    assert!(pg_err.contains("UNIQUE constraint failed"), "{pg_err}");
    assert!(pg_err.contains("SQLSTATE 23505"), "{pg_err}");

    f.cleanup().await;
}

// =============================================================================
// 12. Writer claim enforcement on read-write Postgres handles
// =============================================================================

#[tokio::test]
async fn write_without_writer_claim_is_refused_and_succeeds_after_claim() {
    let Some(url) = live_url() else {
        return;
    };
    let schema = fresh_schema("writer_claim");
    let mut store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open Postgres store");
    store
        .apply_pack_migrations(CharterPack::NAME, charter_postgres_migrations())
        .await
        .expect("apply charter Postgres migrations");

    let stores = PostgresStores::new(store);
    assert_eq!(stores.writer_claim_status(), WriterClaimStatus::None);
    let sql = stores.sql_access();

    let mut builder = VerbRegistryBuilder::new();
    builder.with_actor_id(Some("tester".to_owned()));
    builder.register(CharterPack::from_sql(Arc::clone(&sql)));
    let registry = builder.build().expect("Postgres charter registry");

    // A write verb on an unclaimed read-write handle is refused with the writer-claim conflict.
    let err = registry
        .dispatch("charter.publish", json!({"source": PR_FIX}))
        .await
        .expect_err("unclaimed handle must refuse charter.publish");
    match err {
        RuntimeError::Storage(StorageError::Conflict {
            capability,
            operation,
            message,
        }) => {
            assert_eq!(capability, StorageCapability::Sql);
            assert_eq!(operation, "atomic_unit");
            assert!(
                message.contains("has not taken"),
                "expected not-taken writer claim message, got: {message}"
            );
            assert!(
                !message.to_ascii_lowercase().contains("lost"),
                "expected untaken claim error rather than lost: {message}"
            );
        }
        other => panic!("expected StorageError::Conflict for untaken claim, got: {other:?}"),
    }

    // Nothing was written, and read verbs continue to work on the unclaimed handle.
    let listed = registry
        .dispatch("charter.list", json!({}))
        .await
        .expect("charter.list on unclaimed handle");
    assert_eq!(listed["charters"], json!([]));

    let mut reader = sql.reader().await.expect("reader on unclaimed handle");
    let count_rows = reader
        .query_all(SqlStatement::new(
            "SELECT COUNT(*) AS n FROM {schema}.charter_definitions",
            vec![],
        ))
        .await
        .expect("count definitions");
    assert_eq!(count_rows.len(), 1);
    assert_eq!(count_rows[0].i64("n").expect("integer count"), 0);
    drop(reader);

    // Once the writer claim is taken, the same write succeeds and persists.
    take_test_claim(&stores, &schema, "charter-claim-test").await;
    assert!(stores.writer_claim_status().is_held());

    let published = registry
        .dispatch("charter.publish", json!({"source": PR_FIX}))
        .await
        .expect("charter.publish after taking writer claim");
    assert_eq!(published["published"], true);

    let listed_after = registry
        .dispatch("charter.list", json!({}))
        .await
        .expect("charter.list after publish");
    assert_eq!(listed_after["charters"].as_array().unwrap().len(), 1);
    assert_eq!(listed_after["charters"][0]["charter"], "pr_fix");

    let started = registry
        .dispatch(
            "charter.start",
            json!({
                "charter": "pr_fix",
                "subject_kind": "pull_request",
                "subject_ref": PR,
                "bindings": {"author": "alice"},
            }),
        )
        .await
        .expect("charter.start after taking writer claim");
    assert_eq!(started["started"], true);

    drop(registry);
    drop(sql);
    drop(stores);
    drop_schema(&url, &schema).await;
}
