//! Live Postgres and SQLite parity tests for every runtime statement of the GTD pack.

#![cfg(feature = "postgres")]

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use khive_db_postgres::{OpenMode, PostgresStore, PostgresStores, WriterClaimStatus};
use khive_pack_gtd::handlers::{
    atomic_gtd_transition_with_sql, duplicate, ensure_audit_schema_with_sql,
    gtd_noop_assertion_statement_for_dialect, gtd_transition_statement_for_dialect,
    write_audit_record_with_sql,
};
use khive_pack_gtd::queries::{adapt_prepared_gtd_event, select, select_by_name, Query};
use khive_pack_gtd::GtdPack;
use khive_pack_kg::KgPack;
use khive_runtime::gtd_audit::{prepare_gtd_write, GtdWrite};
use khive_runtime::{
    KhiveRuntime, Namespace, RequestIdentity, RuntimeConfig, RuntimeError, VerbRegistry,
    VerbRegistryBuilder,
};
use khive_storage::{
    render_sql, Note, NoteStore, PackPostgresMigration, PostgresUrl, SqlAccess, SqlDialect, SqlRow,
    SqlStatement, SqlValue, StorageError,
};
use khive_types::Pack;
use serde_json::{json, Value};
use uuid::Uuid;

const CURRENT_TS: i64 = 1_790_208_000_000_000;

fn gtd_postgres_migrations() -> &'static [PackPostgresMigration] {
    GtdPack::SCHEMA_PLAN
        .expect("gtd pack declares a schema plan")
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
    format!("khive_gtds_{short_label}_{}", &suffix[..12])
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

fn text_col<'a>(row: &'a SqlRow, name: &str) -> &'a str {
    match row.get(name) {
        Some(SqlValue::Text(value)) => value,
        other => panic!("expected TEXT column {name}, got {other:?}"),
    }
}

fn opt_text_col(row: &SqlRow, name: &str) -> Option<String> {
    match row.get(name) {
        Some(SqlValue::Text(value)) => Some(value.clone()),
        Some(SqlValue::Null) | None => None,
        other => panic!("expected nullable TEXT column {name}, got {other:?}"),
    }
}

fn int_col(row: &SqlRow, name: &str) -> i64 {
    match row.get(name) {
        Some(SqlValue::Integer(value)) => *value,
        other => panic!("expected INTEGER column {name}, got {other:?}"),
    }
}

fn table_sql(sql: &dyn SqlAccess, template: &str) -> String {
    match sql.dialect() {
        SqlDialect::Sqlite => render_sql(template, SqlDialect::Sqlite, None).expect("sqlite sql"),
        SqlDialect::Postgres => template.to_owned(),
    }
}

struct SeedRow<'a> {
    id: Uuid,
    namespace: &'a str,
    kind: &'a str,
    properties: Option<&'a str>,
    created_at: i64,
    updated_at: i64,
    deleted_at: Option<i64>,
}

async fn seed_raw_note(sql: &dyn SqlAccess, row: &SeedRow<'_>) {
    let stmt = SqlStatement::new(
        table_sql(
            sql,
            "INSERT INTO {schema}.notes \
             (id, namespace, kind, status, name, content, properties, created_at, updated_at, deleted_at) \
             VALUES (?1, ?2, ?3, 'active', 'fixture', 'fixture body', ?4, ?5, ?6, ?7)",
        ),
        vec![
            SqlValue::Text(row.id.to_string()),
            SqlValue::Text(row.namespace.to_owned()),
            SqlValue::Text(row.kind.to_owned()),
            row.properties
                .map_or(SqlValue::Null, |p| SqlValue::Text(p.to_owned())),
            SqlValue::Integer(row.created_at),
            SqlValue::Integer(row.updated_at),
            row.deleted_at.map_or(SqlValue::Null, SqlValue::Integer),
        ],
    );
    let mut writer = sql.writer().await.expect("seed writer");
    writer.execute(stmt).await.expect("seed note row");
}

async fn read_note_row(sql: &dyn SqlAccess, id: Uuid) -> SqlRow {
    let stmt = SqlStatement::new(
        table_sql(
            sql,
            "SELECT id, namespace, kind, properties, created_at, updated_at, version, deleted_at \
             FROM {schema}.notes WHERE id = ?1",
        ),
        vec![SqlValue::Text(id.to_string())],
    );
    let mut reader = sql.reader().await.expect("read note reader");
    reader
        .query_row(stmt)
        .await
        .expect("read note query")
        .expect("seeded note row must exist")
}

async fn read_audit_rows(sql: &dyn SqlAccess, note_id: Uuid) -> Vec<SqlRow> {
    let stmt = SqlStatement::new(
        table_sql(
            sql,
            "SELECT note_id, from_state, to_state, note, at, namespace \
             FROM {schema}.gtd_lifecycle_audit \
             WHERE note_id = ?1 \
             ORDER BY at ASC, from_state ASC, to_state ASC",
        ),
        vec![SqlValue::Text(note_id.to_string())],
    );
    let mut reader = sql.reader().await.expect("audit reader");
    reader.query_all(stmt).await.expect("read audit rows")
}

async fn read_event_rows(sql: &dyn SqlAccess, target_id: Uuid) -> Vec<SqlRow> {
    let stmt = SqlStatement::new(
        table_sql(
            sql,
            "SELECT verb, kind, outcome, namespace, actor, target_id, payload \
             FROM {schema}.events \
             WHERE target_id = ?1 \
             ORDER BY created_at ASC, id ASC",
        ),
        vec![SqlValue::Text(target_id.to_string())],
    );
    let mut reader = sql.reader().await.expect("events reader");
    reader.query_all(stmt).await.expect("read event rows")
}

struct BackendInstance {
    sql: Arc<dyn SqlAccess>,
    runtime: KhiveRuntime,
    registry: VerbRegistry,
}

impl BackendInstance {
    fn new_sqlite(extra_visible: &[&str]) -> Self {
        let runtime = KhiveRuntime::new(RuntimeConfig {
            db_path: None,
            packs: vec!["kg".to_owned(), GtdPack::NAME.to_owned()],
            brain_profile: None,
            actor_id: Some("tester".to_owned()),
            ..RuntimeConfig::no_embeddings()
        })
        .expect("in-memory SQLite runtime");
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some("tester".to_owned()));
        if !extra_visible.is_empty() {
            builder.with_visible_namespaces(
                extra_visible
                    .iter()
                    .map(|ns| Namespace::parse(ns).expect("valid namespace"))
                    .collect(),
            );
        }
        builder.register(KgPack::new(runtime.clone()));
        builder.register(GtdPack::new(runtime.clone()));
        let registry = builder.build().expect("SQLite GTD registry");
        registry
            .apply_schema_plans_with_map(&Default::default(), runtime.backend())
            .expect("apply SQLite schema plans");
        Self {
            sql: runtime.sql(),
            runtime,
            registry,
        }
    }

    async fn new_postgres(
        url: &PostgresUrl,
        schema: &str,
        extra_visible: &[&str],
        apply_migrations: bool,
        take_claim: bool,
    ) -> (Self, PostgresStores) {
        let mut store = PostgresStore::open(url, schema, OpenMode::ReadWrite)
            .await
            .expect("open Postgres store");
        if apply_migrations {
            store
                .apply_pack_migrations(GtdPack::NAME, gtd_postgres_migrations())
                .await
                .expect("apply GTD Postgres migrations");
        }
        let stores = PostgresStores::new(store);
        if take_claim {
            take_test_claim(&stores, schema, "gtd-test").await;
        }
        let sql = stores.sql_access();
        assert_eq!(sql.dialect(), SqlDialect::Postgres);

        let runtime = KhiveRuntime::new(RuntimeConfig {
            db_path: None,
            packs: vec!["kg".to_owned()],
            brain_profile: None,
            actor_id: Some("tester".to_owned()),
            ..RuntimeConfig::no_embeddings()
        })
        .expect("in-memory companion runtime");
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some("tester".to_owned()));
        if !extra_visible.is_empty() {
            builder.with_visible_namespaces(
                extra_visible
                    .iter()
                    .map(|ns| Namespace::parse(ns).expect("valid namespace"))
                    .collect(),
            );
        }
        builder.register(KgPack::new(runtime.clone()));
        builder.register(GtdPack::with_sql(runtime.clone(), Arc::clone(&sql)));
        let registry = builder.build().expect("Postgres GTD registry");
        registry
            .apply_schema_plans_with_map(&Default::default(), runtime.backend())
            .expect("apply companion schema plans");
        (
            Self {
                sql,
                runtime,
                registry,
            },
            stores,
        )
    }

    async fn call(&self, verb: &str, params: Value) -> Value {
        self.registry
            .dispatch(verb, params.clone())
            .await
            .unwrap_or_else(|e| panic!("[{:?}] {verb} {params}: {e}", self.sql.dialect()))
    }

    async fn call_as(&self, actor: &str, visible: &[&str], verb: &str, params: Value) -> Value {
        let identity = RequestIdentity {
            namespace: "local".to_owned(),
            actor_id: Some(actor.to_owned()),
            visible_namespaces: visible.iter().map(|s| (*s).to_owned()).collect(),
            ..Default::default()
        };
        self.registry
            .dispatch_with_identity(verb, params.clone(), Some(identity))
            .await
            .unwrap_or_else(|e| panic!("[{:?}] {verb} {params}: {e}", self.sql.dialect()))
    }
}

struct ParityFixture {
    sqlite: BackendInstance,
    pg: BackendInstance,
    pg_stores: PostgresStores,
    url: PostgresUrl,
    schema: String,
}

impl ParityFixture {
    async fn open(label: &str, extra_visible: &[&str]) -> Option<Self> {
        let url = live_url()?;
        let schema = fresh_schema(label);
        let (pg, pg_stores) =
            BackendInstance::new_postgres(&url, &schema, extra_visible, true, true).await;
        let sqlite = BackendInstance::new_sqlite(extra_visible);
        Some(Self {
            sqlite,
            pg,
            pg_stores,
            url,
            schema,
        })
    }

    async fn seed_note(&self, row: SeedRow<'_>) {
        seed_raw_note(self.sqlite.sql.as_ref(), &row).await;
        seed_raw_note(self.pg.sql.as_ref(), &row).await;
    }

    async fn call_both(&self, verb: &str, params: Value) -> (Value, Value) {
        let sq = self.sqlite.call(verb, params.clone()).await;
        let pg = self.pg.call(verb, params).await;
        (sq, pg)
    }

    async fn cleanup(self) {
        let url = self.url;
        let schema = self.schema;
        drop(self.pg);
        drop(self.pg_stores);
        drop(self.sqlite);
        drop_schema(&url, &schema).await;
    }
}

fn normalize_repair_timestamps(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for (k, v) in map.iter_mut() {
                if k == "at" && v.is_i64() {
                    *v = json!("<ts>");
                } else {
                    normalize_repair_timestamps(v);
                }
            }
        }
        Value::Array(items) => {
            for item in items.iter_mut() {
                normalize_repair_timestamps(item);
            }
        }
        _ => {}
    }
}

// =============================================================================
// 1. Every statement selects for both dialects and prepares on live Postgres
// =============================================================================

fn sample_params_for(query: Query) -> Vec<Vec<SqlValue>> {
    let t = |s: &str| SqlValue::Text(s.to_owned());
    let i = SqlValue::Integer;
    let id = Uuid::new_v4().to_string();
    let partner = Uuid::new_v4().to_string();
    match query {
        Query::TaskLifecycleAuditDdl
        | Query::TaskLifecycleAuditNoteIndex
        | Query::TaskLifecycleAuditTableInfo
        | Query::TaskLifecycleAuditAddNamespace => vec![vec![]],
        Query::TaskLifecycleAuditInsert => vec![
            vec![
                t(&id),
                t("inbox"),
                t("next"),
                t("note"),
                i(CURRENT_TS),
                t("local"),
            ],
            vec![
                t(&id),
                t("next"),
                t("done"),
                SqlValue::Null,
                i(CURRENT_TS + 1),
                SqlValue::Null,
            ],
        ],
        Query::TaskTransitionUpdate => vec![
            vec![
                t(r#"{"status":"next"}"#),
                i(CURRENT_TS + 10),
                t(&id),
                i(CURRENT_TS),
                SqlValue::Null,
                t("inbox"),
                i(1),
            ],
            vec![
                t(r#"{"status":"next"}"#),
                i(CURRENT_TS + 10),
                t(&id),
                i(CURRENT_TS),
                i(CURRENT_TS + 5),
                t("inbox"),
                i(1),
            ],
        ],
        Query::TaskTransitionUpdateDuplicate => vec![vec![
            t(&format!(
                r#"{{"status":"cancelled","duplicate_of":"{partner}"}}"#
            )),
            i(CURRENT_TS + 10),
            t(&id),
            i(CURRENT_TS),
            SqlValue::Null,
            t("inbox"),
            i(1),
            t(&partner),
        ]],
        Query::TaskNoopAssertion => vec![
            vec![t(&id), i(CURRENT_TS), SqlValue::Null, t("inbox"), i(1)],
            vec![t(&id), i(CURRENT_TS), i(CURRENT_TS + 5), t("inbox"), i(1)],
        ],
        Query::TaskNoopAssertionDuplicate => vec![vec![
            t(&id),
            i(CURRENT_TS),
            SqlValue::Null,
            t("cancelled"),
            i(1),
            t(&partner),
            t(&partner),
        ]],
        Query::TaskRepairSnapshot => vec![vec![t(&id)]],
        Query::TaskRepairUpdate => vec![
            vec![
                t(&id),
                t(r#"{"status":"archived"}"#),
                i(1),
                i(100),
                i(CURRENT_TS),
                t("integer"),
                t("integer"),
                i(1),
                i(CURRENT_TS),
                i(0),
                SqlValue::Null,
                i(1),
                t("done"),
                t(r#"{"originals":{},"last":{"at":1,"actor":"tester","changes":{}}}"#),
            ],
            vec![
                t(&id),
                SqlValue::Null,
                i(1),
                i(100),
                i(200),
                t("integer"),
                t("integer"),
                i(0),
                SqlValue::Null,
                i(1),
                i(CURRENT_TS),
                i(0),
                SqlValue::Null,
                t(r#"{"originals":{},"last":{"at":1,"actor":"tester","changes":{}}}"#),
            ],
        ],
        Query::TaskTimestampCensus => vec![vec![t(r#"["local","foreign"]"#)]],
        Query::TaskTimestampCandidates => vec![
            vec![t(r#"["local"]"#), SqlValue::Null, SqlValue::Null, i(10)],
            vec![t(r#"["local","foreign"]"#), t("local"), t(&id), i(10)],
        ],
        Query::GtdEventInsert => vec![
            vec![
                t(&Uuid::new_v4().to_string()),
                t("local"),
                t("gtd.transition"),
                t("note"),
                t("tester"),
                t("task_transitioned"),
                t("success"),
                t("{}"),
                i(1),
                SqlValue::Null,
                i(0),
                t(&id),
                SqlValue::Null,
                SqlValue::Null,
                SqlValue::Null,
                i(CURRENT_TS),
                SqlValue::Null,
                SqlValue::Null,
            ],
            vec![
                t(&Uuid::new_v4().to_string()),
                t("local"),
                t("gtd.repair"),
                t("note"),
                t("tester"),
                t("note_updated"),
                t("success"),
                t("{}"),
                i(1),
                i(2),
                i(15),
                t(&id),
                t(&Uuid::new_v4().to_string()),
                t("gtd_atomic_batch"),
                t(&Uuid::new_v4().to_string()),
                i(CURRENT_TS),
                i(0),
                t("literal"),
            ],
        ],
        Query::GtdEventObservationInsert => vec![vec![
            t(&Uuid::new_v4().to_string()),
            t(&id),
            t("note"),
            t("target"),
            i(0),
        ]],
    }
}

#[tokio::test]
async fn every_statement_selects_for_both_dialects_and_prepares_on_live_postgres() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("prepare_all");

    // Verify every file under sql/*.sql is registered in Query::ALL.
    let sql_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("sql");
    let mut disk_names = BTreeSet::new();
    for entry in std::fs::read_dir(&sql_dir).expect("read sql directory") {
        let path = entry.expect("sql entry").path();
        if path.extension().is_some_and(|e| e == "sql") {
            let stem = path
                .file_stem()
                .expect("file stem")
                .to_string_lossy()
                .into_owned();
            disk_names.insert(stem);
        }
    }
    let registered: BTreeSet<String> = Query::ALL.iter().map(|q| q.name().to_owned()).collect();
    for name in &disk_names {
        assert!(
            registered.contains(name),
            "sql/{name}.sql is missing from Query::ALL"
        );
    }

    let mut store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open postgres store");
    store
        .apply_pack_migrations(GtdPack::NAME, gtd_postgres_migrations())
        .await
        .expect("apply gtd postgres migrations");
    let stores = PostgresStores::new(store);
    take_test_claim(&stores, &schema, "prepare-all").await;
    let pg_sql = stores.sql_access();

    for &query in Query::ALL {
        let name = query.name();
        let sqlite_text = select_by_name(name, SqlDialect::Sqlite)
            .unwrap_or_else(|| panic!("missing SQLite selection for {name}"));
        let pg_text = select_by_name(name, SqlDialect::Postgres)
            .unwrap_or_else(|| panic!("missing Postgres selection for {name}"));
        assert!(
            !sqlite_text.contains("{schema}"),
            "SQLite text for {name} still contains {{schema}}"
        );
        let rendered_pg = render_sql(&pg_text, SqlDialect::Postgres, Some(&schema))
            .unwrap_or_else(|e| panic!("render_sql failed for {name}: {e}"));
        assert!(
            rendered_pg.contains(&format!("\"{schema}\".")),
            "rendered Postgres SQL for {name} missing schema qualification"
        );

        let samples = sample_params_for(query);
        assert!(!samples.is_empty(), "missing sample params for {name}");
        for params in samples {
            match query {
                Query::TaskLifecycleAuditDdl
                | Query::TaskLifecycleAuditNoteIndex
                | Query::TaskLifecycleAuditAddNamespace => {
                    let mut writer = pg_sql.writer().await.expect("ddl writer");
                    writer
                        .execute_script(pg_text.clone().into_owned())
                        .await
                        .unwrap_or_else(|e| panic!("DDL {name} failed on Postgres: {e}"));
                }
                Query::TaskLifecycleAuditTableInfo
                | Query::TaskNoopAssertion
                | Query::TaskNoopAssertionDuplicate
                | Query::TaskRepairSnapshot
                | Query::TaskTimestampCensus
                | Query::TaskTimestampCandidates => {
                    let mut reader = pg_sql.reader().await.expect("read query reader");
                    reader
                        .query_all(SqlStatement::new(pg_text.clone().into_owned(), params))
                        .await
                        .unwrap_or_else(|e| panic!("SELECT {name} failed on Postgres: {e}"));
                }
                Query::TaskLifecycleAuditInsert
                | Query::TaskTransitionUpdate
                | Query::TaskTransitionUpdateDuplicate
                | Query::TaskRepairUpdate
                | Query::GtdEventInsert
                | Query::GtdEventObservationInsert => {
                    let mut writer = pg_sql.writer().await.expect("dml writer");
                    writer
                        .execute(SqlStatement::new(pg_text.clone().into_owned(), params))
                        .await
                        .unwrap_or_else(|e| panic!("DML {name} failed on Postgres: {e}"));
                }
            }
        }
    }

    drop(pg_sql);
    drop(stores);
    drop_schema(&url, &schema).await;
}

// =============================================================================
// 2. Unclaimed Postgres writes are refused by name and write nothing
// =============================================================================

#[tokio::test]
async fn unclaimed_postgres_write_is_refused_and_writes_nothing() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("unclaimed");

    let (pg, stores) = BackendInstance::new_postgres(&url, &schema, &[], true, false).await;
    assert_eq!(
        stores.writer_claim_status(),
        WriterClaimStatus::None,
        "test starts without writer claim"
    );

    // Seed one task using a separate claimed handle so we can attempt repairs and transitions
    // through the unclaimed handle.
    let task_id = Uuid::new_v4();
    {
        let mut seed_store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open seed store");
        let _ = &mut seed_store;
        let seed_stores = PostgresStores::new(seed_store);
        take_test_claim(&seed_stores, &schema, "seeder").await;
        seed_raw_note(
            seed_stores.sql_access().as_ref(),
            &SeedRow {
                id: task_id,
                namespace: "local",
                kind: "task",
                properties: Some(r#"{"status":"archived"}"#),
                created_at: 100,
                updated_at: CURRENT_TS,
                deleted_at: None,
            },
        )
        .await;
        seed_stores
            .release_writer_claim()
            .await
            .expect("release seeder claim");
    }

    // 1. gtd.repair(apply=true) refuses with StorageError::Conflict and leaves the row untouched.
    let repair_err = pg
        .registry
        .dispatch(
            "gtd.repair",
            json!({
                "apply": true,
                "items": [{
                    "id": task_id.to_string(),
                    "changes": {
                        "created_at": {"observed": "100", "value": CURRENT_TS},
                        "status": {"observed": "\"archived\"", "value": "done"}
                    }
                }]
            }),
        )
        .await
        .expect_err("unclaimed gtd.repair(apply=true) must be refused");
    assert!(
        matches!(
            repair_err,
            RuntimeError::Storage(StorageError::Conflict { .. })
        ),
        "expected StorageError::Conflict, got {repair_err:?}"
    );

    // 2. atomic_gtd_transition_with_sql refuses with StorageError::Conflict.
    let token = pg.runtime.authorize(Namespace::local()).expect("token");
    let mut snapshot = Note::new("local", "task", "fixture");
    snapshot.id = task_id;
    snapshot.created_at = 100;
    snapshot.updated_at = CURRENT_TS;
    snapshot.version = 1;
    snapshot.properties = Some(json!({"status": "archived"}));
    let trans_err = atomic_gtd_transition_with_sql(
        &pg.sql,
        &token,
        &snapshot,
        GtdWrite::Transition {
            from_status: "archived".into(),
            to_status: "done".into(),
        },
        &json!({"status": "done"}),
        CURRENT_TS + 1,
        None,
    )
    .await
    .expect_err("unclaimed atomic_gtd_transition_with_sql must be refused");
    assert!(
        matches!(
            trans_err,
            RuntimeError::Storage(StorageError::Conflict { .. })
        ),
        "expected StorageError::Conflict, got {trans_err:?}"
    );

    // 3. write_audit_record_with_sql degrades cleanly (returns false) and writes nothing.
    assert!(
        !write_audit_record_with_sql(pg.sql.as_ref(), task_id, "inbox", "next", None, "local")
            .await
    );

    // Verify nothing was mutated.
    let after = read_note_row(pg.sql.as_ref(), task_id).await;
    assert_eq!(int_col(&after, "created_at"), 100);
    assert_eq!(int_col(&after, "version"), 1);
    assert!(read_audit_rows(pg.sql.as_ref(), task_id).await.is_empty());
    assert!(read_event_rows(pg.sql.as_ref(), task_id).await.is_empty());

    // After taking the writer claim, the same repair succeeds.
    take_test_claim(&stores, &schema, "gtd-claimed").await;
    let applied = pg
        .call(
            "gtd.repair",
            json!({
                "apply": true,
                "items": [{
                    "id": task_id.to_string(),
                    "changes": {
                        "created_at": {"observed": "100", "value": CURRENT_TS},
                        "status": {"observed": "\"archived\"", "value": "done"}
                    }
                }]
            }),
        )
        .await;
    assert_eq!(applied["applied"], 1);
    assert_eq!(read_audit_rows(pg.sql.as_ref(), task_id).await.len(), 1);
    assert_eq!(read_event_rows(pg.sql.as_ref(), task_id).await.len(), 1);

    drop(pg);
    drop(stores);
    drop_schema(&url, &schema).await;
}

// =============================================================================
// 3. gtd.census parity: magnitude buckets, raw comparison, multi-namespace
// =============================================================================

#[tokio::test]
async fn census_magnitude_buckets_and_raw_comparison_match_sqlite() {
    let Some(fx) = ParityFixture::open("census_buckets", &["foreign"]).await else {
        return;
    };

    let boundaries = [
        0_i64,
        999_999_999,
        -999_999_999,
        1_000_000_000,
        -1_000_000_000,
        9_999_999_999,
        -9_999_999_999,
        10_000_000_000,
        -10_000_000_000,
        999_999_999_999,
        -999_999_999_999,
        1_000_000_000_000,
        -1_000_000_000_000,
        9_999_999_999_999,
        -9_999_999_999_999,
        10_000_000_000_000,
        -10_000_000_000_000,
        999_999_999_999_999,
        -999_999_999_999_999,
        1_000_000_000_000_000,
        -1_000_000_000_000_000,
        9_999_999_999_999_999,
        -9_999_999_999_999_999,
        10_000_000_000_000_000,
        -10_000_000_000_000_000,
        i64::MAX,
        i64::MIN,
    ];
    for value in boundaries {
        let props = json!({"status": "archived", "archived_at": value}).to_string();
        fx.seed_note(SeedRow {
            id: Uuid::new_v4(),
            namespace: "local",
            kind: "task",
            properties: Some(&props),
            created_at: value,
            updated_at: CURRENT_TS,
            deleted_at: None,
        })
        .await;
    }

    // Nonnumeric, null, absent, float, and comparison edge cases.
    let cases = [
        ("local", "task", None, CURRENT_TS, None),
        (
            "local",
            "task",
            Some(r#"{"status":"next"}"#),
            CURRENT_TS,
            None,
        ),
        (
            "local",
            "task",
            Some(r#"{"status":"done","archived_at":null}"#),
            CURRENT_TS,
            None,
        ),
        (
            "local",
            "task",
            Some(r#"{"status":"done","archived_at":"1772323200"}"#),
            CURRENT_TS,
            None,
        ),
        (
            "local",
            "task",
            Some(r#"{"status":"done","archived_at":true}"#),
            CURRENT_TS,
            None,
        ),
        (
            "local",
            "task",
            Some(r#"{"status":"done","archived_at":{"v":1}}"#),
            CURRENT_TS,
            None,
        ),
        (
            "local",
            "task",
            Some(r#"{"status":"done","archived_at":1772323200.5}"#),
            1_772_323_201,
            None,
        ),
        ("local", "task", Some(r#"[1, 2, 3]"#), CURRENT_TS, None),
        // created_at > archived_at (raw) in foreign visible namespace.
        (
            "foreign",
            "task",
            Some(r#"{"status":"archived","archived_at":1772323200000}"#),
            CURRENT_TS,
            None,
        ),
        // created_at < archived_at (raw) in foreign visible namespace.
        (
            "foreign",
            "task",
            Some(r#"{"status":"archived","archived_at":9999999999999999}"#),
            1_772_323_200,
            None,
        ),
        // Invisible namespace must be excluded.
        (
            "hidden",
            "task",
            Some(r#"{"status":"inbox","archived_at":1}"#),
            0,
            None,
        ),
        // Soft-deleted task must be excluded.
        (
            "local",
            "task",
            Some(r#"{"status":"inbox","archived_at":1}"#),
            0,
            Some(CURRENT_TS),
        ),
        // Non-task note must be excluded.
        (
            "local",
            "observation",
            Some(r#"{"status":"inbox","archived_at":1}"#),
            0,
            None,
        ),
    ];
    for (ns, kind, props, created_at, deleted_at) in cases {
        fx.seed_note(SeedRow {
            id: Uuid::new_v4(),
            namespace: ns,
            kind,
            properties: props,
            created_at,
            updated_at: CURRENT_TS,
            deleted_at,
        })
        .await;
    }

    let (sq, pg) = fx.call_both("gtd.census", json!({})).await;
    assert_eq!(sq, pg, "gtd.census aggregate parity mismatch");
    assert_eq!(
        pg["scope"]["namespaces"],
        json!(["foreign", "local", "tester"])
    );
    assert!(pg["created_at_gt_archived_at_raw"].as_u64().unwrap() >= 2);

    fx.cleanup().await;
}

// =============================================================================
// 4. gtd.census candidates pagination, ordering, and raw JSON source parity
// =============================================================================

#[tokio::test]
async fn census_candidates_pagination_ordering_and_raw_json_sources_match_sqlite() {
    let Some(fx) = ParityFixture::open("census_cand", &["alpha", "zeta"]).await else {
        return;
    };

    // Fixed UUIDs to pin lexicographical COLLATE "C" / BINARY ordering across namespaces.
    let fixtures = [
        (
            Uuid::parse_str("00000000-0000-4000-8000-000000000002").unwrap(),
            "alpha",
            Some(r#"{"status":"archived","archived_at":1772323200000}"#),
            1_772_323_200_i64,
            CURRENT_TS,
        ),
        (
            Uuid::parse_str("00000000-0000-4000-8000-000000000001").unwrap(),
            "alpha",
            Some(r#"{"status":null,"archived_at":null}"#),
            0,
            CURRENT_TS,
        ),
        (
            Uuid::parse_str("00000000-0000-4000-8000-000000000003").unwrap(),
            "local",
            None,
            CURRENT_TS,
            42,
        ),
        (
            Uuid::parse_str("00000000-0000-4000-8000-000000000004").unwrap(),
            "local",
            Some(r#"{"status":123,"archived_at":"not-a-number"}"#),
            i64::MAX,
            CURRENT_TS,
        ),
        (
            Uuid::parse_str("00000000-0000-4000-8000-000000000005").unwrap(),
            "zeta",
            Some(r#"{"status":"next"}"#),
            -1_000_000_000,
            CURRENT_TS,
        ),
        // Normal 16-digit task must NOT appear in candidates even if archived_at is 13 digits.
        (
            Uuid::parse_str("00000000-0000-4000-8000-000000000006").unwrap(),
            "local",
            Some(r#"{"status":"done","archived_at":1772323200000}"#),
            CURRENT_TS,
            CURRENT_TS,
        ),
    ];
    for (id, ns, props, created, updated) in fixtures {
        fx.seed_note(SeedRow {
            id,
            namespace: ns,
            kind: "task",
            properties: props,
            created_at: created,
            updated_at: updated,
            deleted_at: None,
        })
        .await;
    }

    let mut cursor: Option<Value> = None;
    let mut total_rows = 0usize;
    loop {
        let mut params = json!({"include_candidates": true, "limit": 2});
        if let Some(c) = cursor.take() {
            params["cursor"] = c;
        }
        let (sq, pg) = fx.call_both("gtd.census", params).await;
        assert_eq!(sq, pg, "candidate page parity mismatch");
        let rows = pg["candidates"]["rows"].as_array().unwrap();
        total_rows += rows.len();
        let next = &pg["candidates"]["next_cursor"];
        if next.is_null() {
            break;
        }
        cursor = Some(next.clone());
    }
    assert_eq!(total_rows, 5, "all 5 anomalous candidates must be paged");

    fx.cleanup().await;
}

#[tokio::test]
async fn census_candidates_validate_once_and_keep_raw_json_tokens() {
    let Some(fx) = ParityFixture::open("census_tokens", &[]).await else {
        return;
    };
    let sql = fx.pg.sql.as_ref();
    // SQLite rejects malformed JSON. Check the Postgres statement directly and
    // distinguish a missing field (SQL NULL) from a JSON null (the text "null").
    let cases = [
        (None, None, None, "null"),
        (Some("{"), None, None, "null"),
        (Some("[]"), None, None, "null"),
        (Some("{}"), None, None, "null"),
        (
            Some(r#"{"status":null,"archived_at":null}"#),
            Some("null"),
            Some("null"),
            "null",
        ),
        (
            Some(r#"{"status":"a","status":"b","archived_at":1.2300e+9}"#),
            Some(r#""b""#),
            Some("1.2300e+9"),
            "magnitude_10_digits",
        ),
        (
            Some(r#"{"archived_at":"1e9"}"#),
            None,
            Some(r#""1e9""#),
            "nonnumeric",
        ),
    ];
    for (id, (properties, ..)) in (1_u128..).zip(cases) {
        seed_raw_note(
            sql,
            &SeedRow {
                id: Uuid::from_u128(id),
                namespace: "local",
                kind: "task",
                properties,
                created_at: 0,
                updated_at: CURRENT_TS,
                deleted_at: None,
            },
        )
        .await;
    }
    let query = Query::TaskTimestampCandidates;
    let stmt = select(query, SqlDialect::Postgres);
    let params = sample_params_for(query).remove(0);
    let mut reader = sql.reader().await.unwrap();
    let explain = format!("EXPLAIN (VERBOSE, COSTS OFF)\n{stmt}");
    let rows = reader
        .query_all(SqlStatement::new(stmt.into_owned(), params.clone()))
        .await
        .unwrap();
    assert_eq!(rows.len(), cases.len());
    for (row, (input, status, archived, bucket)) in rows.iter().zip(cases) {
        assert_eq!(
            opt_text_col(row, "stored_status_json").as_deref(),
            status,
            "{input:?}"
        );
        assert_eq!(
            opt_text_col(row, "archived_json").as_deref(),
            archived,
            "{input:?}"
        );
        assert_eq!(text_col(row, "archived_bucket"), bucket, "{input:?}");
    }
    let plan = reader
        .query_all(SqlStatement::new(explain, params))
        .await
        .unwrap();
    let calls: usize = plan
        .iter()
        .map(|row| {
            text_col(row, "QUERY PLAN")
                .matches("pg_input_is_valid(")
                .count()
        })
        .sum();
    assert_eq!(calls, 1, "candidate plan must validate each row once");
    drop(reader);
    fx.cleanup().await;
}

// =============================================================================
// 5. gtd.repair dry-run, apply, originals preservation, audit and event parity
// =============================================================================

#[tokio::test]
async fn repair_dry_run_apply_and_originals_preservation_match_sqlite() {
    let Some(fx) = ParityFixture::open("repair_apply", &[]).await else {
        return;
    };

    let id = Uuid::new_v4();
    let initial_props =
        r#"{"status":"archived","archived_at":1772323200000,"unrelated":"retain me"}"#;
    fx.seed_note(SeedRow {
        id,
        namespace: "local",
        kind: "task",
        properties: Some(initial_props),
        created_at: 1_772_323_200,
        updated_at: 1_772_323_201,
        deleted_at: None,
    })
    .await;

    // 1. Dry-run: accepted=1, applied=0, no mutation.
    let dry_params = json!({
        "apply": false,
        "items": [{
            "id": id.to_string(),
            "changes": {
                "created_at": {"observed": "1772323200", "value": CURRENT_TS},
                "status": {"observed": "\"archived\"", "value": "done"}
            }
        }]
    });
    let (sq_dry, pg_dry) = fx.call_both("gtd.repair", dry_params).await;
    assert_eq!(sq_dry, pg_dry, "gtd.repair dry-run parity mismatch");
    assert_eq!(pg_dry["accepted"], 1);
    assert_eq!(pg_dry["applied"], 0);
    assert_eq!(
        int_col(&read_note_row(fx.pg.sql.as_ref(), id).await, "version"),
        1
    );

    // 2. Apply first repair: created_at + noncanonical status -> done.
    let apply_params = json!({
        "apply": true,
        "items": [{
            "id": id.to_string(),
            "changes": {
                "created_at": {"observed": "1772323200", "value": CURRENT_TS},
                "status": {"observed": "\"archived\"", "value": "done"}
            }
        }]
    });
    let (sq_res, pg_res) = fx.call_both("gtd.repair", apply_params).await;
    assert_eq!(sq_res, pg_res, "gtd.repair first apply parity mismatch");
    assert_eq!(pg_res["applied"], 1);

    let sq_row = read_note_row(fx.sqlite.sql.as_ref(), id).await;
    let pg_row = read_note_row(fx.pg.sql.as_ref(), id).await;
    assert_eq!(int_col(&sq_row, "created_at"), CURRENT_TS);
    assert_eq!(int_col(&pg_row, "created_at"), CURRENT_TS);
    assert_eq!(int_col(&sq_row, "updated_at"), 1_772_323_201);
    assert_eq!(int_col(&pg_row, "updated_at"), 1_772_323_201);
    assert_eq!(int_col(&sq_row, "version"), 2);
    assert_eq!(int_col(&pg_row, "version"), 2);

    let mut sq_props: Value = serde_json::from_str(text_col(&sq_row, "properties")).unwrap();
    let mut pg_props: Value = serde_json::from_str(text_col(&pg_row, "properties")).unwrap();
    normalize_repair_timestamps(&mut sq_props);
    normalize_repair_timestamps(&mut pg_props);
    assert_eq!(
        sq_props, pg_props,
        "repaired properties JSON parity mismatch"
    );
    assert_eq!(pg_props["status"], "done");
    assert_eq!(pg_props["archived_at"], 1_772_323_200_000_i64);
    assert_eq!(pg_props["unrelated"], "retain me");

    // Verify audit row and committed event row on both backends.
    let sq_audits = read_audit_rows(fx.sqlite.sql.as_ref(), id).await;
    let pg_audits = read_audit_rows(fx.pg.sql.as_ref(), id).await;
    assert_eq!(sq_audits.len(), 1);
    assert_eq!(pg_audits.len(), 1);
    assert_eq!(
        text_col(&sq_audits[0], "from_state"),
        text_col(&pg_audits[0], "from_state")
    );
    assert_eq!(
        text_col(&sq_audits[0], "to_state"),
        text_col(&pg_audits[0], "to_state")
    );
    assert_eq!(
        opt_text_col(&sq_audits[0], "namespace"),
        opt_text_col(&pg_audits[0], "namespace")
    );
    let mut sq_audit_note: Value = serde_json::from_str(text_col(&sq_audits[0], "note")).unwrap();
    let mut pg_audit_note: Value = serde_json::from_str(text_col(&pg_audits[0], "note")).unwrap();
    normalize_repair_timestamps(&mut sq_audit_note);
    normalize_repair_timestamps(&mut pg_audit_note);
    assert_eq!(sq_audit_note, pg_audit_note);

    let sq_events = read_event_rows(fx.sqlite.sql.as_ref(), id).await;
    let pg_events = read_event_rows(fx.pg.sql.as_ref(), id).await;
    assert_eq!(sq_events.len(), 1);
    assert_eq!(pg_events.len(), 1);
    assert_eq!(text_col(&sq_events[0], "verb"), "gtd.repair");
    assert_eq!(text_col(&pg_events[0], "verb"), "gtd.repair");
    assert_eq!(
        serde_json::from_str::<Value>(text_col(&sq_events[0], "payload")).unwrap(),
        serde_json::from_str::<Value>(text_col(&pg_events[0], "payload")).unwrap()
    );

    // 3. Second repair updates updated_at and re-updates created_at; first original must survive.
    let second_params = json!({
        "apply": true,
        "items": [{
            "id": id.to_string(),
            "changes": {
                "created_at": {"observed": CURRENT_TS.to_string(), "value": CURRENT_TS + 5},
                "updated_at": {"observed": "1772323201", "value": CURRENT_TS + 10}
            }
        }]
    });
    let (sq_res2, pg_res2) = fx.call_both("gtd.repair", second_params).await;
    assert_eq!(sq_res2, pg_res2, "second repair parity mismatch");
    let pg_row2 = read_note_row(fx.pg.sql.as_ref(), id).await;
    assert_eq!(int_col(&pg_row2, "version"), 3);
    let pg_props2: Value = serde_json::from_str(text_col(&pg_row2, "properties")).unwrap();
    assert_eq!(
        pg_props2["gtd_repair"]["originals"]["created_at"]["value"],
        "1772323200"
    );
    assert_eq!(
        pg_props2["gtd_repair"]["originals"]["updated_at"]["value"],
        "1772323201"
    );
    assert_eq!(read_audit_rows(fx.pg.sql.as_ref(), id).await.len(), 2);
    assert_eq!(read_event_rows(fx.pg.sql.as_ref(), id).await.len(), 2);

    fx.cleanup().await;
}

// =============================================================================
// 6. gtd.repair refusals parity (every refusal class + NULL properties repair)
// =============================================================================

#[tokio::test]
async fn repair_refusals_and_null_properties_match_sqlite() {
    let Some(fx) = ParityFixture::open("repair_refuse", &[]).await else {
        return;
    };

    let missing_id = Uuid::new_v4();
    let non_task_id = Uuid::new_v4();
    let deleted_id = Uuid::new_v4();
    let string_props_id = Uuid::new_v4();
    let array_props_id = Uuid::new_v4();
    let null_status_id = Uuid::new_v4();
    let canonical_id = Uuid::new_v4();
    let bad_history_id = Uuid::new_v4();
    let null_props_id = Uuid::new_v4();

    for row in [
        SeedRow {
            id: non_task_id,
            namespace: "local",
            kind: "observation",
            properties: Some("{}"),
            created_at: 10,
            updated_at: 20,
            deleted_at: None,
        },
        SeedRow {
            id: deleted_id,
            namespace: "local",
            kind: "task",
            properties: Some(r#"{"status":"archived"}"#),
            created_at: 10,
            updated_at: 20,
            deleted_at: Some(30),
        },
        SeedRow {
            id: string_props_id,
            namespace: "local",
            kind: "task",
            properties: Some("\"not-an-object\""),
            created_at: 10,
            updated_at: 20,
            deleted_at: None,
        },
        SeedRow {
            id: array_props_id,
            namespace: "local",
            kind: "task",
            properties: Some("[1,2,3]"),
            created_at: 10,
            updated_at: 20,
            deleted_at: None,
        },
        SeedRow {
            id: null_status_id,
            namespace: "local",
            kind: "task",
            properties: Some(r#"{"status":null}"#),
            created_at: 10,
            updated_at: 20,
            deleted_at: None,
        },
        SeedRow {
            id: canonical_id,
            namespace: "local",
            kind: "task",
            properties: Some(r#"{"status":"next"}"#),
            created_at: 10,
            updated_at: 20,
            deleted_at: None,
        },
        SeedRow {
            id: bad_history_id,
            namespace: "local",
            kind: "task",
            properties: Some(r#"{"status":"archived","gtd_repair":{"unexpected":1}}"#),
            created_at: 10,
            updated_at: 20,
            deleted_at: None,
        },
        SeedRow {
            id: null_props_id,
            namespace: "local",
            kind: "task",
            properties: None,
            created_at: 10,
            updated_at: 20,
            deleted_at: None,
        },
    ] {
        fx.seed_note(row).await;
    }

    let batch1 = json!({
        "apply": true,
        "items": [
            {"id": missing_id.to_string(), "changes": {"created_at": {"observed": "10", "value": CURRENT_TS}}},
            {"id": non_task_id.to_string(), "changes": {"created_at": {"observed": "10", "value": CURRENT_TS}}},
            {"id": deleted_id.to_string(), "changes": {"created_at": {"observed": "10", "value": CURRENT_TS}}},
            {"id": string_props_id.to_string(), "changes": {"created_at": {"observed": "10", "value": CURRENT_TS}}},
            {"id": array_props_id.to_string(), "changes": {"created_at": {"observed": "10", "value": CURRENT_TS}}},
            {"id": null_status_id.to_string(), "changes": {"status": {"observed": "null", "value": "done"}}},
            {"id": canonical_id.to_string(), "changes": {"status": {"observed": "\"next\"", "value": "done"}}},
            {"id": bad_history_id.to_string(), "changes": {"created_at": {"observed": "10", "value": CURRENT_TS}}},
            {"id": null_props_id.to_string(), "changes": {"created_at": {"observed": "10", "value": CURRENT_TS}}},
        ]
    });
    let (sq1, pg1) = fx.call_both("gtd.repair", batch1).await;
    assert_eq!(sq1, pg1, "refusal batch parity mismatch");
    assert_eq!(pg1["applied"], 1, "only null_props_id should apply");
    assert_eq!(pg1["refused"], 8);
    let reasons: Vec<Option<&str>> = pg1["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["reason"].as_str())
        .collect();
    assert_eq!(
        reasons,
        vec![
            Some("not_found"),
            Some("not_task"),
            Some("deleted"),
            Some("invalid_properties"),
            Some("invalid_properties"),
            Some("lifecycle_status"),
            Some("canonical_status"),
            Some("invalid_repair_history"),
            None,
        ]
    );

    // Verify task-repair-update's optimistic snapshot guard refuses stale version on both backends.
    for (sql, dialect) in [
        (&fx.sqlite.sql, SqlDialect::Sqlite),
        (&fx.pg.sql, SqlDialect::Postgres),
    ] {
        let stale_update = SqlStatement::new(
            select(Query::TaskRepairUpdate, dialect).into_owned(),
            vec![
                SqlValue::Text(canonical_id.to_string()),
                SqlValue::Text(r#"{"status":"next"}"#.into()),
                SqlValue::Integer(99),
                SqlValue::Integer(10),
                SqlValue::Integer(20),
                SqlValue::Text("integer".into()),
                SqlValue::Text("integer".into()),
                SqlValue::Integer(1),
                SqlValue::Integer(CURRENT_TS),
                SqlValue::Integer(0),
                SqlValue::Null,
                SqlValue::Integer(0),
                SqlValue::Null,
                SqlValue::Text(
                    r#"{"originals":{},"last":{"at":1,"actor":"tester","changes":{}}}"#.into(),
                ),
            ],
        );
        let affected = sql
            .writer()
            .await
            .unwrap()
            .execute(stale_update)
            .await
            .unwrap();
        assert_eq!(
            affected, 0,
            "[{dialect:?}] stale version in task-repair-update must affect 0 rows"
        );
    }

    // Verify NULL properties became a valid JSON object containing gtd_repair on both backends.
    let sq_np = read_note_row(fx.sqlite.sql.as_ref(), null_props_id).await;
    let pg_np = read_note_row(fx.pg.sql.as_ref(), null_props_id).await;
    let mut sq_np_props: Value = serde_json::from_str(text_col(&sq_np, "properties")).unwrap();
    let mut pg_np_props: Value = serde_json::from_str(text_col(&pg_np, "properties")).unwrap();
    normalize_repair_timestamps(&mut sq_np_props);
    normalize_repair_timestamps(&mut pg_np_props);
    assert_eq!(sq_np_props, pg_np_props);

    // Also test stale_observed and invalid_target.
    let batch2 = json!({
        "apply": false,
        "items": [
            {"id": canonical_id.to_string(), "changes": {"created_at": {"observed": "999", "value": CURRENT_TS}}},
            {"id": null_status_id.to_string(), "changes": {"created_at": {"observed": "10", "value": "not-an-int"}}},
        ]
    });
    let (sq2, pg2) = fx.call_both("gtd.repair", batch2).await;
    assert_eq!(sq2, pg2);
    assert_eq!(pg2["results"][0]["reason"], "stale_observed");
    assert_eq!(pg2["results"][1]["reason"], "invalid_target");

    fx.cleanup().await;
}

// =============================================================================
// 7. Lifecycle audit schema inspection, legacy namespace upgrade, and inserts
// =============================================================================

#[tokio::test]
async fn lifecycle_audit_schema_upgrade_and_insert_match_sqlite() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("audit_upgrade");

    // Open Postgres WITHOUT applying GTD pack migration so we can simulate a legacy table
    // missing the `namespace` column.
    let (pg, stores) = BackendInstance::new_postgres(&url, &schema, &[], false, true).await;
    let sqlite = BackendInstance::new_sqlite(&[]);

    // Drop and recreate gtd_lifecycle_audit without the namespace column on both backends.
    {
        let mut w = sqlite.sql.writer().await.expect("sqlite writer");
        w.execute_script(
            "DROP TABLE IF EXISTS gtd_lifecycle_audit; \
             CREATE TABLE gtd_lifecycle_audit ( \
                 note_id TEXT NOT NULL, \
                 from_state TEXT NOT NULL, \
                 to_state TEXT NOT NULL, \
                 note TEXT, \
                 at INTEGER NOT NULL \
             ); \
             INSERT INTO gtd_lifecycle_audit (note_id, from_state, to_state, note, at) \
             VALUES ('00000000-0000-4000-8000-000000000010', 'inbox', 'next', 'legacy', 100);"
                .into(),
        )
        .await
        .expect("seed legacy sqlite audit table");
    }
    {
        let mut w = pg.sql.writer().await.expect("pg writer");
        w.execute_script(
            "CREATE TABLE {schema}.gtd_lifecycle_audit ( \
                 note_id TEXT COLLATE \"C\" NOT NULL, \
                 from_state TEXT COLLATE \"C\" NOT NULL, \
                 to_state TEXT COLLATE \"C\" NOT NULL, \
                 note TEXT, \
                 at BIGINT NOT NULL \
             ); \
             INSERT INTO {schema}.gtd_lifecycle_audit (note_id, from_state, to_state, note, at) \
             VALUES ('00000000-0000-4000-8000-000000000010', 'inbox', 'next', 'legacy', 100);"
                .into(),
        )
        .await
        .expect("seed legacy pg audit table");
    }

    // Run ensure_audit_schema_with_sql twice on both backends: first upgrades legacy table,
    // second is an idempotent no-op.
    ensure_audit_schema_with_sql(sqlite.sql.as_ref()).await;
    ensure_audit_schema_with_sql(sqlite.sql.as_ref()).await;
    ensure_audit_schema_with_sql(pg.sql.as_ref()).await;
    ensure_audit_schema_with_sql(pg.sql.as_ref()).await;

    let legacy_id = Uuid::parse_str("00000000-0000-4000-8000-000000000010").unwrap();
    let sq_legacy = read_audit_rows(sqlite.sql.as_ref(), legacy_id).await;
    let pg_legacy = read_audit_rows(pg.sql.as_ref(), legacy_id).await;
    assert_eq!(sq_legacy.len(), 1);
    assert_eq!(pg_legacy.len(), 1);
    assert_eq!(opt_text_col(&sq_legacy[0], "namespace"), None);
    assert_eq!(opt_text_col(&pg_legacy[0], "namespace"), None);

    // Insert new rows with Some(note) and None(note).
    let note_id = Uuid::new_v4();
    assert!(
        write_audit_record_with_sql(
            sqlite.sql.as_ref(),
            note_id,
            "inbox",
            "next",
            Some("triaged"),
            "local"
        )
        .await
    );
    assert!(
        write_audit_record_with_sql(
            pg.sql.as_ref(),
            note_id,
            "inbox",
            "next",
            Some("triaged"),
            "local"
        )
        .await
    );
    assert!(
        write_audit_record_with_sql(sqlite.sql.as_ref(), note_id, "next", "done", None, "local")
            .await
    );
    assert!(
        write_audit_record_with_sql(pg.sql.as_ref(), note_id, "next", "done", None, "local").await
    );

    let sq_rows = read_audit_rows(sqlite.sql.as_ref(), note_id).await;
    let pg_rows = read_audit_rows(pg.sql.as_ref(), note_id).await;
    assert_eq!(sq_rows.len(), 2);
    assert_eq!(pg_rows.len(), 2);
    for (sq_r, pg_r) in sq_rows.iter().zip(pg_rows.iter()) {
        assert_eq!(text_col(sq_r, "from_state"), text_col(pg_r, "from_state"));
        assert_eq!(text_col(sq_r, "to_state"), text_col(pg_r, "to_state"));
        assert_eq!(opt_text_col(sq_r, "note"), opt_text_col(pg_r, "note"));
        assert_eq!(
            opt_text_col(sq_r, "namespace"),
            opt_text_col(pg_r, "namespace")
        );
    }

    drop(pg);
    drop(stores);
    drop(sqlite);
    drop_schema(&url, &schema).await;
}

// =============================================================================
// 8. Transition update & noop assertion guards (including legacy inbox fallback)
// =============================================================================

#[tokio::test]
async fn transition_update_and_noop_assertion_guards_match_sqlite() {
    let Some(fx) = ParityFixture::open("transition_guard", &[]).await else {
        return;
    };

    let sq_token = fx.sqlite.runtime.authorize(Namespace::local()).unwrap();
    let pg_token = fx.pg.runtime.authorize(Namespace::local()).unwrap();

    // Test explicit status + every legacy inbox fallback shape: NULL properties, missing status,
    // explicit JSON null status, non-text status.
    let shapes: [(&str, Option<&str>); 5] = [
        ("explicit", Some(r#"{"status":"inbox","priority":"p1"}"#)),
        ("null_props", None),
        ("missing_status", Some(r#"{"priority":"p2"}"#)),
        ("json_null_status", Some(r#"{"status":null}"#)),
        ("nontext_status", Some(r#"{"status":42}"#)),
    ];

    for (label, initial_props) in shapes {
        let id = Uuid::new_v4();
        fx.seed_note(SeedRow {
            id,
            namespace: "local",
            kind: "task",
            properties: initial_props,
            created_at: CURRENT_TS,
            updated_at: CURRENT_TS,
            deleted_at: None,
        })
        .await;

        let mut snapshot = Note::new("local", "task", "fixture");
        snapshot.id = id;
        snapshot.created_at = CURRENT_TS;
        snapshot.updated_at = CURRENT_TS;
        snapshot.version = 1;
        snapshot.properties = initial_props.map(|s| serde_json::from_str(s).unwrap());

        // Noop assertion must match 1 row on exact snapshot for both backends.
        for (sql, dialect) in [
            (&fx.sqlite.sql, SqlDialect::Sqlite),
            (&fx.pg.sql, SqlDialect::Postgres),
        ] {
            let noop = gtd_noop_assertion_statement_for_dialect(&snapshot, "inbox", dialect)
                .expect("noop statement");
            let rows = sql.reader().await.unwrap().query_all(noop).await.unwrap();
            assert_eq!(rows.len(), 1, "[{label} {dialect:?}] noop must match 1 row");

            let wrong_status = gtd_noop_assertion_statement_for_dialect(&snapshot, "next", dialect)
                .expect("wrong status noop");
            let rows = sql
                .reader()
                .await
                .unwrap()
                .query_all(wrong_status)
                .await
                .unwrap();
            assert_eq!(
                rows.len(),
                0,
                "[{label} {dialect:?}] wrong status noop must match 0 rows"
            );
        }

        // Guarded transition update succeeds, bumps version to 2, and writes a domain event.
        let next_props = json!({"status": "next", "priority": "p1"});
        let sq_affected = atomic_gtd_transition_with_sql(
            &fx.sqlite.sql,
            &sq_token,
            &snapshot,
            GtdWrite::Transition {
                from_status: "inbox".into(),
                to_status: "next".into(),
            },
            &next_props,
            CURRENT_TS + 10,
            None,
        )
        .await
        .expect("sqlite transition");
        let pg_affected = atomic_gtd_transition_with_sql(
            &fx.pg.sql,
            &pg_token,
            &snapshot,
            GtdWrite::Transition {
                from_status: "inbox".into(),
                to_status: "next".into(),
            },
            &next_props,
            CURRENT_TS + 10,
            None,
        )
        .await
        .expect("pg transition");
        assert_eq!(sq_affected, 1, "[{label}] sqlite affected");
        assert_eq!(pg_affected, 1, "[{label}] pg affected");

        let sq_after = read_note_row(fx.sqlite.sql.as_ref(), id).await;
        let pg_after = read_note_row(fx.pg.sql.as_ref(), id).await;
        assert_eq!(int_col(&sq_after, "version"), 2);
        assert_eq!(int_col(&pg_after, "version"), 2);
        assert_eq!(int_col(&sq_after, "updated_at"), CURRENT_TS + 10);
        assert_eq!(int_col(&pg_after, "updated_at"), CURRENT_TS + 10);
        assert_eq!(
            serde_json::from_str::<Value>(text_col(&sq_after, "properties")).unwrap(),
            serde_json::from_str::<Value>(text_col(&pg_after, "properties")).unwrap()
        );
        assert_eq!(read_event_rows(fx.sqlite.sql.as_ref(), id).await.len(), 1);
        assert_eq!(read_event_rows(fx.pg.sql.as_ref(), id).await.len(), 1);

        // Stale snapshot (version 1) must now affect 0 rows and append no extra event.
        let sq_stale = atomic_gtd_transition_with_sql(
            &fx.sqlite.sql,
            &sq_token,
            &snapshot,
            GtdWrite::Transition {
                from_status: "inbox".into(),
                to_status: "active".into(),
            },
            &json!({"status": "active"}),
            CURRENT_TS + 20,
            None,
        )
        .await
        .expect("sqlite stale transition");
        let pg_stale = atomic_gtd_transition_with_sql(
            &fx.pg.sql,
            &pg_token,
            &snapshot,
            GtdWrite::Transition {
                from_status: "inbox".into(),
                to_status: "active".into(),
            },
            &json!({"status": "active"}),
            CURRENT_TS + 20,
            None,
        )
        .await
        .expect("pg stale transition");
        assert_eq!(sq_stale, 0);
        assert_eq!(pg_stale, 0);
        assert_eq!(read_event_rows(fx.sqlite.sql.as_ref(), id).await.len(), 1);
        assert_eq!(read_event_rows(fx.pg.sql.as_ref(), id).await.len(), 1);
    }

    // Soft-delete fence: a row deleted without changing updated_at or version fails both
    // transition update and noop assertion.
    let del_id = Uuid::new_v4();
    fx.seed_note(SeedRow {
        id: del_id,
        namespace: "local",
        kind: "task",
        properties: Some(r#"{"status":"next"}"#),
        created_at: CURRENT_TS,
        updated_at: CURRENT_TS,
        deleted_at: Some(CURRENT_TS + 1),
    })
    .await;
    let mut del_snap = Note::new("local", "task", "fixture");
    del_snap.id = del_id;
    del_snap.created_at = CURRENT_TS;
    del_snap.updated_at = CURRENT_TS;
    del_snap.version = 1;
    del_snap.deleted_at = None;
    for (sql, dialect) in [
        (&fx.sqlite.sql, SqlDialect::Sqlite),
        (&fx.pg.sql, SqlDialect::Postgres),
    ] {
        let upd = gtd_transition_statement_for_dialect(
            &del_snap,
            "next",
            "done",
            &json!({"status": "done"}),
            CURRENT_TS + 10,
            dialect,
        )
        .unwrap();
        let affected = sql.writer().await.unwrap().execute(upd).await.unwrap();
        assert_eq!(
            affected, 0,
            "[{dialect:?}] soft-deleted row must not update"
        );

        let noop = gtd_noop_assertion_statement_for_dialect(&del_snap, "next", dialect).unwrap();
        let rows = sql.reader().await.unwrap().query_all(noop).await.unwrap();
        assert_eq!(
            rows.len(),
            0,
            "[{dialect:?}] soft-deleted row must not pass noop"
        );
    }

    fx.cleanup().await;
}

// =============================================================================
// 9. Duplicate-partner cancellation update & noop assertion parity
// =============================================================================

#[tokio::test]
async fn duplicate_cancellation_update_and_noop_guards_match_sqlite() {
    let Some(fx) = ParityFixture::open("dup_guard", &[]).await else {
        return;
    };

    let sq_token = fx.sqlite.runtime.authorize(Namespace::local()).unwrap();
    let pg_token = fx.pg.runtime.authorize(Namespace::local()).unwrap();

    let source_id = Uuid::new_v4();
    let live_partner = Uuid::new_v4();
    let deleted_partner = Uuid::new_v4();
    let non_task_partner = Uuid::new_v4();
    let missing_partner = Uuid::new_v4();

    for row in [
        SeedRow {
            id: source_id,
            namespace: "local",
            kind: "task",
            properties: Some(r#"{"status":"next"}"#),
            created_at: CURRENT_TS,
            updated_at: CURRENT_TS,
            deleted_at: None,
        },
        SeedRow {
            id: live_partner,
            namespace: "local",
            kind: "task",
            properties: Some(r#"{"status":"active"}"#),
            created_at: CURRENT_TS,
            updated_at: CURRENT_TS,
            deleted_at: None,
        },
        SeedRow {
            id: deleted_partner,
            namespace: "local",
            kind: "task",
            properties: Some(r#"{"status":"active"}"#),
            created_at: CURRENT_TS,
            updated_at: CURRENT_TS,
            deleted_at: Some(CURRENT_TS + 1),
        },
        SeedRow {
            id: non_task_partner,
            namespace: "local",
            kind: "observation",
            properties: Some("{}"),
            created_at: CURRENT_TS,
            updated_at: CURRENT_TS,
            deleted_at: None,
        },
    ] {
        fx.seed_note(row).await;
    }

    let mut snap = Note::new("local", "task", "fixture");
    snap.id = source_id;
    snap.created_at = CURRENT_TS;
    snap.updated_at = CURRENT_TS;
    snap.version = 1;
    snap.properties = Some(json!({"status": "next"}));

    // Missing, deleted, and non-task partners must all affect 0 rows on both backends.
    for bad_partner in [missing_partner, deleted_partner, non_task_partner] {
        let props = json!({"status": "cancelled", "duplicate_of": bad_partner.to_string()});
        for (sql, token) in [(&fx.sqlite.sql, &sq_token), (&fx.pg.sql, &pg_token)] {
            let affected = atomic_gtd_transition_with_sql(
                sql,
                token,
                &snap,
                GtdWrite::Completion {
                    from_status: "next".into(),
                    to_status: "cancelled".into(),
                },
                &props,
                CURRENT_TS + 5,
                Some(bad_partner),
            )
            .await
            .unwrap();
            assert_eq!(affected, 0, "bad partner {bad_partner} must affect 0 rows");
        }
    }

    // Live task partner succeeds on both backends.
    let cancel_props = json!({"status": "cancelled", "duplicate_of": live_partner.to_string()});
    let sq_ok = atomic_gtd_transition_with_sql(
        &fx.sqlite.sql,
        &sq_token,
        &snap,
        GtdWrite::Completion {
            from_status: "next".into(),
            to_status: "cancelled".into(),
        },
        &cancel_props,
        CURRENT_TS + 10,
        Some(live_partner),
    )
    .await
    .unwrap();
    let pg_ok = atomic_gtd_transition_with_sql(
        &fx.pg.sql,
        &pg_token,
        &snap,
        GtdWrite::Completion {
            from_status: "next".into(),
            to_status: "cancelled".into(),
        },
        &cancel_props,
        CURRENT_TS + 10,
        Some(live_partner),
    )
    .await
    .unwrap();
    assert_eq!(sq_ok, 1);
    assert_eq!(pg_ok, 1);

    // Duplicate noop assertion succeeds while partner is live and source matches.
    let mut cancelled_snap = snap.clone();
    cancelled_snap.updated_at = CURRENT_TS + 10;
    cancelled_snap.version = 2;
    cancelled_snap.properties = Some(cancel_props);

    for (sql, dialect) in [
        (&fx.sqlite.sql, SqlDialect::Sqlite),
        (&fx.pg.sql, SqlDialect::Postgres),
    ] {
        let noop = duplicate::noop_assertion_statement_for_dialect(
            &cancelled_snap,
            "cancelled",
            Some(live_partner),
            dialect,
        )
        .unwrap();
        let rows = sql.reader().await.unwrap().query_all(noop).await.unwrap();
        assert_eq!(rows.len(), 1, "[{dialect:?}] live partner noop must match");
    }

    // Soft-delete the partner and verify duplicate noop assertion now returns 0 rows.
    for sql in [&fx.sqlite.sql, &fx.pg.sql] {
        let del = SqlStatement::new(
            table_sql(
                sql.as_ref(),
                "UPDATE {schema}.notes SET deleted_at = ?2 WHERE id = ?1",
            ),
            vec![
                SqlValue::Text(live_partner.to_string()),
                SqlValue::Integer(CURRENT_TS + 20),
            ],
        );
        sql.writer().await.unwrap().execute(del).await.unwrap();

        let noop = duplicate::noop_assertion_statement_for_dialect(
            &cancelled_snap,
            "cancelled",
            Some(live_partner),
            sql.dialect(),
        )
        .unwrap();
        let rows = sql.reader().await.unwrap().query_all(noop).await.unwrap();
        assert_eq!(
            rows.len(),
            0,
            "[{:?}] deleted partner noop must return 0 rows",
            sql.dialect()
        );
    }

    fx.cleanup().await;
}

// =============================================================================
// 10. Revisit update, equal-date noop assertion, and PostgresStores::upsert_note
// =============================================================================

#[tokio::test]
async fn revisit_update_and_noop_statements_match_sqlite() {
    let Some(fx) = ParityFixture::open("revisit_stmt", &[]).await else {
        return;
    };

    let sq_token = fx.sqlite.runtime.authorize(Namespace::local()).unwrap();
    let pg_token = fx.pg.runtime.authorize(Namespace::local()).unwrap();

    // Seed the parked task through NoteStore::upsert_note on both backends to also verify
    // interoperability with PostgresStores's NoteStore writer.
    let mut note = Note::new("local", "task", "parked task");
    note.created_at = CURRENT_TS;
    note.updated_at = CURRENT_TS;
    note.properties = Some(json!({"status": "waiting", "priority": "p2"}));
    let id = note.id;

    fx.sqlite
        .runtime
        .notes(&sq_token)
        .unwrap()
        .upsert_note(note.clone())
        .await
        .expect("sqlite upsert_note");
    fx.pg_stores
        .upsert_note(note.clone())
        .await
        .expect("postgres upsert_note");

    let revisit_props = json!({
        "status": "waiting",
        "priority": "p2",
        "revisit_at": "2026-09-01T00:00:00Z",
    });

    // Apply revisit update + GtdWrite::Revisit event inside one atomic unit on both backends.
    for (sql, token) in [(&fx.sqlite.sql, &sq_token), (&fx.pg.sql, &pg_token)] {
        let dialect = sql.dialect();
        let stmt = gtd_transition_statement_for_dialect(
            &note,
            "waiting",
            "waiting",
            &revisit_props,
            CURRENT_TS + 1,
            dialect,
        )
        .unwrap();
        let mut event =
            prepare_gtd_write(token, &note.namespace, note.id, GtdWrite::Revisit, None).unwrap();
        adapt_prepared_gtd_event(&mut event, dialect).unwrap();
        let out = sql
            .atomic_unit(Box::new(move |writer| {
                Box::pin(async move {
                    let affected = writer.execute(stmt).await?;
                    if affected == 1 {
                        event.append_on_writer(writer).await?;
                    }
                    Ok(Box::new(affected) as Box<dyn std::any::Any + Send>)
                })
            }))
            .await
            .expect("revisit atomic unit");
        assert_eq!(*out.downcast::<u64>().unwrap(), 1);
    }

    let sq_row = read_note_row(fx.sqlite.sql.as_ref(), id).await;
    let pg_row = read_note_row(fx.pg.sql.as_ref(), id).await;
    assert_eq!(int_col(&sq_row, "version"), 2);
    assert_eq!(int_col(&pg_row, "version"), 2);
    assert_eq!(
        serde_json::from_str::<Value>(text_col(&sq_row, "properties")).unwrap(),
        serde_json::from_str::<Value>(text_col(&pg_row, "properties")).unwrap()
    );
    let sq_events = read_event_rows(fx.sqlite.sql.as_ref(), id).await;
    let pg_events = read_event_rows(fx.pg.sql.as_ref(), id).await;
    assert_eq!(sq_events.len(), 1);
    assert_eq!(pg_events.len(), 1);
    assert_eq!(text_col(&sq_events[0], "verb"), "gtd.revisit");
    assert_eq!(text_col(&pg_events[0], "verb"), "gtd.revisit");

    // Equal-date noop assertion succeeds on v2 snapshot and fails on stale v1 snapshot.
    let mut v2 = note.clone();
    v2.updated_at = CURRENT_TS + 1;
    v2.version = 2;
    v2.properties = Some(revisit_props);
    for (sql, dialect) in [
        (&fx.sqlite.sql, SqlDialect::Sqlite),
        (&fx.pg.sql, SqlDialect::Postgres),
    ] {
        let fresh = gtd_noop_assertion_statement_for_dialect(&v2, "waiting", dialect).unwrap();
        assert_eq!(
            sql.reader()
                .await
                .unwrap()
                .query_all(fresh)
                .await
                .unwrap()
                .len(),
            1
        );
        let stale = gtd_noop_assertion_statement_for_dialect(&note, "waiting", dialect).unwrap();
        assert_eq!(
            sql.reader()
                .await
                .unwrap()
                .query_all(stale)
                .await
                .unwrap()
                .len(),
            0
        );
    }

    // Also confirm gtd.census sees the PostgresStores::upsert_note row with identical results.
    let (sq_c, pg_c) = fx
        .call_both("gtd.census", json!({"include_candidates": true}))
        .await;
    assert_eq!(sq_c, pg_c);
    assert_eq!(pg_c["total_tasks"], 1);
    assert_eq!(pg_c["candidates"]["rows"], json!([]));

    // Confirm select() returns consistent text for GtdEventInsert on both dialects.
    assert!(!select(Query::GtdEventInsert, SqlDialect::Sqlite).contains("{schema}"));
    assert!(select(Query::GtdEventInsert, SqlDialect::Postgres).contains("{schema}.events"));

    // Confirm multi-actor identity dispatch on gtd.census works identically.
    let sq_as = fx
        .sqlite
        .call_as("alice", &[], "gtd.census", json!({}))
        .await;
    let pg_as = fx.pg.call_as("alice", &[], "gtd.census", json!({})).await;
    assert_eq!(sq_as, pg_as);

    fx.cleanup().await;
}
