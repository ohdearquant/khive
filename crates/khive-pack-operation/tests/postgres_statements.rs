//! Live Postgres and SQLite parity tests for every runtime statement of the operation pack.

#![cfg(feature = "postgres")]

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use khive_db_postgres::{OpenMode, PostgresStore, PostgresStores, WriterClaimStatus};
use khive_pack_forms as _;
use khive_pack_kg as _;
use khive_pack_operation::queries::{select_by_name, Query};
use khive_pack_operation::OperationPack;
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

const TYPES: &str = "filing-types";
const PREPARER: &str = "preparer-1";

fn operation_postgres_migrations() -> &'static [PackPostgresMigration] {
    OperationPack::SCHEMA_PLAN
        .expect("operation pack declares a schema plan")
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
    format!("khive_ops_{short_label}_{}", &suffix[..12])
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

#[derive(Clone)]
struct Caller {
    identity: RequestIdentity,
    explicit: Option<&'static str>,
}

fn who(actor: &str, explicit: Option<&'static str>, visible: &[&str]) -> Caller {
    Caller {
        identity: RequestIdentity {
            namespace: explicit.unwrap_or("local").to_owned(),
            actor_id: Some(actor.to_owned()),
            visible_namespaces: visible.iter().map(|ns| (*ns).to_owned()).collect(),
            ..Default::default()
        },
        explicit,
    }
}

fn author() -> Caller {
    who("type-author", Some(TYPES), &[])
}

fn office() -> Caller {
    who(PREPARER, None, &[TYPES])
}

fn second_office() -> Caller {
    who("importer-1", Some("office-2"), &[TYPES])
}

fn with_namespace(caller: &Caller, mut params: Value) -> Value {
    if let (Some(namespace), Value::Object(map)) = (caller.explicit, &mut params) {
        map.insert("namespace".to_owned(), json!(namespace));
    }
    params
}

fn error_text(err: &RuntimeError) -> String {
    match err {
        RuntimeError::Storage(StorageError::InvalidInput { message, .. })
        | RuntimeError::Storage(StorageError::Conflict { message, .. }) => message.clone(),
        other => other.to_string(),
    }
}

struct BackendInstance {
    sql: Arc<dyn SqlAccess>,
    runtime: KhiveRuntime,
    registry: VerbRegistry,
}

impl BackendInstance {
    fn new_sqlite() -> Self {
        let packs = vec![
            "kg".to_owned(),
            "forms".to_owned(),
            OperationPack::NAME.to_owned(),
        ];
        let runtime = KhiveRuntime::new(RuntimeConfig {
            db_path: None,
            packs: packs.clone(),
            actor_id: Some(PREPARER.to_owned()),
            ..RuntimeConfig::no_embeddings()
        })
        .expect("in-memory SQLite runtime");
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some(PREPARER.to_owned()));
        PackRegistry::register_packs(&packs, runtime.clone(), &mut builder)
            .expect("register kg, forms and operation on SQLite");
        let registry = builder.build().expect("SQLite operation registry");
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

    async fn new_postgres(url: &PostgresUrl, schema: &str) -> Self {
        let mut store = PostgresStore::open(url, schema, OpenMode::ReadWrite)
            .await
            .expect("open Postgres store");
        store
            .apply_pack_migrations(OperationPack::NAME, operation_postgres_migrations())
            .await
            .expect("apply operation Postgres migrations");
        let stores = PostgresStores::new(store);
        take_test_claim(&stores, schema, "operation-test").await;
        let sql = stores.sql_access();
        assert_eq!(sql.dialect(), SqlDialect::Postgres);

        let companion_packs = vec!["kg".to_owned(), "forms".to_owned()];
        let runtime = KhiveRuntime::new(RuntimeConfig {
            db_path: None,
            packs: companion_packs.clone(),
            actor_id: Some(PREPARER.to_owned()),
            ..RuntimeConfig::no_embeddings()
        })
        .expect("in-memory companion runtime");
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some(PREPARER.to_owned()));
        PackRegistry::register_packs(&companion_packs, runtime.clone(), &mut builder)
            .expect("register companion kg and forms packs");
        builder.register(OperationPack::with_sql(runtime.clone(), Arc::clone(&sql)));
        let registry = builder.build().expect("Postgres operation registry");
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

    async fn call(&self, caller: Caller, verb: &str, params: Value) -> Value {
        let params = with_namespace(&caller, params);
        self.registry
            .dispatch_with_identity(verb, params.clone(), Some(caller.identity))
            .await
            .unwrap_or_else(|e| panic!("[{:?}] {verb} {params}: {e}", self.sql.dialect()))
    }

    async fn refused(&self, caller: Caller, verb: &str, params: Value) -> String {
        let params = with_namespace(&caller, params);
        match self
            .registry
            .dispatch_with_identity(verb, params.clone(), Some(caller.identity))
            .await
        {
            Ok(v) => panic!(
                "[{:?}] {verb} {params} unexpectedly succeeded: {v}",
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

    async fn call_both(&self, caller: Caller, verb: &str, params: Value) -> (Value, Value) {
        let sq = self.sqlite.call(caller.clone(), verb, params.clone()).await;
        let pg = self.pg.call(caller, verb, params).await;
        (sq, pg)
    }

    async fn refused_both(&self, caller: Caller, verb: &str, params: Value) -> (String, String) {
        let sq = self
            .sqlite
            .refused(caller.clone(), verb, params.clone())
            .await;
        let pg = self.pg.refused(caller, verb, params).await;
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
            "companion SQLite table {table} must stay empty when OperationPack runs on Postgres"
        );
    }
}

fn normalize_volatile(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for (k, v) in map.iter_mut() {
                match k.as_str() {
                    "opened_at" | "recorded_at" | "decided_at" | "observed_at" | "counted_at"
                    | "approved_at" => {
                        if v.is_string() {
                            *v = json!("<ts>");
                        }
                    }
                    "opened_at_us" | "recorded_at_us" | "observed_at_us" | "decided_at_us"
                    | "created_at_us" | "approved_at_us" => {
                        if v.is_i64() {
                            *v = json!("<ts_us>");
                        }
                    }
                    "operation_id"
                    | "parent_operation_id"
                    | "decision_id"
                    | "proposal_id"
                    | "scoreboard_id" => {
                        if v.is_string() {
                            *v = json!("<uuid>");
                        }
                    }
                    "id" | "proposal" | "parent" | "operation" => {
                        if let Some(s) = v.as_str() {
                            if Uuid::parse_str(s).is_ok() {
                                *v = json!("<uuid>");
                            }
                        } else {
                            normalize_volatile(v);
                        }
                    }
                    "supersedes" => {
                        if let Some(arr) = v.as_array_mut() {
                            for item in arr.iter_mut() {
                                if item.as_str().is_some_and(|s| Uuid::parse_str(s).is_ok()) {
                                    *item = json!("<uuid>");
                                }
                            }
                        }
                    }
                    "decision" => {
                        if let Some(s) = v.as_str() {
                            if Uuid::parse_str(s).is_ok() {
                                *v = json!("<uuid>");
                            }
                        } else {
                            normalize_volatile(v);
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

fn assert_refusal_parity(label: &str, sq_err: &str, pg_err: &str, expected_fragment: &str) {
    assert!(
        sq_err.contains(expected_fragment),
        "[{label}] SQLite refusal missing {expected_fragment:?}: {sq_err}"
    );
    assert!(
        pg_err.contains(expected_fragment),
        "[{label}] Postgres refusal missing {expected_fragment:?}: {pg_err}"
    );
    assert!(
        sq_err.ends_with(pg_err),
        "[{label}] refusal core mismatch\nSQLite:   {sq_err}\nPostgres: {pg_err}"
    );
}

fn joint_filing_document() -> Value {
    json!({
        "document": {
            "step_types": [{
                "id": "sign-filing",
                "version": 1,
                "by": "applicant",
                "act": "sign",
                "quantifier": "all_of"
            }],
            "operation_types": [{
                "id": "joint-filing",
                "version": 1,
                "slots": [
                    {"name": "preparer"},
                    {"name": "applicant", "repeats": true},
                    {"name": "office"}
                ],
                "steps": [
                    {"name": "request", "by": "preparer"},
                    {"name": "sign", "step_type": {"id": "sign-filing", "version": 1}, "after": ["request"]},
                    {"name": "issue", "by": "office", "after": ["sign"], "outcome": true}
                ]
            }]
        }
    })
}

fn sample_params_for(query: Query) -> Vec<Vec<SqlValue>> {
    let t = |s: &str| SqlValue::Text(s.to_owned());
    let i = SqlValue::Integer;
    let b = || SqlValue::Blob(b"{}".to_vec());
    let ns = || t("[\"local\"]");
    match query {
        Query::ApprovalHeld => vec![vec![
            t(TYPES),
            t("joint-filing"),
            i(1),
            t("outcome"),
            t("dig"),
            t("alice"),
            t("lead"),
        ]],
        Query::ApprovalInsert => vec![
            vec![
                t(TYPES),
                t("joint-filing"),
                i(1),
                t("outcome"),
                t("dig"),
                t("alice"),
                t("lead"),
                SqlValue::Null,
                i(10),
            ],
            vec![
                t(TYPES),
                t("joint-filing"),
                i(2),
                t("outcome"),
                t("dig2"),
                t("alice"),
                t("lead"),
                t("prop-1"),
                i(20),
            ],
        ],
        Query::ApprovalsOfType => vec![vec![t(TYPES), t("joint-filing")]],
        Query::ApproverListGet => vec![vec![t(TYPES), i(1)]],
        Query::ApproverListInsert => vec![vec![t(TYPES), i(1), t("dig"), b(), t("{}"), i(10)]],
        Query::ApproverListNewest => vec![vec![t(TYPES)]],
        Query::BindingsForAppend => vec![vec![t("op-1")]],
        Query::ConformanceRecords => vec![vec![t("op-1"), i(100), i(50)]],
        Query::DecisionInsert => vec![
            vec![
                t(TYPES),
                t("dec-1"),
                t("joint-filing"),
                t("PERMIT-A"),
                t("[\"applicant\"]"),
                i(1),
                t("2026-01"),
                t("applicant"),
                t("fills applicant slot"),
                t("desk"),
                i(10),
                t("[]"),
            ],
            vec![
                t(TYPES),
                t("dec-2"),
                t("joint-filing"),
                t("PERMIT-A"),
                t("[\"applicant\"]"),
                i(1),
                t("2026-01"),
                SqlValue::Null,
                t("not this type"),
                t("desk"),
                i(20),
                t("[\"dec-1\"]"),
            ],
        ],
        Query::DecisionsFor => vec![vec![t(TYPES), t("joint-filing"), t("PERMIT-A")]],
        Query::DefinitionAny => vec![vec![t(TYPES)]],
        Query::DefinitionAuthor => vec![vec![t(TYPES), t("joint-filing"), i(1)]],
        Query::DefinitionFind => vec![
            vec![t("joint-filing"), ns(), SqlValue::Null, SqlValue::Null],
            vec![t("joint-filing"), ns(), t(TYPES), i(1)],
        ],
        Query::DefinitionFromProposal => vec![vec![t("prop-1")]],
        Query::DefinitionGet => vec![vec![t(TYPES), t("joint-filing"), i(1)]],
        Query::DefinitionInsert => vec![
            vec![
                t(TYPES),
                t("joint-filing"),
                i(1),
                t("operation_type"),
                t("dig"),
                b(),
                t("{}"),
                i(10),
                t("author"),
                SqlValue::Null,
            ],
            vec![
                t(TYPES),
                t("joint-filing"),
                i(2),
                t("operation_type"),
                t("dig2"),
                b(),
                t("{}"),
                i(20),
                t("author"),
                t("prop-1"),
            ],
        ],
        Query::DefinitionVersions => vec![vec![t(TYPES), t("joint-filing")]],
        Query::NamespaceListGet => vec![vec![t(TYPES), t("goal_list"), i(1)]],
        Query::NamespaceListInsert => {
            vec![vec![
                t(TYPES),
                t("goal_list"),
                i(1),
                t("dig"),
                b(),
                t("{}"),
                i(10),
            ]]
        }
        Query::NamespaceListNewest => vec![vec![t(TYPES), t("word_list")]],
        Query::NextRecordSequence => vec![vec![t("op-1")]],
        Query::OperationGet => vec![vec![t("op-1")]],
        Query::OperationHeaderRecords => vec![vec![t("op-1")]],
        Query::OperationInsert => vec![
            vec![
                t("op-1"),
                t("local"),
                t(TYPES),
                t("joint-filing"),
                i(1),
                t("dig"),
                SqlValue::Null,
                t(PREPARER),
                i(10),
                i(10),
            ],
            vec![
                t("op-2"),
                t("local"),
                SqlValue::Null,
                SqlValue::Null,
                SqlValue::Null,
                SqlValue::Null,
                t("op-1"),
                t(PREPARER),
                i(20),
                SqlValue::Null,
            ],
        ],
        Query::OperationProposalGet => vec![vec![t("prop-1")]],
        Query::OperationProposalInsert => vec![
            vec![
                t("prop-1"),
                t(TYPES),
                t("joint-filing"),
                i(1),
                t("file_joint"),
                t("trace-key"),
                t("keep"),
                t("cand-dig"),
                t("set-dig"),
                i(10),
                SqlValue::Null,
                SqlValue::Null,
            ],
            vec![
                t("prop-2"),
                t(TYPES),
                t("joint-filing"),
                i(2),
                SqlValue::Null,
                SqlValue::Null,
                SqlValue::Null,
                t("cand-dig-2"),
                t("ev-dig"),
                i(20),
                i(1),
                t("base-dig"),
            ],
        ],
        Query::OperationProposalsLaterSame => {
            vec![vec![t(TYPES), t("joint-filing"), i(1), t("cand-dig-2")]]
        }
        Query::OperationProposalsSame => vec![vec![
            t(TYPES),
            t("joint-filing"),
            t("file_joint"),
            t("trace-key"),
            t("keep"),
            t("cand-dig"),
        ]],
        Query::OperationsInNamespace => vec![vec![t("local"), i(50)]],
        Query::OperationsOfType => vec![vec![t("local"), t("joint-filing"), i(50)]],
        Query::OperationsToList => vec![
            vec![
                t("local"),
                SqlValue::Null,
                SqlValue::Null,
                SqlValue::Null,
                SqlValue::Null,
                SqlValue::Null,
                SqlValue::Null,
                SqlValue::Null,
                SqlValue::Null,
                i(50),
            ],
            vec![
                t("local"),
                i(1),
                i(100),
                i(1),
                t("issue_permit"),
                t("person"),
                t("alice"),
                i(5),
                t("op-0"),
                i(50),
            ],
        ],
        Query::OperationsToTrace => vec![
            vec![t("local"), SqlValue::Null, SqlValue::Null, i(50)],
            vec![t("local"), i(0), t("file_joint"), i(50)],
            vec![t("local"), i(1), t("file_joint"), i(50)],
        ],
        Query::OperationsTypedTo => vec![vec![ns(), t(TYPES), t("joint-filing"), i(50)]],
        Query::RecordActorInsert => vec![vec![t("op-1"), i(1), t("local"), t(PREPARER)]],
        Query::RecordByKey => vec![vec![t("op-1"), t("key-1")]],
        Query::RecordImport => vec![
            vec![
                t("op-1"),
                i(1),
                t("local"),
                t("fact"),
                t("k1"),
                t("dig"),
                b(),
                i(10),
                i(10),
                SqlValue::Null,
            ],
            vec![
                t("op-1"),
                i(2),
                t("local"),
                t("fact"),
                t("k2"),
                t("dig2"),
                b(),
                i(20),
                i(20),
                i(1),
            ],
        ],
        Query::RecordInsert => vec![vec![
            t("op-1"),
            i(1),
            t("local"),
            t("fact"),
            t("k1"),
            t("dig"),
            b(),
            i(10),
            i(10),
        ]],
        Query::RecordTotals => vec![vec![t("op-1")]],
        Query::RecordsForOperation => vec![vec![t("op-1")]],
        Query::RecordsForOperations => vec![vec![t("[\"op-1\",\"op-2\"]")]],
        Query::ScoreboardInsert => vec![vec![
            t("sb-1"),
            t(TYPES),
            t("joint-filing"),
            i(1),
            t("dig"),
            t("triage"),
            t("pop-dig"),
            t("{}"),
            t("cnt-dig"),
            i(10),
            t("author"),
        ]],
        Query::SourceOrderGet => vec![vec![t(TYPES), i(1)]],
        Query::SourceOrderInsert => vec![vec![t(TYPES), i(1), t("dig"), b(), t("{}"), i(10)]],
        Query::SourceOrderNewest => vec![vec![t(TYPES)]],
        Query::TypingForOperation => vec![vec![t("op-1")]],
    }
}

#[tokio::test]
async fn every_statement_selects_for_both_dialects_and_prepares_on_live_postgres() {
    let Some(f) = ParityFixture::open("prepare_all").await else {
        return;
    };

    // Confirm Query::ALL covers every runtime .sql file in sql/ (excluding numbered SQLite
    // schema migrations and SQLite-only table replacement scripts).
    let sql_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("sql");
    let mut disk_names = BTreeSet::new();
    for entry in std::fs::read_dir(&sql_dir).expect("read sql directory") {
        let path = entry.expect("dir entry").path();
        if path.extension().and_then(|s| s.to_str()) != Some("sql") {
            continue;
        }
        let stem = path.file_stem().and_then(|s| s.to_str()).expect("stem");
        if stem.chars().next().is_some_and(|c| c.is_ascii_digit()) || stem.starts_with("replace-") {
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
    assert_eq!(registered_names.len(), 45);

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
async fn define_operation_and_step_types_parity() {
    let Some(f) = ParityFixture::open("define_types").await else {
        return;
    };

    let doc = joint_filing_document();
    let (sq, pg) = f.call_both(author(), "operation.define", doc.clone()).await;
    assert_eq!(sq, pg, "first define reply parity");
    assert_eq!(pg["published"].as_array().unwrap().len(), 1);
    assert_eq!(pg["step_types_published"].as_array().unwrap().len(), 1);
    assert_eq!(pg["graph"][0]["status"], "written");
    assert_eq!(pg["graph"][1]["status"], "written");

    // Replaying the exact same document is an idempotent no-op with matching graph status.
    let (sq_replay, pg_replay) = f.call_both(author(), "operation.define", doc).await;
    assert_eq!(sq_replay, pg_replay, "replay define reply parity");
    assert_eq!(pg_replay["published"], json!([]));
    assert_eq!(pg_replay["already_published"].as_array().unwrap().len(), 1);

    // Changing a published version is refused with version_conflict.
    let mut conflicting = joint_filing_document();
    conflicting["document"]["operation_types"][0]["slots"] = json!([
        {"name": "preparer"},
        {"name": "applicant", "repeats": true},
        {"name": "office"},
        {"name": "reviewer"}
    ]);
    let (sq_err, pg_err) = f
        .refused_both(author(), "operation.define", conflicting)
        .await;
    assert_refusal_parity("version_conflict", &sq_err, &pg_err, "version_conflict");

    // Publishing a step_type under an operation_type id is refused with kind_conflict.
    let kind_conflict = json!({
        "document": {
            "step_types": [{
                "id": "joint-filing",
                "version": 1,
                "by": "office",
                "act": "issue"
            }]
        }
    });
    let (sq_kc, pg_kc) = f
        .refused_both(author(), "operation.define", kind_conflict)
        .await;
    assert_refusal_parity("kind_conflict", &sq_kc, &pg_kc, "kind_conflict");

    // Verify all operation_definitions rows live in Postgres, not the companion SQLite runtime.
    f.assert_sqlite_companion_table_empty("operation_definitions")
        .await;
    let mut reader = f.pg.sql.reader().await.expect("pg reader");
    let count = reader
        .query_row(SqlStatement::new(
            "SELECT COUNT(*) AS n FROM {schema}.operation_definitions",
            vec![],
        ))
        .await
        .expect("count pg definitions")
        .expect("count row")
        .i64("n")
        .expect("integer count");
    assert_eq!(
        count, 4,
        "1 standalone step_type + 2 inline step_types + 1 operation_type"
    );
    drop(reader);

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
        .apply_pack_migrations(OperationPack::NAME, operation_postgres_migrations())
        .await
        .expect("apply operation Postgres migrations");

    let stores = PostgresStores::new(store);
    assert_eq!(stores.writer_claim_status(), WriterClaimStatus::None);
    let sql = stores.sql_access();

    let companion_packs = vec!["kg".to_owned(), "forms".to_owned()];
    let runtime = KhiveRuntime::new(RuntimeConfig {
        db_path: None,
        packs: companion_packs.clone(),
        actor_id: Some(PREPARER.to_owned()),
        ..RuntimeConfig::no_embeddings()
    })
    .expect("in-memory companion runtime");
    let mut builder = VerbRegistryBuilder::new();
    builder.with_actor_id(Some(PREPARER.to_owned()));
    PackRegistry::register_packs(&companion_packs, runtime.clone(), &mut builder)
        .expect("register companion packs");
    builder.register(OperationPack::with_sql(runtime.clone(), Arc::clone(&sql)));
    let registry = builder.build().expect("Postgres operation registry");
    registry
        .apply_schema_plans_with_map(&Default::default(), runtime.backend())
        .expect("apply companion schema plans");
    runtime.install_edge_rules(registry.all_edge_rules());

    let caller = author();
    let params = with_namespace(&caller, joint_filing_document());
    let err = registry
        .dispatch_with_identity(
            "operation.define",
            params.clone(),
            Some(caller.identity.clone()),
        )
        .await
        .expect_err("unclaimed handle must refuse operation.define");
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
        }
        other => panic!("expected StorageError::Conflict for untaken claim, got: {other:?}"),
    }

    // Nothing was written.
    let mut reader = sql.reader().await.expect("reader on unclaimed handle");
    let row = reader
        .query_row(SqlStatement::new(
            "SELECT COUNT(*) AS n FROM {schema}.operation_definitions",
            vec![],
        ))
        .await
        .expect("count definitions")
        .expect("count row");
    assert_eq!(row.i64("n").expect("integer count"), 0);
    drop(reader);

    // After taking the claim, the same write succeeds.
    take_test_claim(&stores, &schema, "operation-claim-test").await;
    assert!(stores.writer_claim_status().is_held());

    let reply = registry
        .dispatch_with_identity("operation.define", params, Some(caller.identity))
        .await
        .expect("operation.define after taking writer claim");
    assert_eq!(reply["published"].as_array().unwrap().len(), 1);

    drop(registry);
    drop(sql);
    drop(stores);
    drop_schema(&url, &schema).await;
}

fn permit_form_document() -> Value {
    json!({
        "document": {
            "form_id": "PERMIT-A",
            "revision": "2026-01",
            "title": "Permit application PERMIT-A",
            "source": {
                "url": "https://forms.example/permit-1.pdf",
                "sha256": "1".repeat(64)
            },
            "document_type": {
                "id": "permit-application",
                "name": "Permit application",
                "system": true
            },
            "terms": {
                "kinds": [{"name": "person"}, {"name": "parcel"}],
                "roles": [{"name": "applicant"}, {"name": "parcel"}, {"name": "contact"}],
                "relations": [{"name": "owns"}]
            },
            "subjects": [
                {"id": "applicant", "kind": "person", "role": "applicant"},
                {"id": "co_applicant", "kind": "person", "role": "applicant", "qualifier": "additional"},
                {"id": "parcel", "kind": "parcel", "role": "parcel"},
                {"id": "extra_party", "kind": "person", "role": "contact"}
            ],
            "fields": [{
                "name": "identification number",
                "definition": "Number identifying a party or parcel.",
                "value_type": "identifier"
            }],
            "items": [{
                "label": "Applicant ID",
                "page": 1,
                "order": 1,
                "item_kind": "text",
                "relation": "states",
                "about": "applicant",
                "field": "identification number"
            }]
        }
    })
}

#[tokio::test]
async fn namespace_lists_and_slot_decisions_parity() {
    let Some(f) = ParityFixture::open("lists_decisions").await else {
        return;
    };

    // Load form so source_order can name its document type and decide/resolve can inspect subjects.
    let (sq_load, pg_load) = f
        .call_both(author(), "forms.load", permit_form_document())
        .await;
    assert_eq!(sq_load["loaded"], true);
    assert_eq!(pg_load["loaded"], true);

    // Publish operation type plus source_order, goal_list, word_list, and approver_list v1.
    let lists_v1 = json!({
        "document": {
            "operation_types": [{
                "id": "permit-app",
                "version": 1,
                "slots": [
                    {"name": "applicant", "kind": "person", "role": "applicant"},
                    {"name": "reviewer"}
                ],
                "steps": [
                    {"name": "apply", "by": "applicant"},
                    {"name": "review", "by": "reviewer", "after": ["apply"], "outcome": true}
                ]
            }],
            "source_order": {"version": 1, "places": ["permit-application"]},
            "goal_list": {"version": 1, "goals": [{"term": "issue_permit"}, {"term": "renew_permit"}]},
            "word_list": {
                "version": 1,
                "words": [
                    {"word": "granted", "means": "reached"},
                    {"word": "returned", "means": "sent_back"},
                    {"word": "withdrawn", "means": "abandoned"},
                    {"word": "pending", "means": "none"}
                ]
            },
            "approver_list": {
                "version": 1,
                "approvers": [
                    {"actor": "alice", "roles": ["lead", "counsel"]},
                    {"actor": "bob", "roles": ["reviewer"]}
                ]
            }
        }
    });
    let (sq_def, pg_def) = f
        .call_both(author(), "operation.define", lists_v1.clone())
        .await;
    assert_eq!(sq_def, pg_def, "lists v1 define parity");
    assert_eq!(pg_def["source_order_published"]["version"], 1);
    assert_eq!(pg_def["goal_list_published"]["version"], 1);
    assert_eq!(pg_def["word_list_published"]["version"], 1);
    assert_eq!(pg_def["approver_list_published"]["version"], 1);

    // Replay is idempotent across every list table.
    let (sq_rep, pg_rep) = f.call_both(author(), "operation.define", lists_v1).await;
    assert_eq!(sq_rep, pg_rep, "lists v1 replay parity");
    assert_eq!(pg_rep["source_order_already_published"]["version"], 1);
    assert_eq!(pg_rep["goal_list_already_published"]["version"], 1);
    assert_eq!(pg_rep["word_list_already_published"]["version"], 1);
    assert_eq!(pg_rep["approver_list_already_published"]["version"], 1);

    // Conflicting version 1 on each list table is refused with version_conflict.
    for (label, doc) in [
        (
            "goal_list conflict",
            json!({"document": {"goal_list": {"version": 1, "goals": [{"term": "other_goal"}]}}}),
        ),
        (
            "word_list conflict",
            json!({"document": {"word_list": {"version": 1, "words": [{"word": "done", "means": "reached"}]}}}),
        ),
        (
            "approver_list conflict",
            json!({"document": {"approver_list": {"version": 1, "approvers": [{"actor": "carol", "roles": ["lead"]}]}}}),
        ),
    ] {
        let (sq_e, pg_e) = f.refused_both(author(), "operation.define", doc).await;
        assert_refusal_parity(label, &sq_e, &pg_e, "version_conflict");
    }

    // Publish v2 of goal_list, word_list, and approver_list.
    let lists_v2 = json!({
        "document": {
            "goal_list": {"version": 2, "goals": [{"term": "issue_permit"}, {"term": "amend_permit"}]},
            "word_list": {"version": 2, "words": [{"word": "approved", "means": "reached"}]},
            "approver_list": {"version": 2, "approvers": [{"actor": "alice", "roles": ["lead"]}]}
        }
    });
    let (sq_v2, pg_v2) = f.call_both(author(), "operation.define", lists_v2).await;
    assert_eq!(sq_v2, pg_v2, "lists v2 parity");

    // Record slot decisions and verify superseding order via operation.decide + operation.resolve.
    let (sq_d1, pg_d1) = f
        .call_both(
            author(),
            "operation.decide",
            json!({
                "type": "permit-app",
                "form": "PERMIT-A",
                "subjects": ["extra_party"],
                "slot": "reviewer",
                "reason": "extra party acts as reviewer"
            }),
        )
        .await;
    assert_json_parity("decide 1", &sq_d1, &pg_d1);
    assert_eq!(pg_d1["decision"]["supersedes"], json!([]));

    let (sq_d2, pg_d2) = f
        .call_both(
            author(),
            "operation.decide",
            json!({
                "type": "permit-app",
                "form": "PERMIT-A",
                "subjects": ["extra_party"],
                "not_this_type": true,
                "reason": "extra party is not part of this operation type"
            }),
        )
        .await;
    assert_json_parity("decide 2 supersedes decide 1", &sq_d2, &pg_d2);
    assert_eq!(
        pg_d2["decision"]["supersedes"],
        json!([pg_d1["decision"]["id"]])
    );

    let (sq_res, pg_res) = f
        .call_both(
            author(),
            "operation.resolve",
            json!({"type": "permit-app", "form": "PERMIT-A"}),
        )
        .await;
    assert_json_parity("resolve after decisions", &sq_res, &pg_res);
    assert_eq!(pg_res["decisions_read"], 2);

    for table in [
        "operation_source_orders",
        "operation_namespace_lists",
        "operation_approver_lists",
        "operation_slot_decisions",
    ] {
        f.assert_sqlite_companion_table_empty(table).await;
    }

    f.cleanup().await;
}

#[tokio::test]
async fn open_record_list_frontier_export_import_conform_and_replay_parity() {
    let Some(f) = ParityFixture::open("ops_records").await else {
        return;
    };

    // Publish a type with a check suitable for operation.replay and status words for observations.
    let type_doc = json!({
        "document": {
            "step_types": [{
                "id": "sign-filing",
                "version": 1,
                "by": "applicant",
                "act": "sign",
                "quantifier": "all_of"
            }],
            "operation_types": [{
                "id": "joint-filing",
                "version": 1,
                "slots": [
                    {"name": "preparer"},
                    {"name": "applicant", "repeats": true},
                    {"name": "office"}
                ],
                "steps": [
                    {"name": "request", "by": "preparer"},
                    {"name": "sign", "step_type": {"id": "sign-filing", "version": 1}, "after": ["request"]},
                    {"name": "issue", "by": "office", "after": ["sign"], "outcome": true}
                ],
                "status_words": ["preparer", "applicant", "office", "none"],
                "checks": [{
                    "name": "triage",
                    "results": ["preparer", "applicant", "office", "none"]
                }]
            }]
        }
    });
    let (sq_def, pg_def) = f.call_both(author(), "operation.define", type_doc).await;
    assert_eq!(sq_def, pg_def, "define joint-filing parity");

    // Publish goal_list and word_list in the operations namespace (`local`).
    let (sq_gl, pg_gl) = f
        .call_both(
            office(),
            "operation.define",
            json!({
                "document": {
                    "goal_list": {"version": 1, "goals": [{"term": "file_joint"}]},
                    "word_list": {"version": 1, "words": [{"word": "done", "means": "reached"}]}
                }
            }),
        )
        .await;
    assert_eq!(sq_gl, pg_gl, "office goal/word list parity");

    // Open a typed operation with initial bindings and goal.
    let open_params = json!({
        "type": "joint-filing",
        "observed_at": "2026-04-01T10:00:00Z",
        "goals": ["file_joint"],
        "bindings": {
            "preparer": {"kind": "person", "key": "prep-1", "label": "Pat"},
            "office": {"kind": "office", "key": "city-hall", "label": "City Hall"}
        }
    });
    let (sq_open, pg_open) = f.call_both(office(), "operation.open", open_params).await;
    assert_json_parity("operation.open typed", &sq_open, &pg_open);
    let sq_op = sq_open["operation_id"].as_str().unwrap().to_owned();
    let pg_op = pg_open["operation_id"].as_str().unwrap().to_owned();

    // Bind two applicants via operation.bind (and verify idempotent replay).
    for (key, name) in [("app-1", "Alice"), ("app-2", "Bob")] {
        let sq_b = f
            .sqlite
            .call(
                office(),
                "operation.bind",
                json!({
                    "operation": sq_op,
                    "slot": "applicant",
                    "identity": {"kind": "person", "key": key, "label": name},
                    "observed_at": "2026-04-01T10:05:00Z"
                }),
            )
            .await;
        let pg_b =
            f.pg.call(
                office(),
                "operation.bind",
                json!({
                    "operation": pg_op,
                    "slot": "applicant",
                    "identity": {"kind": "person", "key": key, "label": name},
                    "observed_at": "2026-04-01T10:05:00Z"
                }),
            )
            .await;
        assert_json_parity(&format!("bind {key}"), &sq_b, &pg_b);
    }

    // Open a child untyped operation with parent and goal.
    let sq_child = f
        .sqlite
        .call(
            office(),
            "operation.open",
            json!({
                "parent": sq_op,
                "observed_at": "2026-04-01T10:10:00Z",
                "goals": ["file_joint"]
            }),
        )
        .await;
    let pg_child =
        f.pg.call(
            office(),
            "operation.open",
            json!({
                "parent": pg_op,
                "observed_at": "2026-04-01T10:10:00Z",
                "goals": ["file_joint"]
            }),
        )
        .await;
    assert_json_parity("operation.open untyped child", &sq_child, &pg_child);

    // Check frontier before acts are recorded.
    let sq_f1 = f
        .sqlite
        .call(
            office(),
            "operation.frontier",
            json!({"operation": sq_op, "as_of": "2026-04-01T12:00:00Z"}),
        )
        .await;
    let pg_f1 =
        f.pg.call(
            office(),
            "operation.frontier",
            json!({"operation": pg_op, "as_of": "2026-04-01T12:00:00Z"}),
        )
        .await;
    assert_json_parity("frontier before acts", &sq_f1, &pg_f1);
    assert_eq!(pg_f1["complete"], false);

    // Record acts (including act placed by act_type), a triage observation, and complete the operation.
    let items = json!([
        {
            "kind": "observation",
            "key": "obs-triage-1",
            "word": "preparer",
            "check": "triage",
            "producer": "desk",
            "observed_at": "2026-04-01T10:15:00Z"
        },
        {
            "kind": "act",
            "key": "act-request",
            "step": "request",
            "observed_at": "2026-04-01T10:20:00Z"
        },
        {
            "kind": "act",
            "key": "act-sign-1",
            "act_type": "sign",
            "by": "applicant",
            "identity": {"kind": "person", "key": "app-1"},
            "observed_at": "2026-04-01T10:30:00Z"
        },
        {
            "kind": "act",
            "key": "act-sign-2",
            "step": "sign",
            "identity": {"kind": "person", "key": "app-2"},
            "observed_at": "2026-04-01T10:35:00Z"
        },
        {
            "kind": "act",
            "key": "act-issue",
            "step": "issue",
            "observed_at": "2026-04-01T10:40:00Z"
        }
    ]);
    let sq_rec = f
        .sqlite
        .call(
            office(),
            "operation.record",
            json!({"operation": sq_op, "items": items}),
        )
        .await;
    let pg_rec =
        f.pg.call(
            office(),
            "operation.record",
            json!({"operation": pg_op, "items": items}),
        )
        .await;
    assert_json_parity("operation.record complete flow", &sq_rec, &pg_rec);

    // Replay one item and verify caller_key_conflict on a differing item.
    let sq_rep = f
        .sqlite
        .call(
            office(),
            "operation.record",
            json!({"operation": sq_op, "items": [items[1]]}),
        )
        .await;
    let pg_rep =
        f.pg.call(
            office(),
            "operation.record",
            json!({"operation": pg_op, "items": [items[1]]}),
        )
        .await;
    assert_json_parity("operation.record replay", &sq_rep, &pg_rep);
    assert_eq!(pg_rep["recorded"][0]["replayed"], true);

    let sq_ck = f
        .sqlite
        .refused(
            office(),
            "operation.record",
            json!({
                "operation": sq_op,
                "items": [{"kind": "act", "key": "act-request", "step": "issue", "observed_at": "2026-04-01T10:20:00Z"}]
            }),
        )
        .await;
    let pg_ck = f
        .pg
        .refused(
            office(),
            "operation.record",
            json!({
                "operation": pg_op,
                "items": [{"kind": "act", "key": "act-request", "step": "issue", "observed_at": "2026-04-01T10:20:00Z"}]
            }),
        )
        .await;
    assert_refusal_parity("caller_key_conflict", &sq_ck, &pg_ck, "caller_key_conflict");

    // Frontier is now complete; operation.check runs cleanly.
    let sq_f2 = f
        .sqlite
        .call(
            office(),
            "operation.frontier",
            json!({"operation": sq_op, "as_of": "2026-04-01T12:00:00Z"}),
        )
        .await;
    let pg_f2 =
        f.pg.call(
            office(),
            "operation.frontier",
            json!({"operation": pg_op, "as_of": "2026-04-01T12:00:00Z"}),
        )
        .await;
    assert_json_parity("frontier after completion", &sq_f2, &pg_f2);
    assert_eq!(pg_f2["complete"], true);

    let sq_chk = f
        .sqlite
        .call(
            office(),
            "operation.check",
            json!({"operation": sq_op, "as_of": "2026-04-01T12:00:00Z"}),
        )
        .await;
    let pg_chk =
        f.pg.call(
            office(),
            "operation.check",
            json!({"operation": pg_op, "as_of": "2026-04-01T12:00:00Z"}),
        )
        .await;
    assert_json_parity("operation.check", &sq_chk, &pg_chk);

    // operation.get and operation.list with typed/goal/identity/time-window filters.
    let sq_get = f
        .sqlite
        .call(office(), "operation.get", json!({"id": sq_op}))
        .await;
    let pg_get =
        f.pg.call(office(), "operation.get", json!({"id": pg_op}))
            .await;
    assert_json_parity("operation.get", &sq_get, &pg_get);

    for (label, filter) in [
        ("list all", json!({})),
        ("list typed true", json!({"typed": true})),
        ("list typed false", json!({"typed": false})),
        ("list goal", json!({"goal": "file_joint"})),
        (
            "list identity",
            json!({"identity": {"kind": "person", "key": "app-1"}}),
        ),
        (
            "list time window",
            json!({"opened_from": "2026-04-01T09:00:00Z", "opened_to": "2026-04-01T10:05:00Z"}),
        ),
    ] {
        let (sq_l, pg_l) = f.call_both(office(), "operation.list", filter).await;
        assert_json_parity(label, &sq_l, &pg_l);
    }

    // Export records (by type and full namespace) and import into a second namespace.
    let (sq_exp, pg_exp) = f
        .call_both(
            office(),
            "operation.export_records",
            json!({"type": "joint-filing"}),
        )
        .await;
    assert_json_parity("export_records by type", &sq_exp, &pg_exp);
    assert_eq!(pg_exp["operations"].as_array().unwrap().len(), 1);

    // Re-key exported operation_id so it imports cleanly into `office-2`.
    let mut sq_doc = sq_exp.clone();
    let mut pg_doc = pg_exp.clone();
    sq_doc["operations"][0]["operation_id"] = json!("imported-op-1");
    pg_doc["operations"][0]["operation_id"] = json!("imported-op-1");
    let sq_imp = f
        .sqlite
        .call(
            second_office(),
            "operation.import_records",
            json!({"document": sq_doc}),
        )
        .await;
    let pg_imp =
        f.pg.call(
            second_office(),
            "operation.import_records",
            json!({"document": pg_doc}),
        )
        .await;
    assert_eq!(sq_imp, pg_imp, "import_records parity");
    assert_eq!(pg_imp["operations"], json!(["imported-op-1"]));

    // operation.conform and operation.replay (writes scoreboard row).
    let sq_conf = f
        .sqlite
        .call(
            office(),
            "operation.conform",
            json!({"operation": sq_op, "type": "joint-filing", "version": 1}),
        )
        .await;
    let pg_conf =
        f.pg.call(
            office(),
            "operation.conform",
            json!({"operation": pg_op, "type": "joint-filing", "version": 1}),
        )
        .await;
    assert_json_parity("operation.conform", &sq_conf, &pg_conf);

    let replay_caller = who("type-author", Some(TYPES), &["local"]);
    let sq_replay = f
        .sqlite
        .call(
            replay_caller.clone(),
            "operation.replay",
            json!({
                "type": "joint-filing",
                "version": 1,
                "operations": [sq_op],
                "label": "triage"
            }),
        )
        .await;
    let pg_replay =
        f.pg.call(
            replay_caller,
            "operation.replay",
            json!({
                "type": "joint-filing",
                "version": 1,
                "operations": [pg_op],
                "label": "triage"
            }),
        )
        .await;
    assert_eq!(
        sq_replay["scoreboard"]["counts"], pg_replay["scoreboard"]["counts"],
        "replay scoreboard counts parity"
    );
    assert_eq!(
        sq_replay["scoreboard"]["counts_digest"], pg_replay["scoreboard"]["counts_digest"],
        "replay scoreboard counts_digest parity"
    );
    assert_eq!(pg_replay["scoreboard"]["counts"]["label"]["moments"], 1);
    assert_eq!(pg_replay["scoreboard"]["counts"]["label"]["agreed"], 1);

    for table in [
        "operations",
        "operation_records",
        "operation_record_actors",
        "operation_scoreboards",
    ] {
        f.assert_sqlite_companion_table_empty(table).await;
    }

    f.cleanup().await;
}

#[tokio::test]
async fn propose_later_version_and_approve_parity() {
    let Some(f) = ParityFixture::open("propose_approve").await else {
        return;
    };

    let proposer = who("proposer-1", Some(TYPES), &["local"]);
    let approver = who("approver-1", Some(TYPES), &["local"]);

    // Publish sign-off v1 and an approver list naming approver-1 in role "auditor".
    let v1_doc = json!({
        "document": {
            "operation_types": [{
                "id": "sign-off",
                "version": 1,
                "slots": [
                    {"name": "requester"},
                    {"name": "reviewer"}
                ],
                "steps": [
                    {"name": "submit", "by": "requester"},
                    {"name": "approve", "by": "reviewer", "after": ["submit"], "outcome": true}
                ],
                "approvers": {
                    "slot:requester": ["auditor"],
                    "slot:reviewer": ["auditor"],
                    "outcome": ["auditor"]
                }
            }],
            "approver_list": {
                "version": 1,
                "approvers": [
                    {"actor": "approver-1", "roles": ["auditor"]}
                ]
            }
        }
    });
    let (sq_def, pg_def) = f
        .call_both(proposer.clone(), "operation.define", v1_doc)
        .await;
    assert_eq!(sq_def, pg_def, "sign-off v1 define parity");

    // Read published v1 contract and approve every part directly.
    let (sq_c1, pg_c1) = f
        .call_both(
            approver.clone(),
            "operation.contract",
            json!({"type": "sign-off", "version": 1}),
        )
        .await;
    assert_json_parity("v1 contract before approval", &sq_c1, &pg_c1);
    assert_eq!(pg_c1["approved"], false);

    let parts: Vec<(String, String)> = pg_c1["parts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            (
                p["part"].as_str().unwrap().to_owned(),
                p["digest"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert!(!parts.is_empty());

    let mut last_pg_approved = false;
    for (part, digest) in &parts {
        let (sq_a, pg_a) = f
            .call_both(
                approver.clone(),
                "operation.approve",
                json!({
                    "type": "sign-off",
                    "version": 1,
                    "part": part,
                    "part_digest": digest,
                    "role": "auditor"
                }),
            )
            .await;
        assert_json_parity(&format!("approve v1 part {part}"), &sq_a, &pg_a);
        assert_eq!(pg_a["written"], true);
        last_pg_approved = pg_a["approved"].as_bool().unwrap();
    }
    assert!(
        last_pg_approved,
        "v1 should be approved once all parts are approved"
    );

    // Replaying an approval reports already_approved=true and written=false.
    let (sq_dup, pg_dup) = f
        .call_both(
            approver.clone(),
            "operation.approve",
            json!({
                "type": "sign-off",
                "version": 1,
                "part": parts[0].0,
                "part_digest": parts[0].1,
                "role": "auditor"
            }),
        )
        .await;
    assert_json_parity("v1 approval replay", &sq_dup, &pg_dup);
    assert_eq!(pg_dup["written"], false);
    assert_eq!(pg_dup["already_approved"], true);

    // Open an operation pinning v1 so operation.propose (change) reads operations-typed-to.
    let (sq_op, pg_op) = f
        .call_both(
            office(),
            "operation.open",
            json!({
                "type": "sign-off",
                "observed_at": "2026-04-02T10:00:00Z",
                "bindings": {
                    "requester": {"kind": "person", "key": "req-1"},
                    "reviewer": {"kind": "person", "key": "rev-1"}
                }
            }),
        )
        .await;
    assert_json_parity("open sign-off v1 operation", &sq_op, &pg_op);

    // Propose v2 adding a third slot and step (later proposal version, call 2).
    let v2_change = json!({
        "id": "sign-off",
        "slots": [
            {"name": "requester"},
            {"name": "reviewer"},
            {"name": "director"}
        ],
        "steps": [
            {"name": "submit", "by": "requester"},
            {"name": "approve", "by": "reviewer", "after": ["submit"]},
            {"name": "countersign", "by": "director", "after": ["approve"], "outcome": true}
        ],
        "approvers": {
            "slot:requester": ["auditor"],
            "slot:reviewer": ["auditor"],
            "slot:director": ["auditor"],
            "outcome": ["auditor"]
        }
    });
    let (sq_p2, pg_p2) = f
        .call_both(
            proposer.clone(),
            "operation.propose",
            json!({"type": "sign-off", "change": v2_change}),
        )
        .await;
    assert_eq!(pg_p2["version"], 2);
    assert_eq!(pg_p2["base_version"], 1);
    assert_eq!(sq_p2["candidate_digest"], pg_p2["candidate_digest"]);
    assert_eq!(sq_p2["diff"], pg_p2["diff"]);
    assert_eq!(
        sq_p2["measure"]["operations"],
        pg_p2["measure"]["operations"]
    );
    assert_eq!(pg_p2["measure"]["operations"], 1);

    let sq_prop_id = sq_p2["proposal"].as_str().unwrap().to_owned();
    let pg_prop_id = pg_p2["proposal"].as_str().unwrap().to_owned();

    // Repeating the same later proposal while open is refused with proposal_repeated.
    let (sq_rep_err, pg_rep_err) = f
        .refused_both(
            proposer.clone(),
            "operation.propose",
            json!({"type": "sign-off", "change": v2_change}),
        )
        .await;
    assert!(sq_rep_err.contains("proposal_repeated"), "{sq_rep_err}");
    assert!(pg_rep_err.contains("proposal_repeated"), "{pg_rep_err}");

    // Read contract for the v2 proposal and approve every unapproved part until it publishes v2.
    let sq_c2 = f
        .sqlite
        .call(
            approver.clone(),
            "operation.contract",
            json!({"proposal": sq_prop_id}),
        )
        .await;
    let pg_c2 =
        f.pg.call(
            approver.clone(),
            "operation.contract",
            json!({"proposal": pg_prop_id}),
        )
        .await;
    assert_json_parity("v2 proposal contract", &sq_c2, &pg_c2);
    assert_eq!(pg_c2["base_version"], 1);
    assert_eq!(pg_c2["published_from_proposal"], false);

    let mut sq_published = Value::Null;
    let mut pg_published = Value::Null;
    for part in pg_c2["parts"].as_array().unwrap() {
        if part["approved"] == json!(true) {
            continue;
        }
        let name = part["part"].as_str().unwrap();
        let digest = part["digest"].as_str().unwrap();
        let sq_a = f
            .sqlite
            .call(
                approver.clone(),
                "operation.approve",
                json!({
                    "type": "sign-off",
                    "version": 2,
                    "proposal": sq_prop_id,
                    "part": name,
                    "part_digest": digest,
                    "role": "auditor"
                }),
            )
            .await;
        let pg_a =
            f.pg.call(
                approver.clone(),
                "operation.approve",
                json!({
                    "type": "sign-off",
                    "version": 2,
                    "proposal": pg_prop_id,
                    "part": name,
                    "part_digest": digest,
                    "role": "auditor"
                }),
            )
            .await;
        assert_json_parity(&format!("approve v2 proposal part {name}"), &sq_a, &pg_a);
        if !sq_a["published"].is_null() {
            sq_published = sq_a["published"].clone();
        }
        if !pg_a["published"].is_null() {
            pg_published = pg_a["published"].clone();
        }
    }
    assert_eq!(sq_published, pg_published, "v2 published summary parity");
    assert_eq!(pg_published["version"], 2);

    // Calling contract again on the published proposal sees published_from_proposal=true.
    let sq_c2_after = f
        .sqlite
        .call(
            approver.clone(),
            "operation.contract",
            json!({"proposal": sq_prop_id}),
        )
        .await;
    let pg_c2_after =
        f.pg.call(
            approver,
            "operation.contract",
            json!({"proposal": pg_prop_id}),
        )
        .await;
    assert_json_parity(
        "v2 proposal contract after publish",
        &sq_c2_after,
        &pg_c2_after,
    );
    assert_eq!(pg_c2_after["published_from_proposal"], true);

    for table in ["operation_proposals", "operation_approvals"] {
        f.assert_sqlite_companion_table_empty(table).await;
    }

    f.cleanup().await;
}

#[tokio::test]
async fn resolve_typed_and_untyped_parity() {
    let Some(f) = ParityFixture::open("resolve").await else {
        return;
    };

    // Load form in BOTH type namespace (for typed resolve) and office namespace (for untyped resolve).
    let form_doc = json!({
        "document": {
            "form_id": "PERMIT-R",
            "revision": "2026-01",
            "title": "Permit application PERMIT-R",
            "source": {
                "url": "https://forms.example/permit-r.pdf",
                "sha256": "2".repeat(64)
            },
            "terms": {
                "kinds": [{"name": "person"}, {"name": "parcel"}],
                "roles": [{"name": "applicant"}, {"name": "parcel"}, {"name": "owner"}],
                "relations": [{"name": "owns"}]
            },
            "subjects": [
                {"id": "applicant", "kind": "person", "role": "applicant"},
                {"id": "parcel", "kind": "parcel", "role": "parcel"},
                {"id": "landlord", "kind": "person", "role": "owner", "relations": [{"relation": "owns", "to": "parcel"}]}
            ],
            "fields": [{
                "name": "identification number",
                "definition": "Number identifying a party or parcel.",
                "value_type": "identifier"
            }],
            "items": [{
                "label": "Applicant ID",
                "page": 1,
                "order": 1,
                "item_kind": "text",
                "filled_by": "applicant",
                "about": "applicant",
                "field": "identification number"
            }]
        }
    });
    f.call_both(author(), "forms.load", form_doc.clone()).await;
    f.call_both(office(), "forms.load", form_doc).await;

    // Define a type with role-matched slots and a relation-defined slot.
    let type_doc = json!({
        "document": {
            "operation_types": [{
                "id": "permit-resolve",
                "version": 1,
                "slots": [
                    {"name": "applicant", "kind": "person", "role": "applicant"},
                    {"name": "parcel", "kind": "parcel", "role": "parcel"},
                    {"name": "parcel_owner", "defined_by": {"relation": "owns", "slot": "parcel"}}
                ],
                "steps": [
                    {"name": "apply", "by": "applicant"},
                    {"name": "consent", "by": "parcel_owner", "after": ["apply"], "outcome": true}
                ]
            }]
        }
    });
    f.call_both(author(), "operation.define", type_doc).await;

    // Typed resolve exercises role and relation rungs.
    let (sq_tr, pg_tr) = f
        .call_both(
            author(),
            "operation.resolve",
            json!({"type": "permit-resolve", "form": "PERMIT-R"}),
        )
        .await;
    assert_json_parity("typed resolve", &sq_tr, &pg_tr);

    // Open an untyped operation and record bindings with roles, then resolve against the operation.
    let (sq_open, pg_open) = f
        .call_both(
            office(),
            "operation.open",
            json!({"observed_at": "2026-04-03T10:00:00Z"}),
        )
        .await;
    let sq_op = sq_open["operation_id"].as_str().unwrap().to_owned();
    let pg_op = pg_open["operation_id"].as_str().unwrap().to_owned();
    let items = json!([
        {
            "kind": "binding",
            "key": "b-app",
            "slot": "applicant",
            "role": "applicant",
            "identity": {"kind": "person", "key": "p-1"},
            "observed_at": "2026-04-03T10:01:00Z"
        },
        {
            "kind": "binding",
            "key": "b-parcel",
            "slot": "parcel",
            "role": "parcel",
            "identity": {"kind": "parcel", "key": "lot-9"},
            "observed_at": "2026-04-03T10:02:00Z"
        }
    ]);
    f.sqlite
        .call(
            office(),
            "operation.record",
            json!({"operation": sq_op, "items": items}),
        )
        .await;
    f.pg.call(
        office(),
        "operation.record",
        json!({"operation": pg_op, "items": items}),
    )
    .await;

    let sq_ur = f
        .sqlite
        .call(
            office(),
            "operation.resolve",
            json!({"operation": sq_op, "form": "PERMIT-R"}),
        )
        .await;
    let pg_ur =
        f.pg.call(
            office(),
            "operation.resolve",
            json!({"operation": pg_op, "form": "PERMIT-R"}),
        )
        .await;
    assert_json_parity("untyped resolve", &sq_ur, &pg_ur);
    assert_eq!(pg_ur["bindings_read"], 2);

    f.cleanup().await;
}

#[tokio::test]
async fn trace_traces_and_v1_proposal_parity() {
    let Some(f) = ParityFixture::open("trace_v1").await else {
        return;
    };

    let proposer = who("proposer-1", Some(TYPES), &["local"]);
    let approver = who("approver-1", Some(TYPES), &["local"]);

    // Load terms in both namespaces so untyped records and v1 proposal compilation see them.
    let terms_form = json!({
        "document": {
            "form_id": "TERMS-T",
            "revision": "2026-01",
            "title": "Terms form",
            "source": {
                "url": "https://forms.example/terms-t.pdf",
                "sha256": "3".repeat(64)
            },
            "terms": {
                "kinds": [{"name": "person"}],
                "roles": [{"name": "applicant"}, {"name": "clerk"}]
            },
            "subjects": [
                {"id": "applicant", "kind": "person", "role": "applicant"}
            ],
            "fields": [{
                "name": "case ref",
                "definition": "Case reference identifier.",
                "value_type": "identifier"
            }],
            "items": [{
                "label": "Case ref",
                "page": 1,
                "order": 1,
                "item_kind": "text",
                "filled_by": "applicant",
                "about": "applicant",
                "field": "case ref"
            }]
        }
    });
    f.call_both(office(), "forms.load", terms_form.clone())
        .await;
    f.call_both(proposer.clone(), "forms.load", terms_form)
        .await;

    // Publish goal_list and word_list in `local`, and approver_list in `filing-types`.
    f.call_both(
        office(),
        "operation.define",
        json!({
            "document": {
                "goal_list": {"version": 1, "goals": [{"term": "issue_license"}]},
                "word_list": {
                    "version": 1,
                    "words": [
                        {"word": "granted", "means": "reached"},
                        {"word": "sent_back", "means": "sent_back"}
                    ]
                }
            }
        }),
    )
    .await;
    f.call_both(
        proposer.clone(),
        "operation.define",
        json!({
            "document": {
                "approver_list": {
                    "version": 1,
                    "approvers": [{"actor": "approver-1", "roles": ["auditor"]}]
                }
            }
        }),
    )
    .await;

    // Open two untyped operations with goal `issue_license` and identical act sequences
    // (one includes a sent_back observation so keep vs drop voided modes both exercise).
    let mut sq_ops = Vec::new();
    let mut pg_ops = Vec::new();
    for idx in 0..2 {
        let opened_at = format!("2026-04-04T1{idx}:00:00Z");
        let (sq_o, pg_o) = f
            .call_both(
                office(),
                "operation.open",
                json!({"observed_at": opened_at, "goals": ["issue_license"]}),
            )
            .await;
        let sq_id = sq_o["operation_id"].as_str().unwrap().to_owned();
        let pg_id = pg_o["operation_id"].as_str().unwrap().to_owned();

        let mut items = vec![
            json!({
                "kind": "binding",
                "key": "b-app",
                "slot": "applicant",
                "role": "applicant",
                "identity": {"kind": "person", "key": format!("a-{idx}")},
                "observed_at": format!("2026-04-04T1{idx}:01:00Z")
            }),
            json!({
                "kind": "binding",
                "key": "b-clerk",
                "slot": "clerk",
                "role": "clerk",
                "identity": {"kind": "person", "key": format!("c-{idx}")},
                "observed_at": format!("2026-04-04T1{idx}:02:00Z")
            }),
            json!({
                "kind": "act",
                "key": "act-apply",
                "act_type": "apply",
                "by": "applicant",
                "observed_at": format!("2026-04-04T1{idx}:05:00Z")
            }),
        ];
        if idx == 1 {
            items.push(json!({
                "kind": "observation",
                "key": "obs-back",
                "word": "sent_back",
                "producer": "desk",
                "about": ["act-apply"],
                "observed_at": format!("2026-04-04T1{idx}:06:00Z")
            }));
            items.push(json!({
                "kind": "act",
                "key": "act-apply-2",
                "act_type": "apply",
                "by": "applicant",
                "observed_at": format!("2026-04-04T1{idx}:07:00Z")
            }));
        }
        items.push(json!({
            "kind": "act",
            "key": "act-issue",
            "act_type": "issue",
            "by": "clerk",
            "observed_at": format!("2026-04-04T1{idx}:10:00Z")
        }));
        items.push(json!({
            "kind": "observation",
            "key": "obs-done",
            "word": "granted",
            "producer": "desk",
            "observed_at": format!("2026-04-04T1{idx}:12:00Z")
        }));

        f.sqlite
            .call(
                office(),
                "operation.record",
                json!({"operation": sq_id, "items": items}),
            )
            .await;
        f.pg.call(
            office(),
            "operation.record",
            json!({"operation": pg_id, "items": items}),
        )
        .await;
        sq_ops.push(sq_id);
        pg_ops.push(pg_id);
    }

    // operation.trace in both voided modes (`keep` and `drop`).
    for voided in ["keep", "drop"] {
        let sq_t = f
            .sqlite
            .call(
                office(),
                "operation.trace",
                json!({"operation": sq_ops[1], "voided": voided}),
            )
            .await;
        let pg_t =
            f.pg.call(
                office(),
                "operation.trace",
                json!({"operation": pg_ops[1], "voided": voided}),
            )
            .await;
        assert_json_parity(&format!("operation.trace voided={voided}"), &sq_t, &pg_t);
    }

    // operation.traces filtered by goal and typed=false (exercises operations-to-trace and records-for-operations).
    let (sq_ts, pg_ts) = f
        .call_both(
            office(),
            "operation.traces",
            json!({"goal": "issue_license", "typed": false, "voided": "drop"}),
        )
        .await;
    assert_json_parity("operation.traces drop", &sq_ts, &pg_ts);
    let trace_key = pg_ts["groups"][0]["key"].as_str().unwrap().to_owned();
    assert_eq!(pg_ts["groups"][0]["n"], 2);

    // Propose v1 from that trace group (exercises operations-to-trace, operation-proposals-same, operation-proposal-insert).
    let propose_params = json!({
        "type": "license-flow",
        "goal": "issue_license",
        "trace": trace_key,
        "voided": "drop",
        "approvers": {
            "slot:applicant": ["auditor"],
            "slot:clerk": ["auditor"],
            "outcome": ["auditor"]
        }
    });
    let (sq_p1, pg_p1) = f
        .call_both(proposer.clone(), "operation.propose", propose_params)
        .await;
    assert_eq!(pg_p1["version"], 1);
    assert_eq!(sq_p1["candidate_digest"], pg_p1["candidate_digest"]);
    assert_eq!(sq_p1["counted"]["n"], pg_p1["counted"]["n"]);
    assert_eq!(pg_p1["counted"]["n"], 2);

    // Approve every part of the v1 proposal so it publishes v1.
    let sq_pid = sq_p1["proposal"].as_str().unwrap().to_owned();
    let pg_pid = pg_p1["proposal"].as_str().unwrap().to_owned();
    let sq_c = f
        .sqlite
        .call(
            approver.clone(),
            "operation.contract",
            json!({"proposal": sq_pid}),
        )
        .await;
    let pg_c =
        f.pg.call(
            approver.clone(),
            "operation.contract",
            json!({"proposal": pg_pid}),
        )
        .await;
    assert_json_parity("v1 proposal contract", &sq_c, &pg_c);

    let mut published = Value::Null;
    for part in pg_c["parts"].as_array().unwrap() {
        let name = part["part"].as_str().unwrap();
        let digest = part["digest"].as_str().unwrap();
        let sq_a = f
            .sqlite
            .call(
                approver.clone(),
                "operation.approve",
                json!({
                    "type": "license-flow",
                    "version": 1,
                    "proposal": sq_pid,
                    "part": name,
                    "part_digest": digest,
                    "role": "auditor"
                }),
            )
            .await;
        let pg_a =
            f.pg.call(
                approver.clone(),
                "operation.approve",
                json!({
                    "type": "license-flow",
                    "version": 1,
                    "proposal": pg_pid,
                    "part": name,
                    "part_digest": digest,
                    "role": "auditor"
                }),
            )
            .await;
        assert_json_parity(&format!("approve v1 proposal part {name}"), &sq_a, &pg_a);
        if !pg_a["published"].is_null() {
            published = pg_a["published"].clone();
        }
    }
    assert_eq!(published["version"], 1);

    f.cleanup().await;
}

#[tokio::test]
async fn decisions_tie_break_order_difference_is_pinned() {
    let Some(f) = ParityFixture::open("dec_tiebreak").await else {
        return;
    };

    // Insert two decisions with identical decided_at_us and reverse-lexicographical decision_ids:
    // "dec-b" inserted first, "dec-a" inserted second. SQLite's `ORDER BY decided_at_us, rowid`
    // returns insertion order ["dec-b", "dec-a"], whereas Postgres has no rowid and orders ties
    // by `decision_id`, returning ["dec-a", "dec-b"]. (In normal operation, decision_ids are
    // monotonic UUIDv7s so both orders agree.)
    for (id, slot) in [("dec-b", "slot_first"), ("dec-a", "slot_second")] {
        let params = vec![
            SqlValue::Text(TYPES.to_owned()),
            SqlValue::Text(id.to_owned()),
            SqlValue::Text("permit-app".to_owned()),
            SqlValue::Text("PERMIT-A".to_owned()),
            SqlValue::Text("[\"applicant\"]".to_owned()),
            SqlValue::Integer(1),
            SqlValue::Text("2026-01".to_owned()),
            SqlValue::Text(slot.to_owned()),
            SqlValue::Text("tie-break test".to_owned()),
            SqlValue::Text("desk".to_owned()),
            SqlValue::Integer(1_000_000),
            SqlValue::Text("[]".to_owned()),
        ];
        let mut sq_w = f.sqlite.sql.writer().await.expect("sqlite writer");
        sq_w.execute(khive_pack_operation::queries::statement(
            Query::DecisionInsert,
            SqlDialect::Sqlite,
            params.clone(),
        ))
        .await
        .expect("sqlite insert decision");
        drop(sq_w);

        let mut pg_w = f.pg.sql.writer().await.expect("pg writer");
        pg_w.execute(khive_pack_operation::queries::statement(
            Query::DecisionInsert,
            SqlDialect::Postgres,
            params,
        ))
        .await
        .expect("pg insert decision");
        drop(pg_w);
    }

    let query_params = vec![
        SqlValue::Text(TYPES.to_owned()),
        SqlValue::Text("permit-app".to_owned()),
        SqlValue::Text("PERMIT-A".to_owned()),
    ];
    let mut sq_r = f.sqlite.sql.reader().await.expect("sqlite reader");
    let sq_ids: Vec<String> = sq_r
        .query_all(khive_pack_operation::queries::statement(
            Query::DecisionsFor,
            SqlDialect::Sqlite,
            query_params.clone(),
        ))
        .await
        .expect("sqlite decisions_for")
        .iter()
        .map(|row| row.text("decision_id").unwrap().to_owned())
        .collect();
    drop(sq_r);

    let mut pg_r = f.pg.sql.reader().await.expect("pg reader");
    let pg_ids: Vec<String> = pg_r
        .query_all(khive_pack_operation::queries::statement(
            Query::DecisionsFor,
            SqlDialect::Postgres,
            query_params,
        ))
        .await
        .expect("pg decisions_for")
        .iter()
        .map(|row| row.text("decision_id").unwrap().to_owned())
        .collect();
    drop(pg_r);

    assert_eq!(sq_ids, vec!["dec-b", "dec-a"]);
    assert_eq!(pg_ids, vec!["dec-a", "dec-b"]);

    f.cleanup().await;
}
