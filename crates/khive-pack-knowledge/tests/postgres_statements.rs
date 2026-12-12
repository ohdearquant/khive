//! Live Postgres and SQLite parity tests for the runtime statements of the knowledge pack.

#![cfg(feature = "postgres")]

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use khive_db_postgres::{OpenMode, PostgresStore, PostgresStores};
use khive_pack_kg as _;
use khive_pack_knowledge::queries::{
    sample_postgres_sql, select_by_name, statement, DynamicQuery, Query,
};
use khive_pack_knowledge::KnowledgePack;
use khive_runtime::pack::PackByIdResolver;
use khive_runtime::{
    KhiveRuntime, PackRegistry, RequestIdentity, Resolved, RuntimeConfig, RuntimeError,
    VerbRegistry, VerbRegistryBuilder,
};
use khive_storage::{
    render_sql, PackPostgresMigration, PostgresUrl, SqlAccess, SqlDialect, SqlStatement, SqlValue,
    StorageError,
};
use khive_types::Pack;
use serde_json::{json, Value};
use uuid::Uuid;

const ACTOR: &str = "knowledge-tester";

/// SQLite schema plan and prototype DDL files under `sql/` that are not runtime queries.
const SQLITE_DDL_FILES: &[&str] = &[
    "knowledge_eval_runs_create",
    "knowledge_eval_runs_ns_run_at_index",
    "knowledge_fts_namespace_keys_create",
    "knowledge_fts_namespace_tokens_create",
];

/// SQLite-only FTS5, Vamana ANN, and legacy snapshot statements under `sql/` that have no
/// Postgres counterpart and are refused on Postgres with `StorageError::Unsupported`.
const SQLITE_ONLY_FILES: &[&str] = &[
    "knowledge_ann_final_states",
    "knowledge_fts_integrity_check",
    "knowledge_fts_rebuild",
    "knowledge_legacy_snapshot_load",
    "knowledge_legacy_snapshot_namespaces",
    "knowledge_legacy_snapshots_invalidate",
    "knowledge_query_expansion_ann_guard",
    "knowledge_search_fts_namespace_present",
    "knowledge_search_fts_rowids",
    "knowledge_search_fts_term_frequency",
    "knowledge_search_namespace_key",
    "knowledge_sections_fts_integrity_check",
    "knowledge_sections_fts_rebuild",
];

fn knowledge_postgres_migrations() -> &'static [PackPostgresMigration] {
    KnowledgePack::SCHEMA_PLAN
        .expect("knowledge pack declares a schema plan")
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
    format!("khive_kn_{short_label}_{}", &suffix[..12])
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
    let stmt = format!("DROP SCHEMA IF EXISTS \"{schema}\" CASCADE");
    let tx = store
        .write_transaction("test_cleanup")
        .await
        .expect("cleanup transaction");
    tx.batch_execute(&stmt).await.expect("drop schema");
    tx.commit().await.expect("commit schema drop");
}

fn long_body(topic: &str) -> String {
    format!(
        "This knowledge entry covers {topic} in sufficient technical detail so that every \
         content validation rule passes cleanly with more than twenty words of substantive \
         documentation explaining invariants, failure modes, and operational guidance."
    )
}

fn long_section(topic: &str) -> String {
    format!(
        "Detailed section text about {topic} that clearly exceeds eighty Unicode characters \
         and provides durable explanation for storage and retrieval parity verification."
    )
}

fn caller_identity(ns: &str) -> RequestIdentity {
    RequestIdentity {
        namespace: ns.to_owned(),
        actor_id: Some(ACTOR.to_owned()),
        ..Default::default()
    }
}

struct BackendInstance {
    sql: Arc<dyn SqlAccess>,
    _runtime: KhiveRuntime,
    registry: VerbRegistry,
    resolver: KnowledgePack,
}

impl BackendInstance {
    fn new_sqlite(import_roots: Vec<std::path::PathBuf>) -> Self {
        let packs = vec!["kg".to_owned(), KnowledgePack::NAME.to_owned()];
        let mut config = RuntimeConfig {
            db_path: None,
            packs: packs.clone(),
            actor_id: Some(ACTOR.to_owned()),
            ..RuntimeConfig::no_embeddings()
        };
        config.knowledge.import_roots = import_roots;
        let runtime = KhiveRuntime::new(config).expect("in-memory SQLite runtime");
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some(ACTOR.to_owned()));
        PackRegistry::register_packs(&packs, runtime.clone(), &mut builder)
            .expect("register kg and knowledge on SQLite");
        let registry = builder.build().expect("SQLite knowledge registry");
        registry
            .apply_schema_plans_with_map(&Default::default(), runtime.backend())
            .expect("apply SQLite schema plans");
        runtime.install_edge_rules(registry.all_edge_rules());
        let sql = runtime.sql();
        let resolver = KnowledgePack::new(runtime.clone());
        Self {
            sql,
            _runtime: runtime,
            registry,
            resolver,
        }
    }

    async fn new_postgres(
        url: &PostgresUrl,
        schema: &str,
        import_roots: Vec<std::path::PathBuf>,
    ) -> Self {
        let mut store = PostgresStore::open(url, schema, OpenMode::ReadWrite)
            .await
            .expect("open Postgres store");
        store
            .apply_pack_migrations(KnowledgePack::NAME, knowledge_postgres_migrations())
            .await
            .expect("apply knowledge Postgres migrations");
        let stores = PostgresStores::new(store);
        take_test_claim(&stores, schema, "knowledge-test").await;
        let sql = stores.sql_access();
        assert_eq!(sql.dialect(), SqlDialect::Postgres);

        let companion_packs = vec!["kg".to_owned()];
        let mut config = RuntimeConfig {
            db_path: None,
            packs: companion_packs.clone(),
            actor_id: Some(ACTOR.to_owned()),
            ..RuntimeConfig::no_embeddings()
        };
        config.knowledge.import_roots = import_roots;
        let runtime = KhiveRuntime::new(config).expect("in-memory companion runtime");
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some(ACTOR.to_owned()));
        PackRegistry::register_packs(&companion_packs, runtime.clone(), &mut builder)
            .expect("register companion kg pack");
        builder.register(KnowledgePack::with_sql(runtime.clone(), Arc::clone(&sql)));
        let registry = builder.build().expect("Postgres knowledge registry");
        registry
            .apply_schema_plans_with_map(&Default::default(), runtime.backend())
            .expect("apply companion SQLite schema plans");
        runtime.install_edge_rules(registry.all_edge_rules());
        let resolver = KnowledgePack::with_sql(runtime.clone(), Arc::clone(&sql));
        Self {
            sql,
            _runtime: runtime,
            registry,
            resolver,
        }
    }

    async fn call(&self, ns: &str, verb: &str, params: Value) -> Value {
        self.registry
            .dispatch_with_identity(verb, params.clone(), Some(caller_identity(ns)))
            .await
            .unwrap_or_else(|e| panic!("[{:?}] {verb} {params}: {e}", self.sql.dialect()))
    }

    async fn call_err(&self, ns: &str, verb: &str, params: Value) -> RuntimeError {
        match self
            .registry
            .dispatch_with_identity(verb, params.clone(), Some(caller_identity(ns)))
            .await
        {
            Ok(v) => panic!(
                "[{:?}] {verb} {params} unexpectedly succeeded: {v}",
                self.sql.dialect()
            ),
            Err(e) => e,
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
        Self::open_with_import_roots(label, Vec::new()).await
    }

    async fn open_with_import_roots(
        label: &str,
        import_roots: Vec<std::path::PathBuf>,
    ) -> Option<Self> {
        let url = live_url()?;
        let schema = fresh_schema(label);
        let pg = BackendInstance::new_postgres(&url, &schema, import_roots.clone()).await;
        let sqlite = BackendInstance::new_sqlite(import_roots);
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
}

fn strip_volatile(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut out = serde_json::Map::new();
            for (k, v) in map {
                if matches!(
                    k.as_str(),
                    "id" | "atom_id" | "created_at" | "updated_at" | "next_after" | "event_id"
                ) && !v.is_null()
                {
                    out.insert(k.clone(), json!("<volatile>"));
                    continue;
                }
                out.insert(k.clone(), strip_volatile(v));
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(strip_volatile).collect()),
        other => other.clone(),
    }
}

fn assert_parity_normalized(label: &str, sq: &Value, pg: &Value) {
    assert_eq!(
        strip_volatile(sq),
        strip_volatile(pg),
        "parity mismatch for {label}:\nSQLite: {sq:#}\nPostgres: {pg:#}"
    );
}

fn t(s: &str) -> SqlValue {
    SqlValue::Text(s.to_owned())
}

fn i(n: i64) -> SqlValue {
    SqlValue::Integer(n)
}

fn flt(x: f64) -> SqlValue {
    SqlValue::Float(x)
}

fn b() -> SqlValue {
    SqlValue::Blob(khive_storage::encode_f32_le(&[1.0, 0.0, 0.0, 0.0]))
}

fn sample_params_for(query: Query) -> Vec<Vec<SqlValue>> {
    match query {
        Query::AtomContentUpdate => vec![
            vec![
                t("Name"),
                t("Content"),
                t("[]"),
                SqlValue::Null,
                i(1),
                SqlValue::Null,
                i(1),
                SqlValue::Null,
                i(1),
                i(1),
                i(100),
                t("atom-1"),
                t("local"),
            ],
            vec![
                t("Name"),
                t("Content"),
                t("[\"a\"]"),
                t("{\"k\":1}"),
                i(1),
                t("file:///a.md"),
                i(1),
                t("atlas"),
                i(0),
                i(0),
                i(200),
                t("atom-1"),
                t("local"),
            ],
        ],
        Query::AtomCursorKey => vec![vec![t("local"), t("atom-1")]],
        Query::AtomGetId => vec![vec![t("atom-1")]],
        Query::AtomGetSlug => vec![vec![t("local"), t("slug-1")]],
        Query::AtomHardDelete => vec![vec![t("atom-1")]],
        Query::AtomInsert => vec![
            vec![
                t("atom-1"),
                t("local"),
                t("slug-1"),
                t("Name"),
                t("Content"),
                t("[]"),
                SqlValue::Null,
                SqlValue::Null,
                SqlValue::Null,
                t("draft"),
                i(0),
                i(100),
                i(100),
            ],
            vec![
                t("atom-2"),
                t("local"),
                t("slug-2"),
                t("Name"),
                t("Content"),
                t("[\"tag\"]"),
                t("{\"a\":1}"),
                t("file:///x.md"),
                t("atlas"),
                t("reviewed"),
                i(1),
                i(100),
                i(100),
            ],
        ],
        Query::AtomPropertiesUpdate => vec![
            vec![SqlValue::Null, i(100), t("atom-1")],
            vec![t("{\"k\":\"v\"}"), i(100), t("atom-1")],
        ],
        Query::AtomResolveId => vec![vec![t("atom-1"), t("local")]],
        Query::AtomResolveSlug => vec![vec![t("slug-1"), t("local")]],
        Query::AtomSectionsDelete => vec![vec![t("atom-1")]],
        Query::AtomSlugProbe => vec![vec![t("local"), t("slug-1")]],
        Query::AtomSoftDelete => vec![vec![i(100), t("atom-1")]],
        Query::AtomStats => vec![vec![t("local")]],
        Query::ComposeAtomId => vec![vec![t("atom-1"), t("local")]],
        Query::ComposeAtomPrefix => vec![vec![t("abcd%"), t("local")]],
        Query::ComposeAtomSlug => vec![vec![t("slug-1"), t("local")]],
        Query::ComposeDomainId => vec![vec![t("dom-1"), t("local")]],
        Query::ComposeDomainPrefix => vec![vec![t("abcd"), t("abce"), t("local")]],
        Query::ComposeDomainSlug => vec![vec![t("dom-slug"), t("local")]],
        Query::DomainCount => vec![vec![t("local")]],
        Query::DomainCursorKey => vec![vec![t("local"), t("dom-1")]],
        Query::DomainGetId => vec![vec![t("dom-1")]],
        Query::DomainGetSlug => vec![vec![t("local"), t("dom-slug")]],
        Query::DomainHardDelete => vec![vec![t("dom-1")]],
        Query::DomainInsert => vec![vec![
            t("dom-1"),
            t("local"),
            t("dom-slug"),
            t("Domain"),
            SqlValue::Null,
            t("[\"type:domain\"]"),
            t("[]"),
            i(100),
            i(100),
        ]],
        Query::DomainMirrorUpsert => vec![vec![
            t("dom-1"),
            t("local"),
            t("dom-slug"),
            t("Domain"),
            t("Desc"),
            t("[\"type:domain\"]"),
            t("{\"members\":[]}"),
            i(100),
            i(100),
        ]],
        Query::DomainSlugProbe => vec![vec![t("local"), t("dom-slug")]],
        Query::DomainSoftDelete => vec![vec![i(100), t("dom-1")]],
        Query::DomainUpdate => vec![vec![
            t("Domain"),
            t("Desc"),
            t("[\"type:domain\"]"),
            t("[\"atom-a\"]"),
            i(200),
            t("dom-1"),
            t("local"),
        ]],
        Query::EvalLatest => vec![vec![t("local")]],
        Query::EvalRunCount => vec![vec![t("local")]],
        Query::EvalRunInsert => vec![vec![
            t("run-1"),
            t("local"),
            i(100),
            t("/tmp/eval.toml"),
            i(5),
            flt(0.8),
            flt(0.6),
            flt(0.75),
        ]],
        Query::EventCount => vec![vec![t("local")]],
        Query::Export => vec![vec![t("local")]],
        Query::GetPrefix => vec![vec![t("00000000"), t("00000001")]],
        Query::ImportAtomTags => vec![vec![t("slug-1"), t("local")]],
        Query::ImportExistingIdentities => vec![vec![t("local")]],
        Query::IndexAtomAfter => vec![vec![t("local"), i(10), i(100), t("atom-1")]],
        Query::IndexAtomBatch => vec![vec![t("local"), t("[\"atom-1\",\"atom-2\"]")]],
        Query::IndexAtomPage => vec![vec![t("local"), i(10)]],
        Query::IndexAtomTarget => vec![vec![t("local"), t("slug-1")]],
        Query::ResolverAtomIncludingDeleted => vec![vec![t("atom-1")]],
        Query::ResolverDomainIncludingDeleted => vec![vec![t("dom-1")]],
        Query::ResolverLiveAtom => vec![vec![t("atom-1")]],
        Query::ResolverLiveDomain => vec![vec![t("dom-1")]],
        Query::SearchCandidatePresence => vec![vec![t("local"), t("atom-1")]],
        Query::SectionDispute => vec![vec![t("atom-1"), t("overview"), t("hash-1")]],
        Query::SectionEmbeddingUpdate => vec![vec![
            b(),
            i(200),
            t("sec-1"),
            t("Heading"),
            t("Content"),
            t("Atom Name"),
        ]],
        Query::SectionHashProbe => vec![vec![t("atom-1"), t("hash-1")]],
        Query::SectionInsert => vec![vec![
            t("sec-1"),
            t("atom-1"),
            t("local"),
            t("overview"),
            t("Heading"),
            t("Content"),
            t("hash-1"),
            i(20),
            i(0),
            i(100),
            i(100),
        ]],
        Query::SectionMetadataUpdate => vec![vec![
            t("overview"),
            t("Heading"),
            i(20),
            i(0),
            i(200),
            t("sec-1"),
        ]],
        Query::SectionsForAtom => vec![vec![t("atom-1"), t("local")]],
        Query::SectionsInvalidateAtomRename => {
            vec![vec![i(200), t("atom-1"), t("local"), t("New Name")]]
        }
        Query::TargetAtomSlugProbe => vec![vec![t("local"), t("slug-1")]],
        Query::TargetAtomTags => vec![vec![t("atom-1")]],
        Query::TargetDomainProbe => vec![vec![t("dom-1")]],
    }
}

fn sample_params_for_dynamic(query: DynamicQuery) -> Vec<SqlValue> {
    match query {
        DynamicQuery::AdjudicateDisputeCount | DynamicQuery::ChallengeDisputeCount => {
            vec![t("atom-1"), t("local")]
        }
        DynamicQuery::AdjudicateStatus => vec![t("atom-1"), t("overview"), t("hash-1")],
        DynamicQuery::AtomBodyLines
        | DynamicQuery::ComposeSectionWindow
        | DynamicQuery::DeleteKeyMatch
        | DynamicQuery::DomainMemberSizes
        | DynamicQuery::HydrateAtoms
        | DynamicQuery::HydrateDomains => vec![t("local"), t("id-1")],
        DynamicQuery::AtomCount => vec![t("local"), t("reviewed")],
        DynamicQuery::AtomCursorPage => vec![t("local"), i(100), t("atom-1"), i(10), t("reviewed")],
        DynamicQuery::AtomOffsetList => vec![t("local"), i(10), i(0), t("reviewed")],
        DynamicQuery::ComposeAtomWindow => vec![t("local"), t("slug-1"), SqlValue::Null],
        DynamicQuery::DeleteAtomUpdate => vec![t("local"), i(200), t("atom-1")],
        DynamicQuery::DomainCursorPage => vec![t("local"), i(100), t("dom-1"), i(10)],
        DynamicQuery::DomainOffsetList => vec![t("local"), i(10), i(0)],
        DynamicQuery::FeedbackTarget => vec![t("atom-1")],
        DynamicQuery::RefusalTarget => vec![t("local"), t("slug-1")],
        DynamicQuery::ResolveSectionStatus => vec![t("atom-1"), t("overview"), t("hash-1")],
        DynamicQuery::SectionEmbedCount => vec![t("local"), t("atom-1")],
        DynamicQuery::SectionEmbedPage => vec![t("local"), t("atom-1"), t("sec-0"), i(10)],
    }
}

#[tokio::test]
async fn every_statement_selects_for_both_dialects_and_prepares_on_live_postgres() {
    let Some(f) = ParityFixture::open("prepare_all").await else {
        return;
    };

    // Confirm Query::ALL + explicit DDL and SQLite-only lists cover every .sql file in sql/.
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
    let mut accounted: BTreeSet<String> = Query::ALL.iter().map(|q| q.name().to_owned()).collect();
    for &name in SQLITE_DDL_FILES.iter().chain(SQLITE_ONLY_FILES.iter()) {
        assert!(
            accounted.insert(name.to_owned()),
            "{name} should not be duplicated across Query::ALL and excluded lists"
        );
    }
    assert_eq!(
        disk_names, accounted,
        "every .sql file in sql/ must be accounted for in Query::ALL, SQLITE_DDL_FILES, or SQLITE_ONLY_FILES"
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

        let rendered_pg = render_sql(&pg_sql, SqlDialect::Postgres, Some(&f.schema))
            .unwrap_or_else(|err| panic!("render_sql failed for {name}: {err}"));
        assert!(
            rendered_pg.contains(&format!("\"{}\".", f.schema)),
            "rendered Postgres SQL for {name} does not qualify schema: {rendered_pg}"
        );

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

    for &dq in DynamicQuery::ALL {
        let name = dq.name();
        let pg_sql = sample_postgres_sql(dq);
        let params = sample_params_for_dynamic(dq);
        let pg_plan = pg_writer
            .explain(SqlStatement::new(pg_sql.clone(), params.clone()))
            .await
            .unwrap_or_else(|err| {
                panic!(
                    "Postgres explain/prepare failed for dynamic query {name} ({pg_sql}) with {params:?}: {err}"
                )
            });
        assert!(
            !pg_plan.is_empty(),
            "Postgres explain returned empty plan for dynamic query {name}"
        );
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
async fn write_without_writer_claim_is_refused_by_name_and_writes_nothing() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("unclaimed");

    let mut store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open Postgres store");
    store
        .apply_pack_migrations(KnowledgePack::NAME, knowledge_postgres_migrations())
        .await
        .expect("apply knowledge Postgres migrations");
    let stores = PostgresStores::new(store);
    let sql = stores.sql_access();

    let companion_packs = vec!["kg".to_owned()];
    let runtime = KhiveRuntime::new(RuntimeConfig {
        db_path: None,
        packs: companion_packs.clone(),
        actor_id: Some(ACTOR.to_owned()),
        ..RuntimeConfig::no_embeddings()
    })
    .expect("companion runtime");
    let mut builder = VerbRegistryBuilder::new();
    builder.with_actor_id(Some(ACTOR.to_owned()));
    PackRegistry::register_packs(&companion_packs, runtime.clone(), &mut builder)
        .expect("register companion kg pack");
    builder.register(KnowledgePack::with_sql(runtime.clone(), Arc::clone(&sql)));
    let registry = builder.build().expect("registry");
    registry
        .apply_schema_plans_with_map(&Default::default(), runtime.backend())
        .expect("apply companion schema plans");

    let err = registry
        .dispatch_with_identity(
            "knowledge.upsert_atoms",
            json!({
                "atoms": [{
                    "slug": "unclaimed-atom",
                    "name": "Unclaimed Atom",
                    "content": long_body("unclaimed writer check"),
                    "finalized": true
                }]
            }),
            Some(caller_identity("local")),
        )
        .await
        .expect_err("write without writer claim must be refused");

    match err.refusal_source() {
        RuntimeError::Storage(StorageError::Conflict { message, .. }) => {
            let lower = message.to_ascii_lowercase();
            assert!(
                lower.contains("claim"),
                "expected writer-claim refusal message, got: {message}"
            );
            assert!(
                !lower.contains("lost"),
                "expected untaken claim refusal rather than lost: {message}"
            );
        }
        other => panic!("expected StorageError::Conflict for untaken claim, got: {other:?}"),
    }

    // Nothing was written, and read verbs continue to work on the unclaimed handle.
    let listed = registry
        .dispatch_with_identity("knowledge.list", json!({}), Some(caller_identity("local")))
        .await
        .expect("knowledge.list on unclaimed handle");
    assert_eq!(listed["total"], 0);
    assert_eq!(listed["results"], json!([]));

    let mut reader = sql.reader().await.expect("reader on unclaimed handle");
    let rows = reader
        .query_all(SqlStatement::new(
            "SELECT COUNT(*) AS n FROM {schema}.knowledge_atoms",
            vec![],
        ))
        .await
        .expect("count atoms");
    assert_eq!(rows[0].i64("n").expect("integer count"), 0);
    drop(reader);

    // Once the writer claim is taken, the exact same write succeeds and persists.
    take_test_claim(&stores, &schema, "knowledge-claim-test").await;
    assert!(stores.writer_claim_status().is_held());

    let created = registry
        .dispatch_with_identity(
            "knowledge.upsert_atoms",
            json!({
                "atoms": [{
                    "slug": "unclaimed-atom",
                    "name": "Unclaimed Atom",
                    "content": long_body("unclaimed writer check"),
                    "finalized": true
                }]
            }),
            Some(caller_identity("local")),
        )
        .await
        .expect("knowledge.upsert_atoms after taking claim");
    assert_eq!(created["created"], 1);

    let listed_after = registry
        .dispatch_with_identity("knowledge.list", json!({}), Some(caller_identity("local")))
        .await
        .expect("knowledge.list after write");
    assert_eq!(listed_after["total"], 1);

    drop(registry);
    drop(runtime);
    drop(sql);
    drop(stores);
    drop_schema(&url, &schema).await;
}

#[tokio::test]
async fn read_get_and_resolver_parity() {
    let Some(f) = ParityFixture::open("read_get").await else {
        return;
    };

    let atom_params = json!({
        "atoms": [{
            "slug": "alpha-atom",
            "name": "Alpha Atom",
            "content": long_body("alpha retrieval"),
            "tags": ["topic:alpha"],
            "properties": {"tier": 1},
            "source_uri": "https://example.invalid/alpha",
            "source_type": "atlas",
            "finalized": true
        }]
    });
    let domain_params = json!({
        "domains": [{
            "slug": "alpha-domain",
            "name": "Alpha Domain",
            "description": long_body("alpha domain overview"),
            "tags": ["area:alpha"],
            "members": ["alpha-atom"]
        }]
    });

    for b in [&f.sqlite, &f.pg] {
        b.call("local", "knowledge.upsert_atoms", atom_params.clone())
            .await;
        b.call("local", "knowledge.upsert_domains", domain_params.clone())
            .await;
        b.call(
            "local",
            "knowledge.edit",
            json!({
                "id": "alpha-atom",
                "sections": [
                    {
                        "section_type": "overview",
                        "heading": "Overview",
                        "content": long_section("alpha overview"),
                        "sort_order": 0
                    },
                    {
                        "section_type": "core_model",
                        "heading": "Core Model",
                        "content": long_section("alpha core model"),
                        "sort_order": 1
                    }
                ]
            }),
        )
        .await;
    }

    // Get atom by slug with sections.
    let sq_atom = f
        .sqlite
        .call(
            "local",
            "knowledge.get",
            json!({"id": "alpha-atom", "include_sections": true}),
        )
        .await;
    let pg_atom =
        f.pg.call(
            "local",
            "knowledge.get",
            json!({"id": "alpha-atom", "include_sections": true}),
        )
        .await;
    assert_parity_normalized("get atom by slug with sections", &sq_atom, &pg_atom);
    assert_eq!(pg_atom["sections"].as_array().unwrap().len(), 2);

    // Get domain by slug (domain wins over mirror atom).
    let sq_dom = f
        .sqlite
        .call("local", "knowledge.get", json!({"id": "alpha-domain"}))
        .await;
    let pg_dom =
        f.pg.call("local", "knowledge.get", json!({"id": "alpha-domain"}))
            .await;
    assert_parity_normalized("get domain by slug", &sq_dom, &pg_dom);
    assert_eq!(pg_dom["kind"], "domain");

    // Get by full UUID and by 8-char hex prefix (namespace-agnostic).
    let sq_atom_id = sq_atom["id"].as_str().unwrap().to_owned();
    let pg_atom_id = pg_atom["id"].as_str().unwrap().to_owned();
    let sq_dom_id = sq_dom["id"].as_str().unwrap().to_owned();
    let pg_dom_id = pg_dom["id"].as_str().unwrap().to_owned();

    let sq_by_id = f
        .sqlite
        .call(
            "other-ns",
            "knowledge.get",
            json!({"id": sq_atom_id, "include_sections": true}),
        )
        .await;
    let pg_by_id =
        f.pg.call(
            "other-ns",
            "knowledge.get",
            json!({"id": pg_atom_id, "include_sections": true}),
        )
        .await;
    assert_parity_normalized("get atom by UUID cross-namespace", &sq_by_id, &pg_by_id);

    let sq_dom_prefix = sq_dom_id.replace('-', "")[..12].to_owned();
    let pg_dom_prefix = pg_dom_id.replace('-', "")[..12].to_owned();
    let sq_by_prefix = f
        .sqlite
        .call("other-ns", "knowledge.get", json!({"id": sq_dom_prefix}))
        .await;
    let pg_by_prefix =
        f.pg.call("other-ns", "knowledge.get", json!({"id": pg_dom_prefix}))
            .await;
    assert_parity_normalized("get domain by hex prefix", &sq_by_prefix, &pg_by_prefix);
    assert_eq!(pg_by_prefix["kind"], "domain");

    // Missing prefix refuses with InvalidInput on both.
    let sq_miss = f
        .sqlite
        .call_err("local", "knowledge.get", json!({"id": "ffffffffffff"}))
        .await;
    let pg_miss =
        f.pg.call_err("local", "knowledge.get", json!({"id": "ffffffffffff"}))
            .await;
    assert!(matches!(sq_miss, RuntimeError::InvalidInput(_)));
    assert!(matches!(pg_miss, RuntimeError::InvalidInput(_)));

    // PackByIdResolver live reads (domain wins over mirror atom).
    let sq_res_dom = f
        .sqlite
        .resolver
        .resolve_by_id(Uuid::parse_str(&sq_dom_id).unwrap())
        .await
        .expect("sqlite resolve domain")
        .expect("sqlite domain found");
    let pg_res_dom =
        f.pg.resolver
            .resolve_by_id(Uuid::parse_str(&pg_dom_id).unwrap())
            .await
            .expect("pg resolve domain")
            .expect("pg domain found");
    match (sq_res_dom, pg_res_dom) {
        (
            Resolved::PackRecord {
                kind: sk, data: sd, ..
            },
            Resolved::PackRecord {
                kind: pk, data: pd, ..
            },
        ) => {
            assert_eq!(sk, pk);
            assert_eq!(pk, "domain");
            assert_parity_normalized("resolver domain", &sd, &pd);
        }
        other => panic!("unexpected resolver outputs: {other:?}"),
    }

    let sq_res_atom = f
        .sqlite
        .resolver
        .resolve_by_id(Uuid::parse_str(&sq_atom_id).unwrap())
        .await
        .expect("sqlite resolve atom")
        .expect("sqlite atom found");
    let pg_res_atom =
        f.pg.resolver
            .resolve_by_id(Uuid::parse_str(&pg_atom_id).unwrap())
            .await
            .expect("pg resolve atom")
            .expect("pg atom found");
    match (sq_res_atom, pg_res_atom) {
        (
            Resolved::PackRecord {
                kind: sk, data: sd, ..
            },
            Resolved::PackRecord {
                kind: pk, data: pd, ..
            },
        ) => {
            assert_eq!(sk, pk);
            assert_eq!(pk, "atom");
            assert_parity_normalized("resolver atom", &sd, &pd);
        }
        other => panic!("unexpected resolver outputs: {other:?}"),
    }

    f.cleanup().await;
}

#[tokio::test]
async fn read_list_offset_cursor_projection_and_tag_fallback_parity() {
    let Some(f) = ParityFixture::open("read_list").await else {
        return;
    };

    // Seed atoms with deterministic timestamps + a domain (mirror atom must be excluded from atom list)
    // plus a malformed non-JSON tags row to pin JSONB + substring fallback parity.
    for (dialect, sql) in [
        (SqlDialect::Sqlite, &f.sqlite.sql),
        (SqlDialect::Postgres, &f.pg.sql),
    ] {
        let mut w = sql.writer().await.expect("writer");
        for (idx, (id, slug, status, finalized, tags, created)) in [
            (
                "00000000-0000-0000-0000-000000000001",
                "atom-one",
                "reviewed",
                1i64,
                "[\"alpha\"]",
                1000i64,
            ),
            (
                "00000000-0000-0000-0000-000000000002",
                "atom-two",
                "draft",
                0i64,
                "[\"not-type:domain\"]",
                2000i64,
            ),
            (
                "00000000-0000-0000-0000-000000000003",
                "atom-three",
                "reviewed",
                1i64,
                "malformed-not-json-plain",
                3000i64,
            ),
            (
                "00000000-0000-0000-0000-000000000004",
                "atom-deprecated",
                "deprecated",
                0i64,
                "[]",
                4000i64,
            ),
            (
                "00000000-0000-0000-0000-000000000005",
                "legacy-bad-mirror",
                "reviewed",
                1i64,
                "malformed type:domain text",
                5000i64,
            ),
        ]
        .iter()
        .enumerate()
        {
            w.execute(statement(
                Query::AtomInsert,
                dialect,
                vec![
                    t(id),
                    t("local"),
                    t(slug),
                    t(&format!("Atom {idx}")),
                    t(&long_body(slug)),
                    t(tags),
                    SqlValue::Null,
                    SqlValue::Null,
                    SqlValue::Null,
                    t(status),
                    i(*finalized),
                    i(*created),
                    i(*created),
                ],
            ))
            .await
            .expect("insert seed atom");
        }
        drop(w);
    }

    // Also add two real domains with distinct created_at timestamps (creating mirror atoms with ["type:domain"]).
    for b in [&f.sqlite, &f.pg] {
        b.call(
            "local",
            "knowledge.upsert_domains",
            json!({
                "domains": [{
                    "slug": "dom-a",
                    "name": "Domain A",
                    "description": long_body("domain a"),
                    "members": ["atom-one"]
                }]
            }),
        )
        .await;
    }
    tokio::time::sleep(Duration::from_millis(5)).await;
    for b in [&f.sqlite, &f.pg] {
        b.call(
            "local",
            "knowledge.upsert_domains",
            json!({
                "domains": [{
                    "slug": "dom-b",
                    "name": "Domain B",
                    "description": long_body("domain b"),
                    "members": ["atom-three"]
                }]
            }),
        )
        .await;
    }

    // Offset list of atoms (default excludes deprecated, excludes domain mirrors & malformed type:domain).
    for (label, params) in [
        ("list atoms default", json!({"limit": 10})),
        (
            "list atoms status reviewed",
            json!({"status": "reviewed", "fields": ["id", "slug", "status", "finalized"]}),
        ),
        (
            "list atoms status array",
            json!({"status": ["draft", "deprecated"], "fields": ["slug", "status"]}),
        ),
        (
            "list atoms exclude draft",
            json!({"exclude_status": "draft", "fields": ["slug", "status"]}),
        ),
        (
            "list domains offset",
            json!({"type": "domain", "limit": 10, "fields": ["slug", "name", "members"]}),
        ),
    ] {
        let sq = f
            .sqlite
            .call("local", "knowledge.list", params.clone())
            .await;
        let pg = f.pg.call("local", "knowledge.list", params).await;
        assert_parity_normalized(label, &sq, &pg);
    }

    // Cursor pagination walk over atoms (page size 2) and domains (page size 1).
    let mut sq_walked = Vec::new();
    let mut pg_walked = Vec::new();
    let (mut sq_after, mut pg_after) = (Some(String::new()), Some(String::new()));
    while let (Some(sa), Some(pa)) = (sq_after, pg_after) {
        let sq = f
            .sqlite
            .call(
                "local",
                "knowledge.list",
                json!({"after": sa, "limit": 2, "fields": ["slug", "status"]}),
            )
            .await;
        let pg =
            f.pg.call(
                "local",
                "knowledge.list",
                json!({"after": pa, "limit": 2, "fields": ["slug", "status"]}),
            )
            .await;
        assert_parity_normalized("cursor atom page", &sq, &pg);
        sq_walked.extend(
            sq["results"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| r["slug"].as_str().unwrap().to_owned()),
        );
        pg_walked.extend(
            pg["results"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| r["slug"].as_str().unwrap().to_owned()),
        );
        sq_after = sq["next_after"].as_str().map(str::to_owned);
        pg_after = pg["next_after"].as_str().map(str::to_owned);
    }
    assert_eq!(sq_walked, vec!["atom-one", "atom-two", "atom-three"]);
    assert_eq!(pg_walked, sq_walked);

    // Cursor walk over domains.
    let sq_d1 = f
        .sqlite
        .call(
            "local",
            "knowledge.list",
            json!({"type": "domain", "after": "", "limit": 1, "fields": ["slug"]}),
        )
        .await;
    let pg_d1 =
        f.pg.call(
            "local",
            "knowledge.list",
            json!({"type": "domain", "after": "", "limit": 1, "fields": ["slug"]}),
        )
        .await;
    assert_eq!(sq_d1["results"].as_array().unwrap().len(), 1);
    assert_eq!(pg_d1["results"].as_array().unwrap().len(), 1);
    assert!(sq_d1["next_after"].is_string());
    assert!(pg_d1["next_after"].is_string());

    let sq_d2 = f
        .sqlite
        .call(
            "local",
            "knowledge.list",
            json!({"type": "domain", "after": sq_d1["next_after"], "limit": 1, "fields": ["slug"]}),
        )
        .await;
    let pg_d2 =
        f.pg.call(
            "local",
            "knowledge.list",
            json!({"type": "domain", "after": pg_d1["next_after"], "limit": 1, "fields": ["slug"]}),
        )
        .await;
    assert_eq!(sq_d2["results"].as_array().unwrap().len(), 1);
    assert_eq!(pg_d2["results"].as_array().unwrap().len(), 1);
    assert!(sq_d2["next_after"].is_null());
    assert!(pg_d2["next_after"].is_null());

    f.cleanup().await;
}

#[tokio::test]
async fn read_stats_and_export_jsonl_parity() {
    let Some(f) = ParityFixture::open("read_stats_exp").await else {
        return;
    };

    for (dialect, sql) in [
        (SqlDialect::Sqlite, &f.sqlite.sql),
        (SqlDialect::Postgres, &f.pg.sql),
    ] {
        let mut w = sql.writer().await.expect("writer");
        // Insert deterministic IDs and timestamps so JSONL export matches byte-for-byte.
        w.execute(statement(
            Query::AtomInsert,
            dialect,
            vec![
                t("10000000-0000-0000-0000-000000000001"),
                t("local"),
                t("exp-atom-1"),
                t("Export Atom One"),
                t(&long_body("export one")),
                t("[\"tag-a\"]"),
                t("{\"k\":\"v\"}"),
                t("https://example.invalid/one"),
                t("atlas"),
                t("reviewed"),
                i(1),
                i(1000),
                i(1000),
            ],
        ))
        .await
        .expect("insert atom 1");
        w.execute(statement(
            Query::AtomInsert,
            dialect,
            vec![
                t("10000000-0000-0000-0000-000000000002"),
                t("local"),
                t("exp-atom-2"),
                t("Export Atom Two"),
                t(&long_body("export two")),
                t("[]"),
                SqlValue::Null,
                SqlValue::Null,
                SqlValue::Null,
                t("draft"),
                i(0),
                i(2000),
                i(2000),
            ],
        ))
        .await
        .expect("insert atom 2");
        w.execute(statement(
            Query::DomainInsert,
            dialect,
            vec![
                t("20000000-0000-0000-0000-000000000001"),
                t("local"),
                t("exp-dom-1"),
                t("Export Domain"),
                t(&long_body("export domain")),
                t("[\"type:domain\"]"),
                t("[\"exp-atom-1\"]"),
                i(3000),
                i(3000),
            ],
        ))
        .await
        .expect("insert domain");
        w.execute(statement(
            Query::DomainMirrorUpsert,
            dialect,
            vec![
                t("20000000-0000-0000-0000-000000000001"),
                t("local"),
                t("exp-dom-1"),
                t("Export Domain"),
                t(&long_body("export domain")),
                t("[\"type:domain\"]"),
                t("{\"members\":[\"exp-atom-1\"]}"),
                i(3000),
                i(3000),
            ],
        ))
        .await
        .expect("insert domain mirror");
        w.execute(statement(
            Query::SectionInsert,
            dialect,
            vec![
                t("30000000-0000-0000-0000-000000000001"),
                t("10000000-0000-0000-0000-000000000001"),
                t("local"),
                t("overview"),
                t("Overview"),
                t(&long_section("export overview")),
                t("hash-ov-1"),
                i(22),
                i(0),
                i(4000),
                i(4000),
            ],
        ))
        .await
        .expect("insert live section");
        w.execute(statement(
            Query::SectionInsert,
            dialect,
            vec![
                t("30000000-0000-0000-0000-000000000002"),
                t("10000000-0000-0000-0000-000000000001"),
                t("local"),
                t("references"),
                t("References"),
                t(&long_section("retired references")),
                t("hash-ref-1"),
                i(20),
                i(1),
                i(4001),
                i(4001),
            ],
        ))
        .await
        .expect("insert retired section");
        w.execute(statement(
            Query::EvalRunInsert,
            dialect,
            vec![
                t("40000000-0000-0000-0000-000000000001"),
                t("local"),
                i(5000),
                t("/tmp/queries.toml"),
                i(4),
                flt(0.75),
                flt(0.5),
                flt(0.8),
            ],
        ))
        .await
        .expect("insert eval run");
        drop(w);
    }

    let sq_stats = f.sqlite.call("local", "knowledge.stats", json!({})).await;
    let pg_stats = f.pg.call("local", "knowledge.stats", json!({})).await;
    assert_eq!(sq_stats, pg_stats, "knowledge.stats must match exactly");
    assert_eq!(pg_stats["total_atoms"], 2);
    assert_eq!(pg_stats["total_domains"], 1);
    assert_eq!(pg_stats["eval_coverage"], 0.5);
    assert_eq!(pg_stats["retrieval_eval_run_count"], 1);
    assert_eq!(pg_stats["retrieval_eval_last_run_at"], 5000);
    assert_eq!(pg_stats["retrieval_eval_last_mrr"], 0.8);

    let sq_export = f.sqlite.call("local", "knowledge.export", json!({})).await;
    let pg_export = f.pg.call("local", "knowledge.export", json!({})).await;
    assert_eq!(
        sq_export, pg_export,
        "knowledge.export JSONL must match byte-for-byte on identical data"
    );
    assert_eq!(
        pg_export["counts"],
        json!({"atoms": 3, "domains": 1, "sections": 2})
    );
    assert!(pg_export["data"]
        .as_str()
        .unwrap()
        .contains("\"retired\":true"));

    f.cleanup().await;
}

#[tokio::test]
async fn read_compose_explicit_domains_atoms_prefix_and_sections_parity() {
    let Some(f) = ParityFixture::open("read_compose").await else {
        return;
    };

    for (dialect, sql) in [
        (SqlDialect::Sqlite, &f.sqlite.sql),
        (SqlDialect::Postgres, &f.pg.sql),
    ] {
        let mut w = sql.writer().await.expect("writer");
        w.execute(statement(
            Query::AtomInsert,
            dialect,
            vec![
                t("a1111111-0000-0000-0000-000000000001"),
                t("local"),
                t("compose-atom-a"),
                t("Compose Atom A"),
                t(&long_body("compose atom A")),
                t("[]"),
                SqlValue::Null,
                SqlValue::Null,
                SqlValue::Null,
                t("reviewed"),
                i(1),
                i(1000),
                i(1000),
            ],
        ))
        .await
        .expect("atom A");
        w.execute(statement(
            Query::AtomInsert,
            dialect,
            vec![
                t("b2222222-0000-0000-0000-000000000002"),
                t("local"),
                t("compose-atom-b"),
                t("Compose Atom B"),
                t(&long_body("compose atom B")),
                t("[]"),
                SqlValue::Null,
                SqlValue::Null,
                SqlValue::Null,
                t("reviewed"),
                i(1),
                i(2000),
                i(2000),
            ],
        ))
        .await
        .expect("atom B");
        w.execute(statement(
            Query::DomainInsert,
            dialect,
            vec![
                t("d3333333-0000-0000-0000-000000000003"),
                t("local"),
                t("compose-dom"),
                t("Compose Domain"),
                t(&long_body("compose domain")),
                t("[\"type:domain\"]"),
                t("[\"compose-atom-a\",\"missing-member-slug\"]"),
                i(3000),
                i(3000),
            ],
        ))
        .await
        .expect("domain");
        w.execute(statement(
            Query::SectionInsert,
            dialect,
            vec![
                t("51111111-0000-0000-0000-000000000001"),
                t("a1111111-0000-0000-0000-000000000001"),
                t("local"),
                t("overview"),
                t("Overview"),
                t(&long_section("servable overview section")),
                t("hash-servable"),
                i(20),
                i(0),
                i(4000),
                i(4000),
            ],
        ))
        .await
        .expect("servable section");
        // Retired section with Unicode whitespace padding must be excluded on both backends.
        w.execute(statement(
            Query::SectionInsert,
            dialect,
            vec![
                t("52222222-0000-0000-0000-000000000002"),
                t("a1111111-0000-0000-0000-000000000001"),
                t("local"),
                t("\u{00A0}See-Also\u{3000}"),
                t("See Also"),
                t(&long_section("retired section should be filtered out")),
                t("hash-retired"),
                i(20),
                i(1),
                i(4001),
                i(4001),
            ],
        ))
        .await
        .expect("retired section");
        drop(w);
    }

    // Compose by domain hex prefix + explicit atom hex prefix!
    let sq = f
        .sqlite
        .call(
            "local",
            "knowledge.compose",
            json!({
                "query": "compose briefing",
                "domain_ids": ["d3333333"],
                "atom_ids": ["b2222222"],
                "blend_kg": false
            }),
        )
        .await;
    let pg =
        f.pg.call(
            "local",
            "knowledge.compose",
            json!({
                "query": "compose briefing",
                "domain_ids": ["d3333333"],
                "atom_ids": ["b2222222"],
                "blend_kg": false
            }),
        )
        .await;
    assert_eq!(sq, pg, "explicit knowledge.compose must match exactly");
    assert_eq!(pg["data"]["count"], 2);
    assert_eq!(pg["data"]["omissions"], json!(["missing-member-slug"]));

    // Also test compose by exact slug + full UUID.
    let sq2 = f
        .sqlite
        .call(
            "local",
            "knowledge.compose",
            json!({
                "query": "compose exact",
                "domain_ids": ["compose-dom"],
                "atom_ids": ["b2222222-0000-0000-0000-000000000002"],
                "blend_kg": false
            }),
        )
        .await;
    let pg2 =
        f.pg.call(
            "local",
            "knowledge.compose",
            json!({
                "query": "compose exact",
                "domain_ids": ["compose-dom"],
                "atom_ids": ["b2222222-0000-0000-0000-000000000002"],
                "blend_kg": false
            }),
        )
        .await;
    assert_eq!(sq2, pg2);

    f.cleanup().await;
}

#[tokio::test]
async fn read_helper_queries_member_sizes_body_lines_hydration_and_feedback_parity() {
    let Some(f) = ParityFixture::open("read_helpers").await else {
        return;
    };

    let atom_id = "c1111111-0000-0000-0000-000000000001";
    let dom_id = "c2222222-0000-0000-0000-000000000002";
    for (dialect, sql) in [
        (SqlDialect::Sqlite, &f.sqlite.sql),
        (SqlDialect::Postgres, &f.pg.sql),
    ] {
        let mut w = sql.writer().await.expect("writer");
        w.execute(statement(
            Query::AtomInsert,
            dialect,
            vec![
                t(atom_id),
                t("local"),
                t("helper-atom"),
                t("Helper Atom"),
                t(&long_body("helper body")),
                t("[\"h\"]"),
                SqlValue::Null,
                SqlValue::Null,
                SqlValue::Null,
                t("reviewed"),
                i(1),
                i(1000),
                i(1000),
            ],
        ))
        .await
        .expect("atom");
        w.execute(statement(
            Query::DomainInsert,
            dialect,
            vec![
                t(dom_id),
                t("local"),
                t("helper-dom"),
                t("Helper Domain"),
                t(&long_body("helper dom")),
                t("[\"type:domain\"]"),
                t("[\"helper-atom\",\"helper-atom\",\"missing-slug\"]"),
                i(2000),
                i(2000),
            ],
        ))
        .await
        .expect("domain");
        // Three sections testing str::lines() semantics:
        // 1. "line1\n\nline3\n" -> 3 lines (trailing newline adds 0, blank interior counts)
        // 2. "single" -> 1 line
        // 3. retired "appendix" -> 0 lines (excluded!)
        for (sid, stype, content, hash) in [
            ("s1", "overview", "line1\n\nline3\n", "h1"),
            ("s2", "details", "single", "h2"),
            ("s3", "appendix", "ignored\nlines\nhere", "h3"),
        ] {
            w.execute(statement(
                Query::SectionInsert,
                dialect,
                vec![
                    t(sid),
                    t(atom_id),
                    t("local"),
                    t(stype),
                    t("H"),
                    t(content),
                    t(hash),
                    i(5),
                    i(0),
                    i(3000),
                    i(3000),
                ],
            ))
            .await
            .expect("section");
        }
        drop(w);
    }

    // 1. DomainMemberSizes parity (repeated slug deduplicated via DISTINCT, missing slug yields NULL atom).
    let mut sq_r = f.sqlite.sql.reader().await.unwrap();
    let mut pg_r = f.pg.sql.reader().await.unwrap();
    let sq_ms = sq_r
        .query_all(SqlStatement::new(
            "SELECT DISTINCT d.id AS domain_id, a.id AS atom_id, a.name, a.content \
             FROM knowledge_domains AS d \
             LEFT JOIN json_each(d.members) AS member ON 1 = 1 \
             LEFT JOIN knowledge_atoms AS a \
               ON a.namespace = d.namespace AND a.slug = member.value AND a.deleted_at IS NULL \
             WHERE d.namespace = ?1 AND d.id IN (?2) AND d.deleted_at IS NULL",
            vec![t("local"), t(dom_id)],
        ))
        .await
        .unwrap();
    let pg_ms = pg_r
        .query_all(SqlStatement::new(
            sample_postgres_sql(DynamicQuery::DomainMemberSizes),
            vec![t("local"), t(dom_id)],
        ))
        .await
        .unwrap();
    let collect_ms = |rows: &[khive_storage::SqlRow]| -> BTreeSet<(String, Option<String>)> {
        rows.iter()
            .map(|r| {
                (
                    r.text("domain_id").unwrap().to_owned(),
                    r.text_or_none("atom_id").map(str::to_owned),
                )
            })
            .collect()
    };
    assert_eq!(collect_ms(&sq_ms), collect_ms(&pg_ms));
    assert!(collect_ms(&pg_ms).contains(&(dom_id.to_owned(), Some(atom_id.to_owned()))));

    // 2. AtomBodyLines parity (3 + 1 = 4 lines, retired appendix excluded).
    let pg_bl = pg_r
        .query_all(SqlStatement::new(
            sample_postgres_sql(DynamicQuery::AtomBodyLines),
            vec![t("local"), t(atom_id)],
        ))
        .await
        .unwrap();
    assert_eq!(pg_bl.len(), 1);
    assert_eq!(pg_bl[0].i64("body_lines").unwrap(), 4);

    // 3. HydrateAtoms, HydrateDomains, SearchCandidatePresence parity.
    let pg_ha = pg_r
        .query_all(SqlStatement::new(
            sample_postgres_sql(DynamicQuery::HydrateAtoms),
            vec![t("local"), t(atom_id)],
        ))
        .await
        .unwrap();
    assert_eq!(pg_ha.len(), 1);
    assert_eq!(pg_ha[0].text("slug").unwrap(), "helper-atom");

    let pg_hd = pg_r
        .query_all(SqlStatement::new(
            sample_postgres_sql(DynamicQuery::HydrateDomains),
            vec![t("local"), t(dom_id)],
        ))
        .await
        .unwrap();
    assert_eq!(pg_hd.len(), 1);
    assert_eq!(pg_hd[0].text("slug").unwrap(), "helper-dom");

    let sq_cp = sq_r
        .query_all(statement(
            Query::SearchCandidatePresence,
            SqlDialect::Sqlite,
            vec![t("local"), t(atom_id)],
        ))
        .await
        .unwrap();
    let pg_cp = pg_r
        .query_all(statement(
            Query::SearchCandidatePresence,
            SqlDialect::Postgres,
            vec![t("local"), t(atom_id)],
        ))
        .await
        .unwrap();
    assert_eq!(sq_cp.len(), 1);
    assert_eq!(pg_cp.len(), 1);
    assert_eq!(sq_cp[0].text("id").unwrap(), pg_cp[0].text("id").unwrap());
    drop(sq_r);
    drop(pg_r);

    // 4. knowledge.feedback target resolution by UUID and 8+ hex prefix.
    let sq_fb = f
        .sqlite
        .call(
            "local",
            "knowledge.feedback",
            json!({"target_id": "c1111111", "signal": "useful"}),
        )
        .await;
    let pg_fb =
        f.pg.call(
            "local",
            "knowledge.feedback",
            json!({"target_id": "c1111111", "signal": "useful"}),
        )
        .await;
    assert_parity_normalized("feedback target prefix", &sq_fb, &pg_fb);
    assert_eq!(pg_fb["target_id"], atom_id);
    assert_eq!(pg_fb["target_kind"], "atom");

    f.cleanup().await;
}

#[tokio::test]
async fn write_upsert_atoms_domains_and_delete_parity() {
    let Some(f) = ParityFixture::open("write_crud").await else {
        return;
    };

    // 1. Insert atoms (one finalized, one draft).
    let insert_req = json!({
        "atoms": [
            {
                "slug": "w-atom-1",
                "name": "Write Atom One",
                "content": long_body("write atom one"),
                "tags": ["k:v"],
                "properties": {"v": 1},
                "source_uri": "https://example.invalid/1",
                "source_type": "atlas",
                "finalized": true
            },
            {
                "slug": "w-atom-2",
                "name": "Write Atom Two",
                "content": long_body("write atom two"),
                "finalized": false
            }
        ]
    });
    let sq_ins = f
        .sqlite
        .call("local", "knowledge.upsert_atoms", insert_req.clone())
        .await;
    let pg_ins =
        f.pg.call("local", "knowledge.upsert_atoms", insert_req)
            .await;
    assert_eq!(sq_ins, pg_ins);
    assert_eq!(pg_ins["created"], 2);

    // 2. Update atom by slug: clear source_uri with null, promote draft -> reviewed.
    let update_req = json!({
        "atoms": [
            {
                "slug": "w-atom-1",
                "name": "Write Atom One Renamed",
                "content": long_body("write atom one updated"),
                "source_uri": null,
                "source_type": ""
            },
            {
                "slug": "w-atom-2",
                "name": "Write Atom Two Promoted",
                "content": long_body("write atom two promoted"),
                "finalized": true
            }
        ]
    });
    let sq_upd = f
        .sqlite
        .call("local", "knowledge.upsert_atoms", update_req.clone())
        .await;
    let pg_upd =
        f.pg.call("local", "knowledge.upsert_atoms", update_req)
            .await;
    assert_eq!(sq_upd, pg_upd);
    assert_eq!(pg_upd["updated"], 2);

    let sq_a1 = f
        .sqlite
        .call("local", "knowledge.get", json!({"id": "w-atom-1"}))
        .await;
    let pg_a1 =
        f.pg.call("local", "knowledge.get", json!({"id": "w-atom-1"}))
            .await;
    assert_parity_normalized("updated atom 1", &sq_a1, &pg_a1);
    assert!(pg_a1["source_uri"].is_null());
    assert_eq!(pg_a1["source_type"], "atlas");

    let sq_a2 = f
        .sqlite
        .call("local", "knowledge.get", json!({"id": "w-atom-2"}))
        .await;
    let pg_a2 =
        f.pg.call("local", "knowledge.get", json!({"id": "w-atom-2"}))
            .await;
    assert_parity_normalized("promoted atom 2", &sq_a2, &pg_a2);
    assert_eq!(pg_a2["status"], "reviewed");
    assert_eq!(pg_a2["finalized"], true);

    // 3. Properties-only update by UUID (set object then clear to null).
    let sq_a1_id = sq_a1["id"].as_str().unwrap().to_owned();
    let pg_a1_id = pg_a1["id"].as_str().unwrap().to_owned();
    let sq_prop = f
        .sqlite
        .call(
            "local",
            "knowledge.upsert_atoms",
            json!({"atoms": [{"id": sq_a1_id, "properties": {"patched": true}}]}),
        )
        .await;
    let pg_prop =
        f.pg.call(
            "local",
            "knowledge.upsert_atoms",
            json!({"atoms": [{"id": pg_a1_id, "properties": {"patched": true}}]}),
        )
        .await;
    assert_eq!(sq_prop, pg_prop);

    let sq_a1_after = f
        .sqlite
        .call("local", "knowledge.get", json!({"id": "w-atom-1"}))
        .await;
    let pg_a1_after =
        f.pg.call("local", "knowledge.get", json!({"id": "w-atom-1"}))
            .await;
    assert_parity_normalized("properties-only patched atom", &sq_a1_after, &pg_a1_after);
    assert_eq!(pg_a1_after["properties"], json!({"patched": true}));

    // 4. Dry-run check.
    let dry_req = json!({
        "dry_run": true,
        "atoms": [{
            "slug": "dry-run-atom",
            "name": "Dry Run",
            "content": long_body("dry run check")
        }]
    });
    let sq_dry = f
        .sqlite
        .call("local", "knowledge.upsert_atoms", dry_req.clone())
        .await;
    let pg_dry = f.pg.call("local", "knowledge.upsert_atoms", dry_req).await;
    assert_eq!(sq_dry, pg_dry);
    assert_eq!(pg_dry["would_refuse_batch"], false);

    // 5. Upsert domain (create + update + collision with existing atom slug refused).
    let dom_create = json!({
        "domains": [{
            "slug": "w-domain-1",
            "name": "Write Domain One",
            "description": long_body("write domain one"),
            "members": ["w-atom-1"]
        }]
    });
    let sq_dc = f
        .sqlite
        .call("local", "knowledge.upsert_domains", dom_create.clone())
        .await;
    let pg_dc =
        f.pg.call("local", "knowledge.upsert_domains", dom_create)
            .await;
    assert_eq!(sq_dc, pg_dc);
    assert_eq!(pg_dc["created"], 1);

    let dom_update = json!({
        "domains": [{
            "slug": "w-domain-1",
            "name": "Write Domain One v2",
            "description": long_body("write domain one updated"),
            "members": ["w-atom-1", "w-atom-2"]
        }]
    });
    let sq_du = f
        .sqlite
        .call("local", "knowledge.upsert_domains", dom_update.clone())
        .await;
    let pg_du =
        f.pg.call("local", "knowledge.upsert_domains", dom_update)
            .await;
    assert_eq!(sq_du, pg_du);
    assert_eq!(pg_du["updated"], 1);

    let dom_collision = json!({
        "domains": [{
            "slug": "w-atom-1",
            "name": "Collision",
            "description": long_body("collides with atom")
        }]
    });
    let sq_col = f
        .sqlite
        .call_err("local", "knowledge.upsert_domains", dom_collision.clone())
        .await;
    let pg_col =
        f.pg.call_err("local", "knowledge.upsert_domains", dom_collision)
            .await;
    assert!(matches!(
        sq_col.refusal_source(),
        RuntimeError::InvalidInput(_)
    ));
    assert!(matches!(
        pg_col.refusal_source(),
        RuntimeError::InvalidInput(_)
    ));

    // 6. delete_atoms refuses domains, soft-deletes atoms, and deleted slug cannot be reused.
    let sq_del_dom = f
        .sqlite
        .call_err(
            "local",
            "knowledge.delete_atoms",
            json!({"ids": ["w-domain-1"]}),
        )
        .await;
    let pg_del_dom =
        f.pg.call_err(
            "local",
            "knowledge.delete_atoms",
            json!({"ids": ["w-domain-1"]}),
        )
        .await;
    assert!(matches!(sq_del_dom, RuntimeError::InvalidInput(_)));
    assert!(matches!(pg_del_dom, RuntimeError::InvalidInput(_)));

    let sq_del = f
        .sqlite
        .call(
            "local",
            "knowledge.delete_atoms",
            json!({"ids": ["w-atom-2"]}),
        )
        .await;
    let pg_del =
        f.pg.call(
            "local",
            "knowledge.delete_atoms",
            json!({"ids": ["w-atom-2"]}),
        )
        .await;
    assert_eq!(sq_del, pg_del);
    assert_eq!(pg_del["deleted"], 1);

    // Reusing deleted slug is refused (and exercises refusal target lookup on Postgres).
    let reuse_req = json!({
        "atoms": [{
            "slug": "w-atom-2",
            "name": "Reuse",
            "content": long_body("reuse tombstoned slug")
        }]
    });
    let sq_reuse = f
        .sqlite
        .call_err("local", "knowledge.upsert_atoms", reuse_req.clone())
        .await;
    let pg_reuse =
        f.pg.call_err("local", "knowledge.upsert_atoms", reuse_req)
            .await;
    assert!(matches!(
        sq_reuse.refusal_source(),
        RuntimeError::InvalidInput(_)
    ));
    assert!(matches!(
        pg_reuse.refusal_source(),
        RuntimeError::InvalidInput(_)
    ));

    // 7. PackByIdResolver::delete_by_id soft-delete + resolve_by_id_including_deleted + hard-delete.
    let sq_dom_id = Uuid::parse_str(
        f.sqlite
            .call("local", "knowledge.get", json!({"id": "w-domain-1"}))
            .await["id"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    let pg_dom_id = Uuid::parse_str(
        f.pg.call("local", "knowledge.get", json!({"id": "w-domain-1"}))
            .await["id"]
            .as_str()
            .unwrap(),
    )
    .unwrap();

    let sq_soft = f
        .sqlite
        .resolver
        .delete_by_id(sq_dom_id, false)
        .await
        .expect("sqlite soft delete domain");
    let pg_soft =
        f.pg.resolver
            .delete_by_id(pg_dom_id, false)
            .await
            .expect("pg soft delete domain");
    assert_parity_normalized("soft delete domain by id", &sq_soft, &pg_soft);
    assert!(f
        .pg
        .resolver
        .resolve_by_id(pg_dom_id)
        .await
        .unwrap()
        .is_none());
    assert!(f
        .pg
        .resolver
        .resolve_by_id_including_deleted(pg_dom_id)
        .await
        .unwrap()
        .is_some());

    let sq_hard = f
        .sqlite
        .resolver
        .delete_by_id(sq_dom_id, true)
        .await
        .expect("sqlite hard delete domain");
    let pg_hard =
        f.pg.resolver
            .delete_by_id(pg_dom_id, true)
            .await
            .expect("pg hard delete domain");
    assert_parity_normalized("hard delete domain by id", &sq_hard, &pg_hard);
    assert!(f
        .pg
        .resolver
        .resolve_by_id_including_deleted(pg_dom_id)
        .await
        .unwrap()
        .is_none());

    f.cleanup().await;
}

#[tokio::test]
async fn write_sections_edit_import_challenge_and_adjudicate_parity() {
    let temp = tempfile::tempdir().expect("tempdir");
    let md_path = temp.path().join("atlas-guide.md");
    std::fs::write(
        &md_path,
        "---\natlas_id: atlas-guide-01\ntags: [guide, parity]\n---\n# Atlas Guide\n\n\
         This introductory overview describes the atlas guide in full detail with more than \
         twenty clear words so atom content validation succeeds across every backend.\n\n\
         ## Overview\n\n\
         This overview section explains the core architecture with well over eighty characters \
         so section validation accepts it during atlas markdown import.\n\n\
         ## Operational Guidance\n\n\
         This operational guidance section documents invariants with well over eighty characters \
         so both SQLite and Postgres persist identical sections.\n",
    )
    .expect("write atlas markdown");

    let Some(f) =
        ParityFixture::open_with_import_roots("write_sections", vec![temp.path().to_path_buf()])
            .await
    else {
        return;
    };

    // 1. knowledge.import (section strategy) + idempotent re-import.
    let import_req = json!({"path": md_path.to_str().unwrap(), "chunk_strategy": "section"});
    let sq_imp = f
        .sqlite
        .call("local", "knowledge.import", import_req.clone())
        .await;
    let pg_imp =
        f.pg.call("local", "knowledge.import", import_req.clone())
            .await;
    assert_eq!(sq_imp, pg_imp);
    assert_eq!(pg_imp["imported_atoms"], 1);
    assert_eq!(pg_imp["imported_sections"], 2);

    // Re-importing the exact same file is idempotent (exercises identity preflight + metadata refresh).
    let sq_imp2 = f
        .sqlite
        .call("local", "knowledge.import", import_req.clone())
        .await;
    let pg_imp2 = f.pg.call("local", "knowledge.import", import_req).await;
    assert_eq!(sq_imp2, pg_imp2);

    // 2. knowledge.edit adds a sibling section + updates metadata on identical content.
    let edit_req = json!({
        "id": "atlas-guide-01",
        "sections": [{
            "section_type": "examples",
            "heading": "Worked Example",
            "content": long_section("worked example section")
        }]
    });
    let sq_ed = f
        .sqlite
        .call("local", "knowledge.edit", edit_req.clone())
        .await;
    let pg_ed = f.pg.call("local", "knowledge.edit", edit_req).await;
    assert_parity_normalized("edit add section", &sq_ed, &pg_ed);

    // 3. knowledge.challenge disputes section and increments properties.dispute_count.
    let ch_req = json!({
        "atom_id": "atlas-guide-01",
        "section_type": "examples",
        "reason": "needs verification"
    });
    let sq_ch = f
        .sqlite
        .call("local", "knowledge.challenge", ch_req.clone())
        .await;
    let pg_ch = f.pg.call("local", "knowledge.challenge", ch_req).await;
    assert_parity_normalized("challenge section", &sq_ch, &pg_ch);
    assert_eq!(pg_ch["disputed"], 1);

    let sq_after_ch = f
        .sqlite
        .call(
            "local",
            "knowledge.get",
            json!({"id": "atlas-guide-01", "include_sections": true}),
        )
        .await;
    let pg_after_ch =
        f.pg.call(
            "local",
            "knowledge.get",
            json!({"id": "atlas-guide-01", "include_sections": true}),
        )
        .await;
    assert_parity_normalized("after challenge", &sq_after_ch, &pg_after_ch);
    assert_eq!(pg_after_ch["properties"]["dispute_count"], 1);

    // 4. knowledge.adjudicate resolves dispute -> verified and decrements dispute_count to 0.
    let adj_req = json!({
        "atom_id": "atlas-guide-01",
        "section_type": "examples",
        "resolution": "accept"
    });
    let sq_adj = f
        .sqlite
        .call("local", "knowledge.adjudicate", adj_req.clone())
        .await;
    let pg_adj = f.pg.call("local", "knowledge.adjudicate", adj_req).await;
    assert_parity_normalized("adjudicate section", &sq_adj, &pg_adj);
    assert_eq!(pg_adj["new_status"], "verified");

    let sq_after_adj = f
        .sqlite
        .call(
            "local",
            "knowledge.get",
            json!({"id": "atlas-guide-01", "include_sections": true}),
        )
        .await;
    let pg_after_adj =
        f.pg.call(
            "local",
            "knowledge.get",
            json!({"id": "atlas-guide-01", "include_sections": true}),
        )
        .await;
    assert_parity_normalized("after adjudicate", &sq_after_adj, &pg_after_adj);
    assert_eq!(pg_after_adj["properties"]["dispute_count"], 0);

    f.cleanup().await;
}

#[tokio::test]
async fn maintenance_section_embedding_bytea_and_index_catalogue_parity() {
    let Some(f) = ParityFixture::open("maint_idx").await else {
        return;
    };

    let expected_vec = vec![0.25f32, -0.5, 0.75, 0.125];
    let expected_blob = khive_storage::encode_f32_le(&expected_vec);

    for (dialect, sql) in [
        (SqlDialect::Sqlite, &f.sqlite.sql),
        (SqlDialect::Postgres, &f.pg.sql),
    ] {
        let mut w = sql.writer().await.expect("writer");
        for (id, slug, created) in [
            ("e0000000-0000-0000-0000-000000000001", "idx-1", 100i64),
            ("e0000000-0000-0000-0000-000000000002", "idx-2", 200i64),
            ("e0000000-0000-0000-0000-000000000003", "idx-3", 200i64),
        ] {
            w.execute(statement(
                Query::AtomInsert,
                dialect,
                vec![
                    t(id),
                    t("local"),
                    t(slug),
                    t("Index Atom"),
                    t(&long_body(slug)),
                    t("[]"),
                    SqlValue::Null,
                    SqlValue::Null,
                    SqlValue::Null,
                    t("reviewed"),
                    i(1),
                    i(created),
                    i(created),
                ],
            ))
            .await
            .expect("insert atom");
        }
        w.execute(statement(
            Query::SectionInsert,
            dialect,
            vec![
                t("f0000000-0000-0000-0000-000000000001"),
                t("e0000000-0000-0000-0000-000000000001"),
                t("local"),
                t("overview"),
                t("Heading"),
                t(&long_section("embedding section")),
                t("hash-emb"),
                i(15),
                i(0),
                i(300),
                i(300),
            ],
        ))
        .await
        .expect("insert section");

        // Write BYTEA embedding through conditional SectionEmbeddingUpdate.
        let updated = w
            .execute(statement(
                Query::SectionEmbeddingUpdate,
                dialect,
                vec![
                    SqlValue::Blob(expected_blob.clone()),
                    i(400),
                    t("f0000000-0000-0000-0000-000000000001"),
                    t("Heading"),
                    t(&long_section("embedding section")),
                    t("Index Atom"),
                ],
            ))
            .await
            .expect("update section embedding");
        assert_eq!(updated, 1);
        drop(w);
    }

    // Read BYTEA embedding back via ComposeSectionWindow and verify exact f32 round-trip.
    let mut pg_r = f.pg.sql.reader().await.unwrap();
    let sec_rows = pg_r
        .query_all(SqlStatement::new(
            sample_postgres_sql(DynamicQuery::ComposeSectionWindow),
            vec![t("local"), t("e0000000-0000-0000-0000-000000000001")],
        ))
        .await
        .unwrap();
    assert_eq!(sec_rows.len(), 1);
    match sec_rows[0].get("embedding") {
        Some(SqlValue::Blob(bytes)) => {
            let decoded = khive_storage::decode_f32_le(bytes).expect("decode f32 le");
            assert_eq!(decoded, expected_vec);
        }
        other => panic!("expected Blob for BYTEA embedding, got {other:?}"),
    }

    // Verify catalogue paging (IndexAtomPage + IndexAtomAfter) and ordered reload (IndexAtomBatch).
    let mut sq_r = f.sqlite.sql.reader().await.unwrap();
    let sq_p1 = sq_r
        .query_all(statement(
            Query::IndexAtomPage,
            SqlDialect::Sqlite,
            vec![t("local"), i(2)],
        ))
        .await
        .unwrap();
    let pg_p1 = pg_r
        .query_all(statement(
            Query::IndexAtomPage,
            SqlDialect::Postgres,
            vec![t("local"), i(2)],
        ))
        .await
        .unwrap();
    let ids = |rows: &[khive_storage::SqlRow]| -> Vec<String> {
        rows.iter()
            .map(|r| r.text("id").unwrap().to_owned())
            .collect()
    };
    assert_eq!(ids(&sq_p1), ids(&pg_p1));
    assert_eq!(
        ids(&pg_p1),
        vec![
            "e0000000-0000-0000-0000-000000000001",
            "e0000000-0000-0000-0000-000000000002",
        ]
    );

    let sq_p2 = sq_r
        .query_all(statement(
            Query::IndexAtomAfter,
            SqlDialect::Sqlite,
            vec![
                t("local"),
                i(2),
                i(200),
                t("e0000000-0000-0000-0000-000000000002"),
            ],
        ))
        .await
        .unwrap();
    let pg_p2 = pg_r
        .query_all(statement(
            Query::IndexAtomAfter,
            SqlDialect::Postgres,
            vec![
                t("local"),
                i(2),
                i(200),
                t("e0000000-0000-0000-0000-000000000002"),
            ],
        ))
        .await
        .unwrap();
    assert_eq!(ids(&sq_p2), ids(&pg_p2));
    assert_eq!(ids(&pg_p2), vec!["e0000000-0000-0000-0000-000000000003"]);

    // IndexAtomBatch must preserve the exact JSON array order (reverse of created_at order here).
    let batch_json = json!([
        "e0000000-0000-0000-0000-000000000003",
        "e0000000-0000-0000-0000-000000000001"
    ])
    .to_string();
    let sq_batch = sq_r
        .query_all(statement(
            Query::IndexAtomBatch,
            SqlDialect::Sqlite,
            vec![t("local"), t(&batch_json)],
        ))
        .await
        .unwrap();
    let pg_batch = pg_r
        .query_all(statement(
            Query::IndexAtomBatch,
            SqlDialect::Postgres,
            vec![t("local"), t(&batch_json)],
        ))
        .await
        .unwrap();
    assert_eq!(ids(&sq_batch), ids(&pg_batch));
    assert_eq!(
        ids(&pg_batch),
        vec![
            "e0000000-0000-0000-0000-000000000003",
            "e0000000-0000-0000-0000-000000000001",
        ]
    );
    drop(sq_r);
    drop(pg_r);

    // Rename atom via upsert_atoms invalidates section embedding (SectionsInvalidateAtomRename).
    f.pg.call(
        "local",
        "knowledge.upsert_atoms",
        json!({
            "atoms": [{
                "slug": "idx-1",
                "name": "Renamed Index Atom",
                "content": long_body("idx-1 renamed")
            }]
        }),
    )
    .await;
    let mut pg_r = f.pg.sql.reader().await.unwrap();
    let sec_after = pg_r
        .query_all(SqlStatement::new(
            sample_postgres_sql(DynamicQuery::ComposeSectionWindow),
            vec![t("local"), t("e0000000-0000-0000-0000-000000000001")],
        ))
        .await
        .unwrap();
    assert!(matches!(
        sec_after[0].get("embedding"),
        Some(SqlValue::Null)
    ));
    drop(pg_r);

    // knowledge.index with no embedder returns the same early no-embedder answer on both backends.
    let sq_idx = f.sqlite.call("local", "knowledge.index", json!({})).await;
    let pg_idx = f.pg.call("local", "knowledge.index", json!({})).await;
    assert_eq!(sq_idx, pg_idx);
    assert_eq!(pg_idx["reason"], "no embedding model configured");

    f.cleanup().await;
}

#[tokio::test]
async fn unsupported_sqlite_only_paths_refuse_by_name_on_postgres() {
    let Some(f) = ParityFixture::open("unsupported").await else {
        return;
    };

    let cases: &[(&str, Value, &str)] = &[
        (
            "knowledge.search",
            json!({"query": "retrieval parity"}),
            "knowledge.search",
        ),
        (
            "knowledge.suggest",
            json!({"query": "suggest domains for retrieval parity across stores"}),
            "knowledge.suggest",
        ),
        (
            "knowledge.compose",
            json!({
                "query": "auto compose requires ten distinct words to pass the query length guard on postgres"
            }),
            "knowledge.compose.auto",
        ),
        (
            "knowledge.eval_retrieval",
            json!({"query_set": "/tmp/does-not-matter.toml"}),
            "knowledge.eval_retrieval",
        ),
    ];

    for (verb, params, expected_op) in cases {
        let err = f.pg.call_err("local", verb, params.clone()).await;
        match err {
            RuntimeError::Storage(StorageError::Unsupported { operation, .. }) => {
                assert_eq!(
                    operation, *expected_op,
                    "unexpected Unsupported operation for {verb}"
                );
            }
            other => panic!("expected StorageError::Unsupported for {verb}, got: {other:?}"),
        }
    }

    let rebuild_err =
        f.pg.resolver
            .rebuild_fts_indexes()
            .await
            .expect_err("rebuild_fts_indexes must refuse on Postgres");
    match rebuild_err {
        RuntimeError::Storage(StorageError::Unsupported { operation, .. }) => {
            assert_eq!(operation, "knowledge.rebuild_fts_indexes");
        }
        other => {
            panic!("expected StorageError::Unsupported for rebuild_fts_indexes, got: {other:?}")
        }
    }

    f.cleanup().await;
}

#[tokio::test]
async fn eval_latest_tie_break_order_difference_is_pinned() {
    let Some(f) = ParityFixture::open("eval_tiebreak").await else {
        return;
    };

    // Insert two eval runs with identical run_at and reverse-lexicographical ids:
    // "eval-b" (mrr 0.9) first, "eval-a" (mrr 0.4) second.
    // SQLite's `ORDER BY run_at DESC, rowid DESC` picks "eval-a" (higher rowid, mrr 0.4),
    // whereas Postgres has no rowid and orders ties by `id DESC`, picking "eval-b" (mrr 0.9).
    for (dialect, sql) in [
        (SqlDialect::Sqlite, &f.sqlite.sql),
        (SqlDialect::Postgres, &f.pg.sql),
    ] {
        let mut w = sql.writer().await.expect("writer");
        for (id, mrr) in [("eval-b", 0.9), ("eval-a", 0.4)] {
            w.execute(statement(
                Query::EvalRunInsert,
                dialect,
                vec![
                    t(id),
                    t("local"),
                    i(1_000_000),
                    t("/tmp/eval.toml"),
                    i(5),
                    flt(0.8),
                    flt(0.7),
                    flt(mrr),
                ],
            ))
            .await
            .expect("insert eval run");
        }
        drop(w);
    }

    let sq_stats = f.sqlite.call("local", "knowledge.stats", json!({})).await;
    let pg_stats = f.pg.call("local", "knowledge.stats", json!({})).await;
    assert_eq!(sq_stats["retrieval_eval_last_mrr"], 0.4);
    assert_eq!(pg_stats["retrieval_eval_last_mrr"], 0.9);

    f.cleanup().await;
}

#[tokio::test]
async fn read_fold_stateless_parity() {
    let Some(f) = ParityFixture::open("read_fold").await else {
        return;
    };

    let params = json!({
        "budget": 100,
        "candidates": [
            {"id": "a", "score": 0.9, "size": 60, "name": "A"},
            {"id": "b", "score": 0.8, "size": 50, "name": "B"},
            {"id": "c", "score": 0.7, "size": 30, "name": "C"}
        ]
    });
    let sq = f
        .sqlite
        .call("local", "knowledge.fold", params.clone())
        .await;
    let pg = f.pg.call("local", "knowledge.fold", params).await;
    assert_eq!(sq, pg);
    let selected: BTreeMap<String, Value> = pg["selected"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| (item["id"].as_str().unwrap().to_owned(), item.clone()))
        .collect();
    assert!(selected.contains_key("a"));
    assert!(selected.contains_key("c"));

    f.cleanup().await;
}
