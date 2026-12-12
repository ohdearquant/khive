//! Live schema parity and invariant tests for the operation pack's Postgres
//! migrations against both SQLite and Postgres (including a transaction-mode
//! pooler).

#![cfg(feature = "postgres")]

use std::collections::{BTreeMap, BTreeSet};

use khive_db_postgres::{OpenMode, PostgresStore, PACK_LEDGER_TABLE};
use khive_pack_forms as _;
use khive_pack_kg as _;
use khive_pack_operation::OperationPack;
use khive_runtime::{KhiveRuntime, PackRegistry, RuntimeConfig, VerbRegistryBuilder};
use khive_storage::{
    validate_pack_postgres_migrations, PackPostgresMigration, PostgresUrl, SqlStatement, SqlValue,
};
use khive_types::Pack;
use uuid::Uuid;

const OPERATION_TABLES: &[&str] = &[
    "operation_definitions",
    "operations",
    "operation_records",
    "operation_record_actors",
    "operation_slot_decisions",
    "operation_source_orders",
    "operation_namespace_lists",
    "operation_proposals",
    "operation_approvals",
    "operation_approver_lists",
    "operation_scoreboards",
];

const OPERATION_INDEXES: &[&str] = &[
    "operation_binding_sequence",
    "operation_proposals_same",
    "operation_proposals_later",
    "operation_approvals_by_digest",
    "operation_scoreboards_by_type",
];

fn postgres_migrations() -> &'static [PackPostgresMigration] {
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
    let suffix = &Uuid::new_v4().simple().to_string()[..12];
    let short_label: String = label
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        .take(20)
        .collect::<String>()
        .to_ascii_lowercase();
    format!("khive_op_{short_label}_{suffix}")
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
        .expect("drop test schema");
    transaction.commit().await.expect("commit schema drop");
}

fn open_sqlite_runtime() -> KhiveRuntime {
    let packs = vec![
        "kg".to_owned(),
        "forms".to_owned(),
        OperationPack::NAME.to_owned(),
    ];
    let runtime = KhiveRuntime::new(RuntimeConfig {
        db_path: None,
        packs: packs.clone(),
        actor_id: Some("schema-test".to_owned()),
        ..RuntimeConfig::no_embeddings()
    })
    .expect("in-memory SQLite runtime");
    let mut builder = VerbRegistryBuilder::new();
    builder.with_actor_id(Some("schema-test".to_owned()));
    PackRegistry::register_packs(&packs, runtime.clone(), &mut builder)
        .expect("operation pack registration");
    let registry = builder.build().expect("verb registry");
    registry
        .apply_schema_plans_with_map(&Default::default(), runtime.backend())
        .expect("SQLite operation schema installation");
    runtime
}

fn render_postgres_sql(schema: &str, template: &str) -> String {
    let prefix = format!("\"{schema}\".");
    template
        .replace("{schema}.", &prefix)
        .replace("{blob}", "'\\x7b7d'::bytea")
}

struct DualStore {
    sqlite: KhiveRuntime,
    postgres: PostgresStore,
    schema: String,
}

impl DualStore {
    async fn open(url: &PostgresUrl, label: &str) -> Self {
        let sqlite = open_sqlite_runtime();
        let schema = fresh_schema(label);
        let mut postgres = PostgresStore::open(url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open Postgres store");
        if let Err(err) = postgres
            .apply_pack_migrations(OperationPack::NAME, postgres_migrations())
            .await
        {
            drop_schema(&mut postgres).await;
            panic!("apply operation pack Postgres migrations: {err}");
        }
        Self {
            sqlite,
            postgres,
            schema,
        }
    }

    fn render_sqlite(template: &str) -> String {
        template
            .replace("{schema}.", "")
            .replace("{blob}", "X'7b7d'")
    }

    fn render_postgres(&self, template: &str) -> String {
        render_postgres_sql(&self.schema, template)
    }

    async fn run_sqlite(&self, template: &str) -> Result<(), String> {
        let sql = Self::render_sqlite(template);
        let mut writer = self
            .sqlite
            .sql()
            .writer()
            .await
            .map_err(|e| e.to_string())?;
        writer
            .execute(SqlStatement::new(sql, vec![]))
            .await
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    async fn run_postgres(&mut self, template: &str) -> Result<(), String> {
        let sql = self.render_postgres(template);
        let tx = self
            .postgres
            .write_transaction("invariant_check")
            .await
            .map_err(|e| e.to_string())?;
        match tx.batch_execute(&sql).await {
            Ok(()) => tx.commit().await.map_err(|e| e.to_string()),
            Err(error) => {
                let message = error.to_string();
                let _ = tx.rollback().await;
                Err(message)
            }
        }
    }

    async fn check_invariant(mut self, setup: &[&str], accept: &[&str], refuse: &[&str]) {
        let mut failure: Option<String> = None;

        'run: {
            for stmt in setup {
                if let Err(err) = self.run_sqlite(stmt).await {
                    failure = Some(format!("SQLite setup failed on `{stmt}`: {err}"));
                    break 'run;
                }
                if let Err(err) = self.run_postgres(stmt).await {
                    failure = Some(format!("Postgres setup failed on `{stmt}`: {err}"));
                    break 'run;
                }
            }
            for stmt in accept {
                if let Err(err) = self.run_sqlite(stmt).await {
                    failure = Some(format!("SQLite unexpectedly refused `{stmt}`: {err}"));
                    break 'run;
                }
                if let Err(err) = self.run_postgres(stmt).await {
                    failure = Some(format!("Postgres unexpectedly refused `{stmt}`: {err}"));
                    break 'run;
                }
            }
            for stmt in refuse {
                let sqlite_res = self.run_sqlite(stmt).await;
                let pg_res = self.run_postgres(stmt).await;
                if sqlite_res.is_ok() {
                    failure = Some(format!("SQLite unexpectedly accepted `{stmt}`"));
                    break 'run;
                }
                if pg_res.is_ok() {
                    failure = Some(format!("Postgres unexpectedly accepted `{stmt}`"));
                    break 'run;
                }
            }
        }

        drop_schema(&mut self.postgres).await;
        if let Some(message) = failure {
            panic!("{message}");
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct TableShape {
    columns: Vec<(String, bool)>,
    primary_key: Vec<String>,
}

async fn read_sqlite_shapes(runtime: &KhiveRuntime) -> BTreeMap<String, TableShape> {
    let mut reader = runtime.sql().reader().await.expect("SQLite reader");
    let table_rows = reader
        .query_all(SqlStatement::new(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name LIKE 'operation%' ORDER BY name",
            vec![],
        ))
        .await
        .expect("list SQLite operation tables");

    let mut shapes = BTreeMap::new();
    for row in table_rows {
        let Some(SqlValue::Text(table)) = row.get("name") else {
            panic!("expected table name text");
        };
        let info_rows = reader
            .query_all(SqlStatement::new(
                format!(
                    "SELECT name, \"notnull\", pk FROM pragma_table_info('{table}') ORDER BY cid"
                ),
                vec![],
            ))
            .await
            .expect("pragma_table_info");
        let mut columns = Vec::new();
        let mut pk_cols: Vec<(i64, String)> = Vec::new();
        for info in info_rows {
            let Some(SqlValue::Text(name)) = info.get("name") else {
                panic!("column name");
            };
            let Some(SqlValue::Integer(notnull)) = info.get("notnull") else {
                panic!("notnull flag");
            };
            let Some(SqlValue::Integer(pk)) = info.get("pk") else {
                panic!("pk ordinal");
            };
            columns.push((name.clone(), *notnull != 0));
            if *pk > 0 {
                pk_cols.push((*pk, name.clone()));
            }
        }
        pk_cols.sort_by_key(|(ord, _)| *ord);
        let primary_key = pk_cols.into_iter().map(|(_, name)| name).collect();
        shapes.insert(
            table.clone(),
            TableShape {
                columns,
                primary_key,
            },
        );
    }
    shapes
}

async fn read_postgres_shapes(
    store: &mut PostgresStore,
) -> (BTreeMap<String, TableShape>, BTreeSet<String>) {
    let schema = store.schema().to_owned();
    let tx = store.read_transaction().await.expect("read transaction");

    let table_rows = tx
        .query_typed(
            &format!(
                "SELECT table_name FROM information_schema.tables \
                 WHERE table_schema = '{schema}' AND table_type = 'BASE TABLE' \
                   AND table_name LIKE 'operation%' \
                 ORDER BY table_name"
            ),
            &[],
        )
        .await
        .expect("list Postgres operation tables");

    let mut shapes = BTreeMap::new();
    for row in table_rows {
        let table: String = row.get(0);
        let col_rows = tx
            .query_typed(
                &format!(
                    "SELECT column_name, is_nullable \
                     FROM information_schema.columns \
                     WHERE table_schema = '{schema}' AND table_name = '{table}' \
                     ORDER BY ordinal_position"
                ),
                &[],
            )
            .await
            .expect("read Postgres columns");
        let columns = col_rows
            .into_iter()
            .map(|c| {
                let name: String = c.get(0);
                let nullable: String = c.get(1);
                (name, nullable == "NO")
            })
            .collect();

        let pk_rows = tx
            .query_typed(
                &format!(
                    "SELECT kcu.column_name \
                     FROM information_schema.table_constraints tc \
                     JOIN information_schema.key_column_usage kcu \
                       ON tc.constraint_name = kcu.constraint_name \
                      AND tc.table_schema = kcu.table_schema \
                      AND tc.table_name = kcu.table_name \
                     WHERE tc.table_schema = '{schema}' \
                       AND tc.table_name = '{table}' \
                       AND tc.constraint_type = 'PRIMARY KEY' \
                     ORDER BY kcu.ordinal_position"
                ),
                &[],
            )
            .await
            .expect("read Postgres primary key");
        let primary_key = pk_rows.into_iter().map(|r| r.get::<_, String>(0)).collect();

        shapes.insert(
            table,
            TableShape {
                columns,
                primary_key,
            },
        );
    }

    let idx_rows = tx
        .query_typed(
            &format!(
                "SELECT indexname FROM pg_indexes \
                 WHERE schemaname = '{schema}' AND tablename LIKE 'operation%'"
            ),
            &[],
        )
        .await
        .expect("read Postgres indexes");
    let indexes = idx_rows
        .into_iter()
        .map(|r| r.get::<_, String>(0))
        .collect();

    tx.commit().await.expect("commit shape read");
    (shapes, indexes)
}

#[test]
fn postgres_migrations_pass_validation() {
    let migrations = postgres_migrations();
    assert!(!migrations.is_empty());
    validate_pack_postgres_migrations(migrations)
        .expect("operation pack Postgres migrations are valid");
}

#[tokio::test]
async fn applying_migrations_twice_is_a_noop_and_records_one_ledger_row_per_migration() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("idempotent");
    let migrations = postgres_migrations();

    let mut first = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("first open");
    first
        .apply_pack_migrations(OperationPack::NAME, migrations)
        .await
        .expect("first apply");

    let mut second = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("second open");
    second
        .apply_pack_migrations(OperationPack::NAME, migrations)
        .await
        .expect("second apply must be a no-op");
    drop(second);

    let applied = first
        .applied_pack_migrations(OperationPack::NAME)
        .await
        .expect("applied ledger rows");
    let expected: Vec<(u32, &str)> = migrations.iter().map(|m| (m.version, m.name)).collect();
    let actual: Vec<(u32, &str)> = applied
        .iter()
        .map(|r| (r.version, r.name.as_str()))
        .collect();

    let tx = first.read_transaction().await.expect("ledger count read");
    let count_rows = tx
        .query_typed(
            &format!(
                "SELECT count(*) FROM \"{schema}\".{PACK_LEDGER_TABLE} WHERE pack = 'operation'"
            ),
            &[],
        )
        .await
        .expect("count ledger rows");
    let ledger_count: i64 = count_rows[0].get(0);
    tx.commit().await.expect("commit count read");

    drop_schema(&mut first).await;

    assert_eq!(actual, expected);
    assert_eq!(ledger_count, migrations.len() as i64);
}

#[tokio::test]
async fn sqlite_and_postgres_schema_shape_parity() {
    let Some(url) = live_url() else { return };
    let mut dual = DualStore::open(&url, "parity").await;

    let sqlite_shapes = read_sqlite_shapes(&dual.sqlite).await;
    let (postgres_shapes, postgres_indexes) = read_postgres_shapes(&mut dual.postgres).await;

    drop_schema(&mut dual.postgres).await;

    let expected_tables: BTreeSet<String> =
        OPERATION_TABLES.iter().map(|t| (*t).to_owned()).collect();
    let sqlite_tables: BTreeSet<String> = sqlite_shapes.keys().cloned().collect();
    let postgres_tables: BTreeSet<String> = postgres_shapes.keys().cloned().collect();

    assert_eq!(sqlite_tables, expected_tables, "SQLite table set");
    assert_eq!(postgres_tables, expected_tables, "Postgres table set");

    for table in OPERATION_TABLES {
        assert_eq!(
            postgres_shapes[*table], sqlite_shapes[*table],
            "column names, NOT NULL flags, and primary key order for {table}"
        );
    }

    for index in OPERATION_INDEXES {
        assert!(
            postgres_indexes.contains(*index),
            "expected Postgres index {index} in {postgres_indexes:?}"
        );
    }
}

#[tokio::test]
async fn operation_records_concurrent_writers_serialize_dense_sequence() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("concurrent_seq");
    let mut store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open store");
    store
        .apply_pack_migrations(OperationPack::NAME, postgres_migrations())
        .await
        .expect("apply migrations");

    let op_insert = format!(
        "INSERT INTO \"{schema}\".operations \
         (operation_id, namespace, opened_by, opened_at_us) \
         VALUES ('op-conc', 'work', 'actor-a', 100)"
    );
    let tx = store.write_transaction("seed_op").await.expect("seed tx");
    tx.batch_execute(&op_insert).await.expect("insert op");
    tx.commit().await.expect("commit op");

    let mut writer_a = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("writer A");
    let mut writer_b = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("writer B");

    // Hold a row lock on the parent operation by inserting sequence 1 in writer A
    // without committing yet; writer B concurrently tries to insert sequence 1,
    // blocks on the parent row lock, and must fail once writer A commits.
    let tx_a = writer_a.write_transaction("conc_a").await.expect("tx A");
    tx_a.batch_execute(&format!(
        "INSERT INTO \"{schema}\".operation_records \
         (operation_id, sequence, namespace, kind, caller_key, payload_digest, payload_bytes, observed_at_us, recorded_at_us) \
         VALUES ('op-conc', 1, 'work', 'fact', 'k1', 'd1', '\\x7b7d'::bytea, 100, 100)"
    ))
    .await
    .expect("writer A inserts sequence 1");

    let schema_b = schema.clone();
    let handle_b = tokio::spawn(async move {
        let tx_b = writer_b.write_transaction("conc_b").await.expect("tx B");
        let res = tx_b
            .batch_execute(&format!(
                "INSERT INTO \"{schema_b}\".operation_records \
                 (operation_id, sequence, namespace, kind, caller_key, payload_digest, payload_bytes, observed_at_us, recorded_at_us) \
                 VALUES ('op-conc', 1, 'work', 'fact', 'k2', 'd2', '\\x7b7d'::bytea, 101, 101)"
            ))
            .await;
        match res {
            Ok(()) => {
                tx_b.commit().await.expect("commit B");
                Ok(())
            }
            Err(err) => {
                let _ = tx_b.rollback().await;
                Err(err.to_string())
            }
        }
    });

    // Give writer B a brief moment to block on the operation row lock before A commits.
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    tx_a.commit().await.expect("commit A");

    let res_b = handle_b.await.expect("join B");
    assert!(
        res_b.is_err(),
        "concurrent sequence 1 insert must be refused after writer A commits"
    );

    // Sequence 2 must now succeed cleanly.
    let tx_next = store
        .write_transaction("conc_seq2")
        .await
        .expect("tx seq 2");
    tx_next
        .batch_execute(&format!(
            "INSERT INTO \"{schema}\".operation_records \
             (operation_id, sequence, namespace, kind, caller_key, payload_digest, payload_bytes, observed_at_us, recorded_at_us) \
             VALUES ('op-conc', 2, 'work', 'fact', 'k2', 'd2', '\\x7b7d'::bytea, 101, 101)"
        ))
        .await
        .expect("sequence 2 accepted");
    tx_next.commit().await.expect("commit seq 2");

    drop(writer_a);
    drop_schema(&mut store).await;
}

macro_rules! invariant_test {
    (
        $name:ident,
        setup: [$($setup:expr),* $(,)?],
        accept: [$($accept:expr),+ $(,)?],
        refuse: [$($refuse:expr),+ $(,)?] $(,)?
    ) => {
        #[tokio::test]
        async fn $name() {
            let Some(url) = live_url() else { return };
            let dual = DualStore::open(&url, stringify!($name)).await;
            dual.check_invariant(
                &[$($setup),*],
                &[$($accept),+],
                &[$($refuse),+],
            )
            .await;
        }
    };
}

// Reusable seed rows for dependent tables.
const SEED_DEF: &str = "\
INSERT INTO {schema}.operation_definitions \
(namespace, definition_id, version, kind, digest, definition_bytes, source_bytes, created_at_us) \
VALUES ('types', 'permit', 1, 'operation_type', 'dig-1', {blob}, '{}', 100)";

const SEED_OP: &str = "\
INSERT INTO {schema}.operations \
(operation_id, namespace, opened_by, opened_at_us) \
VALUES ('op-1', 'work', 'actor-1', 100)";

const SEED_REC_1: &str = "\
INSERT INTO {schema}.operation_records \
(operation_id, sequence, namespace, kind, caller_key, payload_digest, payload_bytes, observed_at_us, recorded_at_us) \
VALUES ('op-1', 1, 'work', 'fact', 'key-1', 'pd-1', {blob}, 100, 100)";

// ---------------------------------------------------------------------------
// 1. operation_definitions
// ---------------------------------------------------------------------------

invariant_test!(
    operation_definitions_namespace_non_empty,
    setup: [],
    accept: [SEED_DEF],
    refuse: ["INSERT INTO {schema}.operation_definitions \
        (namespace, definition_id, version, kind, digest, definition_bytes, source_bytes, created_at_us) \
        VALUES ('', 'permit', 1, 'operation_type', 'dig-1', {blob}, '{}', 100)"]
);

invariant_test!(
    operation_definitions_definition_id_non_empty,
    setup: [],
    accept: [SEED_DEF],
    refuse: ["INSERT INTO {schema}.operation_definitions \
        (namespace, definition_id, version, kind, digest, definition_bytes, source_bytes, created_at_us) \
        VALUES ('types', '', 1, 'operation_type', 'dig-1', {blob}, '{}', 100)"]
);

invariant_test!(
    operation_definitions_version_positive,
    setup: [],
    accept: [SEED_DEF],
    refuse: ["INSERT INTO {schema}.operation_definitions \
        (namespace, definition_id, version, kind, digest, definition_bytes, source_bytes, created_at_us) \
        VALUES ('types', 'permit', 0, 'operation_type', 'dig-1', {blob}, '{}', 100)"]
);

invariant_test!(
    operation_definitions_kind_values,
    setup: [],
    accept: [
        SEED_DEF,
        "INSERT INTO {schema}.operation_definitions \
         (namespace, definition_id, version, kind, digest, definition_bytes, source_bytes, created_at_us) \
         VALUES ('types', 'step-a', 1, 'step_type', 'dig-2', {blob}, '{}', 100)"
    ],
    refuse: ["INSERT INTO {schema}.operation_definitions \
        (namespace, definition_id, version, kind, digest, definition_bytes, source_bytes, created_at_us) \
        VALUES ('types', 'bad', 1, 'other', 'dig-3', {blob}, '{}', 100)"]
);

invariant_test!(
    operation_definitions_digest_non_empty,
    setup: [],
    accept: [SEED_DEF],
    refuse: ["INSERT INTO {schema}.operation_definitions \
        (namespace, definition_id, version, kind, digest, definition_bytes, source_bytes, created_at_us) \
        VALUES ('types', 'permit', 2, 'operation_type', '', {blob}, '{}', 100)"]
);

invariant_test!(
    operation_definitions_created_at_non_negative,
    setup: [],
    accept: [SEED_DEF],
    refuse: ["INSERT INTO {schema}.operation_definitions \
        (namespace, definition_id, version, kind, digest, definition_bytes, source_bytes, created_at_us) \
        VALUES ('types', 'permit', 2, 'operation_type', 'dig-2', {blob}, '{}', -1)"]
);

invariant_test!(
    operation_definitions_primary_key_and_no_replace,
    setup: [],
    accept: [SEED_DEF],
    refuse: [SEED_DEF]
);

invariant_test!(
    operation_definitions_one_kind_per_definition_id,
    setup: [SEED_DEF],
    accept: ["INSERT INTO {schema}.operation_definitions \
        (namespace, definition_id, version, kind, digest, definition_bytes, source_bytes, created_at_us) \
        VALUES ('types', 'permit', 2, 'operation_type', 'dig-2', {blob}, '{}', 101)"],
    refuse: ["INSERT INTO {schema}.operation_definitions \
        (namespace, definition_id, version, kind, digest, definition_bytes, source_bytes, created_at_us) \
        VALUES ('types', 'permit', 3, 'step_type', 'dig-3', {blob}, '{}', 102)"]
);

invariant_test!(
    operation_definitions_no_update,
    setup: [],
    accept: [SEED_DEF],
    refuse: ["UPDATE {schema}.operation_definitions SET digest = 'changed' \
        WHERE namespace = 'types' AND definition_id = 'permit' AND version = 1"]
);

invariant_test!(
    operation_definitions_no_delete,
    setup: [],
    accept: [SEED_DEF],
    refuse: ["DELETE FROM {schema}.operation_definitions \
        WHERE namespace = 'types' AND definition_id = 'permit' AND version = 1"]
);

// ---------------------------------------------------------------------------
// 2. operations
// ---------------------------------------------------------------------------

invariant_test!(
    operations_operation_id_non_empty,
    setup: [],
    accept: [SEED_OP],
    refuse: ["INSERT INTO {schema}.operations \
        (operation_id, namespace, opened_by, opened_at_us) \
        VALUES ('', 'work', 'actor-1', 100)"]
);

invariant_test!(
    operations_namespace_non_empty,
    setup: [],
    accept: [SEED_OP],
    refuse: ["INSERT INTO {schema}.operations \
        (operation_id, namespace, opened_by, opened_at_us) \
        VALUES ('op-2', '', 'actor-1', 100)"]
);

invariant_test!(
    operations_opened_by_non_empty,
    setup: [],
    accept: [SEED_OP],
    refuse: ["INSERT INTO {schema}.operations \
        (operation_id, namespace, opened_by, opened_at_us) \
        VALUES ('op-2', 'work', '', 100)"]
);

invariant_test!(
    operations_opened_at_non_negative,
    setup: [],
    accept: [SEED_OP],
    refuse: ["INSERT INTO {schema}.operations \
        (operation_id, namespace, opened_by, opened_at_us) \
        VALUES ('op-2', 'work', 'actor-1', -1)"]
);

invariant_test!(
    operations_definition_columns_all_or_none,
    setup: [SEED_DEF],
    accept: [
        SEED_OP,
        "INSERT INTO {schema}.operations \
         (operation_id, namespace, definition_namespace, definition_id, definition_version, definition_digest, opened_by, opened_at_us) \
         VALUES ('op-typed', 'work', 'types', 'permit', 1, 'dig-1', 'actor-1', 100)"
    ],
    refuse: ["INSERT INTO {schema}.operations \
        (operation_id, namespace, definition_namespace, definition_id, definition_version, definition_digest, opened_by, opened_at_us) \
        VALUES ('op-half', 'work', 'types', 'permit', 1, NULL, 'actor-1', 100)"]
);

invariant_test!(
    operations_definition_namespace_distinct_from_operation_namespace,
    setup: [SEED_DEF],
    accept: ["INSERT INTO {schema}.operations \
        (operation_id, namespace, definition_namespace, definition_id, definition_version, definition_digest, opened_by, opened_at_us) \
        VALUES ('op-ok', 'work', 'types', 'permit', 1, 'dig-1', 'actor-1', 100)"],
    refuse: ["INSERT INTO {schema}.operations \
        (operation_id, namespace, definition_namespace, definition_id, definition_version, definition_digest, opened_by, opened_at_us) \
        VALUES ('op-same-ns', 'types', 'types', 'permit', 1, 'dig-1', 'actor-1', 100)"]
);

invariant_test!(
    operations_parent_not_self,
    setup: [SEED_OP],
    accept: ["INSERT INTO {schema}.operations \
        (operation_id, namespace, parent_operation_id, opened_by, opened_at_us) \
        VALUES ('op-child', 'work', 'op-1', 'actor-1', 101)"],
    refuse: ["INSERT INTO {schema}.operations \
        (operation_id, namespace, parent_operation_id, opened_by, opened_at_us) \
        VALUES ('op-self', 'work', 'op-self', 'actor-1', 102)"]
);

invariant_test!(
    operations_definition_foreign_key,
    setup: [SEED_DEF],
    accept: ["INSERT INTO {schema}.operations \
        (operation_id, namespace, definition_namespace, definition_id, definition_version, definition_digest, opened_by, opened_at_us) \
        VALUES ('op-ok', 'work', 'types', 'permit', 1, 'dig-1', 'actor-1', 100)"],
    refuse: ["INSERT INTO {schema}.operations \
        (operation_id, namespace, definition_namespace, definition_id, definition_version, definition_digest, opened_by, opened_at_us) \
        VALUES ('op-missing-def', 'work', 'types', 'permit', 99, 'dig-99', 'actor-1', 100)"]
);

invariant_test!(
    operations_parent_foreign_key,
    setup: [SEED_OP],
    accept: ["INSERT INTO {schema}.operations \
        (operation_id, namespace, parent_operation_id, opened_by, opened_at_us) \
        VALUES ('op-child', 'work', 'op-1', 'actor-1', 101)"],
    refuse: ["INSERT INTO {schema}.operations \
        (operation_id, namespace, parent_operation_id, opened_by, opened_at_us) \
        VALUES ('op-orphan', 'work', 'no-such-parent', 'actor-1', 102)"]
);

invariant_test!(
    operations_primary_key_and_no_replace,
    setup: [],
    accept: [SEED_OP],
    refuse: [SEED_OP]
);

invariant_test!(
    operations_no_update,
    setup: [],
    accept: [SEED_OP],
    refuse: ["UPDATE {schema}.operations SET opened_by = 'actor-2' WHERE operation_id = 'op-1'"]
);

invariant_test!(
    operations_no_delete,
    setup: [],
    accept: [SEED_OP],
    refuse: ["DELETE FROM {schema}.operations WHERE operation_id = 'op-1'"]
);

// ---------------------------------------------------------------------------
// 3. operation_records
// ---------------------------------------------------------------------------

invariant_test!(
    operation_records_sequence_positive,
    setup: [SEED_OP],
    accept: [SEED_REC_1],
    refuse: ["INSERT INTO {schema}.operation_records \
        (operation_id, sequence, namespace, kind, caller_key, payload_digest, payload_bytes, observed_at_us, recorded_at_us) \
        VALUES ('op-1', 0, 'work', 'fact', 'key-0', 'pd-0', {blob}, 100, 100)"]
);

invariant_test!(
    operation_records_namespace_non_empty,
    setup: [SEED_OP],
    accept: [SEED_REC_1],
    refuse: ["INSERT INTO {schema}.operation_records \
        (operation_id, sequence, namespace, kind, caller_key, payload_digest, payload_bytes, observed_at_us, recorded_at_us) \
        VALUES ('op-1', 2, '', 'fact', 'key-2', 'pd-2', {blob}, 100, 100)"]
);

invariant_test!(
    operation_records_kind_values,
    setup: [SEED_OP],
    accept: [
        SEED_REC_1,
        "INSERT INTO {schema}.operation_records \
         (operation_id, sequence, namespace, kind, caller_key, payload_digest, payload_bytes, observed_at_us, recorded_at_us) \
         VALUES ('op-1', 2, 'work', 'goal', 'key-goal', 'pd-2', {blob}, 100, 100)"
    ],
    refuse: ["INSERT INTO {schema}.operation_records \
        (operation_id, sequence, namespace, kind, caller_key, payload_digest, payload_bytes, observed_at_us, recorded_at_us) \
        VALUES ('op-1', 3, 'work', 'unknown_kind', 'key-3', 'pd-3', {blob}, 100, 100)"]
);

invariant_test!(
    operation_records_caller_key_non_empty,
    setup: [SEED_OP],
    accept: [SEED_REC_1],
    refuse: ["INSERT INTO {schema}.operation_records \
        (operation_id, sequence, namespace, kind, caller_key, payload_digest, payload_bytes, observed_at_us, recorded_at_us) \
        VALUES ('op-1', 2, 'work', 'fact', '', 'pd-2', {blob}, 100, 100)"]
);

invariant_test!(
    operation_records_payload_digest_non_empty,
    setup: [SEED_OP],
    accept: [SEED_REC_1],
    refuse: ["INSERT INTO {schema}.operation_records \
        (operation_id, sequence, namespace, kind, caller_key, payload_digest, payload_bytes, observed_at_us, recorded_at_us) \
        VALUES ('op-1', 2, 'work', 'fact', 'key-2', '', {blob}, 100, 100)"]
);

invariant_test!(
    operation_records_observed_at_non_negative,
    setup: [SEED_OP],
    accept: [SEED_REC_1],
    refuse: ["INSERT INTO {schema}.operation_records \
        (operation_id, sequence, namespace, kind, caller_key, payload_digest, payload_bytes, observed_at_us, recorded_at_us) \
        VALUES ('op-1', 2, 'work', 'fact', 'key-2', 'pd-2', {blob}, -1, 100)"]
);

invariant_test!(
    operation_records_recorded_at_non_negative,
    setup: [SEED_OP],
    accept: [SEED_REC_1],
    refuse: ["INSERT INTO {schema}.operation_records \
        (operation_id, sequence, namespace, kind, caller_key, payload_digest, payload_bytes, observed_at_us, recorded_at_us) \
        VALUES ('op-1', 2, 'work', 'fact', 'key-2', 'pd-2', {blob}, 100, -1)"]
);

invariant_test!(
    operation_records_supersedes_sequence_bounds_and_foreign_key,
    setup: [SEED_OP, SEED_REC_1],
    accept: ["INSERT INTO {schema}.operation_records \
        (operation_id, sequence, namespace, kind, caller_key, payload_digest, payload_bytes, observed_at_us, recorded_at_us, supersedes_sequence) \
        VALUES ('op-1', 2, 'work', 'fact', 'key-2', 'pd-2', {blob}, 101, 101, 1)"],
    refuse: [
        "INSERT INTO {schema}.operation_records \
         (operation_id, sequence, namespace, kind, caller_key, payload_digest, payload_bytes, observed_at_us, recorded_at_us, supersedes_sequence) \
         VALUES ('op-1', 3, 'work', 'fact', 'key-3a', 'pd-3a', {blob}, 102, 102, 0)",
        "INSERT INTO {schema}.operation_records \
         (operation_id, sequence, namespace, kind, caller_key, payload_digest, payload_bytes, observed_at_us, recorded_at_us, supersedes_sequence) \
         VALUES ('op-1', 3, 'work', 'fact', 'key-3b', 'pd-3b', {blob}, 102, 102, 3)"
    ]
);

invariant_test!(
    operation_records_operation_foreign_key,
    setup: [SEED_OP],
    accept: [SEED_REC_1],
    refuse: ["INSERT INTO {schema}.operation_records \
        (operation_id, sequence, namespace, kind, caller_key, payload_digest, payload_bytes, observed_at_us, recorded_at_us) \
        VALUES ('no-such-op', 1, 'work', 'fact', 'key-1', 'pd-1', {blob}, 100, 100)"]
);

invariant_test!(
    operation_records_primary_key_and_no_replace,
    setup: [SEED_OP],
    accept: [SEED_REC_1],
    refuse: ["INSERT INTO {schema}.operation_records \
        (operation_id, sequence, namespace, kind, caller_key, payload_digest, payload_bytes, observed_at_us, recorded_at_us) \
        VALUES ('op-1', 1, 'work', 'fact', 'key-other', 'pd-2', {blob}, 101, 101)"]
);

invariant_test!(
    operation_records_unique_caller_key_per_operation,
    setup: [SEED_OP, SEED_REC_1],
    accept: ["INSERT INTO {schema}.operation_records \
        (operation_id, sequence, namespace, kind, caller_key, payload_digest, payload_bytes, observed_at_us, recorded_at_us) \
        VALUES ('op-1', 2, 'work', 'fact', 'key-2', 'pd-2', {blob}, 101, 101)"],
    refuse: ["INSERT INTO {schema}.operation_records \
        (operation_id, sequence, namespace, kind, caller_key, payload_digest, payload_bytes, observed_at_us, recorded_at_us) \
        VALUES ('op-1', 3, 'work', 'fact', 'key-1', 'pd-3', {blob}, 102, 102)"]
);

invariant_test!(
    operation_records_dense_sequence,
    setup: [SEED_OP, SEED_REC_1],
    accept: ["INSERT INTO {schema}.operation_records \
        (operation_id, sequence, namespace, kind, caller_key, payload_digest, payload_bytes, observed_at_us, recorded_at_us) \
        VALUES ('op-1', 2, 'work', 'fact', 'key-2', 'pd-2', {blob}, 101, 101)"],
    refuse: ["INSERT INTO {schema}.operation_records \
        (operation_id, sequence, namespace, kind, caller_key, payload_digest, payload_bytes, observed_at_us, recorded_at_us) \
        VALUES ('op-1', 4, 'work', 'fact', 'key-4', 'pd-4', {blob}, 102, 102)"]
);

invariant_test!(
    operation_records_operation_namespace,
    setup: [SEED_OP],
    accept: [SEED_REC_1],
    refuse: ["INSERT INTO {schema}.operation_records \
        (operation_id, sequence, namespace, kind, caller_key, payload_digest, payload_bytes, observed_at_us, recorded_at_us) \
        VALUES ('op-1', 2, 'other-ns', 'fact', 'key-2', 'pd-2', {blob}, 101, 101)"]
);

invariant_test!(
    operation_records_no_update,
    setup: [SEED_OP],
    accept: [SEED_REC_1],
    refuse: ["UPDATE {schema}.operation_records SET payload_digest = 'changed' \
        WHERE operation_id = 'op-1' AND sequence = 1"]
);

invariant_test!(
    operation_records_no_delete,
    setup: [SEED_OP],
    accept: [SEED_REC_1],
    refuse: ["DELETE FROM {schema}.operation_records \
        WHERE operation_id = 'op-1' AND sequence = 1"]
);

// ---------------------------------------------------------------------------
// 4. operation_record_actors
// ---------------------------------------------------------------------------

const SEED_ACTOR_1: &str = "\
INSERT INTO {schema}.operation_record_actors \
(operation_id, sequence, namespace, recorded_by) \
VALUES ('op-1', 1, 'work', 'actor-1')";

invariant_test!(
    operation_record_actors_sequence_positive,
    setup: [SEED_OP, SEED_REC_1],
    accept: [SEED_ACTOR_1],
    refuse: ["INSERT INTO {schema}.operation_record_actors \
        (operation_id, sequence, namespace, recorded_by) \
        VALUES ('op-1', 0, 'work', 'actor-1')"]
);

invariant_test!(
    operation_record_actors_namespace_non_empty,
    setup: [SEED_OP, SEED_REC_1],
    accept: [SEED_ACTOR_1],
    refuse: ["INSERT INTO {schema}.operation_record_actors \
        (operation_id, sequence, namespace, recorded_by) \
        VALUES ('op-1', 1, '', 'actor-1')"]
);

invariant_test!(
    operation_record_actors_recorded_by_non_empty,
    setup: [
        SEED_OP,
        SEED_REC_1,
        "INSERT INTO {schema}.operation_records \
         (operation_id, sequence, namespace, kind, caller_key, payload_digest, payload_bytes, observed_at_us, recorded_at_us) \
         VALUES ('op-1', 2, 'work', 'fact', 'key-2', 'pd-2', {blob}, 101, 101)"
    ],
    accept: [SEED_ACTOR_1],
    refuse: ["INSERT INTO {schema}.operation_record_actors \
        (operation_id, sequence, namespace, recorded_by) \
        VALUES ('op-1', 2, 'work', '')"]
);

invariant_test!(
    operation_record_actors_record_foreign_key,
    setup: [SEED_OP, SEED_REC_1],
    accept: [SEED_ACTOR_1],
    refuse: ["INSERT INTO {schema}.operation_record_actors \
        (operation_id, sequence, namespace, recorded_by) \
        VALUES ('op-1', 9, 'work', 'actor-1')"]
);

invariant_test!(
    operation_record_actors_record_namespace,
    setup: [
        SEED_OP,
        SEED_REC_1,
        "INSERT INTO {schema}.operation_records \
         (operation_id, sequence, namespace, kind, caller_key, payload_digest, payload_bytes, observed_at_us, recorded_at_us) \
         VALUES ('op-1', 2, 'work', 'fact', 'key-2', 'pd-2', {blob}, 101, 101)"
    ],
    accept: [SEED_ACTOR_1],
    refuse: ["INSERT INTO {schema}.operation_record_actors \
        (operation_id, sequence, namespace, recorded_by) \
        VALUES ('op-1', 2, 'other-ns', 'actor-1')"]
);

invariant_test!(
    operation_record_actors_primary_key_and_no_replace,
    setup: [SEED_OP, SEED_REC_1],
    accept: [SEED_ACTOR_1],
    refuse: ["INSERT INTO {schema}.operation_record_actors \
        (operation_id, sequence, namespace, recorded_by) \
        VALUES ('op-1', 1, 'work', 'actor-2')"]
);

invariant_test!(
    operation_record_actors_no_update,
    setup: [SEED_OP, SEED_REC_1],
    accept: [SEED_ACTOR_1],
    refuse: ["UPDATE {schema}.operation_record_actors SET recorded_by = 'actor-2' \
        WHERE operation_id = 'op-1' AND sequence = 1"]
);

invariant_test!(
    operation_record_actors_no_delete,
    setup: [SEED_OP, SEED_REC_1],
    accept: [SEED_ACTOR_1],
    refuse: ["DELETE FROM {schema}.operation_record_actors \
        WHERE operation_id = 'op-1' AND sequence = 1"]
);

// ---------------------------------------------------------------------------
// 5. operation_slot_decisions
// ---------------------------------------------------------------------------

const SEED_DECISION: &str = "\
INSERT INTO {schema}.operation_slot_decisions \
(namespace, decision_id, definition_id, form_id, subject_ids, type_version, form_revision, slot, reason, decided_by, decided_at_us, supersedes) \
VALUES ('types', 'dec-1', 'permit', 'form-1', '[\"s1\"]', 1, 'rev-1', 'applicant', 'matched role', 'actor-1', 100, '[]')";

invariant_test!(
    operation_slot_decisions_namespace_non_empty,
    setup: [],
    accept: [SEED_DECISION],
    refuse: ["INSERT INTO {schema}.operation_slot_decisions \
        (namespace, decision_id, definition_id, form_id, subject_ids, type_version, form_revision, slot, reason, decided_by, decided_at_us, supersedes) \
        VALUES ('', 'dec-2', 'permit', 'form-1', '[\"s1\"]', 1, 'rev-1', 'applicant', 'matched role', 'actor-1', 100, '[]')"]
);

invariant_test!(
    operation_slot_decisions_decision_id_non_empty,
    setup: [],
    accept: [SEED_DECISION],
    refuse: ["INSERT INTO {schema}.operation_slot_decisions \
        (namespace, decision_id, definition_id, form_id, subject_ids, type_version, form_revision, slot, reason, decided_by, decided_at_us, supersedes) \
        VALUES ('types', '', 'permit', 'form-1', '[\"s1\"]', 1, 'rev-1', 'applicant', 'matched role', 'actor-1', 100, '[]')"]
);

invariant_test!(
    operation_slot_decisions_definition_id_non_empty,
    setup: [],
    accept: [SEED_DECISION],
    refuse: ["INSERT INTO {schema}.operation_slot_decisions \
        (namespace, decision_id, definition_id, form_id, subject_ids, type_version, form_revision, slot, reason, decided_by, decided_at_us, supersedes) \
        VALUES ('types', 'dec-2', '', 'form-1', '[\"s1\"]', 1, 'rev-1', 'applicant', 'matched role', 'actor-1', 100, '[]')"]
);

invariant_test!(
    operation_slot_decisions_form_id_non_empty,
    setup: [],
    accept: [SEED_DECISION],
    refuse: ["INSERT INTO {schema}.operation_slot_decisions \
        (namespace, decision_id, definition_id, form_id, subject_ids, type_version, form_revision, slot, reason, decided_by, decided_at_us, supersedes) \
        VALUES ('types', 'dec-2', 'permit', '', '[\"s1\"]', 1, 'rev-1', 'applicant', 'matched role', 'actor-1', 100, '[]')"]
);

invariant_test!(
    operation_slot_decisions_subject_ids_non_empty_json_array,
    setup: [],
    accept: [SEED_DECISION],
    refuse: [
        "INSERT INTO {schema}.operation_slot_decisions \
         (namespace, decision_id, definition_id, form_id, subject_ids, type_version, form_revision, slot, reason, decided_by, decided_at_us, supersedes) \
         VALUES ('types', 'dec-empty', 'permit', 'form-1', '[]', 1, 'rev-1', 'applicant', 'matched role', 'actor-1', 100, '[]')",
        "INSERT INTO {schema}.operation_slot_decisions \
         (namespace, decision_id, definition_id, form_id, subject_ids, type_version, form_revision, slot, reason, decided_by, decided_at_us, supersedes) \
         VALUES ('types', 'dec-obj', 'permit', 'form-1', '{\"a\":1}', 1, 'rev-1', 'applicant', 'matched role', 'actor-1', 100, '[]')",
        "INSERT INTO {schema}.operation_slot_decisions \
         (namespace, decision_id, definition_id, form_id, subject_ids, type_version, form_revision, slot, reason, decided_by, decided_at_us, supersedes) \
         VALUES ('types', 'dec-bad', 'permit', 'form-1', 'not-json', 1, 'rev-1', 'applicant', 'matched role', 'actor-1', 100, '[]')"
    ]
);

invariant_test!(
    operation_slot_decisions_type_version_positive,
    setup: [],
    accept: [SEED_DECISION],
    refuse: ["INSERT INTO {schema}.operation_slot_decisions \
        (namespace, decision_id, definition_id, form_id, subject_ids, type_version, form_revision, slot, reason, decided_by, decided_at_us, supersedes) \
        VALUES ('types', 'dec-2', 'permit', 'form-1', '[\"s1\"]', 0, 'rev-1', 'applicant', 'matched role', 'actor-1', 100, '[]')"]
);

invariant_test!(
    operation_slot_decisions_form_revision_non_empty,
    setup: [],
    accept: [SEED_DECISION],
    refuse: ["INSERT INTO {schema}.operation_slot_decisions \
        (namespace, decision_id, definition_id, form_id, subject_ids, type_version, form_revision, slot, reason, decided_by, decided_at_us, supersedes) \
        VALUES ('types', 'dec-2', 'permit', 'form-1', '[\"s1\"]', 1, '', 'applicant', 'matched role', 'actor-1', 100, '[]')"]
);

invariant_test!(
    operation_slot_decisions_slot_null_or_non_empty,
    setup: [],
    accept: [
        SEED_DECISION,
        "INSERT INTO {schema}.operation_slot_decisions \
         (namespace, decision_id, definition_id, form_id, subject_ids, type_version, form_revision, slot, reason, decided_by, decided_at_us, supersedes) \
         VALUES ('types', 'dec-null', 'permit', 'form-1', '[\"s1\"]', 1, 'rev-1', NULL, 'not this type', 'actor-1', 100, '[]')"
    ],
    refuse: ["INSERT INTO {schema}.operation_slot_decisions \
        (namespace, decision_id, definition_id, form_id, subject_ids, type_version, form_revision, slot, reason, decided_by, decided_at_us, supersedes) \
        VALUES ('types', 'dec-empty-slot', 'permit', 'form-1', '[\"s1\"]', 1, 'rev-1', '', 'bad slot', 'actor-1', 100, '[]')"]
);

invariant_test!(
    operation_slot_decisions_reason_non_empty,
    setup: [],
    accept: [SEED_DECISION],
    refuse: ["INSERT INTO {schema}.operation_slot_decisions \
        (namespace, decision_id, definition_id, form_id, subject_ids, type_version, form_revision, slot, reason, decided_by, decided_at_us, supersedes) \
        VALUES ('types', 'dec-2', 'permit', 'form-1', '[\"s1\"]', 1, 'rev-1', 'applicant', '', 'actor-1', 100, '[]')"]
);

invariant_test!(
    operation_slot_decisions_decided_by_non_empty,
    setup: [],
    accept: [SEED_DECISION],
    refuse: ["INSERT INTO {schema}.operation_slot_decisions \
        (namespace, decision_id, definition_id, form_id, subject_ids, type_version, form_revision, slot, reason, decided_by, decided_at_us, supersedes) \
        VALUES ('types', 'dec-2', 'permit', 'form-1', '[\"s1\"]', 1, 'rev-1', 'applicant', 'matched role', '', 100, '[]')"]
);

invariant_test!(
    operation_slot_decisions_decided_at_non_negative,
    setup: [],
    accept: [SEED_DECISION],
    refuse: ["INSERT INTO {schema}.operation_slot_decisions \
        (namespace, decision_id, definition_id, form_id, subject_ids, type_version, form_revision, slot, reason, decided_by, decided_at_us, supersedes) \
        VALUES ('types', 'dec-2', 'permit', 'form-1', '[\"s1\"]', 1, 'rev-1', 'applicant', 'matched role', 'actor-1', -1, '[]')"]
);

invariant_test!(
    operation_slot_decisions_supersedes_json_array,
    setup: [],
    accept: [
        SEED_DECISION,
        "INSERT INTO {schema}.operation_slot_decisions \
         (namespace, decision_id, definition_id, form_id, subject_ids, type_version, form_revision, slot, reason, decided_by, decided_at_us, supersedes) \
         VALUES ('types', 'dec-2', 'permit', 'form-1', '[\"s1\"]', 1, 'rev-1', 'applicant', 'updated', 'actor-1', 101, '[\"dec-1\"]')"
    ],
    refuse: [
        "INSERT INTO {schema}.operation_slot_decisions \
         (namespace, decision_id, definition_id, form_id, subject_ids, type_version, form_revision, slot, reason, decided_by, decided_at_us, supersedes) \
         VALUES ('types', 'dec-obj', 'permit', 'form-1', '[\"s1\"]', 1, 'rev-1', 'applicant', 'bad', 'actor-1', 101, '{}')",
        "INSERT INTO {schema}.operation_slot_decisions \
         (namespace, decision_id, definition_id, form_id, subject_ids, type_version, form_revision, slot, reason, decided_by, decided_at_us, supersedes) \
         VALUES ('types', 'dec-bad', 'permit', 'form-1', '[\"s1\"]', 1, 'rev-1', 'applicant', 'bad', 'actor-1', 101, 'not-json')"
    ]
);

invariant_test!(
    operation_slot_decisions_primary_key_and_no_replace,
    setup: [],
    accept: [SEED_DECISION],
    refuse: [SEED_DECISION]
);

invariant_test!(
    operation_slot_decisions_no_update,
    setup: [],
    accept: [SEED_DECISION],
    refuse: ["UPDATE {schema}.operation_slot_decisions SET reason = 'edited' \
        WHERE namespace = 'types' AND decision_id = 'dec-1'"]
);

invariant_test!(
    operation_slot_decisions_no_delete,
    setup: [],
    accept: [SEED_DECISION],
    refuse: ["DELETE FROM {schema}.operation_slot_decisions \
        WHERE namespace = 'types' AND decision_id = 'dec-1'"]
);

// ---------------------------------------------------------------------------
// 6. operation_source_orders
// ---------------------------------------------------------------------------

const SEED_SOURCE_ORDER: &str = "\
INSERT INTO {schema}.operation_source_orders \
(namespace, version, digest, order_bytes, source_bytes, created_at_us) \
VALUES ('types', 1, 'dig-1', {blob}, '{}', 100)";

invariant_test!(
    operation_source_orders_namespace_non_empty,
    setup: [],
    accept: [SEED_SOURCE_ORDER],
    refuse: ["INSERT INTO {schema}.operation_source_orders \
        (namespace, version, digest, order_bytes, source_bytes, created_at_us) \
        VALUES ('', 1, 'dig-1', {blob}, '{}', 100)"]
);

invariant_test!(
    operation_source_orders_version_positive,
    setup: [],
    accept: [SEED_SOURCE_ORDER],
    refuse: ["INSERT INTO {schema}.operation_source_orders \
        (namespace, version, digest, order_bytes, source_bytes, created_at_us) \
        VALUES ('types', 0, 'dig-1', {blob}, '{}', 100)"]
);

invariant_test!(
    operation_source_orders_digest_non_empty,
    setup: [],
    accept: [SEED_SOURCE_ORDER],
    refuse: ["INSERT INTO {schema}.operation_source_orders \
        (namespace, version, digest, order_bytes, source_bytes, created_at_us) \
        VALUES ('types', 2, '', {blob}, '{}', 100)"]
);

invariant_test!(
    operation_source_orders_created_at_non_negative,
    setup: [],
    accept: [SEED_SOURCE_ORDER],
    refuse: ["INSERT INTO {schema}.operation_source_orders \
        (namespace, version, digest, order_bytes, source_bytes, created_at_us) \
        VALUES ('types', 2, 'dig-2', {blob}, '{}', -1)"]
);

invariant_test!(
    operation_source_orders_primary_key_and_no_replace,
    setup: [],
    accept: [SEED_SOURCE_ORDER],
    refuse: [SEED_SOURCE_ORDER]
);

invariant_test!(
    operation_source_orders_no_update,
    setup: [],
    accept: [SEED_SOURCE_ORDER],
    refuse: ["UPDATE {schema}.operation_source_orders SET digest = 'changed' \
        WHERE namespace = 'types' AND version = 1"]
);

invariant_test!(
    operation_source_orders_no_delete,
    setup: [],
    accept: [SEED_SOURCE_ORDER],
    refuse: ["DELETE FROM {schema}.operation_source_orders \
        WHERE namespace = 'types' AND version = 1"]
);

// ---------------------------------------------------------------------------
// 7. operation_namespace_lists
// ---------------------------------------------------------------------------

const SEED_NS_LIST: &str = "\
INSERT INTO {schema}.operation_namespace_lists \
(namespace, list, version, digest, list_bytes, source_bytes, created_at_us) \
VALUES ('work', 'goal_list', 1, 'dig-1', {blob}, '{}', 100)";

invariant_test!(
    operation_namespace_lists_namespace_non_empty,
    setup: [],
    accept: [SEED_NS_LIST],
    refuse: ["INSERT INTO {schema}.operation_namespace_lists \
        (namespace, list, version, digest, list_bytes, source_bytes, created_at_us) \
        VALUES ('', 'goal_list', 1, 'dig-1', {blob}, '{}', 100)"]
);

invariant_test!(
    operation_namespace_lists_list_values,
    setup: [],
    accept: [
        SEED_NS_LIST,
        "INSERT INTO {schema}.operation_namespace_lists \
         (namespace, list, version, digest, list_bytes, source_bytes, created_at_us) \
         VALUES ('work', 'word_list', 1, 'dig-2', {blob}, '{}', 100)"
    ],
    refuse: ["INSERT INTO {schema}.operation_namespace_lists \
        (namespace, list, version, digest, list_bytes, source_bytes, created_at_us) \
        VALUES ('work', 'approver_list', 1, 'dig-3', {blob}, '{}', 100)"]
);

invariant_test!(
    operation_namespace_lists_version_positive,
    setup: [],
    accept: [SEED_NS_LIST],
    refuse: ["INSERT INTO {schema}.operation_namespace_lists \
        (namespace, list, version, digest, list_bytes, source_bytes, created_at_us) \
        VALUES ('work', 'goal_list', 0, 'dig-1', {blob}, '{}', 100)"]
);

invariant_test!(
    operation_namespace_lists_digest_non_empty,
    setup: [],
    accept: [SEED_NS_LIST],
    refuse: ["INSERT INTO {schema}.operation_namespace_lists \
        (namespace, list, version, digest, list_bytes, source_bytes, created_at_us) \
        VALUES ('work', 'goal_list', 2, '', {blob}, '{}', 100)"]
);

invariant_test!(
    operation_namespace_lists_created_at_non_negative,
    setup: [],
    accept: [SEED_NS_LIST],
    refuse: ["INSERT INTO {schema}.operation_namespace_lists \
        (namespace, list, version, digest, list_bytes, source_bytes, created_at_us) \
        VALUES ('work', 'goal_list', 2, 'dig-2', {blob}, '{}', -1)"]
);

invariant_test!(
    operation_namespace_lists_primary_key_and_no_replace,
    setup: [],
    accept: [SEED_NS_LIST],
    refuse: [SEED_NS_LIST]
);

invariant_test!(
    operation_namespace_lists_no_update,
    setup: [],
    accept: [SEED_NS_LIST],
    refuse: ["UPDATE {schema}.operation_namespace_lists SET digest = 'changed' \
        WHERE namespace = 'work' AND list = 'goal_list' AND version = 1"]
);

invariant_test!(
    operation_namespace_lists_no_delete,
    setup: [],
    accept: [SEED_NS_LIST],
    refuse: ["DELETE FROM {schema}.operation_namespace_lists \
        WHERE namespace = 'work' AND list = 'goal_list' AND version = 1"]
);

// ---------------------------------------------------------------------------
// 8. operation_proposals
// ---------------------------------------------------------------------------

const SEED_PROPOSAL: &str = "\
INSERT INTO {schema}.operation_proposals \
(proposal_id, namespace, type_id, version, goal, trace, voided, candidate_digest, set_digest, created_at_us) \
VALUES ('prop-1', 'types', 'permit', 1, 'issue', 't1', 'keep', 'cd-1', 'sd-1', 100)";

invariant_test!(
    operation_proposals_proposal_id_non_empty,
    setup: [],
    accept: [SEED_PROPOSAL],
    refuse: ["INSERT INTO {schema}.operation_proposals \
        (proposal_id, namespace, type_id, version, goal, trace, voided, candidate_digest, set_digest, created_at_us) \
        VALUES ('', 'types', 'permit', 1, 'issue', 't1', 'keep', 'cd-1', 'sd-1', 100)"]
);

invariant_test!(
    operation_proposals_namespace_non_empty,
    setup: [],
    accept: [SEED_PROPOSAL],
    refuse: ["INSERT INTO {schema}.operation_proposals \
        (proposal_id, namespace, type_id, version, goal, trace, voided, candidate_digest, set_digest, created_at_us) \
        VALUES ('prop-2', '', 'permit', 1, 'issue', 't1', 'keep', 'cd-1', 'sd-1', 100)"]
);

invariant_test!(
    operation_proposals_type_id_non_empty,
    setup: [],
    accept: [SEED_PROPOSAL],
    refuse: ["INSERT INTO {schema}.operation_proposals \
        (proposal_id, namespace, type_id, version, goal, trace, voided, candidate_digest, set_digest, created_at_us) \
        VALUES ('prop-2', 'types', '', 1, 'issue', 't1', 'keep', 'cd-1', 'sd-1', 100)"]
);

invariant_test!(
    operation_proposals_version_positive,
    setup: [],
    accept: [SEED_PROPOSAL],
    refuse: ["INSERT INTO {schema}.operation_proposals \
        (proposal_id, namespace, type_id, version, goal, trace, voided, candidate_digest, set_digest, created_at_us) \
        VALUES ('prop-2', 'types', 'permit', 0, 'issue', 't1', 'keep', 'cd-1', 'sd-1', 100)"]
);

invariant_test!(
    operation_proposals_goal_non_empty,
    setup: [],
    accept: [SEED_PROPOSAL],
    refuse: ["INSERT INTO {schema}.operation_proposals \
        (proposal_id, namespace, type_id, version, goal, trace, voided, candidate_digest, set_digest, created_at_us) \
        VALUES ('prop-2', 'types', 'permit', 1, '', 't1', 'keep', 'cd-1', 'sd-1', 100)"]
);

invariant_test!(
    operation_proposals_trace_non_empty,
    setup: [],
    accept: [SEED_PROPOSAL],
    refuse: ["INSERT INTO {schema}.operation_proposals \
        (proposal_id, namespace, type_id, version, goal, trace, voided, candidate_digest, set_digest, created_at_us) \
        VALUES ('prop-2', 'types', 'permit', 1, 'issue', '', 'keep', 'cd-1', 'sd-1', 100)"]
);

invariant_test!(
    operation_proposals_voided_values,
    setup: [],
    accept: [
        SEED_PROPOSAL,
        "INSERT INTO {schema}.operation_proposals \
         (proposal_id, namespace, type_id, version, goal, trace, voided, candidate_digest, set_digest, created_at_us) \
         VALUES ('prop-drop', 'types', 'permit', 1, 'issue', 't1', 'drop', 'cd-1', 'sd-1', 100)"
    ],
    refuse: ["INSERT INTO {schema}.operation_proposals \
        (proposal_id, namespace, type_id, version, goal, trace, voided, candidate_digest, set_digest, created_at_us) \
        VALUES ('prop-bad', 'types', 'permit', 1, 'issue', 't1', 'other', 'cd-1', 'sd-1', 100)"]
);

invariant_test!(
    operation_proposals_candidate_digest_non_empty,
    setup: [],
    accept: [SEED_PROPOSAL],
    refuse: ["INSERT INTO {schema}.operation_proposals \
        (proposal_id, namespace, type_id, version, goal, trace, voided, candidate_digest, set_digest, created_at_us) \
        VALUES ('prop-2', 'types', 'permit', 1, 'issue', 't1', 'keep', '', 'sd-1', 100)"]
);

invariant_test!(
    operation_proposals_set_digest_non_empty,
    setup: [],
    accept: [SEED_PROPOSAL],
    refuse: ["INSERT INTO {schema}.operation_proposals \
        (proposal_id, namespace, type_id, version, goal, trace, voided, candidate_digest, set_digest, created_at_us) \
        VALUES ('prop-2', 'types', 'permit', 1, 'issue', 't1', 'keep', 'cd-1', '', 100)"]
);

invariant_test!(
    operation_proposals_created_at_non_negative,
    setup: [],
    accept: [SEED_PROPOSAL],
    refuse: ["INSERT INTO {schema}.operation_proposals \
        (proposal_id, namespace, type_id, version, goal, trace, voided, candidate_digest, set_digest, created_at_us) \
        VALUES ('prop-2', 'types', 'permit', 1, 'issue', 't1', 'keep', 'cd-1', 'sd-1', -1)"]
);

invariant_test!(
    operation_proposals_later_version_names_its_base_and_no_goal,
    setup: [SEED_PROPOSAL],
    accept: ["INSERT INTO {schema}.operation_proposals \
        (proposal_id, namespace, type_id, version, candidate_digest, set_digest, created_at_us, \
         base_version, base_digest) \
        VALUES ('prop-2', 'types', 'permit', 2, 'cd-2', 'sd-2', 200, 1, 'cd-1')"],
    refuse: [
        "INSERT INTO {schema}.operation_proposals \
         (proposal_id, namespace, type_id, version, goal, trace, voided, candidate_digest, \
          set_digest, created_at_us, base_version, base_digest) \
         VALUES ('prop-3', 'types', 'permit', 2, 'issue', 't1', 'keep', 'cd-3', 'sd-3', 300, 1, 'cd-1')",
        "INSERT INTO {schema}.operation_proposals \
         (proposal_id, namespace, type_id, version, candidate_digest, set_digest, created_at_us, \
          base_version, base_digest) \
         VALUES ('prop-4', 'types', 'permit', 3, 'cd-4', 'sd-4', 400, 1, 'cd-1')",
        "INSERT INTO {schema}.operation_proposals \
         (proposal_id, namespace, type_id, version, candidate_digest, set_digest, created_at_us, \
          base_version) \
         VALUES ('prop-5', 'types', 'permit', 2, 'cd-5', 'sd-5', 500, 1)",
        "INSERT INTO {schema}.operation_proposals \
         (proposal_id, namespace, type_id, version, goal, trace, voided, candidate_digest, \
          set_digest, created_at_us, base_version, base_digest) \
         VALUES ('prop-6', 'types', 'permit', 1, 'issue', 't1', 'keep', 'cd-6', 'sd-6', 600, 1, 'cd-1')",
        "INSERT INTO {schema}.operation_proposals \
         (proposal_id, namespace, type_id, version, candidate_digest, set_digest, created_at_us) \
         VALUES ('prop-7', 'types', 'permit', 1, 'cd-7', 'sd-7', 700)"
    ]
);

invariant_test!(
    operation_proposals_primary_key_and_no_replace,
    setup: [],
    accept: [SEED_PROPOSAL],
    refuse: [SEED_PROPOSAL]
);

invariant_test!(
    operation_proposals_no_update,
    setup: [],
    accept: [SEED_PROPOSAL],
    refuse: ["UPDATE {schema}.operation_proposals SET goal = 'other' WHERE proposal_id = 'prop-1'"]
);

invariant_test!(
    operation_proposals_no_delete,
    setup: [],
    accept: [SEED_PROPOSAL],
    refuse: ["DELETE FROM {schema}.operation_proposals WHERE proposal_id = 'prop-1'"]
);

// ---------------------------------------------------------------------------
// 9. operation_approvals
// ---------------------------------------------------------------------------

const SEED_APPROVAL: &str = "\
INSERT INTO {schema}.operation_approvals \
(namespace, definition_id, version, part, part_digest, actor, role, proposal_id, approved_at_us) \
VALUES ('work', 'permit', 1, 'type', 'pd-1', 'actor-1', 'approver', 'prop-1', 100)";

invariant_test!(
    operation_approvals_namespace_non_empty,
    setup: [],
    accept: [SEED_APPROVAL],
    refuse: ["INSERT INTO {schema}.operation_approvals \
        (namespace, definition_id, version, part, part_digest, actor, role, proposal_id, approved_at_us) \
        VALUES ('', 'permit', 1, 'type', 'pd-1', 'actor-1', 'approver', 'prop-1', 100)"]
);

invariant_test!(
    operation_approvals_definition_id_non_empty,
    setup: [],
    accept: [SEED_APPROVAL],
    refuse: ["INSERT INTO {schema}.operation_approvals \
        (namespace, definition_id, version, part, part_digest, actor, role, proposal_id, approved_at_us) \
        VALUES ('work', '', 1, 'type', 'pd-1', 'actor-1', 'approver', 'prop-1', 100)"]
);

invariant_test!(
    operation_approvals_version_positive,
    setup: [],
    accept: [SEED_APPROVAL],
    refuse: ["INSERT INTO {schema}.operation_approvals \
        (namespace, definition_id, version, part, part_digest, actor, role, proposal_id, approved_at_us) \
        VALUES ('work', 'permit', 0, 'type', 'pd-1', 'actor-1', 'approver', 'prop-1', 100)"]
);

invariant_test!(
    operation_approvals_part_non_empty,
    setup: [],
    accept: [SEED_APPROVAL],
    refuse: ["INSERT INTO {schema}.operation_approvals \
        (namespace, definition_id, version, part, part_digest, actor, role, proposal_id, approved_at_us) \
        VALUES ('work', 'permit', 1, '', 'pd-1', 'actor-1', 'approver', 'prop-1', 100)"]
);

invariant_test!(
    operation_approvals_part_digest_non_empty,
    setup: [],
    accept: [SEED_APPROVAL],
    refuse: ["INSERT INTO {schema}.operation_approvals \
        (namespace, definition_id, version, part, part_digest, actor, role, proposal_id, approved_at_us) \
        VALUES ('work', 'permit', 1, 'type', '', 'actor-1', 'approver', 'prop-1', 100)"]
);

invariant_test!(
    operation_approvals_actor_non_empty,
    setup: [],
    accept: [SEED_APPROVAL],
    refuse: ["INSERT INTO {schema}.operation_approvals \
        (namespace, definition_id, version, part, part_digest, actor, role, proposal_id, approved_at_us) \
        VALUES ('work', 'permit', 1, 'type', 'pd-1', '', 'approver', 'prop-1', 100)"]
);

invariant_test!(
    operation_approvals_role_non_empty,
    setup: [],
    accept: [SEED_APPROVAL],
    refuse: ["INSERT INTO {schema}.operation_approvals \
        (namespace, definition_id, version, part, part_digest, actor, role, proposal_id, approved_at_us) \
        VALUES ('work', 'permit', 1, 'type', 'pd-1', 'actor-1', '', 'prop-1', 100)"]
);

invariant_test!(
    operation_approvals_proposal_id_null_or_non_empty,
    setup: [],
    accept: [
        SEED_APPROVAL,
        "INSERT INTO {schema}.operation_approvals \
         (namespace, definition_id, version, part, part_digest, actor, role, proposal_id, approved_at_us) \
         VALUES ('work', 'permit', 1, 'type', 'pd-1', 'actor-2', 'approver', NULL, 100)"
    ],
    refuse: ["INSERT INTO {schema}.operation_approvals \
        (namespace, definition_id, version, part, part_digest, actor, role, proposal_id, approved_at_us) \
        VALUES ('work', 'permit', 1, 'type', 'pd-1', 'actor-3', 'approver', '', 100)"]
);

invariant_test!(
    operation_approvals_approved_at_non_negative,
    setup: [],
    accept: [SEED_APPROVAL],
    refuse: ["INSERT INTO {schema}.operation_approvals \
        (namespace, definition_id, version, part, part_digest, actor, role, proposal_id, approved_at_us) \
        VALUES ('work', 'permit', 1, 'type', 'pd-1', 'actor-2', 'approver', 'prop-1', -1)"]
);

invariant_test!(
    operation_approvals_primary_key_and_no_replace,
    setup: [],
    accept: [SEED_APPROVAL],
    refuse: [SEED_APPROVAL]
);

invariant_test!(
    operation_approvals_no_update,
    setup: [],
    accept: [SEED_APPROVAL],
    refuse: ["UPDATE {schema}.operation_approvals SET approved_at_us = 200 \
        WHERE namespace = 'work' AND definition_id = 'permit' AND version = 1 \
          AND part = 'type' AND part_digest = 'pd-1' AND actor = 'actor-1' AND role = 'approver'"]
);

invariant_test!(
    operation_approvals_no_delete,
    setup: [],
    accept: [SEED_APPROVAL],
    refuse: ["DELETE FROM {schema}.operation_approvals \
        WHERE namespace = 'work' AND definition_id = 'permit' AND version = 1 \
          AND part = 'type' AND part_digest = 'pd-1' AND actor = 'actor-1' AND role = 'approver'"]
);

// ---------------------------------------------------------------------------
// 10. operation_approver_lists
// ---------------------------------------------------------------------------

const SEED_APPROVER_LIST: &str = "\
INSERT INTO {schema}.operation_approver_lists \
(namespace, version, digest, list_bytes, source_bytes, created_at_us) \
VALUES ('work', 1, 'dig-1', {blob}, '{}', 100)";

invariant_test!(
    operation_approver_lists_namespace_non_empty,
    setup: [],
    accept: [SEED_APPROVER_LIST],
    refuse: ["INSERT INTO {schema}.operation_approver_lists \
        (namespace, version, digest, list_bytes, source_bytes, created_at_us) \
        VALUES ('', 1, 'dig-1', {blob}, '{}', 100)"]
);

invariant_test!(
    operation_approver_lists_version_positive,
    setup: [],
    accept: [SEED_APPROVER_LIST],
    refuse: ["INSERT INTO {schema}.operation_approver_lists \
        (namespace, version, digest, list_bytes, source_bytes, created_at_us) \
        VALUES ('work', 0, 'dig-1', {blob}, '{}', 100)"]
);

invariant_test!(
    operation_approver_lists_digest_non_empty,
    setup: [],
    accept: [SEED_APPROVER_LIST],
    refuse: ["INSERT INTO {schema}.operation_approver_lists \
        (namespace, version, digest, list_bytes, source_bytes, created_at_us) \
        VALUES ('work', 2, '', {blob}, '{}', 100)"]
);

invariant_test!(
    operation_approver_lists_created_at_non_negative,
    setup: [],
    accept: [SEED_APPROVER_LIST],
    refuse: ["INSERT INTO {schema}.operation_approver_lists \
        (namespace, version, digest, list_bytes, source_bytes, created_at_us) \
        VALUES ('work', 2, 'dig-2', {blob}, '{}', -1)"]
);

invariant_test!(
    operation_approver_lists_primary_key_and_no_replace,
    setup: [],
    accept: [SEED_APPROVER_LIST],
    refuse: [SEED_APPROVER_LIST]
);

invariant_test!(
    operation_approver_lists_no_update,
    setup: [],
    accept: [SEED_APPROVER_LIST],
    refuse: ["UPDATE {schema}.operation_approver_lists SET digest = 'changed' \
        WHERE namespace = 'work' AND version = 1"]
);

invariant_test!(
    operation_approver_lists_no_delete,
    setup: [],
    accept: [SEED_APPROVER_LIST],
    refuse: ["DELETE FROM {schema}.operation_approver_lists \
        WHERE namespace = 'work' AND version = 1"]
);

// ---------------------------------------------------------------------------
// 11. operation_scoreboards
// ---------------------------------------------------------------------------

const SEED_SCOREBOARD: &str = "\
INSERT INTO {schema}.operation_scoreboards \
(scoreboard_id, namespace, definition_id, version, definition_digest, label, population_digest, counts, counts_digest, observed_at_us, recorded_by) \
VALUES ('sb-1', 'work', 'permit', 1, 'dd-1', 'baseline', 'pop-1', '{}', 'cd-1', 100, 'actor-1')";

invariant_test!(
    operation_scoreboards_scoreboard_id_non_empty,
    setup: [],
    accept: [SEED_SCOREBOARD],
    refuse: ["INSERT INTO {schema}.operation_scoreboards \
        (scoreboard_id, namespace, definition_id, version, definition_digest, label, population_digest, counts, counts_digest, observed_at_us, recorded_by) \
        VALUES ('', 'work', 'permit', 1, 'dd-1', 'baseline', 'pop-1', '{}', 'cd-1', 100, 'actor-1')"]
);

invariant_test!(
    operation_scoreboards_namespace_non_empty,
    setup: [],
    accept: [SEED_SCOREBOARD],
    refuse: ["INSERT INTO {schema}.operation_scoreboards \
        (scoreboard_id, namespace, definition_id, version, definition_digest, label, population_digest, counts, counts_digest, observed_at_us, recorded_by) \
        VALUES ('sb-2', '', 'permit', 1, 'dd-1', 'baseline', 'pop-1', '{}', 'cd-1', 100, 'actor-1')"]
);

invariant_test!(
    operation_scoreboards_definition_id_non_empty,
    setup: [],
    accept: [SEED_SCOREBOARD],
    refuse: ["INSERT INTO {schema}.operation_scoreboards \
        (scoreboard_id, namespace, definition_id, version, definition_digest, label, population_digest, counts, counts_digest, observed_at_us, recorded_by) \
        VALUES ('sb-2', 'work', '', 1, 'dd-1', 'baseline', 'pop-1', '{}', 'cd-1', 100, 'actor-1')"]
);

invariant_test!(
    operation_scoreboards_version_positive,
    setup: [],
    accept: [SEED_SCOREBOARD],
    refuse: ["INSERT INTO {schema}.operation_scoreboards \
        (scoreboard_id, namespace, definition_id, version, definition_digest, label, population_digest, counts, counts_digest, observed_at_us, recorded_by) \
        VALUES ('sb-2', 'work', 'permit', 0, 'dd-1', 'baseline', 'pop-1', '{}', 'cd-1', 100, 'actor-1')"]
);

invariant_test!(
    operation_scoreboards_definition_digest_non_empty,
    setup: [],
    accept: [SEED_SCOREBOARD],
    refuse: ["INSERT INTO {schema}.operation_scoreboards \
        (scoreboard_id, namespace, definition_id, version, definition_digest, label, population_digest, counts, counts_digest, observed_at_us, recorded_by) \
        VALUES ('sb-2', 'work', 'permit', 1, '', 'baseline', 'pop-1', '{}', 'cd-1', 100, 'actor-1')"]
);

invariant_test!(
    operation_scoreboards_label_non_empty,
    setup: [],
    accept: [SEED_SCOREBOARD],
    refuse: ["INSERT INTO {schema}.operation_scoreboards \
        (scoreboard_id, namespace, definition_id, version, definition_digest, label, population_digest, counts, counts_digest, observed_at_us, recorded_by) \
        VALUES ('sb-2', 'work', 'permit', 1, 'dd-1', '', 'pop-1', '{}', 'cd-1', 100, 'actor-1')"]
);

invariant_test!(
    operation_scoreboards_population_digest_non_empty,
    setup: [],
    accept: [SEED_SCOREBOARD],
    refuse: ["INSERT INTO {schema}.operation_scoreboards \
        (scoreboard_id, namespace, definition_id, version, definition_digest, label, population_digest, counts, counts_digest, observed_at_us, recorded_by) \
        VALUES ('sb-2', 'work', 'permit', 1, 'dd-1', 'baseline', '', '{}', 'cd-1', 100, 'actor-1')"]
);

invariant_test!(
    operation_scoreboards_counts_non_empty,
    setup: [],
    accept: [SEED_SCOREBOARD],
    refuse: ["INSERT INTO {schema}.operation_scoreboards \
        (scoreboard_id, namespace, definition_id, version, definition_digest, label, population_digest, counts, counts_digest, observed_at_us, recorded_by) \
        VALUES ('sb-2', 'work', 'permit', 1, 'dd-1', 'baseline', 'pop-1', '', 'cd-1', 100, 'actor-1')"]
);

invariant_test!(
    operation_scoreboards_counts_digest_non_empty,
    setup: [],
    accept: [SEED_SCOREBOARD],
    refuse: ["INSERT INTO {schema}.operation_scoreboards \
        (scoreboard_id, namespace, definition_id, version, definition_digest, label, population_digest, counts, counts_digest, observed_at_us, recorded_by) \
        VALUES ('sb-2', 'work', 'permit', 1, 'dd-1', 'baseline', 'pop-1', '{}', '', 100, 'actor-1')"]
);

invariant_test!(
    operation_scoreboards_observed_at_non_negative,
    setup: [],
    accept: [SEED_SCOREBOARD],
    refuse: ["INSERT INTO {schema}.operation_scoreboards \
        (scoreboard_id, namespace, definition_id, version, definition_digest, label, population_digest, counts, counts_digest, observed_at_us, recorded_by) \
        VALUES ('sb-2', 'work', 'permit', 1, 'dd-1', 'baseline', 'pop-1', '{}', 'cd-1', -1, 'actor-1')"]
);

invariant_test!(
    operation_scoreboards_recorded_by_non_empty,
    setup: [],
    accept: [SEED_SCOREBOARD],
    refuse: ["INSERT INTO {schema}.operation_scoreboards \
        (scoreboard_id, namespace, definition_id, version, definition_digest, label, population_digest, counts, counts_digest, observed_at_us, recorded_by) \
        VALUES ('sb-2', 'work', 'permit', 1, 'dd-1', 'baseline', 'pop-1', '{}', 'cd-1', 100, '')"]
);

invariant_test!(
    operation_scoreboards_primary_key_and_no_replace,
    setup: [],
    accept: [SEED_SCOREBOARD],
    refuse: [SEED_SCOREBOARD]
);

invariant_test!(
    operation_scoreboards_no_update,
    setup: [],
    accept: [SEED_SCOREBOARD],
    refuse: ["UPDATE {schema}.operation_scoreboards SET label = 'edited' WHERE scoreboard_id = 'sb-1'"]
);

invariant_test!(
    operation_scoreboards_no_delete,
    setup: [],
    accept: [SEED_SCOREBOARD],
    refuse: ["DELETE FROM {schema}.operation_scoreboards WHERE scoreboard_id = 'sb-1'"]
);

// ---------------------------------------------------------------------------
// TRUNCATE guards (statement-level BEFORE TRUNCATE on every append-only table)
// ---------------------------------------------------------------------------

async fn check_truncate_guard(
    url: &PostgresUrl,
    label: &str,
    table: &str,
    cascade: bool,
    setup: &[&str],
    expected_message: &str,
) {
    let schema = fresh_schema(label);
    let mut store = PostgresStore::open(url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open Postgres store");
    if let Err(err) = store
        .apply_pack_migrations(OperationPack::NAME, postgres_migrations())
        .await
    {
        drop_schema(&mut store).await;
        panic!("apply operation pack Postgres migrations: {err}");
    }

    let mut failure: Option<String> = None;

    'run: {
        for stmt in setup {
            let sql = render_postgres_sql(&schema, stmt);
            let tx = match store.write_transaction("truncate_setup").await {
                Ok(tx) => tx,
                Err(err) => {
                    failure = Some(format!("setup transaction failed: {err}"));
                    break 'run;
                }
            };
            if let Err(err) = tx.batch_execute(&sql).await {
                let _ = tx.rollback().await;
                failure = Some(format!("setup failed on `{stmt}`: {err}"));
                break 'run;
            }
            if let Err(err) = tx.commit().await {
                failure = Some(format!("setup commit failed: {err}"));
                break 'run;
            }
        }

        let count_sql = format!("SELECT count(*) FROM \"{schema}\".{table}");
        let before_count: i64 = {
            let tx = match store.read_transaction().await {
                Ok(tx) => tx,
                Err(err) => {
                    failure = Some(format!("pre-truncate read transaction failed: {err}"));
                    break 'run;
                }
            };
            let rows = match tx.query_typed(&count_sql, &[]).await {
                Ok(rows) => rows,
                Err(err) => {
                    let _ = tx.rollback().await;
                    failure = Some(format!("pre-truncate count failed: {err}"));
                    break 'run;
                }
            };
            let count: i64 = rows[0].get(0);
            if let Err(err) = tx.commit().await {
                failure = Some(format!("pre-truncate count commit failed: {err}"));
                break 'run;
            }
            count
        };
        if before_count == 0 {
            failure = Some(format!("expected seeded rows in {table}, found 0"));
            break 'run;
        }

        let truncate_sql = if cascade {
            format!("TRUNCATE \"{schema}\".{table} CASCADE")
        } else {
            format!("TRUNCATE \"{schema}\".{table}")
        };
        let tx = match store.write_transaction("truncate_attempt").await {
            Ok(tx) => tx,
            Err(err) => {
                failure = Some(format!("truncate transaction failed: {err}"));
                break 'run;
            }
        };
        match tx.batch_execute(&truncate_sql).await {
            Ok(()) => {
                let _ = tx.commit().await;
                failure = Some(format!("Postgres unexpectedly accepted `{truncate_sql}`"));
                break 'run;
            }
            Err(err) => {
                let message = err
                    .as_db_error()
                    .map(|db| db.message().to_owned())
                    .unwrap_or_else(|| err.to_string());
                let _ = tx.rollback().await;
                if message != expected_message {
                    failure = Some(format!(
                        "expected TRUNCATE refusal `{expected_message}`, got `{message}`"
                    ));
                    break 'run;
                }
            }
        }

        let after_count: i64 = {
            let tx = match store.read_transaction().await {
                Ok(tx) => tx,
                Err(err) => {
                    failure = Some(format!("post-truncate read transaction failed: {err}"));
                    break 'run;
                }
            };
            let rows = match tx.query_typed(&count_sql, &[]).await {
                Ok(rows) => rows,
                Err(err) => {
                    let _ = tx.rollback().await;
                    failure = Some(format!("post-truncate count failed: {err}"));
                    break 'run;
                }
            };
            let count: i64 = rows[0].get(0);
            if let Err(err) = tx.commit().await {
                failure = Some(format!("post-truncate count commit failed: {err}"));
                break 'run;
            }
            count
        };
        if after_count != before_count {
            failure = Some(format!(
                "expected {before_count} rows to remain in {table} after refused TRUNCATE, found {after_count}"
            ));
        }
    }

    drop_schema(&mut store).await;
    if let Some(message) = failure {
        panic!("{message}");
    }
}

macro_rules! truncate_guard_test {
    (
        $name:ident,
        table: $table:expr,
        cascade: $cascade:expr,
        setup: [$($setup:expr),+ $(,)?],
        message: $message:expr $(,)?
    ) => {
        #[tokio::test]
        async fn $name() {
            let Some(url) = live_url() else { return };
            check_truncate_guard(
                &url,
                stringify!($name),
                $table,
                $cascade,
                &[$($setup),+],
                $message,
            )
            .await;
        }
    };
}

truncate_guard_test!(
    operation_definitions_no_truncate,
    table: "operation_definitions",
    cascade: true,
    setup: [SEED_DEF],
    message: "operation_definitions is immutable and cannot be truncated"
);

truncate_guard_test!(
    operations_no_truncate,
    table: "operations",
    cascade: true,
    setup: [SEED_OP],
    message: "operations is append-only and cannot be truncated"
);

truncate_guard_test!(
    operation_records_no_truncate,
    table: "operation_records",
    cascade: true,
    setup: [SEED_OP, SEED_REC_1],
    message: "operation_records is immutable and cannot be truncated"
);

truncate_guard_test!(
    operation_record_actors_no_truncate,
    table: "operation_record_actors",
    cascade: false,
    setup: [SEED_OP, SEED_REC_1, SEED_ACTOR_1],
    message: "operation_record_actors is immutable and cannot be truncated"
);

truncate_guard_test!(
    operation_slot_decisions_no_truncate,
    table: "operation_slot_decisions",
    cascade: false,
    setup: [SEED_DECISION],
    message: "operation_slot_decisions is immutable and cannot be truncated"
);

truncate_guard_test!(
    operation_source_orders_no_truncate,
    table: "operation_source_orders",
    cascade: false,
    setup: [SEED_SOURCE_ORDER],
    message: "operation_source_orders is immutable and cannot be truncated"
);

truncate_guard_test!(
    operation_namespace_lists_no_truncate,
    table: "operation_namespace_lists",
    cascade: false,
    setup: [SEED_NS_LIST],
    message: "operation_namespace_lists is immutable and cannot be truncated"
);

truncate_guard_test!(
    operation_proposals_no_truncate,
    table: "operation_proposals",
    cascade: false,
    setup: [SEED_PROPOSAL],
    message: "operation_proposals is immutable and cannot be truncated"
);

truncate_guard_test!(
    operation_approvals_no_truncate,
    table: "operation_approvals",
    cascade: false,
    setup: [SEED_APPROVAL],
    message: "operation_approvals is immutable and cannot be truncated"
);

truncate_guard_test!(
    operation_approver_lists_no_truncate,
    table: "operation_approver_lists",
    cascade: false,
    setup: [SEED_APPROVER_LIST],
    message: "operation_approver_lists is immutable and cannot be truncated"
);

truncate_guard_test!(
    operation_scoreboards_no_truncate,
    table: "operation_scoreboards",
    cascade: false,
    setup: [SEED_SCOREBOARD],
    message: "operation_scoreboards is immutable and cannot be truncated"
);

// ---------------------------------------------------------------------------
// Search-path independence (SET LOCAL search_path = pg_catalog vs '')
// ---------------------------------------------------------------------------

enum GuardedStepExpectation {
    Accept,
    Refuse(&'static str),
}

struct GuardedStep {
    label: &'static str,
    sql: &'static str,
    expected: GuardedStepExpectation,
}

const GUARDED_PATH_STEPS: &[GuardedStep] = &[
    // operation_definitions (advisory lock + hashtext + json_build_array + immutability)
    GuardedStep {
        label: "definitions_insert_v1",
        sql: SEED_DEF,
        expected: GuardedStepExpectation::Accept,
    },
    GuardedStep {
        label: "definitions_insert_v2_same_kind",
        sql: "INSERT INTO {schema}.operation_definitions \
              (namespace, definition_id, version, kind, digest, definition_bytes, source_bytes, created_at_us) \
              VALUES ('types', 'permit', 2, 'operation_type', 'dig-2', {blob}, '{}', 101)",
        expected: GuardedStepExpectation::Accept,
    },
    GuardedStep {
        label: "definitions_duplicate_refused",
        sql: SEED_DEF,
        expected: GuardedStepExpectation::Refuse("operation definitions are immutable"),
    },
    GuardedStep {
        label: "definitions_kind_change_refused",
        sql: "INSERT INTO {schema}.operation_definitions \
              (namespace, definition_id, version, kind, digest, definition_bytes, source_bytes, created_at_us) \
              VALUES ('types', 'permit', 3, 'step_type', 'dig-3', {blob}, '{}', 102)",
        expected: GuardedStepExpectation::Refuse("an operation definition id keeps one kind"),
    },
    GuardedStep {
        label: "definitions_update_refused",
        sql: "UPDATE {schema}.operation_definitions SET digest = 'changed' \
              WHERE namespace = 'types' AND definition_id = 'permit' AND version = 1",
        expected: GuardedStepExpectation::Refuse("operation definitions are immutable"),
    },
    GuardedStep {
        label: "definitions_delete_refused",
        sql: "DELETE FROM {schema}.operation_definitions \
              WHERE namespace = 'types' AND definition_id = 'permit' AND version = 1",
        expected: GuardedStepExpectation::Refuse("operation definitions are immutable"),
    },
    GuardedStep {
        label: "definitions_truncate_refused",
        sql: "TRUNCATE {schema}.operation_definitions CASCADE",
        expected: GuardedStepExpectation::Refuse(
            "operation_definitions is immutable and cannot be truncated",
        ),
    },
    // operations
    GuardedStep {
        label: "operations_insert",
        sql: SEED_OP,
        expected: GuardedStepExpectation::Accept,
    },
    GuardedStep {
        label: "operations_duplicate_refused",
        sql: SEED_OP,
        expected: GuardedStepExpectation::Refuse("operations are append-only"),
    },
    GuardedStep {
        label: "operations_update_refused",
        sql: "UPDATE {schema}.operations SET opened_by = 'actor-2' WHERE operation_id = 'op-1'",
        expected: GuardedStepExpectation::Refuse("operations are append-only"),
    },
    GuardedStep {
        label: "operations_delete_refused",
        sql: "DELETE FROM {schema}.operations WHERE operation_id = 'op-1'",
        expected: GuardedStepExpectation::Refuse("operations are append-only"),
    },
    GuardedStep {
        label: "operations_truncate_refused",
        sql: "TRUNCATE {schema}.operations CASCADE",
        expected: GuardedStepExpectation::Refuse(
            "operations is append-only and cannot be truncated",
        ),
    },
    // operation_records (row lock + max(sequence) + dense sequence + immutability)
    GuardedStep {
        label: "records_insert_seq1",
        sql: SEED_REC_1,
        expected: GuardedStepExpectation::Accept,
    },
    GuardedStep {
        label: "records_insert_seq2",
        sql: "INSERT INTO {schema}.operation_records \
              (operation_id, sequence, namespace, kind, caller_key, payload_digest, payload_bytes, observed_at_us, recorded_at_us) \
              VALUES ('op-1', 2, 'work', 'fact', 'key-2', 'pd-2', {blob}, 101, 101)",
        expected: GuardedStepExpectation::Accept,
    },
    GuardedStep {
        label: "records_non_dense_refused",
        sql: "INSERT INTO {schema}.operation_records \
              (operation_id, sequence, namespace, kind, caller_key, payload_digest, payload_bytes, observed_at_us, recorded_at_us) \
              VALUES ('op-1', 4, 'work', 'fact', 'key-4', 'pd-4', {blob}, 102, 102)",
        expected: GuardedStepExpectation::Refuse("operation record sequence must be dense"),
    },
    GuardedStep {
        label: "records_duplicate_refused",
        sql: SEED_REC_1,
        expected: GuardedStepExpectation::Refuse("operation records are immutable"),
    },
    GuardedStep {
        label: "records_wrong_namespace_refused",
        sql: "INSERT INTO {schema}.operation_records \
              (operation_id, sequence, namespace, kind, caller_key, payload_digest, payload_bytes, observed_at_us, recorded_at_us) \
              VALUES ('op-1', 3, 'other-ns', 'fact', 'key-3', 'pd-3', {blob}, 102, 102)",
        expected: GuardedStepExpectation::Refuse(
            "an operation record lives in its operation's namespace",
        ),
    },
    GuardedStep {
        label: "records_update_refused",
        sql: "UPDATE {schema}.operation_records SET payload_digest = 'changed' \
              WHERE operation_id = 'op-1' AND sequence = 1",
        expected: GuardedStepExpectation::Refuse("operation records are immutable"),
    },
    GuardedStep {
        label: "records_delete_refused",
        sql: "DELETE FROM {schema}.operation_records WHERE operation_id = 'op-1' AND sequence = 1",
        expected: GuardedStepExpectation::Refuse("operation records are immutable"),
    },
    GuardedStep {
        label: "records_truncate_refused",
        sql: "TRUNCATE {schema}.operation_records CASCADE",
        expected: GuardedStepExpectation::Refuse(
            "operation_records is immutable and cannot be truncated",
        ),
    },
    // operation_record_actors
    GuardedStep {
        label: "record_actors_insert",
        sql: SEED_ACTOR_1,
        expected: GuardedStepExpectation::Accept,
    },
    GuardedStep {
        label: "record_actors_duplicate_refused",
        sql: SEED_ACTOR_1,
        expected: GuardedStepExpectation::Refuse("operation record actors are immutable"),
    },
    GuardedStep {
        label: "record_actors_wrong_namespace_refused",
        sql: "INSERT INTO {schema}.operation_record_actors \
              (operation_id, sequence, namespace, recorded_by) \
              VALUES ('op-1', 2, 'other-ns', 'actor-1')",
        expected: GuardedStepExpectation::Refuse(
            "an operation record actor names a record in its namespace",
        ),
    },
    GuardedStep {
        label: "record_actors_truncate_refused",
        sql: "TRUNCATE {schema}.operation_record_actors",
        expected: GuardedStepExpectation::Refuse(
            "operation_record_actors is immutable and cannot be truncated",
        ),
    },
    // operation_slot_decisions
    GuardedStep {
        label: "slot_decisions_insert",
        sql: SEED_DECISION,
        expected: GuardedStepExpectation::Accept,
    },
    GuardedStep {
        label: "slot_decisions_duplicate_refused",
        sql: SEED_DECISION,
        expected: GuardedStepExpectation::Refuse("operation slot decisions are immutable"),
    },
    GuardedStep {
        label: "slot_decisions_truncate_refused",
        sql: "TRUNCATE {schema}.operation_slot_decisions",
        expected: GuardedStepExpectation::Refuse(
            "operation_slot_decisions is immutable and cannot be truncated",
        ),
    },
    // operation_source_orders
    GuardedStep {
        label: "source_orders_insert",
        sql: SEED_SOURCE_ORDER,
        expected: GuardedStepExpectation::Accept,
    },
    GuardedStep {
        label: "source_orders_duplicate_refused",
        sql: SEED_SOURCE_ORDER,
        expected: GuardedStepExpectation::Refuse("operation source orders are immutable"),
    },
    GuardedStep {
        label: "source_orders_truncate_refused",
        sql: "TRUNCATE {schema}.operation_source_orders",
        expected: GuardedStepExpectation::Refuse(
            "operation_source_orders is immutable and cannot be truncated",
        ),
    },
    // operation_namespace_lists
    GuardedStep {
        label: "namespace_lists_insert",
        sql: SEED_NS_LIST,
        expected: GuardedStepExpectation::Accept,
    },
    GuardedStep {
        label: "namespace_lists_duplicate_refused",
        sql: SEED_NS_LIST,
        expected: GuardedStepExpectation::Refuse("operation namespace lists are immutable"),
    },
    GuardedStep {
        label: "namespace_lists_truncate_refused",
        sql: "TRUNCATE {schema}.operation_namespace_lists",
        expected: GuardedStepExpectation::Refuse(
            "operation_namespace_lists is immutable and cannot be truncated",
        ),
    },
    // operation_approver_lists
    GuardedStep {
        label: "approver_lists_insert",
        sql: SEED_APPROVER_LIST,
        expected: GuardedStepExpectation::Accept,
    },
    GuardedStep {
        label: "approver_lists_duplicate_refused",
        sql: SEED_APPROVER_LIST,
        expected: GuardedStepExpectation::Refuse("operation approver lists are immutable"),
    },
    GuardedStep {
        label: "approver_lists_truncate_refused",
        sql: "TRUNCATE {schema}.operation_approver_lists",
        expected: GuardedStepExpectation::Refuse(
            "operation_approver_lists is immutable and cannot be truncated",
        ),
    },
    // operation_proposals
    GuardedStep {
        label: "proposals_insert",
        sql: SEED_PROPOSAL,
        expected: GuardedStepExpectation::Accept,
    },
    GuardedStep {
        label: "proposals_duplicate_refused",
        sql: SEED_PROPOSAL,
        expected: GuardedStepExpectation::Refuse("operation proposals are immutable"),
    },
    GuardedStep {
        label: "proposals_truncate_refused",
        sql: "TRUNCATE {schema}.operation_proposals",
        expected: GuardedStepExpectation::Refuse(
            "operation_proposals is immutable and cannot be truncated",
        ),
    },
    // operation_approvals
    GuardedStep {
        label: "approvals_insert",
        sql: SEED_APPROVAL,
        expected: GuardedStepExpectation::Accept,
    },
    GuardedStep {
        label: "approvals_duplicate_refused",
        sql: SEED_APPROVAL,
        expected: GuardedStepExpectation::Refuse("operation approvals are immutable"),
    },
    GuardedStep {
        label: "approvals_truncate_refused",
        sql: "TRUNCATE {schema}.operation_approvals",
        expected: GuardedStepExpectation::Refuse(
            "operation_approvals is immutable and cannot be truncated",
        ),
    },
    // operation_scoreboards
    GuardedStep {
        label: "scoreboards_insert",
        sql: SEED_SCOREBOARD,
        expected: GuardedStepExpectation::Accept,
    },
    GuardedStep {
        label: "scoreboards_duplicate_refused",
        sql: SEED_SCOREBOARD,
        expected: GuardedStepExpectation::Refuse("operation scoreboards are immutable"),
    },
    GuardedStep {
        label: "scoreboards_truncate_refused",
        sql: "TRUNCATE {schema}.operation_scoreboards",
        expected: GuardedStepExpectation::Refuse(
            "operation_scoreboards is immutable and cannot be truncated",
        ),
    },
];

async fn run_guarded_paths_under_search_path(
    url: &PostgresUrl,
    label: &str,
    search_path_sql: &str,
) -> Vec<(&'static str, Result<(), String>)> {
    let schema = fresh_schema(label);
    let mut store = PostgresStore::open(url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open Postgres store");
    if let Err(err) = store
        .apply_pack_migrations(OperationPack::NAME, postgres_migrations())
        .await
    {
        drop_schema(&mut store).await;
        panic!("apply operation pack Postgres migrations: {err}");
    }

    let mut outcomes = Vec::with_capacity(GUARDED_PATH_STEPS.len());
    let mut failure: Option<String> = None;

    'run: {
        let tx = match store.write_transaction("search_path_guarded").await {
            Ok(tx) => tx,
            Err(err) => {
                failure = Some(format!("open write transaction failed: {err}"));
                break 'run;
            }
        };

        if let Err(err) = tx
            .batch_execute(&format!("SET LOCAL search_path = {search_path_sql}"))
            .await
        {
            let _ = tx.rollback().await;
            failure = Some(format!(
                "SET LOCAL search_path = {search_path_sql} failed: {err}"
            ));
            break 'run;
        }

        for step in GUARDED_PATH_STEPS {
            if let Err(err) = tx.batch_execute("SAVEPOINT guarded_step").await {
                let _ = tx.rollback().await;
                failure = Some(format!("savepoint before {} failed: {err}", step.label));
                break 'run;
            }

            let sql = render_postgres_sql(&schema, step.sql);
            let outcome = match tx.batch_execute(&sql).await {
                Ok(()) => {
                    if let Err(err) = tx.batch_execute("RELEASE SAVEPOINT guarded_step").await {
                        let _ = tx.rollback().await;
                        failure = Some(format!(
                            "release savepoint after {} failed: {err}",
                            step.label
                        ));
                        break 'run;
                    }
                    Ok(())
                }
                Err(err) => {
                    let msg = err
                        .as_db_error()
                        .map(|db| db.message().to_owned())
                        .unwrap_or_else(|| err.to_string());
                    if let Err(rb_err) = tx
                        .batch_execute(
                            "ROLLBACK TO SAVEPOINT guarded_step; RELEASE SAVEPOINT guarded_step",
                        )
                        .await
                    {
                        let _ = tx.rollback().await;
                        failure = Some(format!(
                            "rollback savepoint after {} failed: {rb_err}",
                            step.label
                        ));
                        break 'run;
                    }
                    Err(msg)
                }
            };

            match (&step.expected, &outcome) {
                (GuardedStepExpectation::Accept, Ok(())) => {}
                (GuardedStepExpectation::Accept, Err(msg)) => {
                    let _ = tx.rollback().await;
                    failure = Some(format!(
                        "search_path={search_path_sql}: step {} unexpectedly refused: {msg}",
                        step.label
                    ));
                    break 'run;
                }
                (GuardedStepExpectation::Refuse(expected), Ok(())) => {
                    let _ = tx.rollback().await;
                    failure = Some(format!(
                        "search_path={search_path_sql}: step {} unexpectedly accepted (expected refusal containing `{expected}`)",
                        step.label
                    ));
                    break 'run;
                }
                (GuardedStepExpectation::Refuse(expected), Err(msg)) => {
                    if msg != expected {
                        let _ = tx.rollback().await;
                        failure = Some(format!(
                            "search_path={search_path_sql}: step {} refused with `{msg}`, expected `{expected}`",
                            step.label
                        ));
                        break 'run;
                    }
                }
            }

            outcomes.push((step.label, outcome));
        }

        if let Err(err) = tx.commit().await {
            failure = Some(format!(
                "commit under search_path={search_path_sql} failed: {err}"
            ));
        }
    }

    drop_schema(&mut store).await;
    if let Some(message) = failure {
        panic!("{message}");
    }
    outcomes
}

#[tokio::test]
async fn guarded_paths_behave_identically_under_pg_catalog_and_empty_search_path() {
    let Some(url) = live_url() else { return };

    let pg_catalog_outcomes =
        run_guarded_paths_under_search_path(&url, "sp_pg_catalog", "pg_catalog").await;
    let empty_path_outcomes = run_guarded_paths_under_search_path(&url, "sp_empty", "''").await;

    assert_eq!(
        pg_catalog_outcomes, empty_path_outcomes,
        "guarded paths must produce identical outcomes under search_path = pg_catalog and search_path = ''"
    );
}
