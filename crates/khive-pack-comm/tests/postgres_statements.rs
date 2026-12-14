//! Live Postgres and SQLite parity tests for every runtime statement of the comm pack.

#![cfg(feature = "postgres")]

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use khive_db_postgres::{OpenMode, PostgresStore, PostgresStores};
use khive_pack_comm::channel_topic::{
    bind_channel_topic_with_sql, channel_topic_for_thread_with_sql, channel_topic_thread_with_sql,
    comm_topic_by_slug_with_sql, comm_topic_has_participant_with_sql, ChannelChat,
    ChannelTopicBinding, CommTopicRef,
};
use khive_pack_comm::handlers::{
    apply_suppression_mirror_refresh_with_sql, load_inbound_email_suppressions_with_sql,
    load_outbound_email_suppressions_with_sql, record_mailto_unsubscribe_suppression_with_sql,
    record_reply_opt_out_suppression_with_sql, suppression_mirror_last_refresh_with_sql,
};
use khive_pack_comm::queries::{select_by_name, statement, Query};
use khive_pack_comm::CommPack;
use khive_pack_kg as _;
use khive_runtime::pack::PackRuntime;
use khive_runtime::{
    ChannelIngestCapability, KhiveRuntime, OutboundEmailPolicy, PackRegistry, RequestIdentity,
    RuntimeConfig, RuntimeError, VerbRegistry, VerbRegistryBuilder,
};
use khive_storage::{
    render_sql, PackPostgresMigration, PostgresUrl, SqlAccess, SqlDialect, SqlStatement, SqlValue,
    StorageCapability, StorageError,
};
use khive_types::Pack;
use serde_json::{json, Value};
use uuid::Uuid;

const MAINTAINER: &str = "maintainer";

fn comm_postgres_migrations() -> &'static [PackPostgresMigration] {
    CommPack::SCHEMA_PLAN
        .expect("comm pack declares a schema plan")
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
    format!("khive_comm_{short_label}_{}", &suffix[..12])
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
    let ddl = format!("DROP SCHEMA IF EXISTS \"{schema}\" CASCADE");
    let tx = store
        .write_transaction("comm_statements_cleanup")
        .await
        .expect("cleanup transaction");
    tx.batch_execute(&ddl).await.expect("drop test schema");
    tx.commit().await.expect("commit schema drop");
}

fn caller(actor: &str, namespace: &str) -> RequestIdentity {
    RequestIdentity {
        namespace: namespace.to_owned(),
        actor_id: Some(actor.to_owned()),
        ..Default::default()
    }
}

fn error_text(err: &RuntimeError) -> String {
    err.to_string()
}

struct BackendInstance {
    sql: Arc<dyn SqlAccess>,
    runtime: KhiveRuntime,
    registry: VerbRegistry,
}

impl BackendInstance {
    fn new_sqlite(email_policy: Option<OutboundEmailPolicy>) -> Self {
        let companion_packs = vec!["kg".to_owned()];
        let config = RuntimeConfig {
            db_path: None,
            packs: vec!["kg".to_owned(), CommPack::NAME.to_owned()],
            actor_id: Some(MAINTAINER.to_owned()),
            ..RuntimeConfig::no_embeddings()
        };
        let mut runtime = KhiveRuntime::new(config).expect("in-memory SQLite runtime");
        if let Some(policy) = email_policy {
            runtime = runtime.with_outbound_email_policy(policy);
        }
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some(MAINTAINER.to_owned()));
        PackRegistry::register_packs(&companion_packs, runtime.clone(), &mut builder)
            .expect("register kg on SQLite");
        builder.register(CommPack::new_with_channel_ingest_capability(
            runtime.clone(),
            ChannelIngestCapability::grant_for_direct_composition(),
        ));
        let registry = builder.build().expect("SQLite comm registry");
        registry
            .apply_schema_plans_with_map(&Default::default(), runtime.backend())
            .expect("apply SQLite schema plans");
        runtime.install_edge_rules(registry.all_edge_rules());
        Self {
            sql: runtime.sql(),
            runtime,
            registry,
        }
    }

    async fn new_postgres(
        url: &PostgresUrl,
        schema: &str,
        email_policy: Option<OutboundEmailPolicy>,
    ) -> Self {
        let mut store = PostgresStore::open(url, schema, OpenMode::ReadWrite)
            .await
            .expect("open Postgres store");
        store
            .apply_pack_migrations(CommPack::NAME, comm_postgres_migrations())
            .await
            .expect("apply comm Postgres migrations");
        let stores = PostgresStores::new(store);
        take_test_claim(&stores, schema, "comm-test").await;
        let sql = stores.sql_access();
        assert_eq!(sql.dialect(), SqlDialect::Postgres);

        let companion_packs = vec!["kg".to_owned()];
        let config = RuntimeConfig {
            db_path: None,
            packs: companion_packs.clone(),
            actor_id: Some(MAINTAINER.to_owned()),
            ..RuntimeConfig::no_embeddings()
        };
        let mut runtime = KhiveRuntime::new(config).expect("in-memory companion runtime");
        if let Some(policy) = email_policy {
            runtime = runtime.with_outbound_email_policy(policy);
        }
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some(MAINTAINER.to_owned()));
        PackRegistry::register_packs(&companion_packs, runtime.clone(), &mut builder)
            .expect("register companion kg pack");
        let pack = CommPack::with_sql(runtime.clone(), Arc::clone(&sql));
        pack.accept_channel_ingest_capability(
            ChannelIngestCapability::grant_for_direct_composition(),
        );
        builder.register(pack);
        let registry = builder.build().expect("Postgres comm registry");
        registry
            .apply_schema_plans_with_map(&Default::default(), runtime.backend())
            .expect("apply companion SQLite schema plans");
        runtime.install_edge_rules(registry.all_edge_rules());
        Self {
            sql,
            runtime,
            registry,
        }
    }

    async fn call(&self, actor: &str, namespace: &str, verb: &str, params: Value) -> Value {
        self.registry
            .dispatch_with_identity(verb, params.clone(), Some(caller(actor, namespace)))
            .await
            .unwrap_or_else(|e| panic!("[{:?}] {verb} {params}: {e}", self.sql.dialect()))
    }

    async fn call_err(
        &self,
        actor: &str,
        namespace: &str,
        verb: &str,
        params: Value,
    ) -> RuntimeError {
        match self
            .registry
            .dispatch_with_identity(verb, params.clone(), Some(caller(actor, namespace)))
            .await
        {
            Ok(v) => panic!(
                "[{:?}] {verb} {params} unexpectedly succeeded: {v}",
                self.sql.dialect()
            ),
            Err(e) => e,
        }
    }

    async fn refused(&self, actor: &str, namespace: &str, verb: &str, params: Value) -> String {
        error_text(&self.call_err(actor, namespace, verb, params).await)
    }
}

fn assert_split_refusal(err: &RuntimeError, expected_operation: &str) {
    assert!(
        matches!(
            err,
            RuntimeError::Storage(StorageError::Unsupported {
                capability: StorageCapability::Sql,
                operation,
                message,
            }) if operation == expected_operation && message.contains("differ")
        ),
        "expected StorageError::Unsupported(Sql, {expected_operation:?}) naming the store split, got {err:?}"
    );
}

const TRACKED_TABLES: &[&str] = &[
    "notes",
    "notes_seq",
    "events",
    "comm_channel_cursor",
    "comm_channel_topic",
    "comm_maintenance",
    "comm_suppression",
    "comm_suppression_mirror",
    "comm_topic",
    "comm_topic_member",
];

async fn table_count(sql: &dyn SqlAccess, table: &str) -> i64 {
    let tmpl = format!("SELECT COUNT(*) AS n FROM {{schema}}.{table}");
    let rendered = match sql.dialect() {
        SqlDialect::Sqlite => render_sql(&tmpl, SqlDialect::Sqlite, None).unwrap(),
        SqlDialect::Postgres => tmpl,
    };
    let mut reader = sql.reader().await.expect("count reader");
    reader
        .query_row(SqlStatement::new(rendered, vec![]))
        .await
        .unwrap_or_else(|e| panic!("count {table} on {:?}: {e}", sql.dialect()))
        .expect("count row")
        .i64("n")
        .expect("count integer")
}

async fn snapshot_store_counts(sql: &dyn SqlAccess, prefix: &str) -> BTreeMap<String, i64> {
    let mut counts = BTreeMap::new();
    for table in TRACKED_TABLES {
        counts.insert(format!("{prefix}.{table}"), table_count(sql, table).await);
    }
    counts
}

struct ParityFixture {
    sqlite: BackendInstance,
    pg: BackendInstance,
    url: PostgresUrl,
    schema: String,
}

impl ParityFixture {
    async fn open(label: &str) -> Option<Self> {
        Self::open_with_policy(label, None).await
    }

    async fn open_with_policy(
        label: &str,
        email_policy: Option<OutboundEmailPolicy>,
    ) -> Option<Self> {
        let url = live_url()?;
        let schema = fresh_schema(label);
        let pg = BackendInstance::new_postgres(&url, &schema, email_policy.clone()).await;
        let sqlite = BackendInstance::new_sqlite(email_policy);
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

    async fn call_both(
        &self,
        actor: &str,
        namespace: &str,
        verb: &str,
        params: Value,
    ) -> (Value, Value) {
        let sq = self
            .sqlite
            .call(actor, namespace, verb, params.clone())
            .await;
        let pg = self.pg.call(actor, namespace, verb, params).await;
        (sq, pg)
    }

    async fn refused_both(
        &self,
        actor: &str,
        namespace: &str,
        verb: &str,
        params: Value,
    ) -> (String, String) {
        let sq = self
            .sqlite
            .refused(actor, namespace, verb, params.clone())
            .await;
        let pg = self.pg.refused(actor, namespace, verb, params).await;
        (sq, pg)
    }

    async fn assert_sqlite_companion_table_empty(&self, table: &str) {
        let mut reader = self
            .pg
            .runtime
            .sql()
            .reader()
            .await
            .expect("companion sqlite reader");
        let sql = format!("SELECT COUNT(*) AS n FROM {table}");
        let row = reader
            .query_row(SqlStatement::new(sql, vec![]))
            .await
            .expect("count companion table")
            .expect("count row");
        assert_eq!(
            row.i64("n").expect("count integer"),
            0,
            "companion SQLite table {table} must stay empty when CommPack runs on Postgres"
        );
    }

    async fn snapshot_split_counts(&self) -> BTreeMap<String, i64> {
        let mut counts = snapshot_store_counts(self.pg.sql.as_ref(), "pg").await;
        counts.extend(snapshot_store_counts(self.pg.runtime.sql().as_ref(), "companion").await);
        counts
    }
}

struct NoteRow<'a> {
    id: &'a str,
    namespace: &'a str,
    kind: &'a str,
    content: &'a str,
    properties: Option<&'a str>,
    created_at: i64,
    deleted_at: Option<i64>,
}

/// Insert a raw note row directly into `{schema}.notes` on Postgres and `notes` on SQLite so
/// both backends hold identical note rows (and trigger-assigned `notes_seq` entries).
async fn insert_note_row(sql: &dyn SqlAccess, row: NoteRow<'_>) {
    let template = "INSERT INTO {schema}.notes \
        (id, namespace, kind, status, content, properties, created_at, updated_at, deleted_at) \
        VALUES (?1, ?2, ?3, 'active', ?4, ?5, ?6, ?6, ?7)";
    let rendered = match sql.dialect() {
        SqlDialect::Sqlite => render_sql(template, SqlDialect::Sqlite, None).unwrap(),
        SqlDialect::Postgres => template.to_owned(),
    };
    let mut writer = sql.writer().await.expect("note insert writer");
    writer
        .execute(SqlStatement::new(
            rendered,
            vec![
                SqlValue::Text(row.id.to_owned()),
                SqlValue::Text(row.namespace.to_owned()),
                SqlValue::Text(row.kind.to_owned()),
                SqlValue::Text(row.content.to_owned()),
                row.properties
                    .map_or(SqlValue::Null, |p| SqlValue::Text(p.to_owned())),
                SqlValue::Integer(row.created_at),
                row.deleted_at.map_or(SqlValue::Null, SqlValue::Integer),
            ],
        ))
        .await
        .expect("insert note row");
}

fn sample_params_for(query: Query) -> Vec<Vec<SqlValue>> {
    let t = |s: &str| SqlValue::Text(s.to_owned());
    let i = SqlValue::Integer;
    let id1 = "00000000-0000-4000-8000-000000000001";
    let id2 = "00000000-0000-4000-8000-000000000002";
    match query {
        Query::ChannelCursorSelect => vec![vec![t("email"), t("support")]],
        Query::ChannelCursorUpsert => vec![
            vec![t("email"), t("support"), t("imap"), i(1), i(42), i(100)],
            vec![
                t("email"),
                t("support"),
                t("imap"),
                i(2),
                SqlValue::Null,
                i(200),
            ],
        ],
        Query::ChannelTopicInsert => vec![vec![
            t("local"),
            t("telegram"),
            i(-1001),
            t("release"),
            i(10),
            t("alice"),
            i(100),
        ]],
        Query::ChannelTopicSchemaPresent => vec![vec![]],
        Query::ChannelTopicSelectBySlug => {
            vec![vec![t("local"), t("telegram"), i(-1001), t("release")]]
        }
        Query::ChannelTopicSelectByThread => vec![vec![t("local"), t("telegram"), i(-1001), i(10)]],
        Query::CommExternalOutboundEmailRecipientsSince => vec![vec![i(10), i(200)]],
        Query::CommMaintenanceInsert => {
            vec![vec![
                t("quarantine_readdress"),
                t("local"),
                t(MAINTAINER),
                i(100),
            ]]
        }
        Query::CommMaintenanceSelect => vec![vec![t("quarantine_readdress"), t("local")]],
        Query::CommSuppressionInboundList => vec![vec![]],
        Query::CommSuppressionInsert => vec![vec![
            t(id1),
            t("outbound"),
            t("address"),
            t("a@example.com"),
            t("operator"),
            t(MAINTAINER),
            i(100),
            t("opt out"),
        ]],
        Query::CommSuppressionList => vec![
            vec![SqlValue::Null, SqlValue::Null, i(50), i(0)],
            vec![t("outbound"), SqlValue::Null, i(50), i(0)],
            vec![SqlValue::Null, t("address"), i(50), i(0)],
            vec![t("inbound"), t("domain"), i(10), i(5)],
        ],
        Query::CommSuppressionMirrorSelect => vec![vec![]],
        Query::CommSuppressionMirrorUpsert => vec![vec![i(100), t("2026-01-01T00:00:00Z"), i(3)]],
        Query::CommSuppressionOutboundList => vec![vec![]],
        Query::CommSuppressionRemoveDelete => vec![vec![t(id1)]],
        Query::CommSuppressionRemoveSelect => {
            vec![vec![t(id1), SqlValue::Null], vec![t(id1), t(id2)]]
        }
        Query::NotesSeqHighWaterSelect => vec![vec![]],
        Query::ProbeMessagesSelect => vec![
            vec![t("local"), t("alice"), SqlValue::Null, i(1000)],
            vec![t("local"), t("alice"), i(5), i(1000)],
        ],
        Query::QuarantineCountsSelect => vec![vec![t("local")]],
        Query::QuarantineReaddressPage => vec![
            vec![t(""), t(MAINTAINER), i(128), t("local")],
            vec![t(id1), t(""), i(128), t("local")],
        ],
        Query::QuarantineReaddressUpdate => {
            vec![vec![t(id1), t(MAINTAINER), t("alice"), i(100), t("local")]]
        }
        Query::TopicAdvance => vec![vec![t(id1), i(1), i(1)]],
        Query::TopicInsert => vec![vec![
            t(id1),
            t("local"),
            t("release"),
            t("Release prep"),
            t("alice"),
            i(100),
        ]],
        Query::TopicMemberAck => vec![vec![t(id1), t("bob"), i(3)]],
        Query::TopicMemberInsert => vec![vec![t(id1), t("bob"), i(100), t("alice"), i(0)]],
        Query::TopicMemberLeave => vec![vec![t(id1), t("bob"), i(200), t("alice")]],
        Query::TopicMemberPosted => vec![vec![t(id1), t("alice"), i(2)]],
        Query::TopicMembersSelect => vec![vec![t(id1)]],
        Query::TopicRevise => vec![vec![t(id1), i(1)]],
        Query::TopicSchemaPresent => vec![vec![]],
        Query::TopicSeenOnMark => vec![vec![t(id2), t(id1), i(2), t("bob"), t("local")]],
        Query::TopicSelectById => vec![vec![t("local"), t(id1)]],
        Query::TopicSelectBySlug => vec![vec![t("local"), t("release")]],
        Query::TopicSweepMemberships => vec![vec![t("local"), t("bob")]],
        Query::TopicTablePresent => vec![vec![]],
    }
}

#[tokio::test]
async fn every_statement_selects_for_both_dialects_and_prepares_on_live_postgres() {
    let Some(f) = ParityFixture::open("prepare_all").await else {
        return;
    };

    // Confirm Query::ALL covers every runtime .sql file under sql/ (excluding schema-plan DDL
    // statements declared in CommPack::SCHEMA_PLAN).
    let sql_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("sql");
    let ddl_stmts: BTreeSet<&str> = CommPack::SCHEMA_PLAN
        .expect("comm pack declares a schema plan")
        .statements
        .iter()
        .copied()
        .collect();
    let mut disk_names = BTreeSet::new();
    for entry in std::fs::read_dir(&sql_dir).expect("read sql directory") {
        let path = entry.expect("dir entry").path();
        if path.extension().and_then(|s| s.to_str()) != Some("sql") {
            continue;
        }
        let stem = path.file_stem().and_then(|s| s.to_str()).expect("stem");
        let text = std::fs::read_to_string(&path).expect("read sql file");
        if ddl_stmts.contains(text.trim_ascii_end()) {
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
    assert_eq!(registered_names.len(), 36);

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
    let schema = fresh_schema("no_claim");

    let mut store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open Postgres store");
    store
        .apply_pack_migrations(CommPack::NAME, comm_postgres_migrations())
        .await
        .expect("apply comm Postgres migrations");
    let stores = PostgresStores::new(store);
    let sql = stores.sql_access();

    let companion_packs = vec!["kg".to_owned()];
    let runtime = KhiveRuntime::new(RuntimeConfig {
        db_path: None,
        packs: companion_packs.clone(),
        actor_id: Some(MAINTAINER.to_owned()),
        ..RuntimeConfig::no_embeddings()
    })
    .expect("companion runtime");
    let mut builder = VerbRegistryBuilder::new();
    builder.with_actor_id(Some(MAINTAINER.to_owned()));
    PackRegistry::register_packs(&companion_packs, runtime.clone(), &mut builder)
        .expect("register kg");
    builder.register(CommPack::with_sql(runtime.clone(), Arc::clone(&sql)));
    let registry = builder.build().expect("registry");

    let err = registry
        .dispatch_with_identity(
            "comm.cursor_commit",
            json!({
                "channel_kind": "email",
                "channel_slug": "support",
                "source": "imap",
                "generation": 1,
                "high_water": 10
            }),
            Some(caller(MAINTAINER, "local")),
        )
        .await
        .expect_err("write without writer claim must be refused");
    assert!(
        matches!(err, RuntimeError::Storage(StorageError::Conflict { .. })),
        "expected Conflict writer-claim refusal, got {err:?}"
    );

    // Read confirms nothing was written and reads succeed without a writer claim.
    let cursor = registry
        .dispatch_with_identity(
            "comm.cursor_get",
            json!({
                "channel_kind": "email",
                "channel_slug": "support"
            }),
            Some(caller(MAINTAINER, "local")),
        )
        .await
        .expect("cursor_get succeeds without writer claim");
    assert_eq!(cursor, Value::Null);

    drop(registry);
    drop(runtime);
    drop(sql);
    drop(stores);
    drop_schema(&url, &schema).await;
}

#[tokio::test]
async fn read_only_postgres_store_serves_comm_reads_without_ddl_or_claim() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("readonly");

    let mut rw_store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open rw store");
    rw_store
        .apply_pack_migrations(CommPack::NAME, comm_postgres_migrations())
        .await
        .expect("apply comm Postgres migrations");
    let rw_stores = PostgresStores::new(rw_store);
    take_test_claim(&rw_stores, &schema, "ro-seed").await;
    let rw_sql = rw_stores.sql_access();

    // Seed one row in cursor, channel_topic, suppression, and topic tables.
    let mut writer = rw_sql.writer().await.expect("rw writer");
    writer
        .execute(statement(
            Query::ChannelCursorUpsert,
            SqlDialect::Postgres,
            vec![
                SqlValue::Text("email".into()),
                SqlValue::Text("support".into()),
                SqlValue::Text("imap".into()),
                SqlValue::Integer(3),
                SqlValue::Integer(99),
                SqlValue::Integer(1_700_000_000_000_000),
            ],
        ))
        .await
        .expect("seed cursor");
    drop(writer);
    let chat = ChannelChat {
        namespace: "local",
        channel_kind: "telegram",
        chat_id: -1001,
    };
    bind_channel_topic_with_sql(rw_sql.as_ref(), chat, "release", 77, "alice")
        .await
        .expect("seed channel topic");
    drop(rw_sql);
    drop(rw_stores);

    // Reopen read-only with no writer claim.
    let ro_store = PostgresStore::open(&url, &schema, OpenMode::ReadOnly)
        .await
        .expect("open read-only store");
    let ro_stores = PostgresStores::new(ro_store);
    let ro_sql = ro_stores.sql_access();

    let companion_packs = vec!["kg".to_owned()];
    let runtime = KhiveRuntime::new(RuntimeConfig {
        db_path: None,
        packs: companion_packs.clone(),
        actor_id: Some(MAINTAINER.to_owned()),
        ..RuntimeConfig::no_embeddings()
    })
    .expect("companion runtime");
    let mut builder = VerbRegistryBuilder::new();
    builder.with_actor_id(Some(MAINTAINER.to_owned()));
    PackRegistry::register_packs(&companion_packs, runtime.clone(), &mut builder)
        .expect("register kg");
    builder.register(CommPack::with_sql(runtime.clone(), Arc::clone(&ro_sql)));
    let registry = builder.build().expect("registry");

    let cur = registry
        .dispatch_with_identity(
            "comm.cursor_get",
            json!({"channel_kind": "email", "channel_slug": "support"}),
            Some(caller(MAINTAINER, "local")),
        )
        .await
        .expect("cursor_get on read-only Postgres");
    assert_eq!(cur["generation"], 3);
    assert_eq!(cur["high_water"], 99);

    let sup = registry
        .dispatch_with_identity(
            "comm.suppression_list",
            json!({}),
            Some(caller(MAINTAINER, "local")),
        )
        .await
        .expect("suppression_list on read-only Postgres");
    assert_eq!(sup["items"], json!([]));

    assert_eq!(
        channel_topic_thread_with_sql(ro_sql.as_ref(), chat, "release")
            .await
            .expect("channel_topic_thread on read-only Postgres"),
        Some(77)
    );
    assert_eq!(
        suppression_mirror_last_refresh_with_sql(ro_sql.as_ref())
            .await
            .expect("mirror select on read-only Postgres"),
        None
    );
    assert!(load_outbound_email_suppressions_with_sql(ro_sql.as_ref())
        .await
        .expect("outbound suppressions on read-only Postgres")
        .is_empty());
    assert!(load_inbound_email_suppressions_with_sql(ro_sql.as_ref())
        .await
        .expect("inbound suppressions on read-only Postgres")
        .is_empty());

    // Direct statement reads on the read-only Postgres store also execute without DDL or a claim.
    let mut ro_reader = ro_sql.reader().await.expect("ro reader");
    let hwm = ro_reader
        .query_row(statement(
            Query::NotesSeqHighWaterSelect,
            SqlDialect::Postgres,
            vec![],
        ))
        .await
        .expect("notes_seq high-water on read-only Postgres")
        .expect("hwm row");
    assert_eq!(hwm.i64("seq").unwrap(), 0);
    let probe_rows = ro_reader
        .query_all(statement(
            Query::ProbeMessagesSelect,
            SqlDialect::Postgres,
            vec![
                SqlValue::Text("local".into()),
                SqlValue::Text("alice".into()),
                SqlValue::Null,
                SqlValue::Integer(0),
            ],
        ))
        .await
        .expect("probe query on read-only Postgres");
    assert_eq!(probe_rows.len(), 1);
    assert_eq!(probe_rows[0].i64("stale_unread_count").unwrap(), 0);
    let q_rows = ro_reader
        .query_all(statement(
            Query::QuarantineCountsSelect,
            SqlDialect::Postgres,
            vec![SqlValue::Text("local".into())],
        ))
        .await
        .expect("quarantine counts on read-only Postgres");
    assert!(q_rows.is_empty());
    let topic_present = ro_reader
        .query_row(statement(
            Query::TopicTablePresent,
            SqlDialect::Postgres,
            vec![],
        ))
        .await
        .expect("topic_table_present on read-only Postgres")
        .expect("present row");
    assert_eq!(topic_present.i64("present").unwrap(), 1);
    let memberships = ro_reader
        .query_all(statement(
            Query::TopicSweepMemberships,
            SqlDialect::Postgres,
            vec![
                SqlValue::Text("local".into()),
                SqlValue::Text("alice".into()),
            ],
        ))
        .await
        .expect("topic_sweep_memberships on read-only Postgres");
    assert!(memberships.is_empty());
    drop(ro_reader);

    drop(registry);
    drop(runtime);
    drop(ro_sql);
    drop(ro_stores);
    drop_schema(&url, &schema).await;
}

#[tokio::test]
async fn channel_cursor_get_and_commit_parity() {
    let Some(f) = ParityFixture::open("cursor").await else {
        return;
    };

    let (sq_empty, pg_empty) = f
        .call_both(
            MAINTAINER,
            "local",
            "comm.cursor_get",
            json!({"channel_kind": "email", "channel_slug": "support"}),
        )
        .await;
    assert_eq!(sq_empty, Value::Null);
    assert_eq!(sq_empty, pg_empty);

    let (mut sq_c1, mut pg_c1) = f
        .call_both(
            MAINTAINER,
            "local",
            "comm.cursor_commit",
            json!({
                "channel_kind": "email",
                "channel_slug": "support",
                "source": "imap",
                "generation": 1,
                "high_water": 42
            }),
        )
        .await;
    assert!(sq_c1["committed_at"].is_string());
    assert!(pg_c1["committed_at"].is_string());
    sq_c1["committed_at"] = json!("<ts>");
    pg_c1["committed_at"] = json!("<ts>");
    assert_eq!(sq_c1, pg_c1);

    let (mut sq_g1, mut pg_g1) = f
        .call_both(
            MAINTAINER,
            "local",
            "comm.cursor_get",
            json!({"channel_kind": "email", "channel_slug": "support"}),
        )
        .await;
    sq_g1["committed_at"] = json!("<ts>");
    pg_g1["committed_at"] = json!("<ts>");
    assert_eq!(sq_g1, pg_g1);
    assert_eq!(pg_g1["generation"], 1);
    assert_eq!(pg_g1["high_water"], 42);

    // Upsert overwrites with NULL high_water and new generation.
    f.call_both(
        MAINTAINER,
        "local",
        "comm.cursor_commit",
        json!({
            "channel_kind": "email",
            "channel_slug": "support",
            "source": "imap-v2",
            "generation": 2
        }),
    )
    .await;
    let (mut sq_g2, mut pg_g2) = f
        .call_both(
            MAINTAINER,
            "local",
            "comm.cursor_get",
            json!({"channel_kind": "email", "channel_slug": "support"}),
        )
        .await;
    sq_g2["committed_at"] = json!("<ts>");
    pg_g2["committed_at"] = json!("<ts>");
    assert_eq!(sq_g2, pg_g2);
    assert_eq!(pg_g2["source"], "imap-v2");
    assert_eq!(pg_g2["generation"], 2);
    assert_eq!(pg_g2["high_water"], Value::Null);

    f.assert_sqlite_companion_table_empty("comm_channel_cursor")
        .await;
    f.cleanup().await;
}

#[tokio::test]
async fn probe_paging_stale_count_and_high_water_reset_parity() {
    let Some(f) = ParityFixture::open("probe").await else {
        return;
    };

    async fn read_probe_sql(
        sql: &dyn SqlAccess,
        namespace: &str,
        actor: &str,
        since: Option<i64>,
        stale_cutoff_us: i64,
    ) -> (i64, Vec<Value>) {
        let d = sql.dialect();
        let mut reader = sql.reader().await.expect("probe reader");
        let hwm = reader
            .query_row(statement(Query::NotesSeqHighWaterSelect, d, vec![]))
            .await
            .expect("hwm query")
            .and_then(|r| r.i64("seq").ok())
            .unwrap_or(0);
        let effective_since = match since {
            Some(v) if v > hwm => None,
            other => other,
        };
        let rows = reader
            .query_all(statement(
                Query::ProbeMessagesSelect,
                d,
                vec![
                    SqlValue::Text(namespace.into()),
                    SqlValue::Text(actor.into()),
                    effective_since.map_or(SqlValue::Null, SqlValue::Integer),
                    SqlValue::Integer(stale_cutoff_us),
                ],
            ))
            .await
            .expect("probe query");
        let mapped = rows
            .into_iter()
            .map(|r| {
                json!({
                    "stale_unread_count": r.i64("stale_unread_count").ok(),
                    "cursor_us": r.i64("cursor_us").ok(),
                    "id": r.text("id").ok(),
                    "created_at_us": r.i64("created_at_us").ok(),
                    "from_actor": r.text("from_actor").ok(),
                    "subject": r.text("subject").ok(),
                })
            })
            .collect();
        (hwm, mapped)
    }

    let now_us = Utc::now().timestamp_micros();
    let stale_cutoff = now_us - 30 * 60_000_000;

    let (sq_hwm0, sq_rows0) =
        read_probe_sql(f.sqlite.sql.as_ref(), "local", "alice", None, stale_cutoff).await;
    let (pg_hwm0, pg_rows0) =
        read_probe_sql(f.pg.sql.as_ref(), "local", "alice", None, stale_cutoff).await;
    assert_eq!(sq_hwm0, 0);
    assert_eq!(sq_hwm0, pg_hwm0);
    assert_eq!(sq_rows0, pg_rows0);

    let stale_ts = now_us - 120 * 60_000_000;
    let fresh_ts = now_us - 1_000_000;

    let id_stale_unread = Uuid::new_v4().to_string();
    let id_stale_read = Uuid::new_v4().to_string();
    let id_stale_str_read = Uuid::new_v4().to_string();
    let id_fresh_fallback = Uuid::new_v4().to_string();
    let id_fresh_num_subj = Uuid::new_v4().to_string();
    let id_outbound = Uuid::new_v4().to_string();
    let id_deleted = Uuid::new_v4().to_string();
    let id_null_props = Uuid::new_v4().to_string();

    let rows = [
        (
            id_stale_unread.as_str(),
            "local",
            Some(
                r#"{"direction":"inbound","to_actor":"alice","from_actor":"bob","subject":"Old unread","read":false}"#,
            ),
            stale_ts,
            None,
        ),
        (
            id_stale_read.as_str(),
            "local",
            Some(
                r#"{"direction":"inbound","to_actor":"alice","from_actor":"bob","subject":"Old read","read":true}"#,
            ),
            stale_ts + 1,
            None,
        ),
        (
            id_stale_str_read.as_str(),
            "local",
            Some(
                r#"{"direction":"inbound","to_actor":"alice","from_actor":"bob","subject":"String read","read":"true"}"#,
            ),
            stale_ts + 2,
            None,
        ),
        (
            id_fresh_fallback.as_str(),
            "local",
            Some(r#"{"direction":"inbound","to_actor":"alice"}"#),
            fresh_ts,
            None,
        ),
        (
            id_fresh_num_subj.as_str(),
            "local",
            Some(r#"{"direction":"inbound","to_actor":"alice","from_actor":"carol","subject":42}"#),
            fresh_ts + 1,
            None,
        ),
        (
            id_outbound.as_str(),
            "local",
            Some(
                r#"{"direction":"outbound","to_actor":"alice","from_actor":"bob","subject":"Outbound"}"#,
            ),
            stale_ts,
            None,
        ),
        (
            id_deleted.as_str(),
            "local",
            Some(
                r#"{"direction":"inbound","to_actor":"alice","from_actor":"bob","subject":"Deleted"}"#,
            ),
            stale_ts,
            Some(fresh_ts),
        ),
        (id_null_props.as_str(), "local", None, stale_ts, None),
    ];

    for (id, ns, props, ts, del) in &rows {
        for sql in [f.sqlite.sql.as_ref(), f.pg.sql.as_ref()] {
            insert_note_row(
                sql,
                NoteRow {
                    id,
                    namespace: ns,
                    kind: "message",
                    content: "body",
                    properties: *props,
                    created_at: *ts,
                    deleted_at: *del,
                },
            )
            .await;
        }
    }

    // Statement-level SQLite vs Postgres parity for baseline page + stale unread count.
    let (sq_hwm1, sq_rows1) =
        read_probe_sql(f.sqlite.sql.as_ref(), "local", "alice", None, stale_cutoff).await;
    let (pg_hwm1, pg_rows1) =
        read_probe_sql(f.pg.sql.as_ref(), "local", "alice", None, stale_cutoff).await;
    assert_eq!(sq_hwm1, pg_hwm1);
    assert_eq!(sq_rows1, pg_rows1);
    assert_eq!(pg_rows1.len(), 5);
    assert_eq!(pg_rows1[0]["stale_unread_count"], 2); // stale_unread + stale_str_read
    assert_eq!(pg_rows1[3]["from_actor"], "local");
    assert_eq!(pg_rows1[3]["subject"], Value::Null);
    assert_eq!(pg_rows1[4]["subject"], Value::Null);
    let cursor1 = pg_rows1
        .iter()
        .filter_map(|r| r["cursor_us"].as_i64())
        .max()
        .unwrap();
    assert!(cursor1 > 0);

    // Same-store SQLite comm.probe matches the statement results.
    let sq_verb = f
        .sqlite
        .call(
            "alice",
            "local",
            "comm.probe",
            json!({"actor": "alice", "stale_minutes": 30}),
        )
        .await;
    assert_eq!(sq_verb["stale_unread_count"], 2);
    assert_eq!(sq_verb["new_messages"].as_array().unwrap().len(), 5);
    assert_eq!(sq_verb["cursor_us"], cursor1);

    // Incremental probe returns no new messages on both backends.
    let (sq_hwm2, sq_rows2) = read_probe_sql(
        f.sqlite.sql.as_ref(),
        "local",
        "alice",
        Some(cursor1),
        stale_cutoff,
    )
    .await;
    let (pg_hwm2, pg_rows2) = read_probe_sql(
        f.pg.sql.as_ref(),
        "local",
        "alice",
        Some(cursor1),
        stale_cutoff,
    )
    .await;
    assert_eq!(sq_hwm2, pg_hwm2);
    assert_eq!(sq_rows2, pg_rows2);
    assert_eq!(pg_rows2.len(), 1);
    assert_eq!(pg_rows2[0]["id"], Value::Null);
    assert_eq!(pg_rows2[0]["stale_unread_count"], 2);

    // Hard-delete the highest-seq note from both notes and notes_seq; high-water must not regress.
    for sql in [f.sqlite.sql.as_ref(), f.pg.sql.as_ref()] {
        let mut w = sql.writer().await.expect("hard delete writer");
        for tmpl in [
            "DELETE FROM {schema}.notes_seq WHERE note_id = ?1",
            "DELETE FROM {schema}.notes WHERE id = ?1",
        ] {
            let rendered = match sql.dialect() {
                SqlDialect::Sqlite => render_sql(tmpl, SqlDialect::Sqlite, None).unwrap(),
                SqlDialect::Postgres => tmpl.to_owned(),
            };
            w.execute(SqlStatement::new(
                rendered,
                vec![SqlValue::Text(id_null_props.clone())],
            ))
            .await
            .expect("hard delete");
        }
    }
    let (sq_hwm3, sq_rows3) = read_probe_sql(
        f.sqlite.sql.as_ref(),
        "local",
        "alice",
        Some(cursor1),
        stale_cutoff,
    )
    .await;
    let (pg_hwm3, pg_rows3) = read_probe_sql(
        f.pg.sql.as_ref(),
        "local",
        "alice",
        Some(cursor1),
        stale_cutoff,
    )
    .await;
    assert_eq!(sq_hwm3, pg_hwm3);
    assert!(pg_hwm3 >= cursor1);
    assert_eq!(sq_rows3, pg_rows3);

    // A stale pre-upgrade timestamp cursor above the high-water mark triggers baseline reset.
    let (sq_hwm4, sq_rows4) = read_probe_sql(
        f.sqlite.sql.as_ref(),
        "local",
        "alice",
        Some(999_999_999_999_i64),
        stale_cutoff,
    )
    .await;
    let (pg_hwm4, pg_rows4) = read_probe_sql(
        f.pg.sql.as_ref(),
        "local",
        "alice",
        Some(999_999_999_999_i64),
        stale_cutoff,
    )
    .await;
    assert_eq!(sq_hwm4, pg_hwm4);
    assert_eq!(sq_rows4, pg_rows4);
    assert_eq!(pg_rows4.len(), 5);

    f.cleanup().await;
}

#[tokio::test]
async fn channel_topic_binding_and_lookup_parity() {
    let Some(f) = ParityFixture::open("chan_topic").await else {
        return;
    };

    let chat = ChannelChat {
        namespace: "local",
        channel_kind: "telegram",
        chat_id: -10012345,
    };

    assert_eq!(
        channel_topic_thread_with_sql(f.sqlite.sql.as_ref(), chat, "release")
            .await
            .unwrap(),
        channel_topic_thread_with_sql(f.pg.sql.as_ref(), chat, "release")
            .await
            .unwrap(),
    );

    let sq_bound = bind_channel_topic_with_sql(f.sqlite.sql.as_ref(), chat, "release", 42, "alice")
        .await
        .unwrap();
    let pg_bound = bind_channel_topic_with_sql(f.pg.sql.as_ref(), chat, "release", 42, "alice")
        .await
        .unwrap();
    assert_eq!(sq_bound, 42);
    assert_eq!(sq_bound, pg_bound);

    // Race loser for the same slug receives the winner's thread id.
    let sq_race = bind_channel_topic_with_sql(f.sqlite.sql.as_ref(), chat, "release", 99, "bob")
        .await
        .unwrap();
    let pg_race = bind_channel_topic_with_sql(f.pg.sql.as_ref(), chat, "release", 99, "bob")
        .await
        .unwrap();
    assert_eq!(sq_race, 42);
    assert_eq!(sq_race, pg_race);

    // Reverse lookup by thread matches.
    let sq_rev = channel_topic_for_thread_with_sql(f.sqlite.sql.as_ref(), chat, 42)
        .await
        .unwrap();
    let pg_rev = channel_topic_for_thread_with_sql(f.pg.sql.as_ref(), chat, 42)
        .await
        .unwrap();
    assert_eq!(
        sq_rev,
        Some(ChannelTopicBinding {
            topic_slug: "release".into(),
            bound_by: "alice".into(),
        })
    );
    assert_eq!(sq_rev, pg_rev);

    // Different slug attempting to reuse an already-bound thread is refused identically.
    let sq_err = bind_channel_topic_with_sql(f.sqlite.sql.as_ref(), chat, "ops", 42, "bob")
        .await
        .unwrap_err()
        .to_string();
    let pg_err = bind_channel_topic_with_sql(f.pg.sql.as_ref(), chat, "ops", 42, "bob")
        .await
        .unwrap_err()
        .to_string();
    assert!(pg_err.contains("already bound to another topic"));
    assert_eq!(sq_err, pg_err);

    // Seed a topic and members to test comm_topic_by_slug and comm_topic_has_participant parity.
    let topic_id = Uuid::new_v4().to_string();
    for sql in [f.sqlite.sql.as_ref(), f.pg.sql.as_ref()] {
        let d = sql.dialect();
        let mut w = sql.writer().await.unwrap();
        w.execute(statement(
            Query::TopicInsert,
            d,
            vec![
                SqlValue::Text(topic_id.clone()),
                SqlValue::Text("local".into()),
                SqlValue::Text("release".into()),
                SqlValue::Text("Release".into()),
                SqlValue::Text("alice".into()),
                SqlValue::Integer(100),
            ],
        ))
        .await
        .unwrap();
        w.execute(statement(
            Query::TopicMemberInsert,
            d,
            vec![
                SqlValue::Text(topic_id.clone()),
                SqlValue::Text("alice".into()),
                SqlValue::Integer(100),
                SqlValue::Text("alice".into()),
                SqlValue::Integer(1),
            ],
        ))
        .await
        .unwrap();
        w.execute(statement(
            Query::TopicMemberInsert,
            d,
            vec![
                SqlValue::Text(topic_id.clone()),
                SqlValue::Text("bob".into()),
                SqlValue::Integer(100),
                SqlValue::Text("alice".into()),
                SqlValue::Integer(0),
            ],
        ))
        .await
        .unwrap();
        w.execute(statement(
            Query::TopicMemberLeave,
            d,
            vec![
                SqlValue::Text(topic_id.clone()),
                SqlValue::Text("bob".into()),
                SqlValue::Integer(200),
                SqlValue::Text("alice".into()),
            ],
        ))
        .await
        .unwrap();
    }

    assert_eq!(
        comm_topic_by_slug_with_sql(f.sqlite.sql.as_ref(), "local", "release")
            .await
            .unwrap(),
        Some(CommTopicRef {
            id: topic_id.clone(),
            title: "Release".into(),
        })
    );
    assert_eq!(
        comm_topic_by_slug_with_sql(f.sqlite.sql.as_ref(), "local", "release")
            .await
            .unwrap(),
        comm_topic_by_slug_with_sql(f.pg.sql.as_ref(), "local", "release")
            .await
            .unwrap(),
    );
    assert!(
        comm_topic_has_participant_with_sql(f.pg.sql.as_ref(), &topic_id, "alice")
            .await
            .unwrap()
    );
    assert!(
        !comm_topic_has_participant_with_sql(f.pg.sql.as_ref(), &topic_id, "bob")
            .await
            .unwrap()
    );

    f.assert_sqlite_companion_table_empty("comm_channel_topic")
        .await;
    f.cleanup().await;
}

#[tokio::test]
async fn suppression_crud_mirror_and_opt_out_evidence_parity() {
    let Some(f) = ParityFixture::open("suppress").await else {
        return;
    };

    let key1 = "a".repeat(64);
    let key2 = "b".repeat(64);

    // Add entries across scopes and kinds.
    let (sq_op, pg_op) = f
        .call_both(
            MAINTAINER,
            "local",
            "comm.suppression_add",
            json!({
                "scope": "outbound",
                "kind": "address",
                "value": "Alice@Example.COM",
                "source": "operator",
                "reason": "operator block"
            }),
        )
        .await;
    assert_eq!(sq_op["value"], "alice@example.com");
    assert_eq!(pg_op["value"], "alice@example.com");

    // Duplicate add is refused identically.
    let (sq_dup, pg_dup) = f
        .refused_both(
            MAINTAINER,
            "local",
            "comm.suppression_add",
            json!({
                "scope": "outbound",
                "kind": "address",
                "value": "alice@example.com",
                "source": "operator"
            }),
        )
        .await;
    assert_eq!(sq_dup, pg_dup);

    f.call_both(
        MAINTAINER,
        "local",
        "comm.suppression_add",
        json!({
            "scope": "inbound",
            "kind": "domain",
            "value": "Spam.Example",
            "source": "operator",
            "reason": "spam domain"
        }),
    )
    .await;

    // Standalone opt-out helpers + mirror refresh parity.
    assert!(
        record_mailto_unsubscribe_suppression_with_sql(f.sqlite.sql.as_ref(), &key1, "poller")
            .await
            .unwrap()
    );
    assert!(
        record_mailto_unsubscribe_suppression_with_sql(f.pg.sql.as_ref(), &key1, "poller")
            .await
            .unwrap()
    );
    assert!(
        !record_mailto_unsubscribe_suppression_with_sql(f.pg.sql.as_ref(), &key1, "poller")
            .await
            .unwrap()
    );

    assert!(record_reply_opt_out_suppression_with_sql(
        f.sqlite.sql.as_ref(),
        "Stop@Example.com",
        "poller"
    )
    .await
    .unwrap());
    assert!(record_reply_opt_out_suppression_with_sql(
        f.pg.sql.as_ref(),
        "Stop@Example.com",
        "poller"
    )
    .await
    .unwrap());

    assert!(suppression_mirror_last_refresh_with_sql(f.pg.sql.as_ref())
        .await
        .unwrap()
        .is_none());
    let sq_added = apply_suppression_mirror_refresh_with_sql(
        f.sqlite.sql.as_ref(),
        "2026-12-01T00:00:00Z",
        std::slice::from_ref(&key2),
        "mirror",
    )
    .await
    .unwrap();
    let pg_added = apply_suppression_mirror_refresh_with_sql(
        f.pg.sql.as_ref(),
        "2026-12-01T00:00:00Z",
        std::slice::from_ref(&key2),
        "mirror",
    )
    .await
    .unwrap();
    assert_eq!(sq_added, 1);
    assert_eq!(pg_added, 1);
    assert_eq!(
        apply_suppression_mirror_refresh_with_sql(
            f.pg.sql.as_ref(),
            "2026-12-01T00:05:00Z",
            std::slice::from_ref(&key2),
            "mirror",
        )
        .await
        .unwrap(),
        0
    );
    assert!(suppression_mirror_last_refresh_with_sql(f.pg.sql.as_ref())
        .await
        .unwrap()
        .is_some());

    // Filtered & paginated suppression_list parity (exercising NULL and non-NULL bind params).
    for filter in [
        json!({}),
        json!({"scope": "outbound"}),
        json!({"kind": "domain"}),
        json!({"scope": "outbound", "kind": "address", "limit": 1, "offset": 1}),
    ] {
        let (sq_l, pg_l) = f
            .call_both(MAINTAINER, "local", "comm.suppression_list", filter)
            .await;
        assert_eq!(
            sq_l["items"].as_array().unwrap().len(),
            pg_l["items"].as_array().unwrap().len()
        );
    }

    // Outbound and inbound loader parity (compare sets of (scope, kind, value)).
    let out_sq: BTreeSet<_> = load_outbound_email_suppressions_with_sql(f.sqlite.sql.as_ref())
        .await
        .unwrap()
        .into_iter()
        .map(|e| (format!("{:?}", e.scope), format!("{:?}", e.kind), e.value))
        .collect();
    let out_pg: BTreeSet<_> = load_outbound_email_suppressions_with_sql(f.pg.sql.as_ref())
        .await
        .unwrap()
        .into_iter()
        .map(|e| (format!("{:?}", e.scope), format!("{:?}", e.kind), e.value))
        .collect();
    assert_eq!(out_sq, out_pg);
    assert_eq!(out_pg.len(), 4);

    let in_sq: BTreeSet<_> = load_inbound_email_suppressions_with_sql(f.sqlite.sql.as_ref())
        .await
        .unwrap()
        .into_iter()
        .map(|e| (format!("{:?}", e.scope), format!("{:?}", e.kind), e.value))
        .collect();
    let in_pg: BTreeSet<_> = load_inbound_email_suppressions_with_sql(f.pg.sql.as_ref())
        .await
        .unwrap()
        .into_iter()
        .map(|e| (format!("{:?}", e.scope), format!("{:?}", e.kind), e.value))
        .collect();
    assert_eq!(in_sq, in_pg);
    assert_eq!(in_pg.len(), 1);

    // Statement-level SQLite vs Postgres parity for CommSuppressionRemoveSelect + Delete.
    async fn select_remove_row(sql: &dyn SqlAccess, id: &str, evidence_id: Option<&str>) -> Value {
        let mut reader = sql.reader().await.unwrap();
        let row = reader
            .query_row(statement(
                Query::CommSuppressionRemoveSelect,
                sql.dialect(),
                vec![
                    SqlValue::Text(id.to_owned()),
                    evidence_id.map_or(SqlValue::Null, |e| SqlValue::Text(e.to_owned())),
                ],
            ))
            .await
            .unwrap()
            .expect("suppression remove row");
        json!({
            "scope": row.text("scope").ok(),
            "kind": row.text("kind").ok(),
            "value": row.text("value").ok(),
            "source": row.text("source").ok(),
            "evidence_id": row.text("evidence_id").ok(),
            "evidence_direction": row.text("evidence_direction").ok(),
            "evidence_from": row.text("evidence_from").ok(),
            "evidence_channel_kind": row.text("evidence_channel_kind").ok(),
            "evidence_quarantined": row.i64("evidence_quarantined").ok(),
            "evidence_authenticated": row.i64("evidence_authenticated").ok(),
            "evidence_recipient_key": row.text("evidence_recipient_key").ok(),
            "evidence_created_at": row.i64("evidence_created_at").ok(),
        })
    }

    let sq_op_id = sq_op["id"].as_str().unwrap();
    let pg_op_id = pg_op["id"].as_str().unwrap();
    assert_eq!(
        select_remove_row(f.sqlite.sql.as_ref(), sq_op_id, None).await,
        select_remove_row(f.pg.sql.as_ref(), pg_op_id, None).await,
    );

    // Remove operator entry on same-store SQLite via verb and on Postgres via direct delete statement.
    let sq_rm = f
        .sqlite
        .call(
            MAINTAINER,
            "local",
            "comm.suppression_remove",
            json!({"id": sq_op_id, "reason": "cleared"}),
        )
        .await;
    assert_eq!(sq_rm["removed"], true);
    let pg_deleted = {
        let mut w = f.pg.sql.writer().await.unwrap();
        w.execute(statement(
            Query::CommSuppressionRemoveDelete,
            SqlDialect::Postgres,
            vec![SqlValue::Text(pg_op_id.to_owned())],
        ))
        .await
        .unwrap()
    };
    assert_eq!(pg_deleted, 1);

    // Find the reply_stop entry id on each backend and test opt-out evidence select parity.
    let find_by_source = |items: &Value, source: &str| -> String {
        items["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["source"] == source)
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let (sq_all, pg_all) = f
        .call_both(
            MAINTAINER,
            "local",
            "comm.suppression_list",
            json!({"scope": "outbound"}),
        )
        .await;
    let sq_stop_id = find_by_source(&sq_all, "reply_stop");
    let pg_stop_id = find_by_source(&pg_all, "reply_stop");
    let sq_mailto_id = find_by_source(&sq_all, "mailto_token");
    let pg_mailto_id = find_by_source(&pg_all, "mailto_token");

    // Seed quarantined evidence, authenticated evidence, and recipient_key evidence with omitted
    // `authenticated` into both SQL stores to verify CommSuppressionRemoveSelect JSON extraction parity.
    let future_ts = Utc::now().timestamp_micros() + 60_000_000;
    let bad_ev_id = Uuid::new_v4().to_string();
    let good_ev_id = Uuid::new_v4().to_string();
    let key_ev_id = Uuid::new_v4().to_string();
    let bad_props = r#"{"direction":"inbound","from":"email:stop@example.com","channel_kind":"email","quarantined":true,"authenticated":true}"#;
    let good_props = r#"{"direction":"inbound","from":"email:stop@example.com","channel_kind":"email","quarantined":false,"authenticated":true}"#;
    let key_props = format!(
        r#"{{"direction":"inbound","from":"email:reopt@example.com","channel_kind":"email","recipient_key":"{key1}"}}"#
    );
    for sql in [f.sqlite.sql.as_ref(), f.pg.sql.as_ref()] {
        for (id, props) in [
            (&bad_ev_id, bad_props),
            (&good_ev_id, good_props),
            (&key_ev_id, key_props.as_str()),
        ] {
            insert_note_row(
                sql,
                NoteRow {
                    id,
                    namespace: "local",
                    kind: "message",
                    content: "re-opt-in",
                    properties: Some(props),
                    created_at: future_ts,
                    deleted_at: None,
                },
            )
            .await;
        }
    }

    for (sq_id, pg_id, ev_id) in [
        (
            sq_stop_id.as_str(),
            pg_stop_id.as_str(),
            Some(bad_ev_id.as_str()),
        ),
        (
            sq_stop_id.as_str(),
            pg_stop_id.as_str(),
            Some(good_ev_id.as_str()),
        ),
        (
            sq_mailto_id.as_str(),
            pg_mailto_id.as_str(),
            Some(key_ev_id.as_str()),
        ),
    ] {
        assert_eq!(
            select_remove_row(f.sqlite.sql.as_ref(), sq_id, ev_id).await,
            select_remove_row(f.pg.sql.as_ref(), pg_id, ev_id).await,
        );
    }

    // Same-store SQLite comm.suppression_remove enforces opt-out evidence rules end-to-end.
    let sq_no_ev = f
        .sqlite
        .refused(
            MAINTAINER,
            "local",
            "comm.suppression_remove",
            json!({"id": sq_stop_id, "reason": "user asked"}),
        )
        .await;
    assert!(sq_no_ev.contains("evidence_inbound_message_id"));
    let sq_quar = f
        .sqlite
        .refused(
            MAINTAINER,
            "local",
            "comm.suppression_remove",
            json!({
                "id": sq_stop_id,
                "reason": "re-opt-in",
                "evidence_inbound_message_id": bad_ev_id
            }),
        )
        .await;
    assert!(sq_quar.contains("authenticated email"));
    let sq_ok = f
        .sqlite
        .call(
            MAINTAINER,
            "local",
            "comm.suppression_remove",
            json!({
                "id": sq_stop_id,
                "reason": "re-opt-in",
                "evidence_inbound_message_id": good_ev_id
            }),
        )
        .await;
    assert_eq!(sq_ok["removed"], true);
    let sq_key_rm = f
        .sqlite
        .call(
            MAINTAINER,
            "local",
            "comm.suppression_remove",
            json!({
                "id": sq_mailto_id,
                "reason": "recipient key re-opt-in",
                "evidence_inbound_message_id": key_ev_id
            }),
        )
        .await;
    assert_eq!(sq_key_rm["removed"], true);

    f.assert_sqlite_companion_table_empty("comm_suppression")
        .await;
    f.assert_sqlite_companion_table_empty("comm_suppression_mirror")
        .await;
    f.cleanup().await;
}

#[tokio::test]
async fn health_quarantine_counts_parity() {
    let Some(f) = ParityFixture::open("health").await else {
        return;
    };

    let now_us = Utc::now().timestamp_micros();
    let entries: Vec<(&str, Option<&str>, Option<i64>)> = vec![
        (
            "local",
            Some(r#"{"quarantined":"true","channel_kind":"email","channel_slug":"support"}"#),
            None,
        ),
        (
            "local",
            Some(r#"{"quarantined":true,"channel_kind":"email","channel_slug":"support"}"#),
            None,
        ),
        (
            "local",
            Some(r#"{"quarantined":true,"channel_kind":"telegram","channel_slug":"ops"}"#),
            None,
        ),
        (
            "local",
            Some(r#"{"quarantined":true,"channel_kind":"email"}"#),
            None,
        ),
        (
            "local",
            Some(r#"{"quarantined":true,"channel_kind":99,"channel_slug":"bad"}"#),
            None,
        ),
        (
            "local",
            Some(r#"{"quarantined":false,"channel_kind":"email","channel_slug":"support"}"#),
            None,
        ),
        (
            "local",
            Some(r#"{"quarantined":true,"channel_kind":"email","channel_slug":"support"}"#),
            Some(now_us),
        ),
        (
            "other",
            Some(r#"{"quarantined":true,"channel_kind":"email","channel_slug":"support"}"#),
            None,
        ),
        ("local", None, None),
    ];

    for (ns, props, deleted) in entries {
        let id = Uuid::new_v4().to_string();
        for sql in [f.sqlite.sql.as_ref(), f.pg.sql.as_ref()] {
            insert_note_row(
                sql,
                NoteRow {
                    id: &id,
                    namespace: ns,
                    kind: "message",
                    content: "quarantined",
                    properties: props,
                    created_at: now_us,
                    deleted_at: deleted,
                },
            )
            .await;
        }
    }

    // Statement-level SQLite vs Postgres parity for QuarantineCountsSelect (grouping, COLLATE "C",
    // NULLS FIRST, string/boolean quarantined handling).
    async fn query_quarantine_rows(sql: &dyn SqlAccess) -> Vec<Value> {
        let mut reader = sql.reader().await.unwrap();
        reader
            .query_all(statement(
                Query::QuarantineCountsSelect,
                sql.dialect(),
                vec![SqlValue::Text("local".into())],
            ))
            .await
            .unwrap()
            .into_iter()
            .map(|r| {
                json!({
                    "channel_kind": r.text("channel_kind").ok(),
                    "channel_slug": r.text("channel_slug").ok(),
                    "quarantined_count": r.i64("quarantined_count").unwrap(),
                })
            })
            .collect()
    }
    let sq_rows = query_quarantine_rows(f.sqlite.sql.as_ref()).await;
    let pg_rows = query_quarantine_rows(f.pg.sql.as_ref()).await;
    assert_eq!(sq_rows, pg_rows);
    assert_eq!(
        pg_rows,
        vec![
            json!({"channel_kind": null, "channel_slug": "bad", "quarantined_count": 1}),
            json!({"channel_kind": "email", "channel_slug": null, "quarantined_count": 1}),
            json!({"channel_kind": "email", "channel_slug": "support", "quarantined_count": 2}),
            json!({"channel_kind": "telegram", "channel_slug": "ops", "quarantined_count": 1}),
        ]
    );

    // Same-store SQLite comm.health matches the aggregated counts.
    let sq = f
        .sqlite
        .call(MAINTAINER, "local", "comm.health", json!({}))
        .await;
    assert_eq!(sq["quarantined_count"], 5);
    assert_eq!(sq["unattributed_quarantined_count"], 2);
    assert_eq!(sq["channels"].as_array().unwrap().len(), 2);
    assert_eq!(sq["channels"][0]["channel_kind"], "email");
    assert_eq!(sq["channels"][0]["quarantined_count"], 2);
    assert_eq!(sq["channels"][1]["channel_kind"], "telegram");
    assert_eq!(sq["channels"][1]["quarantined_count"], 1);

    f.cleanup().await;
}

#[tokio::test]
async fn external_outbound_email_cap_and_suppression_admission_parity() {
    let policy = OutboundEmailPolicy::configured_for_tests(
        vec!["trusted@example.com".into()],
        vec!["alice".into()],
        2,
    )
    .expect("test outbound email policy");
    let Some(f) = ParityFixture::open_with_policy("ext_cap", Some(policy)).await else {
        return;
    };

    // 1. Suppression entry added through pack-table-only comm.suppression_add matches on both
    // backends and blocks external send on same-store SQLite.
    f.call_both(
        MAINTAINER,
        "local",
        "comm.suppression_add",
        json!({
            "scope": "outbound",
            "kind": "address",
            "value": "blocked@outside.example",
            "source": "operator"
        }),
    )
    .await;
    let sq_loaded = load_outbound_email_suppressions_with_sql(f.sqlite.sql.as_ref())
        .await
        .unwrap();
    let pg_loaded = load_outbound_email_suppressions_with_sql(f.pg.sql.as_ref())
        .await
        .unwrap();
    assert_eq!(sq_loaded.len(), 1);
    assert_eq!(sq_loaded.len(), pg_loaded.len());
    assert_eq!(sq_loaded[0].value, pg_loaded[0].value);

    let sq_sup = f
        .sqlite
        .refused(
            "alice",
            "local",
            "comm.send",
            json!({
                "to": "email:blocked@outside.example",
                "subject": "Hi",
                "content": "hello"
            }),
        )
        .await;
    assert!(sq_sup.contains("recipient is suppressed"));

    // 2. Seed recent outbound email notes so daily external cap (2) is reached.
    let now_us = Utc::now().timestamp_micros();
    let old_us = now_us - 48 * 60 * 60 * 1_000_000;
    let samples = [
        (
            r#"{"direction":"outbound","to_actor":"email:ext1@outside.example"}"#,
            now_us - 10_000,
        ),
        (
            r#"{"direction":"outbound","to_actor":"email:ext2@outside.example"}"#,
            now_us - 5_000,
        ),
        (
            r#"{"direction":"outbound","to_actor":"email:trusted@example.com"}"#,
            now_us - 4_000,
        ),
        (
            r#"{"direction":"inbound","to_actor":"email:ext3@outside.example"}"#,
            now_us - 3_000,
        ),
        (
            r#"{"direction":"outbound","to_actor":"email:old@outside.example"}"#,
            old_us,
        ),
        (
            r#"{"direction":"outbound","to_actor":"bob"}"#,
            now_us - 2_000,
        ),
    ];
    for (props, ts) in samples {
        let id = Uuid::new_v4().to_string();
        for sql in [f.sqlite.sql.as_ref(), f.pg.sql.as_ref()] {
            insert_note_row(
                sql,
                NoteRow {
                    id: &id,
                    namespace: "local",
                    kind: "message",
                    content: "body",
                    properties: Some(props),
                    created_at: ts,
                    deleted_at: None,
                },
            )
            .await;
        }
    }

    // Verify direct statement output order parity.
    let since = now_us - 24 * 60 * 60 * 1_000_000;
    let mut sq_reader = f.sqlite.sql.reader().await.unwrap();
    let sq_rows = sq_reader
        .query_all(statement(
            Query::CommExternalOutboundEmailRecipientsSince,
            SqlDialect::Sqlite,
            vec![SqlValue::Integer(since), SqlValue::Integer(now_us)],
        ))
        .await
        .unwrap();
    let mut pg_reader = f.pg.sql.reader().await.unwrap();
    let pg_rows = pg_reader
        .query_all(statement(
            Query::CommExternalOutboundEmailRecipientsSince,
            SqlDialect::Postgres,
            vec![SqlValue::Integer(since), SqlValue::Integer(now_us)],
        ))
        .await
        .unwrap();
    let extract = |rows: &[khive_storage::SqlRow]| -> Vec<String> {
        rows.iter()
            .map(|r| r.text("to_actor").unwrap().to_owned())
            .collect()
    };
    assert_eq!(
        extract(&sq_rows),
        vec![
            "email:ext1@outside.example",
            "email:ext2@outside.example",
            "email:trusted@example.com",
        ]
    );
    assert_eq!(extract(&sq_rows), extract(&pg_rows));

    // Same-store SQLite comm.send refuses with daily external cap reached.
    let sq_cap = f
        .sqlite
        .refused(
            "alice",
            "local",
            "comm.send",
            json!({
                "to": "email:ext4@outside.example",
                "subject": "Hi",
                "content": "hello"
            }),
        )
        .await;
    assert!(sq_cap.contains("daily external cap reached"));

    f.cleanup().await;
}

#[tokio::test]
async fn forum_topic_statements_members_ack_and_seen_on_mark_parity() {
    let Some(f) = ParityFixture::open("topics").await else {
        return;
    };

    let topic_id = Uuid::new_v4().to_string();
    let now_us = Utc::now().timestamp_micros();

    // 1. Seed topic and members on both SQLite and Postgres using TopicInsert + TopicMemberInsert.
    for sql in [f.sqlite.sql.as_ref(), f.pg.sql.as_ref()] {
        let d = sql.dialect();
        let mut w = sql.writer().await.unwrap();
        let ins1 = w
            .execute(statement(
                Query::TopicInsert,
                d,
                vec![
                    SqlValue::Text(topic_id.clone()),
                    SqlValue::Text("local".into()),
                    SqlValue::Text("roadmap".into()),
                    SqlValue::Text("Q4 Roadmap".into()),
                    SqlValue::Text("alice".into()),
                    SqlValue::Integer(now_us),
                ],
            ))
            .await
            .unwrap();
        assert_eq!(ins1, 1);

        // Duplicate slug insert is ignored (0 rows affected) on both backends.
        let ins_dup = w
            .execute(statement(
                Query::TopicInsert,
                d,
                vec![
                    SqlValue::Text(Uuid::new_v4().to_string()),
                    SqlValue::Text("local".into()),
                    SqlValue::Text("roadmap".into()),
                    SqlValue::Text("Other".into()),
                    SqlValue::Text("bob".into()),
                    SqlValue::Integer(now_us + 1),
                ],
            ))
            .await
            .unwrap();
        assert_eq!(ins_dup, 0);

        for (actor, last_post) in [("alice", 1), ("bob", 0)] {
            w.execute(statement(
                Query::TopicMemberInsert,
                d,
                vec![
                    SqlValue::Text(topic_id.clone()),
                    SqlValue::Text(actor.into()),
                    SqlValue::Integer(now_us),
                    SqlValue::Text("alice".into()),
                    SqlValue::Integer(last_post),
                ],
            ))
            .await
            .unwrap();
        }

        // Advance post number from 1 to 2 (CAS hit) and verify stale CAS miss returns 0.
        assert_eq!(
            w.execute(statement(
                Query::TopicAdvance,
                d,
                vec![
                    SqlValue::Text(topic_id.clone()),
                    SqlValue::Integer(1),
                    SqlValue::Integer(1),
                ],
            ))
            .await
            .unwrap(),
            1
        );
        assert_eq!(
            w.execute(statement(
                Query::TopicAdvance,
                d,
                vec![
                    SqlValue::Text(topic_id.clone()),
                    SqlValue::Integer(1),
                    SqlValue::Integer(1),
                ],
            ))
            .await
            .unwrap(),
            0
        );
        assert_eq!(
            w.execute(statement(
                Query::TopicMemberPosted,
                d,
                vec![
                    SqlValue::Text(topic_id.clone()),
                    SqlValue::Text("alice".into()),
                    SqlValue::Integer(2),
                ],
            ))
            .await
            .unwrap(),
            1
        );
    }

    // 2. Drive comm.topic_members end-to-end through CommPack on both backends.
    let (sq_mem, pg_mem) = f
        .call_both(
            "alice",
            "local",
            "comm.topic_members",
            json!({
                "id": "roadmap",
                "add": ["carol"],
                "remove": ["bob"]
            }),
        )
        .await;
    assert_eq!(sq_mem, pg_mem);
    assert_eq!(pg_mem["member_revision"], 2);
    assert_eq!(pg_mem["added"], json!(["carol"]));
    assert_eq!(pg_mem["removed"], json!(["bob"]));
    assert_eq!(pg_mem["participants"], json!(["alice", "carol"]));

    // Re-add bob and verify opener removal is refused identically.
    f.call_both(
        "alice",
        "local",
        "comm.topic_members",
        json!({"id": topic_id, "add": ["bob"]}),
    )
    .await;
    let (sq_stay, pg_stay) = f
        .refused_both(
            "alice",
            "local",
            "comm.topic_members",
            json!({"id": "roadmap", "remove": ["alice"]}),
        )
        .await;
    assert_eq!(sq_stay, pg_stay);

    // 3. Test TopicMemberAck monotonicity (GREATEST on Postgres vs MAX on SQLite).
    for sql in [f.sqlite.sql.as_ref(), f.pg.sql.as_ref()] {
        let d = sql.dialect();
        let mut w = sql.writer().await.unwrap();
        assert_eq!(
            w.execute(statement(
                Query::TopicMemberAck,
                d,
                vec![
                    SqlValue::Text(topic_id.clone()),
                    SqlValue::Text("carol".into()),
                    SqlValue::Integer(2),
                ],
            ))
            .await
            .unwrap(),
            1
        );
        // Lower ack must not regress seen_number.
        assert_eq!(
            w.execute(statement(
                Query::TopicMemberAck,
                d,
                vec![
                    SqlValue::Text(topic_id.clone()),
                    SqlValue::Text("carol".into()),
                    SqlValue::Integer(1),
                ],
            ))
            .await
            .unwrap(),
            1
        );
        let row = w
            .query_row(statement(
                Query::TopicSweepMemberships,
                d,
                vec![
                    SqlValue::Text("local".into()),
                    SqlValue::Text("carol".into()),
                ],
            ))
            .await
            .unwrap()
            .expect("carol membership row");
        assert_eq!(row.i64("seen_number").unwrap(), 2);
        assert_eq!(row.i64("last_number").unwrap(), 2);
    }

    // 4. Test TopicSeenOnMark parity against live notes rows (accepted + refused edge cases).
    let good_post_id = Uuid::new_v4().to_string();
    let read_post_id = Uuid::new_v4().to_string();
    let float_post_id = Uuid::new_v4().to_string();
    let null_props_post_id = Uuid::new_v4().to_string();
    let good_props = format!(
        r#"{{"direction":"inbound","to_actor":"bob","read":false,"topic":{{"id":"{topic_id}","slug":"roadmap","number":2}}}}"#
    );
    let read_props = format!(
        r#"{{"direction":"inbound","to_actor":"bob","read":true,"topic":{{"id":"{topic_id}","slug":"roadmap","number":2}}}}"#
    );
    let float_props = format!(
        r#"{{"direction":"inbound","to_actor":"bob","read":false,"topic":{{"id":"{topic_id}","slug":"roadmap","number":2.5}}}}"#
    );

    for sql in [f.sqlite.sql.as_ref(), f.pg.sql.as_ref()] {
        for (id, content, props) in [
            (&good_post_id, "post 2", Some(good_props.as_str())),
            (&read_post_id, "already read", Some(read_props.as_str())),
            (
                &float_post_id,
                "non-integer number",
                Some(float_props.as_str()),
            ),
            (&null_props_post_id, "null props", None),
        ] {
            insert_note_row(
                sql,
                NoteRow {
                    id,
                    namespace: "local",
                    kind: "message",
                    content,
                    properties: props,
                    created_at: now_us,
                    deleted_at: None,
                },
            )
            .await;
        }

        let d = sql.dialect();
        let mut w = sql.writer().await.unwrap();

        // Already-read, non-integer, null-props, and out-of-range (3 > last_number=2) affect 0 rows.
        for (note_id, num) in [
            (&read_post_id, 2),
            (&float_post_id, 2),
            (&null_props_post_id, 2),
            (&good_post_id, 3),
        ] {
            let changed = w
                .execute(statement(
                    Query::TopicSeenOnMark,
                    d,
                    vec![
                        SqlValue::Text(note_id.clone()),
                        SqlValue::Text(topic_id.clone()),
                        SqlValue::Integer(num),
                        SqlValue::Text("bob".into()),
                        SqlValue::Text("local".into()),
                    ],
                ))
                .await
                .unwrap();
            assert_eq!(changed, 0, "[{d:?}] expected 0 rows for ({note_id}, {num})");
        }

        // Valid unread inbound copy advances bob's seen_number to 2.
        let changed = w
            .execute(statement(
                Query::TopicSeenOnMark,
                d,
                vec![
                    SqlValue::Text(good_post_id.clone()),
                    SqlValue::Text(topic_id.clone()),
                    SqlValue::Integer(2),
                    SqlValue::Text("bob".into()),
                    SqlValue::Text("local".into()),
                ],
            ))
            .await
            .unwrap();
        assert_eq!(changed, 1);

        let row = w
            .query_row(statement(
                Query::TopicSweepMemberships,
                d,
                vec![SqlValue::Text("local".into()), SqlValue::Text("bob".into())],
            ))
            .await
            .unwrap()
            .expect("bob membership row");
        assert_eq!(row.i64("seen_number").unwrap(), 2);
    }

    // 5. Advance topic to post 3 on both backends, exercise comm.topics(ack=true) and comm.thread
    // on same-store SQLite, and verify TopicSweepMemberships + TopicMemberAck directly on Postgres.
    for sql in [f.sqlite.sql.as_ref(), f.pg.sql.as_ref()] {
        let d = sql.dialect();
        let mut w = sql.writer().await.unwrap();
        assert_eq!(
            w.execute(statement(
                Query::TopicAdvance,
                d,
                vec![
                    SqlValue::Text(topic_id.clone()),
                    SqlValue::Integer(2),
                    SqlValue::Integer(3),
                ],
            ))
            .await
            .unwrap(),
            1
        );
    }
    let post3_id = Uuid::new_v4().to_string();
    let post3_props = format!(
        r#"{{"direction":"outbound","from_actor":"alice","to_actor":"topic:{topic_id}","thread_id":"{topic_id}","subject":"roadmap #3","read":false,"sent_at":"2026-12-11T00:00:00Z","topic":{{"id":"{topic_id}","slug":"roadmap","number":3}}}}"#
    );
    insert_note_row(
        f.sqlite.runtime.sql().as_ref(),
        NoteRow {
            id: &post3_id,
            namespace: "local",
            kind: "message",
            content: "third post",
            properties: Some(&post3_props),
            created_at: now_us + 10,
            deleted_at: None,
        },
    )
    .await;

    let sq_sweep = f
        .sqlite
        .call("bob", "local", "comm.topics", json!({"ack": true}))
        .await;
    assert_eq!(sq_sweep["enumerated"], 1);
    assert_eq!(sq_sweep["with_posts"], 1);
    assert_eq!(sq_sweep["topics"][0]["acknowledged_through"], 3);

    // Mirror the ack on Postgres via TopicMemberAck and confirm TopicSweepMemberships matches.
    {
        let mut w = f.pg.sql.writer().await.unwrap();
        assert_eq!(
            w.execute(statement(
                Query::TopicMemberAck,
                SqlDialect::Postgres,
                vec![
                    SqlValue::Text(topic_id.clone()),
                    SqlValue::Text("bob".into()),
                    SqlValue::Integer(3),
                ],
            ))
            .await
            .unwrap(),
            1
        );
    }
    for sql in [f.sqlite.sql.as_ref(), f.pg.sql.as_ref()] {
        let mut r = sql.reader().await.unwrap();
        let row = r
            .query_row(statement(
                Query::TopicSweepMemberships,
                sql.dialect(),
                vec![SqlValue::Text("local".into()), SqlValue::Text("bob".into())],
            ))
            .await
            .unwrap()
            .expect("bob sweep row");
        assert_eq!(row.i64("seen_number").unwrap(), 3);
        assert_eq!(row.i64("last_number").unwrap(), 3);
    }

    let sq_sweep2 = f
        .sqlite
        .call("bob", "local", "comm.topics", json!({}))
        .await;
    assert_eq!(sq_sweep2["with_posts"], 0);

    let sq_thread = f
        .sqlite
        .call("bob", "local", "comm.thread", json!({"id": "roadmap"}))
        .await;
    assert_eq!(sq_thread["topic"]["slug"], "roadmap");
    assert_eq!(sq_thread["topic"]["last_number"], 3);
    assert_eq!(sq_thread["count"], 1);

    f.assert_sqlite_companion_table_empty("comm_topic").await;
    f.assert_sqlite_companion_table_empty("comm_topic_member")
        .await;
    f.cleanup().await;
}

#[tokio::test]
async fn split_store_refuses_probe_health_and_suppression_remove_without_writes() {
    let Some(f) = ParityFixture::open("split_phr").await else {
        return;
    };

    // Seed real rows in both stores so each verb would have had work to do without the guard.
    let now_us = Utc::now().timestamp_micros();
    let probe_msg_id = Uuid::new_v4().to_string();
    let quar_msg_id = Uuid::new_v4().to_string();
    let probe_props = r#"{"direction":"inbound","to_actor":"alice","from_actor":"bob","subject":"Seeded","read":false}"#;
    let quar_props = r#"{"direction":"inbound","to_actor":"maintainer","from_actor":"email:bad@example.com","quarantined":true,"channel_kind":"email","channel_slug":"support"}"#;
    for sql in [
        f.sqlite.sql.as_ref(),
        f.pg.sql.as_ref(),
        f.pg.runtime.sql().as_ref(),
    ] {
        insert_note_row(
            sql,
            NoteRow {
                id: &probe_msg_id,
                namespace: "local",
                kind: "message",
                content: "hello",
                properties: Some(probe_props),
                created_at: now_us,
                deleted_at: None,
            },
        )
        .await;
        insert_note_row(
            sql,
            NoteRow {
                id: &quar_msg_id,
                namespace: "local",
                kind: "message",
                content: "quarantined",
                properties: Some(quar_props),
                created_at: now_us,
                deleted_at: None,
            },
        )
        .await;
    }

    // Seed a heartbeat in both runtimes so comm.health has channel_health rows too.
    for instance in [&f.sqlite, &f.pg] {
        instance
            .call(
                MAINTAINER,
                "local",
                "comm.heartbeat",
                json!({
                    "channel_kind": "email",
                    "channel_slug": "support",
                    "outcome": "success",
                    "poll_interval_secs": 60
                }),
            )
            .await;
    }

    // Seed an operator suppression entry via pack-table-only comm.suppression_add.
    let (sq_sup, pg_sup) = f
        .call_both(
            MAINTAINER,
            "local",
            "comm.suppression_add",
            json!({
                "scope": "outbound",
                "kind": "address",
                "value": "remove-me@example.com",
                "source": "operator",
                "reason": "seeded"
            }),
        )
        .await;

    // 1. comm.probe
    let before = f.snapshot_split_counts().await;
    let err =
        f.pg.call_err("alice", "local", "comm.probe", json!({"actor": "alice"}))
            .await;
    assert_split_refusal(&err, "comm_probe_split_store");
    assert_eq!(f.snapshot_split_counts().await, before);
    let sq_probe = f
        .sqlite
        .call("alice", "local", "comm.probe", json!({"actor": "alice"}))
        .await;
    assert_eq!(sq_probe["new_messages"].as_array().unwrap().len(), 1);

    // 2. comm.health
    let before = f.snapshot_split_counts().await;
    let err =
        f.pg.call_err(MAINTAINER, "local", "comm.health", json!({}))
            .await;
    assert_split_refusal(&err, "comm_health_split_store");
    assert_eq!(f.snapshot_split_counts().await, before);
    let sq_health = f
        .sqlite
        .call(MAINTAINER, "local", "comm.health", json!({}))
        .await;
    assert_eq!(sq_health["quarantined_count"], 1);

    // 3. comm.suppression_remove (must neither append an audit event to companion SQLite nor
    //    delete the row from Postgres comm_suppression).
    let before = f.snapshot_split_counts().await;
    let err =
        f.pg.call_err(
            MAINTAINER,
            "local",
            "comm.suppression_remove",
            json!({"id": pg_sup["id"], "reason": "operator cleared"}),
        )
        .await;
    assert_split_refusal(&err, "comm_suppression_remove_split_store");
    assert_eq!(f.snapshot_split_counts().await, before);
    assert_eq!(before["pg.comm_suppression"], 1);
    let sq_rm = f
        .sqlite
        .call(
            MAINTAINER,
            "local",
            "comm.suppression_remove",
            json!({"id": sq_sup["id"], "reason": "operator cleared"}),
        )
        .await;
    assert_eq!(sq_rm["removed"], true);

    f.cleanup().await;
}

#[tokio::test]
async fn split_store_refuses_send_reply_and_ingest_without_writes() {
    let policy = OutboundEmailPolicy::configured_for_tests(
        vec!["trusted@example.com".into()],
        vec!["alice".into()],
        5,
    )
    .expect("test outbound email policy");
    let Some(f) = ParityFixture::open_with_policy("split_sri", Some(policy)).await else {
        return;
    };

    // Seed an unread inbound message for bob in both runtimes so comm.reply has a real parent.
    let now_us = Utc::now().timestamp_micros();
    let parent_id = Uuid::new_v4().to_string();
    let parent_props = format!(
        r#"{{"comm_schema_version":1,"direction":"inbound","from":"local","to":"local","from_actor":"alice","to_actor":"bob","subject":"Parent","thread_id":"{parent_id}","read":false,"sent_at":"2026-12-11T00:00:00Z"}}"#
    );
    for sql in [f.sqlite.sql.as_ref(), f.pg.runtime.sql().as_ref()] {
        insert_note_row(
            sql,
            NoteRow {
                id: &parent_id,
                namespace: "local",
                kind: "message",
                content: "please reply",
                properties: Some(&parent_props),
                created_at: now_us,
                deleted_at: None,
            },
        )
        .await;
    }

    // 1. comm.send (local and external email)
    for params in [
        json!({"to": "bob", "subject": "Local", "content": "hello"}),
        json!({"to": "email:ext@outside.example", "subject": "Ext", "content": "hello"}),
    ] {
        let before = f.snapshot_split_counts().await;
        let err = f.pg.call_err("alice", "local", "comm.send", params).await;
        assert_split_refusal(&err, "comm_send_split_store");
        assert_eq!(f.snapshot_split_counts().await, before);
    }
    let sq_sent = f
        .sqlite
        .call(
            "alice",
            "local",
            "comm.send",
            json!({"to": "bob", "subject": "Local", "content": "hello"}),
        )
        .await;
    assert!(sq_sent["full_id"].is_string());

    // 2. comm.reply (must neither create reply notes nor mark the seeded parent read)
    let before = f.snapshot_split_counts().await;
    let err =
        f.pg.call_err(
            "bob",
            "local",
            "comm.reply",
            json!({"id": parent_id, "content": "reply body"}),
        )
        .await;
    assert_split_refusal(&err, "comm_reply_split_store");
    assert_eq!(f.snapshot_split_counts().await, before);
    let parent_still_unread = {
        let mut r = f.pg.runtime.sql().reader().await.unwrap();
        let row = r
            .query_row(SqlStatement::new(
                "SELECT json_extract(properties, '$.read') AS read_flag FROM notes WHERE id = ?1",
                vec![SqlValue::Text(parent_id.clone())],
            ))
            .await
            .unwrap()
            .expect("parent note");
        row.i64("read_flag").unwrap() == 0
    };
    assert!(
        parent_still_unread,
        "refused comm.reply must not mark the parent message read"
    );
    let sq_reply = f
        .sqlite
        .call(
            "bob",
            "local",
            "comm.reply",
            json!({"id": parent_id, "content": "reply body"}),
        )
        .await;
    assert_eq!(sq_reply["marked_read"], true);

    // 3. comm.ingest with reply_opt_out=true (would otherwise write both a note and a
    //    comm_suppression row into companion SQLite while leaving Postgres empty).
    let ingest_params = json!({
        "from": "email:stop-me@outside.example",
        "to": "alice",
        "subject": "Stop",
        "content": "STOP",
        "channel_kind": "email",
        "channel_slug": "support",
        "external_id": "<split-opt-out@outside.example>",
        "reply_opt_out": true,
        "metadata": {
            "origin": "external",
            "trust": "untrusted",
            "labels": ["opt_out.unsubscribe"]
        }
    });
    let before = f.snapshot_split_counts().await;
    let err =
        f.pg.call_err(MAINTAINER, "local", "comm.ingest", ingest_params.clone())
            .await;
    assert_split_refusal(&err, "comm_ingest_split_store");
    assert_eq!(f.snapshot_split_counts().await, before);
    let sq_ingested = f
        .sqlite
        .call(MAINTAINER, "local", "comm.ingest", ingest_params)
        .await;
    assert_eq!(sq_ingested["deduplicated"], false);
    assert!(
        load_outbound_email_suppressions_with_sql(f.sqlite.sql.as_ref())
            .await
            .unwrap()
            .iter()
            .any(|s| s.value == "stop-me@outside.example")
    );

    f.cleanup().await;
}

#[tokio::test]
async fn split_store_refuses_forum_topic_and_read_mark_verbs_without_writes() {
    let Some(f) = ParityFixture::open("split_treads").await else {
        return;
    };

    // Open topic "alpha" on same-store SQLite so SQLite has real topic + post 1 rows.
    let sq_open = f
        .sqlite
        .call(
            "alice",
            "local",
            "comm.topic_open",
            json!({
                "slug": "alpha",
                "title": "Alpha Topic",
                "participants": ["bob"],
                "content": "Opening post"
            }),
        )
        .await;
    let sq_topic_id = sq_open["topic_id"].as_str().unwrap().to_owned();
    let sq_bob_inbox = f.sqlite.call("bob", "local", "comm.inbox", json!({})).await;
    let sq_bob_post1_id = sq_bob_inbox["messages"][0]["full_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Seed an equivalent topic "alpha" + post 1 into BOTH Postgres (comm_topic, comm_topic_member)
    // and companion SQLite (comm_topic, comm_topic_member, notes) so every single verb below would
    // have had real rows to read and mutate without the split-store guard.
    let pg_topic_id = Uuid::new_v4().to_string();
    let pg_post1_inbound_id = Uuid::new_v4().to_string();
    let now_us = Utc::now().timestamp_micros();
    for sql in [f.pg.sql.as_ref(), f.pg.runtime.sql().as_ref()] {
        let d = sql.dialect();
        let mut w = sql.writer().await.unwrap();
        w.execute(statement(
            Query::TopicInsert,
            d,
            vec![
                SqlValue::Text(pg_topic_id.clone()),
                SqlValue::Text("local".into()),
                SqlValue::Text("alpha".into()),
                SqlValue::Text("Alpha Topic".into()),
                SqlValue::Text("alice".into()),
                SqlValue::Integer(now_us),
            ],
        ))
        .await
        .unwrap();
        for (actor, last_post) in [("alice", 1), ("bob", 0)] {
            w.execute(statement(
                Query::TopicMemberInsert,
                d,
                vec![
                    SqlValue::Text(pg_topic_id.clone()),
                    SqlValue::Text(actor.into()),
                    SqlValue::Integer(now_us),
                    SqlValue::Text("alice".into()),
                    SqlValue::Integer(last_post),
                ],
            ))
            .await
            .unwrap();
        }
    }
    let out_props = format!(
        r#"{{"comm_schema_version":1,"direction":"outbound","from":"local","to":"local","from_actor":"alice","to_actor":"topic:{pg_topic_id}","thread_id":"{pg_topic_id}","subject":"alpha #1","read":false,"sent_at":"2026-12-11T00:00:00Z","inbound_refs":["{pg_post1_inbound_id}"],"topic":{{"id":"{pg_topic_id}","slug":"alpha","number":1}}}}"#
    );
    let in_props = format!(
        r#"{{"comm_schema_version":1,"direction":"inbound","from":"local","to":"local","from_actor":"alice","to_actor":"bob","thread_id":"{pg_topic_id}","outbound_ref":"{pg_topic_id}","subject":"alpha #1","read":false,"sent_at":"2026-12-11T00:00:00Z","topic":{{"id":"{pg_topic_id}","slug":"alpha","number":1}}}}"#
    );
    insert_note_row(
        f.pg.runtime.sql().as_ref(),
        NoteRow {
            id: &pg_topic_id,
            namespace: "local",
            kind: "message",
            content: "Opening post",
            properties: Some(&out_props),
            created_at: now_us,
            deleted_at: None,
        },
    )
    .await;
    insert_note_row(
        f.pg.runtime.sql().as_ref(),
        NoteRow {
            id: &pg_post1_inbound_id,
            namespace: "local",
            kind: "message",
            content: "Opening post",
            properties: Some(&in_props),
            created_at: now_us,
            deleted_at: None,
        },
    )
    .await;

    // Helper to read (last_number, bob_seen_number) from a store.
    async fn topic_state(sql: &dyn SqlAccess, topic_id: &str) -> (i64, i64) {
        let mut r = sql.reader().await.unwrap();
        let row = r
            .query_row(statement(
                Query::TopicSweepMemberships,
                sql.dialect(),
                vec![SqlValue::Text("local".into()), SqlValue::Text("bob".into())],
            ))
            .await
            .unwrap()
            .expect("bob topic row");
        assert_eq!(row.text("id").unwrap(), topic_id);
        (
            row.i64("last_number").unwrap(),
            row.i64("seen_number").unwrap(),
        )
    }

    // 1. comm.topic_open
    let before = f.snapshot_split_counts().await;
    let err =
        f.pg.call_err(
            "alice",
            "local",
            "comm.topic_open",
            json!({
                "slug": "beta",
                "title": "Beta Topic",
                "participants": ["bob"],
                "content": "Should not open"
            }),
        )
        .await;
    assert_split_refusal(&err, "comm_topic_open_split_store");
    assert_eq!(f.snapshot_split_counts().await, before);
    let sq_beta = f
        .sqlite
        .call(
            "alice",
            "local",
            "comm.topic_open",
            json!({
                "slug": "beta",
                "title": "Beta Topic",
                "participants": ["bob"],
                "content": "Opens on SQLite"
            }),
        )
        .await;
    assert_eq!(sq_beta["slug"], "beta");

    // 2. comm.post
    let before = f.snapshot_split_counts().await;
    let err =
        f.pg.call_err(
            "alice",
            "local",
            "comm.post",
            json!({"id": "alpha", "content": "Post 2"}),
        )
        .await;
    assert_split_refusal(&err, "comm_post_split_store");
    assert_eq!(f.snapshot_split_counts().await, before);
    assert_eq!(topic_state(f.pg.sql.as_ref(), &pg_topic_id).await, (1, 0));
    assert_eq!(
        topic_state(f.pg.runtime.sql().as_ref(), &pg_topic_id).await,
        (1, 0)
    );
    let sq_post2 = f
        .sqlite
        .call(
            "alice",
            "local",
            "comm.post",
            json!({"id": "alpha", "content": "Post 2"}),
        )
        .await;
    assert_eq!(sq_post2["number"], 2);

    // 3. comm.thread
    let before = f.snapshot_split_counts().await;
    let err =
        f.pg.call_err("bob", "local", "comm.thread", json!({"id": "alpha"}))
            .await;
    assert_split_refusal(&err, "comm_thread_split_store");
    assert_eq!(f.snapshot_split_counts().await, before);
    let sq_thread = f
        .sqlite
        .call("bob", "local", "comm.thread", json!({"id": "alpha"}))
        .await;
    assert_eq!(sq_thread["topic"]["id"], sq_topic_id);
    assert_eq!(sq_thread["count"], 2);

    // 4. comm.topics (ack=true)
    let before = f.snapshot_split_counts().await;
    let err =
        f.pg.call_err("bob", "local", "comm.topics", json!({"ack": true}))
            .await;
    assert_split_refusal(&err, "comm_topics_split_store");
    assert_eq!(f.snapshot_split_counts().await, before);
    assert_eq!(topic_state(f.pg.sql.as_ref(), &pg_topic_id).await, (1, 0));
    let sq_topics = f
        .sqlite
        .call("bob", "local", "comm.topics", json!({"ack": true}))
        .await;
    assert_eq!(sq_topics["with_posts"], 2);

    // 5. comm.read
    let before = f.snapshot_split_counts().await;
    let err =
        f.pg.call_err(
            "bob",
            "local",
            "comm.read",
            json!({"id": pg_post1_inbound_id}),
        )
        .await;
    assert_split_refusal(&err, "comm_read_split_store");
    assert_eq!(f.snapshot_split_counts().await, before);
    assert_eq!(topic_state(f.pg.sql.as_ref(), &pg_topic_id).await, (1, 0));
    assert_eq!(
        topic_state(f.pg.runtime.sql().as_ref(), &pg_topic_id).await,
        (1, 0)
    );
    let sq_read = f
        .sqlite
        .call("bob", "local", "comm.read", json!({"id": sq_bob_post1_id}))
        .await;
    assert_eq!(sq_read["read"], true);

    // 6. comm.mark_read
    let before = f.snapshot_split_counts().await;
    let err =
        f.pg.call_err(
            "bob",
            "local",
            "comm.mark_read",
            json!({"ids": [pg_post1_inbound_id], "atomic": true}),
        )
        .await;
    assert_split_refusal(&err, "comm_mark_read_split_store");
    assert_eq!(f.snapshot_split_counts().await, before);
    assert_eq!(topic_state(f.pg.sql.as_ref(), &pg_topic_id).await, (1, 0));
    assert_eq!(
        topic_state(f.pg.runtime.sql().as_ref(), &pg_topic_id).await,
        (1, 0)
    );
    // Confirm the companion SQLite inbound post note itself was never marked read.
    let inbound_still_unread = {
        let mut r = f.pg.runtime.sql().reader().await.unwrap();
        let row = r
            .query_row(SqlStatement::new(
                "SELECT json_extract(properties, '$.read') AS read_flag FROM notes WHERE id = ?1",
                vec![SqlValue::Text(pg_post1_inbound_id.clone())],
            ))
            .await
            .unwrap()
            .expect("inbound post note");
        row.i64("read_flag").unwrap() == 0
    };
    assert!(
        inbound_still_unread,
        "refused comm.read and comm.mark_read must not mark the inbound post read"
    );

    // Same-store SQLite comm.mark_read marks bob's remaining unread post 2 copy.
    let sq_bob_inbox2 = f
        .sqlite
        .call("bob", "local", "comm.inbox", json!({"status": "unread"}))
        .await;
    let sq_bob_post2_id = sq_bob_inbox2["messages"][0]["full_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let sq_marked = f
        .sqlite
        .call(
            "bob",
            "local",
            "comm.mark_read",
            json!({"ids": [sq_bob_post2_id], "atomic": true}),
        )
        .await;
    assert_eq!(sq_marked["marked_count"], 1);

    f.cleanup().await;
}

/// Find the plan subtree that scans `notes_seq` (the `new_rows` branch of `probe_messages_select`),
/// or if `decoded_notes` was materialized, find the CTE Scan / Materialized CTE node feeding it,
/// and return the total rows examined (actual rows + rows removed by filter) across every scan
/// node inside the `new_rows` branch (and any materialized CTE it references).
fn collect_nodes<'a>(node: &'a Value, out: &mut Vec<&'a Value>) {
    out.push(node);
    if let Some(plans) = node.get("Plans").and_then(Value::as_array) {
        for child in plans {
            collect_nodes(child, out);
        }
    }
}

fn node_rows_examined(node: &Value) -> u64 {
    let loops = node
        .get("Actual Loops")
        .and_then(Value::as_f64)
        .unwrap_or(1.0);
    let actual_rows = node
        .get("Actual Rows")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let removed_filter = node
        .get("Rows Removed by Filter")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let removed_index = node
        .get("Rows Removed by Index Recheck")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    (loops * (actual_rows + removed_filter + removed_index)).round() as u64
}

fn find_new_rows_branch(root: &Value) -> Option<&Value> {
    let mut nodes = Vec::new();
    collect_nodes(root, &mut nodes);
    // In `FROM stats LEFT JOIN new_rows ON TRUE`, the `new_rows` CTE is inlined or scanned
    // as a Limit node (LIMIT 100) containing a scan of `notes_seq`, or as a CTE subplan named
    // "CTE new_rows".
    if let Some(cte) = nodes.iter().copied().find(|n| {
        n.get("Subplan Name")
            .and_then(Value::as_str)
            .is_some_and(|s| s == "CTE new_rows")
    }) {
        return Some(cte);
    }
    // Otherwise look for the Limit node whose subtree scans `notes_seq`.
    nodes.into_iter().find(|n| {
        n.get("Node Type").and_then(Value::as_str) == Some("Limit") && {
            let mut sub = Vec::new();
            collect_nodes(n, &mut sub);
            sub.iter()
                .any(|c| c.get("Relation Name").and_then(Value::as_str) == Some("notes_seq"))
        }
    })
}

#[tokio::test]
async fn probe_messages_select_new_rows_uses_seq_cursor_without_full_note_scan() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("probe_plan");

    let mut store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open Postgres store");
    store
        .apply_pack_migrations(CommPack::NAME, comm_postgres_migrations())
        .await
        .expect("apply comm Postgres migrations");
    let stores = PostgresStores::new(store);
    take_test_claim(&stores, &schema, "probe-plan-test").await;
    let sql = stores.sql_access();

    const TOTAL_NOTES: i64 = 3_000;
    const CURSOR_SEQ: i64 = 2_990;
    const EXPECTED_NEW: i64 = TOTAL_NOTES - CURSOR_SEQ;
    const STALE_CUTOFF_US: i64 = 1_000_000 + 2_990;

    {
        let mut writer = sql.writer().await.expect("writer");
        writer
            .execute(SqlStatement::new(
                "INSERT INTO {schema}.notes \
                 (id, namespace, kind, status, content, properties, created_at, updated_at) \
                 SELECT \
                     format('00000000-0000-4000-8000-%012s', g::text), \
                     'local', \
                     'message', \
                     'active', \
                     'body ' || g::text, \
                     jsonb_build_object( \
                         'from_actor', 'bob', \
                         'to_actor', 'alice', \
                         'direction', 'inbound', \
                         'read', (g <= 2990), \
                         'subject', 'msg ' || g::text \
                     )::text, \
                     1000000 + g, \
                     1000000 + g \
                 FROM generate_series(1, ?1) AS g",
                vec![SqlValue::Integer(TOTAL_NOTES)],
            ))
            .await
            .expect("seed notes");
        writer
            .execute(SqlStatement::new("ANALYZE {schema}.notes", vec![]))
            .await
            .expect("analyze notes");
        writer
            .execute(SqlStatement::new("ANALYZE {schema}.notes_seq", vec![]))
            .await
            .expect("analyze notes_seq");
    }

    let probe_sql = select_by_name(Query::ProbeMessagesSelect.name(), SqlDialect::Postgres)
        .expect("probe Postgres SQL");
    let params = vec![
        SqlValue::Text("local".to_owned()),
        SqlValue::Text("alice".to_owned()),
        SqlValue::Integer(CURSOR_SEQ),
        SqlValue::Integer(STALE_CUTOFF_US),
    ];

    let mut reader = sql.reader().await.expect("reader");
    let text_rows = reader
        .query_all(SqlStatement::new(
            format!("EXPLAIN (ANALYZE, BUFFERS)\n{probe_sql}"),
            params.clone(),
        ))
        .await
        .expect("explain text");
    let text_plan: Vec<String> = text_rows
        .iter()
        .map(|row| row.text("QUERY PLAN").expect("QUERY PLAN text").to_owned())
        .collect();

    let json_rows = reader
        .query_all(SqlStatement::new(
            format!("EXPLAIN (ANALYZE, FORMAT JSON)\n{probe_sql}"),
            params.clone(),
        ))
        .await
        .expect("explain json");
    let plan_doc = match json_rows.first().and_then(|row| row.get("QUERY PLAN")) {
        Some(SqlValue::Json(v)) => v.clone(),
        other => panic!("expected JSON plan, got {other:?}"),
    };
    let root = &plan_doc[0]["Plan"];

    // Confirm no materialized `CTE decoded_notes` subplan exists.
    let mut all_nodes = Vec::new();
    collect_nodes(root, &mut all_nodes);
    let materialized_decoded = all_nodes.iter().find(|n| {
        n.get("Subplan Name")
            .and_then(Value::as_str)
            .is_some_and(|s| s == "CTE decoded_notes")
    });

    let new_rows_branch =
        find_new_rows_branch(root).expect("EXPLAIN JSON must contain new_rows branch");
    let mut branch_nodes = Vec::new();
    collect_nodes(new_rows_branch, &mut branch_nodes);

    let notes_seq_examined: u64 = branch_nodes
        .iter()
        .filter(|n| n.get("Relation Name").and_then(Value::as_str) == Some("notes_seq"))
        .map(|n| node_rows_examined(n))
        .sum();
    let notes_examined_in_new_rows: u64 = branch_nodes
        .iter()
        .filter(|n| n.get("Relation Name").and_then(Value::as_str) == Some("notes"))
        .map(|n| node_rows_examined(n))
        .sum();
    let cte_scan_examined: u64 = branch_nodes
        .iter()
        .filter(|n| {
            n.get("Node Type").and_then(Value::as_str) == Some("CTE Scan")
                && n.get("CTE Name").and_then(Value::as_str) == Some("decoded_notes")
        })
        .map(|n| node_rows_examined(n))
        .sum();
    let decoded_cte_examined: u64 = materialized_decoded
        .map(|cte| {
            let mut sub = Vec::new();
            collect_nodes(cte, &mut sub);
            sub.iter()
                .filter(|n| n.get("Relation Name").and_then(Value::as_str) == Some("notes"))
                .map(|n| node_rows_examined(n))
                .sum()
        })
        .unwrap_or(0);

    let total_new_rows_examined = notes_seq_examined
        .max(notes_examined_in_new_rows)
        .max(cte_scan_examined)
        .max(decoded_cte_examined);

    // Also verify the actual query result matches the seeded data.
    let result_rows = reader
        .query_all(SqlStatement::new(probe_sql.as_ref(), params))
        .await
        .expect("execute probe_messages_select");
    drop(reader);
    drop(sql);
    drop(stores);
    drop_schema(&url, &schema).await;

    assert_eq!(result_rows.len(), EXPECTED_NEW as usize);
    let max_examined = (EXPECTED_NEW as u64) + 32;
    assert!(
        total_new_rows_examined <= max_examined,
        "new_rows branch examined {total_new_rows_examined} rows (expected <= {max_examined} for {EXPECTED_NEW} rows after cursor out of {TOTAL_NOTES}); plan:\n{}",
        text_plan.join("\n")
    );
    assert!(
        notes_seq_examined >= EXPECTED_NEW as u64 && notes_examined_in_new_rows >= EXPECTED_NEW as u64,
        "expected new_rows branch to scan notes_seq and notes directly (notes_seq={notes_seq_examined}, notes={notes_examined_in_new_rows}); plan:\n{}",
        text_plan.join("\n")
    );
    assert!(
        materialized_decoded.is_none(),
        "decoded_notes CTE must not be materialized across stats and new_rows; plan:\n{}",
        text_plan.join("\n")
    );
}

fn assert_missing_migration_refusal(
    err: &RuntimeError,
    expected_operation: &str,
    expected_migration: &str,
) {
    assert!(
        matches!(
            err,
            RuntimeError::Storage(StorageError::Unsupported {
                capability: StorageCapability::Sql,
                operation,
                message,
            }) if operation == expected_operation && message.contains(expected_migration)
        ),
        "expected StorageError::Unsupported(Sql, {expected_operation:?}) naming {expected_migration:?}, got {err:?}"
    );
}

async fn pg_catalog_object_count(sql: &dyn SqlAccess, schema: &str, relnames: &[&str]) -> i64 {
    let mut reader = sql.reader().await.expect("catalog reader");
    let placeholders: Vec<String> = (0..relnames.len()).map(|i| format!("?{}", i + 2)).collect();
    let mut params = Vec::with_capacity(relnames.len() + 1);
    params.push(SqlValue::Text(schema.to_owned()));
    params.extend(
        relnames
            .iter()
            .map(|name| SqlValue::Text((*name).to_owned())),
    );
    let row = reader
        .query_row(SqlStatement::new(
            format!(
                "SELECT COUNT(*) AS n \
                 FROM pg_catalog.pg_class AS c \
                 JOIN pg_catalog.pg_namespace AS n ON n.oid = c.relnamespace \
                 WHERE n.nspname = ?1 AND c.relname IN ({})",
                placeholders.join(", ")
            ),
            params,
        ))
        .await
        .expect("query pg_catalog.pg_class")
        .expect("count row");
    row.i64("n").expect("count integer")
}

#[tokio::test]
async fn missing_channel_topic_migration_is_refused_and_creates_no_table() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("no_chan_topic");

    let mut store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open Postgres store");
    // Apply only 001 (channel_cursor), leaving 002 (channel_topic) unapplied.
    store
        .apply_pack_migrations(CommPack::NAME, &comm_postgres_migrations()[..1])
        .await
        .expect("apply comm migration 001 only");
    let stores = PostgresStores::new(store);
    take_test_claim(&stores, &schema, "missing-002-test").await;
    let sql = stores.sql_access();

    let chat = ChannelChat {
        namespace: "local",
        channel_kind: "telegram",
        chat_id: -1001,
    };

    let bind_err = bind_channel_topic_with_sql(sql.as_ref(), chat, "release", 10, "alice")
        .await
        .expect_err("bind_channel_topic must refuse when comm 002 channel_topic is missing");
    assert_missing_migration_refusal(
        &bind_err,
        "comm_channel_topic_missing_migration",
        "comm 002 channel_topic",
    );

    let by_slug_err = channel_topic_thread_with_sql(sql.as_ref(), chat, "release")
        .await
        .expect_err("channel_topic_thread must refuse when comm 002 channel_topic is missing");
    assert_missing_migration_refusal(
        &by_slug_err,
        "comm_channel_topic_missing_migration",
        "comm 002 channel_topic",
    );

    let by_thread_err = channel_topic_for_thread_with_sql(sql.as_ref(), chat, 10)
        .await
        .expect_err("channel_topic_for_thread must refuse when comm 002 channel_topic is missing");
    assert_missing_migration_refusal(
        &by_thread_err,
        "comm_channel_topic_missing_migration",
        "comm 002 channel_topic",
    );

    let created = pg_catalog_object_count(sql.as_ref(), &schema, &["comm_channel_topic"]).await;
    drop(sql);
    drop(stores);
    drop_schema(&url, &schema).await;

    assert_eq!(
        created, 0,
        "request path must not create comm_channel_topic when migration 002 is absent"
    );
}

#[tokio::test]
async fn missing_topics_migration_is_refused_and_creates_no_tables() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("no_topics");

    let mut store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open Postgres store");
    // Apply migrations 001..=003, leaving 004 (topics) unapplied.
    store
        .apply_pack_migrations(CommPack::NAME, &comm_postgres_migrations()[..3])
        .await
        .expect("apply comm migrations 001..=003 only");
    let stores = PostgresStores::new(store);
    take_test_claim(&stores, &schema, "missing-004-test").await;
    let sql = stores.sql_access();

    let companion_packs = vec!["kg".to_owned()];
    let runtime = KhiveRuntime::new(RuntimeConfig {
        db_path: None,
        packs: companion_packs.clone(),
        actor_id: Some(MAINTAINER.to_owned()),
        ..RuntimeConfig::no_embeddings()
    })
    .expect("companion runtime");
    let mut builder = VerbRegistryBuilder::new();
    builder.with_actor_id(Some(MAINTAINER.to_owned()));
    PackRegistry::register_packs(&companion_packs, runtime.clone(), &mut builder)
        .expect("register kg");
    builder.register(CommPack::with_sql(runtime.clone(), Arc::clone(&sql)));
    let registry = builder.build().expect("registry");

    let members_err = registry
        .dispatch_with_identity(
            "comm.topic_members",
            json!({"id": "release", "add": ["bob"]}),
            Some(caller("alice", "local")),
        )
        .await
        .expect_err("comm.topic_members must refuse when comm 004 topics is missing");
    assert_missing_migration_refusal(
        &members_err,
        "comm_topics_missing_migration",
        "comm 004 topics",
    );

    let by_slug_err = comm_topic_by_slug_with_sql(sql.as_ref(), "local", "release")
        .await
        .expect_err("comm_topic_by_slug must refuse when comm 004 topics is missing");
    assert_missing_migration_refusal(
        &by_slug_err,
        "comm_topics_missing_migration",
        "comm 004 topics",
    );

    let participant_err = comm_topic_has_participant_with_sql(
        sql.as_ref(),
        "00000000-0000-4000-8000-000000000001",
        "alice",
    )
    .await
    .expect_err("comm_topic_has_participant must refuse when comm 004 topics is missing");
    assert_missing_migration_refusal(
        &participant_err,
        "comm_topics_missing_migration",
        "comm 004 topics",
    );

    let created = pg_catalog_object_count(
        sql.as_ref(),
        &schema,
        &[
            "comm_topic",
            "comm_topic_member",
            "comm_topic_member_current",
        ],
    )
    .await;
    drop(registry);
    drop(runtime);
    drop(sql);
    drop(stores);
    drop_schema(&url, &schema).await;

    assert_eq!(
        created, 0,
        "request path must not create topic tables or index when migration 004 is absent"
    );
}

async fn pg_note_properties(sql: &dyn SqlAccess, id: &str) -> (Value, i64) {
    let mut reader = sql.reader().await.expect("pg reader");
    let row = reader
        .query_row(SqlStatement::new(
            "SELECT properties, updated_at FROM {schema}.notes WHERE id = ?1",
            vec![SqlValue::Text(id.to_owned())],
        ))
        .await
        .expect("read pg note")
        .expect("pg note row");
    let properties = match row.get("properties") {
        Some(SqlValue::Text(text)) => serde_json::from_str(text).expect("properties json"),
        other => panic!("properties column: {other:?}"),
    };
    (properties, row.i64("updated_at").expect("updated_at"))
}

#[tokio::test]
async fn quarantine_readdress_moves_legacy_rows_on_postgres_once() {
    use khive_pack_comm::quarantine_readdress::{readdress_legacy_quarantine, QuarantineReaddress};

    let Some(f) = ParityFixture::open("quarantine_readdress").await else {
        return;
    };
    let pg = f.pg.sql.as_ref();
    let now_us = Utc::now().timestamp_micros();
    let legacy = Uuid::new_v4().to_string();
    let legacy_string_marker = Uuid::new_v4().to_string();
    let already = Uuid::new_v4().to_string();
    let deleted = Uuid::new_v4().to_string();
    let ordinary = Uuid::new_v4().to_string();
    let rows = [
        (
            &legacy,
            r#"{"direction":"inbound","to_actor":"alice","quarantined":true}"#,
            None,
        ),
        (
            &legacy_string_marker,
            r#"{"direction":"inbound","to_actor":"alice","quarantined":"true"}"#,
            None,
        ),
        (
            &already,
            r#"{"direction":"inbound","to_actor":"maintainer","quarantined":true}"#,
            None,
        ),
        (
            &deleted,
            r#"{"direction":"inbound","to_actor":"alice","quarantined":true}"#,
            Some(now_us),
        ),
        (
            &ordinary,
            r#"{"direction":"inbound","to_actor":"alice","quarantined":false}"#,
            None,
        ),
    ];
    for (id, properties, deleted_at) in rows {
        insert_note_row(
            pg,
            NoteRow {
                id,
                namespace: "local",
                kind: "message",
                content: "inbound",
                properties: Some(properties),
                created_at: now_us,
                deleted_at,
            },
        )
        .await;
    }
    let mut before = BTreeMap::new();
    for (id, _, _) in rows {
        before.insert(id.clone(), pg_note_properties(pg, id).await);
    }
    // A quarantined message whose `to_actor` is not text is neither moved nor counted.
    let untyped = Uuid::new_v4().to_string();
    insert_note_row(
        pg,
        NoteRow {
            id: &untyped,
            namespace: "local",
            kind: "message",
            content: "inbound",
            properties: Some(r#"{"direction":"inbound","to_actor":7,"quarantined":true}"#),
            created_at: now_us,
            deleted_at: None,
        },
    )
    .await;
    let untyped_before = pg_note_properties(pg, &untyped).await;
    // A legacy quarantine in another namespace is neither moved nor counted by this namespace's
    // step.
    let elsewhere = Uuid::new_v4().to_string();
    insert_note_row(
        pg,
        NoteRow {
            id: &elsewhere,
            namespace: "elsewhere",
            kind: "message",
            content: "inbound",
            properties: Some(r#"{"direction":"inbound","to_actor":"alice","quarantined":true}"#),
            created_at: now_us,
            deleted_at: None,
        },
    )
    .await;
    let elsewhere_before = pg_note_properties(pg, &elsewhere).await;

    // No configured actor: nothing moves and nothing is recorded. The count covers every live
    // quarantined message in the namespace whose `to_actor` is text, the one already naming the
    // maintainer included; the deleted, ordinary, untyped and other-namespace rows are not counted.
    assert_eq!(
        readdress_legacy_quarantine(pg, "local", None)
            .await
            .expect("no actor"),
        QuarantineReaddress::NoConfiguredActor { remaining: 3 }
    );
    assert_eq!(table_count(pg, "comm_maintenance").await, 0);
    for (id, _, _) in rows {
        assert_eq!(pg_note_properties(pg, id).await, before[id.as_str()]);
    }

    assert_eq!(
        readdress_legacy_quarantine(pg, "local", Some(MAINTAINER))
            .await
            .expect("readdress"),
        QuarantineReaddress::Completed { moved: 2 }
    );
    for id in [&legacy, &legacy_string_marker] {
        let (properties, _) = pg_note_properties(pg, id).await;
        assert_eq!(properties["to_actor"], MAINTAINER);
        assert_eq!(properties["quarantine_readdressed_from"], "alice");
    }
    for id in [&already, &deleted, &ordinary] {
        assert_eq!(pg_note_properties(pg, id).await, before[id.as_str()]);
    }
    assert_eq!(pg_note_properties(pg, &untyped).await, untyped_before);
    assert_eq!(pg_note_properties(pg, &elsewhere).await, elsewhere_before);
    assert_eq!(table_count(pg, "comm_maintenance").await, 1);

    // A second run reads the record and changes nothing.
    let mut after = BTreeMap::new();
    for (id, _, _) in rows {
        after.insert(id.clone(), pg_note_properties(pg, id).await);
    }
    assert_eq!(
        readdress_legacy_quarantine(pg, "local", Some(MAINTAINER))
            .await
            .expect("second run"),
        QuarantineReaddress::AlreadyDone
    );
    for (id, _, _) in rows {
        assert_eq!(pg_note_properties(pg, id).await, after[id.as_str()]);
    }
    assert_eq!(table_count(pg, "comm_maintenance").await, 1);
    assert_eq!(pg_note_properties(pg, &elsewhere).await, elsewhere_before);

    // Control: the other namespace's own step moves its message and records that namespace.
    assert_eq!(
        readdress_legacy_quarantine(pg, "elsewhere", Some(MAINTAINER))
            .await
            .expect("other namespace"),
        QuarantineReaddress::Completed { moved: 1 }
    );
    let (properties, _) = pg_note_properties(pg, &elsewhere).await;
    assert_eq!(properties["to_actor"], MAINTAINER);
    assert_eq!(properties["quarantine_readdressed_from"], "alice");
    assert_eq!(table_count(pg, "comm_maintenance").await, 2);

    f.cleanup().await;
}
