//! Live schema parity and invariant tests for the charter pack on Postgres and SQLite.

#![cfg(feature = "postgres")]

use std::collections::BTreeMap;

use khive_db_postgres::{OpenMode, PostgresStore, PACK_LEDGER_TABLE};
use khive_pack_charter::CharterPack;
use khive_runtime::{KhiveRuntime, PackRegistry, RuntimeConfig, VerbRegistryBuilder};
use khive_storage::{
    validate_pack_postgres_migrations, PackPostgresMigration, PostgresUrl, SqlStatement,
};
use khive_types::Pack;
use serde_json::Value;
use uuid::Uuid;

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
        .take(20)
        .collect();
    format!("khive_ch_{short_label}_{}", &suffix[..12])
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

fn new_sqlite_runtime() -> KhiveRuntime {
    let runtime = KhiveRuntime::new(RuntimeConfig {
        db_path: None,
        packs: vec![CharterPack::NAME.to_owned()],
        ..RuntimeConfig::no_embeddings()
    })
    .expect("in-memory SQLite runtime");
    let mut builder = VerbRegistryBuilder::new();
    PackRegistry::register_packs(
        &[CharterPack::NAME.to_owned()],
        runtime.clone(),
        &mut builder,
    )
    .expect("register charter pack");
    let registry = builder.build().expect("charter verb registry");
    registry
        .apply_schema_plans_with_map(&Default::default(), runtime.backend())
        .expect("apply charter SQLite schema plan");
    runtime
}

/// Convert a shared SQL template to SQLite or Postgres syntax.
///
/// Templates write `{s}` before charter table/view names (stripped on SQLite, replaced with
/// `"<schema>".` on Postgres) and SQLite hex blob literals `X'...'` (converted to
/// `'\x...'::bytea` on Postgres).
fn render_for_sqlite(template: &str) -> String {
    template.replace("{s}", "")
}

fn render_for_postgres(template: &str, schema: &str) -> String {
    let qualified = template.replace("{s}", &format!("\"{schema}\"."));
    let mut out = String::with_capacity(qualified.len());
    let bytes = qualified.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'X' && i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
            let prev_ok = i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
            if prev_ok {
                if let Some(end_rel) = qualified[i + 2..].find('\'') {
                    let hex = &qualified[i + 2..i + 2 + end_rel];
                    if hex.len() % 2 == 0 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                        out.push_str("'\\x");
                        out.push_str(hex);
                        out.push_str("'::bytea");
                        i += 2 + end_rel + 1;
                        continue;
                    }
                }
            }
        }
        let ch = qualified[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

struct ParityFixture {
    sqlite: KhiveRuntime,
    pg: PostgresStore,
    url: PostgresUrl,
    schema: String,
}

impl ParityFixture {
    async fn open(label: &str) -> Option<Self> {
        let url = live_url()?;
        let schema = fresh_schema(label);
        let mut pg = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open Postgres store");
        pg.apply_pack_migrations(CharterPack::NAME, charter_postgres_migrations())
            .await
            .expect("apply charter Postgres migrations");
        let sqlite = new_sqlite_runtime();
        Some(Self {
            sqlite,
            pg,
            url,
            schema,
        })
    }

    async fn cleanup(mut self) {
        drop_schema(&mut self.pg).await;
    }

    async fn exec_sqlite(&self, template: &str) -> Result<(), String> {
        let sql = render_for_sqlite(template);
        self.sqlite
            .sql()
            .writer()
            .await
            .map_err(|e| e.to_string())?
            .execute(SqlStatement::new(sql, vec![]))
            .await
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    async fn exec_pg(&mut self, template: &str) -> Result<(), String> {
        let sql = render_for_postgres(template, &self.schema);
        let tx = self
            .pg
            .write_transaction("charter_schema_test")
            .await
            .map_err(|e| e.to_string())?;
        tx.batch_execute(&sql).await.map_err(|e| e.to_string())?;
        tx.commit().await.map_err(|e| e.to_string())
    }

    async fn exec_tx_sqlite(&self, templates: &[&str]) -> Result<(), String> {
        let statements: Vec<String> = templates.iter().map(|t| render_for_sqlite(t)).collect();
        self.sqlite
            .sql()
            .atomic_unit(Box::new(move |writer| {
                Box::pin(async move {
                    for statement in statements {
                        writer.execute(SqlStatement::new(statement, vec![])).await?;
                    }
                    Ok(Box::new(()) as Box<dyn std::any::Any + Send>)
                })
            }))
            .await
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    async fn exec_tx_pg(&mut self, templates: &[&str]) -> Result<(), String> {
        let tx = self
            .pg
            .write_transaction("charter_schema_tx_test")
            .await
            .map_err(|e| e.to_string())?;
        for template in templates {
            let sql = render_for_postgres(template, &self.schema);
            tx.batch_execute(&sql).await.map_err(|e| e.to_string())?;
        }
        tx.commit().await.map_err(|e| e.to_string())
    }

    async fn accept_both(&mut self, template: &str) {
        let sq = self.exec_sqlite(template).await;
        let pg = self.exec_pg(template).await;
        assert!(
            sq.is_ok() && pg.is_ok(),
            "expected BOTH backends to accept:\nSQL: {template}\nSQLite: {sq:?}\nPostgres: {pg:?}"
        );
    }

    async fn refuse_both(&mut self, template: &str) {
        let sq = self.exec_sqlite(template).await;
        let pg = self.exec_pg(template).await;
        assert!(
            sq.is_err() && pg.is_err(),
            "expected BOTH backends to refuse:\nSQL: {template}\nSQLite: {sq:?}\nPostgres: {pg:?}"
        );
    }

    async fn accept_tx_both(&mut self, templates: &[&str]) {
        let sq = self.exec_tx_sqlite(templates).await;
        let pg = self.exec_tx_pg(templates).await;
        assert!(
            sq.is_ok() && pg.is_ok(),
            "expected BOTH backends to accept transaction:\nSQL: {templates:?}\nSQLite: {sq:?}\nPostgres: {pg:?}"
        );
    }

    async fn refuse_tx_both(&mut self, templates: &[&str]) {
        let sq = self.exec_tx_sqlite(templates).await;
        let pg = self.exec_tx_pg(templates).await;
        assert!(
            sq.is_err() && pg.is_err(),
            "expected BOTH backends to refuse transaction:\nSQL: {templates:?}\nSQLite: {sq:?}\nPostgres: {pg:?}"
        );
    }

    async fn seed_definition(&mut self, domain: &str, charter: &str, version: i64) {
        self.accept_both(&format!(
            "INSERT INTO {{s}}charter_definitions \
             (policy_domain, charter_id, version, namespace, schema_version, template_id, \
              definition_digest, definition_bytes, gate_registry_digest, action_contract_version, created_at_us) \
             VALUES ('{domain}', '{charter}', {version}, 'test', 1, 'tmpl/1', \
                     '{charter}-{version}', X'7B7D', 'reg-1', 'act/1', 10)"
        ))
        .await;
    }

    async fn seed_subject(&mut self, domain: &str, id: &str, kind: &str, sref: &str) {
        self.accept_both(&format!(
            "INSERT INTO {{s}}charter_subjects \
             (policy_domain, subject_id, namespace, subject_kind, subject_ref, \
              candidate_digest, candidate_bytes, created_at_us, updated_at_us) \
             VALUES ('{domain}', '{id}', 'test', '{kind}', '{sref}', 'cand-1', X'7B7D', 10, 10)"
        ))
        .await;
    }

    async fn seed_run(
        &mut self,
        domain: &str,
        run_id: &str,
        run_key: &str,
        subject_id: &str,
        charter: &str,
        version: i64,
    ) {
        self.accept_both(&format!(
            "INSERT INTO {{s}}charter_runs \
             (policy_domain, run_id, namespace, run_key, subject_id, subject_epoch, \
              charter_id, definition_version, definition_digest, candidate_digest, \
              candidate_bytes, state, created_at_us, updated_at_us) \
             VALUES ('{domain}', '{run_id}', 'test', '{run_key}', '{subject_id}', 0, \
                     '{charter}', {version}, '{charter}-{version}', 'cand-1', X'7B7D', 'open', 10, 10)"
        ))
        .await;
    }

    async fn seed_phase(&mut self, domain: &str, run_id: &str, phase_id: &str, ordinal: i64) {
        self.accept_both(&format!(
            "INSERT INTO {{s}}charter_phases \
             (policy_domain, run_id, phase_id, namespace, ordinal, state, \
              assignee_kind, assignee, round, created_at_us, updated_at_us) \
             VALUES ('{domain}', '{run_id}', '{phase_id}', 'test', {ordinal}, \
                     'waiting_gate', 'role', 'reviewer', 0, 10, 10)"
        ))
        .await;
    }

    async fn seed_evidence(&mut self, domain: &str, run_id: &str, seq: i64) {
        self.accept_both(&format!(
            "INSERT INTO {{s}}charter_evidence \
             (policy_domain, run_id, sequence, namespace, kind, producer, \
              source_identity, source_event_id, observed_from_us, observed_until_us, \
              completeness, payload_digest, payload_bytes, received_at_us) \
             VALUES ('{domain}', '{run_id}', {seq}, 'test', 'eval', 'prod-1', \
                     'src-1', 'evt-{seq}', 10, 10, 'complete', 'pay-{seq}', X'7B7D', 10)"
        ))
        .await;
    }

    async fn seed_run_stack(&mut self) {
        self.seed_definition("policy-a", "merge", 1).await;
        self.seed_subject("policy-a", "subject-a", "pull_request", "pr-1")
            .await;
        self.seed_run("policy-a", "run-a", "key-a", "subject-a", "merge", 1)
            .await;
    }

    async fn seed_attempt_stack(&mut self) {
        self.seed_run_stack().await;
        self.seed_phase("policy-a", "run-a", "validate", 1).await;
        self.seed_evidence("policy-a", "run-a", 1).await;
    }
}

// =============================================================================
// 1. Validation, idempotence, ledger, and shape parity
// =============================================================================

#[test]
fn charter_postgres_migrations_pass_validation() {
    let migrations = charter_postgres_migrations();
    assert!(!migrations.is_empty());
    validate_pack_postgres_migrations(migrations)
        .expect("charter Postgres migrations must satisfy validation rules");
}

#[tokio::test]
async fn applying_charter_migrations_twice_is_idempotent_with_one_ledger_row_per_migration() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("idempotent");
    let migrations = charter_postgres_migrations();
    let mut store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open store");

    store
        .apply_pack_migrations(CharterPack::NAME, migrations)
        .await
        .expect("first apply");
    store
        .apply_pack_migrations(CharterPack::NAME, migrations)
        .await
        .expect("second apply must be a no-op");

    let ledger = store
        .applied_pack_migrations(CharterPack::NAME)
        .await
        .expect("read pack ledger");
    assert_eq!(ledger.len(), migrations.len());
    for (row, expected) in ledger.iter().zip(migrations.iter()) {
        assert_eq!(row.pack, CharterPack::NAME);
        assert_eq!(row.version, expected.version);
        assert_eq!(row.name, expected.name);
        assert_eq!(row.checksum.len(), 64);
    }

    let tx = store.read_transaction().await.expect("read tx");
    let rows = tx
        .query_typed(
            &format!(
                "SELECT count(*) FROM \"{schema}\".{PACK_LEDGER_TABLE} WHERE pack = 'charter'"
            ),
            &[],
        )
        .await
        .expect("count ledger rows");
    let total: i64 = rows[0].get(0);
    tx.commit().await.expect("commit");
    assert_eq!(total, migrations.len() as i64);

    drop_schema(&mut store).await;
}

#[derive(Debug, PartialEq, Eq)]
struct ColumnShape {
    name: String,
    not_null: bool,
}

#[derive(Debug, PartialEq, Eq)]
struct TableShape {
    columns: Vec<ColumnShape>,
    primary_key: Vec<String>,
}

#[tokio::test]
async fn sqlite_and_postgres_shapes_match_for_tables_columns_nullability_and_primary_keys() {
    let Some(mut f) = ParityFixture::open("shape").await else {
        return;
    };

    // Read SQLite tables, columns, NOT NULL flags, and PK order from pragma_table_info.
    let mut sqlite_shapes: BTreeMap<String, TableShape> = BTreeMap::new();
    {
        let mut reader = f.sqlite.sql().reader().await.expect("sqlite reader");
        let table_rows = reader
            .query_all(SqlStatement::new(
                "SELECT name FROM sqlite_schema WHERE type = 'table' AND name LIKE 'charter_%' ORDER BY name",
                vec![],
            ))
            .await
            .expect("sqlite tables");
        for trow in table_rows {
            let table = trow.text("name").unwrap().to_owned();
            let col_rows = reader
                .query_all(SqlStatement::new(
                    format!("SELECT name, type, \"notnull\", pk FROM pragma_table_info('{table}') ORDER BY cid"),
                    vec![],
                ))
                .await
                .expect("pragma_table_info");
            let mut columns = Vec::new();
            let mut pk_cols: Vec<(i64, String)> = Vec::new();
            for crow in col_rows {
                let name = crow.text("name").unwrap().to_owned();
                let col_type = crow.text("type").unwrap();
                let raw_notnull = crow.i64("notnull").unwrap() != 0;
                let pk = crow.i64("pk").unwrap();
                if pk > 0 {
                    pk_cols.push((pk, name.clone()));
                }
                // SQLite reports notnull = 0 for an INTEGER PRIMARY KEY AUTOINCREMENT rowid alias
                // without an explicit NOT NULL clause, whereas Postgres PRIMARY KEY is always NOT NULL.
                let not_null = raw_notnull || (pk == 1 && col_type.eq_ignore_ascii_case("INTEGER"));
                columns.push(ColumnShape { name, not_null });
            }
            pk_cols.sort_by_key(|(pos, _)| *pos);
            let primary_key = pk_cols.into_iter().map(|(_, n)| n).collect();
            sqlite_shapes.insert(
                table,
                TableShape {
                    columns,
                    primary_key,
                },
            );
        }
    }

    // Read Postgres tables, columns, NOT NULL flags, and PK order from information_schema.
    let mut pg_shapes: BTreeMap<String, TableShape> = BTreeMap::new();
    {
        let tx = f.pg.read_transaction().await.expect("pg read tx");
        let table_rows = tx
            .query_typed(
                &format!(
                    "SELECT table_name FROM information_schema.tables \
                     WHERE table_schema = '{}' AND table_type = 'BASE TABLE' \
                       AND table_name LIKE 'charter_%' \
                     ORDER BY table_name",
                    f.schema
                ),
                &[],
            )
            .await
            .expect("pg tables");
        for trow in table_rows {
            let table: String = trow.get(0);
            let col_rows = tx
                .query_typed(
                    &format!(
                        "SELECT column_name, is_nullable FROM information_schema.columns \
                         WHERE table_schema = '{}' AND table_name = '{table}' \
                         ORDER BY ordinal_position",
                        f.schema
                    ),
                    &[],
                )
                .await
                .expect("pg columns");
            let columns = col_rows
                .into_iter()
                .map(|r| {
                    let name: String = r.get(0);
                    let nullable: String = r.get(1);
                    ColumnShape {
                        name,
                        not_null: nullable == "NO",
                    }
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
                         WHERE tc.table_schema = '{}' \
                           AND tc.table_name = '{table}' \
                           AND tc.constraint_type = 'PRIMARY KEY' \
                         ORDER BY kcu.ordinal_position",
                        f.schema
                    ),
                    &[],
                )
                .await
                .expect("pg primary key");
            let primary_key = pk_rows.into_iter().map(|r| r.get(0)).collect();
            pg_shapes.insert(
                table,
                TableShape {
                    columns,
                    primary_key,
                },
            );
        }
        tx.commit().await.expect("commit");
    }

    assert_eq!(sqlite_shapes.len(), 9, "expected 9 charter tables");
    assert_eq!(
        sqlite_shapes.keys().collect::<Vec<_>>(),
        pg_shapes.keys().collect::<Vec<_>>(),
        "table list mismatch"
    );
    for (table, sqlite_shape) in &sqlite_shapes {
        let pg_shape = &pg_shapes[table];
        assert_eq!(
            sqlite_shape.columns, pg_shape.columns,
            "column names or NOT NULL flags differ on table {table}"
        );
        assert_eq!(
            sqlite_shape.primary_key, pg_shape.primary_key,
            "primary key columns differ on table {table}"
        );
    }

    f.cleanup().await;
}

// =============================================================================
// 2. charter_definitions invariants
// =============================================================================

#[tokio::test]
async fn definitions_check_policy_domain_non_empty() {
    let Some(mut f) = ParityFixture::open("def_dom").await else {
        return;
    };
    f.accept_both(
        "INSERT INTO {s}charter_definitions VALUES ('d', 'c', 1, 'ns', 1, 't', 'dig', X'7B7D', NULL, 'g', 'a', 0)",
    )
    .await;
    f.refuse_both(
        "INSERT INTO {s}charter_definitions VALUES ('', 'c', 1, 'ns', 1, 't', 'dig', X'7B7D', NULL, 'g', 'a', 0)",
    )
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn definitions_check_charter_id_non_empty() {
    let Some(mut f) = ParityFixture::open("def_cid").await else {
        return;
    };
    f.accept_both(
        "INSERT INTO {s}charter_definitions VALUES ('d', 'c', 1, 'ns', 1, 't', 'dig', X'7B7D', NULL, 'g', 'a', 0)",
    )
    .await;
    f.refuse_both(
        "INSERT INTO {s}charter_definitions VALUES ('d', '', 1, 'ns', 1, 't', 'dig', X'7B7D', NULL, 'g', 'a', 0)",
    )
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn definitions_check_version_positive() {
    let Some(mut f) = ParityFixture::open("def_ver").await else {
        return;
    };
    f.accept_both(
        "INSERT INTO {s}charter_definitions VALUES ('d', 'c', 1, 'ns', 1, 't', 'dig', X'7B7D', NULL, 'g', 'a', 0)",
    )
    .await;
    f.refuse_both(
        "INSERT INTO {s}charter_definitions VALUES ('d', 'c', 0, 'ns', 1, 't', 'dig', X'7B7D', NULL, 'g', 'a', 0)",
    )
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn definitions_check_schema_version_positive() {
    let Some(mut f) = ParityFixture::open("def_sver").await else {
        return;
    };
    f.accept_both(
        "INSERT INTO {s}charter_definitions VALUES ('d', 'c', 1, 'ns', 1, 't', 'dig', X'7B7D', NULL, 'g', 'a', 0)",
    )
    .await;
    f.refuse_both(
        "INSERT INTO {s}charter_definitions VALUES ('d', 'c', 2, 'ns', 0, 't', 'dig', X'7B7D', NULL, 'g', 'a', 0)",
    )
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn definitions_check_template_id_non_empty() {
    let Some(mut f) = ParityFixture::open("def_tmpl").await else {
        return;
    };
    f.accept_both(
        "INSERT INTO {s}charter_definitions VALUES ('d', 'c', 1, 'ns', 1, 't', 'dig', X'7B7D', NULL, 'g', 'a', 0)",
    )
    .await;
    f.refuse_both(
        "INSERT INTO {s}charter_definitions VALUES ('d', 'c', 2, 'ns', 1, '', 'dig', X'7B7D', NULL, 'g', 'a', 0)",
    )
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn definitions_check_definition_digest_non_empty() {
    let Some(mut f) = ParityFixture::open("def_dig").await else {
        return;
    };
    f.accept_both(
        "INSERT INTO {s}charter_definitions VALUES ('d', 'c', 1, 'ns', 1, 't', 'dig', X'7B7D', NULL, 'g', 'a', 0)",
    )
    .await;
    f.refuse_both(
        "INSERT INTO {s}charter_definitions VALUES ('d', 'c', 2, 'ns', 1, 't', '', X'7B7D', NULL, 'g', 'a', 0)",
    )
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn definitions_check_gate_registry_digest_non_empty() {
    let Some(mut f) = ParityFixture::open("def_gdig").await else {
        return;
    };
    f.accept_both(
        "INSERT INTO {s}charter_definitions VALUES ('d', 'c', 1, 'ns', 1, 't', 'dig', X'7B7D', NULL, 'g', 'a', 0)",
    )
    .await;
    f.refuse_both(
        "INSERT INTO {s}charter_definitions VALUES ('d', 'c', 2, 'ns', 1, 't', 'dig', X'7B7D', NULL, '', 'a', 0)",
    )
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn definitions_check_action_contract_version_non_empty() {
    let Some(mut f) = ParityFixture::open("def_act").await else {
        return;
    };
    f.accept_both(
        "INSERT INTO {s}charter_definitions VALUES ('d', 'c', 1, 'ns', 1, 't', 'dig', X'7B7D', NULL, 'g', 'a', 0)",
    )
    .await;
    f.refuse_both(
        "INSERT INTO {s}charter_definitions VALUES ('d', 'c', 2, 'ns', 1, 't', 'dig', X'7B7D', NULL, 'g', '', 0)",
    )
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn definitions_check_created_at_us_non_negative() {
    let Some(mut f) = ParityFixture::open("def_ts").await else {
        return;
    };
    f.accept_both(
        "INSERT INTO {s}charter_definitions VALUES ('d', 'c', 1, 'ns', 1, 't', 'dig', X'7B7D', NULL, 'g', 'a', 0)",
    )
    .await;
    f.refuse_both(
        "INSERT INTO {s}charter_definitions VALUES ('d', 'c', 2, 'ns', 1, 't', 'dig', X'7B7D', NULL, 'g', 'a', -1)",
    )
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn definitions_primary_key_and_unique_version_digest() {
    let Some(mut f) = ParityFixture::open("def_pk").await else {
        return;
    };
    f.accept_both(
        "INSERT INTO {s}charter_definitions VALUES ('d', 'c', 1, 'ns', 1, 't', 'dig-1', X'7B7D', 'src', 'g', 'a', 1)",
    )
    .await;
    f.refuse_both(
        "INSERT INTO {s}charter_definitions VALUES ('d', 'c', 1, 'ns', 1, 't', 'dig-2', X'7B7D', 'src', 'g', 'a', 1)",
    )
    .await;
    f.refuse_both(
        "INSERT INTO {s}charter_definitions VALUES ('d', 'c', 1, 'ns', 1, 't', 'dig-1', X'7B7D', 'src', 'g', 'a', 1)",
    )
    .await;
    f.accept_both(
        "INSERT INTO {s}charter_definitions VALUES ('d', 'c', 2, 'ns', 1, 't', 'dig-2', X'7B7D', 'src', 'g', 'a', 1)",
    )
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn definitions_trigger_immutable_update_and_delete() {
    let Some(mut f) = ParityFixture::open("def_imm").await else {
        return;
    };
    f.seed_definition("policy-a", "merge", 1).await;
    f.refuse_both(
        "UPDATE {s}charter_definitions SET definition_bytes = X'00' WHERE charter_id = 'merge'",
    )
    .await;
    f.refuse_both("DELETE FROM {s}charter_definitions WHERE charter_id = 'merge'")
        .await;
    f.cleanup().await;
}

// =============================================================================
// 3. charter_subjects invariants
// =============================================================================

#[tokio::test]
async fn subjects_check_policy_domain_non_empty() {
    let Some(mut f) = ParityFixture::open("sub_dom").await else {
        return;
    };
    f.accept_both(
        "INSERT INTO {s}charter_subjects (policy_domain, subject_id, namespace, subject_kind, subject_ref, candidate_digest, candidate_bytes, created_at_us, updated_at_us) VALUES ('d', 's1', 'ns', 'pr', 'r1', 'c', X'7B7D', 0, 0)",
    )
    .await;
    f.refuse_both(
        "INSERT INTO {s}charter_subjects (policy_domain, subject_id, namespace, subject_kind, subject_ref, candidate_digest, candidate_bytes, created_at_us, updated_at_us) VALUES ('', 's2', 'ns', 'pr', 'r2', 'c', X'7B7D', 0, 0)",
    )
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn subjects_check_subject_id_non_empty() {
    let Some(mut f) = ParityFixture::open("sub_id").await else {
        return;
    };
    f.accept_both(
        "INSERT INTO {s}charter_subjects (policy_domain, subject_id, namespace, subject_kind, subject_ref, candidate_digest, candidate_bytes, created_at_us, updated_at_us) VALUES ('d', 's1', 'ns', 'pr', 'r1', 'c', X'7B7D', 0, 0)",
    )
    .await;
    f.refuse_both(
        "INSERT INTO {s}charter_subjects (policy_domain, subject_id, namespace, subject_kind, subject_ref, candidate_digest, candidate_bytes, created_at_us, updated_at_us) VALUES ('d', '', 'ns', 'pr', 'r2', 'c', X'7B7D', 0, 0)",
    )
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn subjects_check_kind_and_ref_required() {
    let Some(mut f) = ParityFixture::open("sub_kr").await else {
        return;
    };
    f.accept_both(
        "INSERT INTO {s}charter_subjects (policy_domain, subject_id, namespace, subject_kind, subject_ref, candidate_digest, candidate_bytes, created_at_us, updated_at_us) VALUES ('d', 's1', 'ns', 'pr', 'r1', 'c', X'7B7D', 0, 0)",
    )
    .await;
    for (id, kind, sref) in [
        ("s2", "NULL", "'r2'"),
        ("s3", "''", "'r3'"),
        ("s4", "'pr'", "NULL"),
        ("s5", "'pr'", "''"),
    ] {
        f.refuse_both(&format!(
            "INSERT INTO {{s}}charter_subjects (policy_domain, subject_id, namespace, subject_kind, subject_ref, candidate_digest, candidate_bytes, created_at_us, updated_at_us) VALUES ('d', '{id}', 'ns', {kind}, {sref}, 'c', X'7B7D', 0, 0)"
        ))
        .await;
    }
    f.cleanup().await;
}

#[tokio::test]
async fn subjects_check_revision_non_negative() {
    let Some(mut f) = ParityFixture::open("sub_rev").await else {
        return;
    };
    f.accept_both(
        "INSERT INTO {s}charter_subjects (policy_domain, subject_id, namespace, subject_kind, subject_ref, revision, candidate_digest, candidate_bytes, created_at_us, updated_at_us) VALUES ('d', 's1', 'ns', 'pr', 'r1', 0, 'c', X'7B7D', 0, 0)",
    )
    .await;
    f.refuse_both(
        "INSERT INTO {s}charter_subjects (policy_domain, subject_id, namespace, subject_kind, subject_ref, revision, candidate_digest, candidate_bytes, created_at_us, updated_at_us) VALUES ('d', 's2', 'ns', 'pr', 'r2', -1, 'c', X'7B7D', 0, 0)",
    )
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn subjects_check_subject_epoch_non_negative() {
    let Some(mut f) = ParityFixture::open("sub_ep").await else {
        return;
    };
    f.accept_both(
        "INSERT INTO {s}charter_subjects (policy_domain, subject_id, namespace, subject_kind, subject_ref, subject_epoch, candidate_digest, candidate_bytes, created_at_us, updated_at_us) VALUES ('d', 's1', 'ns', 'pr', 'r1', 0, 'c', X'7B7D', 0, 0)",
    )
    .await;
    f.refuse_both(
        "INSERT INTO {s}charter_subjects (policy_domain, subject_id, namespace, subject_kind, subject_ref, subject_epoch, candidate_digest, candidate_bytes, created_at_us, updated_at_us) VALUES ('d', 's2', 'ns', 'pr', 'r2', -1, 'c', X'7B7D', 0, 0)",
    )
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn subjects_check_candidate_digest_non_empty() {
    let Some(mut f) = ParityFixture::open("sub_cdig").await else {
        return;
    };
    f.accept_both(
        "INSERT INTO {s}charter_subjects (policy_domain, subject_id, namespace, subject_kind, subject_ref, candidate_digest, candidate_bytes, created_at_us, updated_at_us) VALUES ('d', 's1', 'ns', 'pr', 'r1', 'c', X'7B7D', 0, 0)",
    )
    .await;
    f.refuse_both(
        "INSERT INTO {s}charter_subjects (policy_domain, subject_id, namespace, subject_kind, subject_ref, candidate_digest, candidate_bytes, created_at_us, updated_at_us) VALUES ('d', 's2', 'ns', 'pr', 'r2', '', X'7B7D', 0, 0)",
    )
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn subjects_check_created_at_us_non_negative() {
    let Some(mut f) = ParityFixture::open("sub_cts").await else {
        return;
    };
    f.accept_both(
        "INSERT INTO {s}charter_subjects (policy_domain, subject_id, namespace, subject_kind, subject_ref, candidate_digest, candidate_bytes, created_at_us, updated_at_us) VALUES ('d', 's1', 'ns', 'pr', 'r1', 'c', X'7B7D', 0, 0)",
    )
    .await;
    f.refuse_both(
        "INSERT INTO {s}charter_subjects (policy_domain, subject_id, namespace, subject_kind, subject_ref, candidate_digest, candidate_bytes, created_at_us, updated_at_us) VALUES ('d', 's2', 'ns', 'pr', 'r2', 'c', X'7B7D', -1, 0)",
    )
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn subjects_check_updated_at_us_ge_created_at_us() {
    let Some(mut f) = ParityFixture::open("sub_uts").await else {
        return;
    };
    f.accept_both(
        "INSERT INTO {s}charter_subjects (policy_domain, subject_id, namespace, subject_kind, subject_ref, candidate_digest, candidate_bytes, created_at_us, updated_at_us) VALUES ('d', 's1', 'ns', 'pr', 'r1', 'c', X'7B7D', 10, 10)",
    )
    .await;
    f.refuse_both(
        "INSERT INTO {s}charter_subjects (policy_domain, subject_id, namespace, subject_kind, subject_ref, candidate_digest, candidate_bytes, created_at_us, updated_at_us) VALUES ('d', 's2', 'ns', 'pr', 'r2', 'c', X'7B7D', 10, 9)",
    )
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn subjects_primary_key_and_unique_kind_ref() {
    let Some(mut f) = ParityFixture::open("sub_uniq").await else {
        return;
    };
    f.seed_subject("policy-a", "subject-a", "pull_request", "pr-1")
        .await;
    // Duplicate subject_id
    f.refuse_both(
        "INSERT INTO {s}charter_subjects (policy_domain, subject_id, namespace, subject_kind, subject_ref, candidate_digest, candidate_bytes, created_at_us, updated_at_us) VALUES ('policy-b', 'subject-a', 'test', 'pull_request', 'pr-2', 'c', X'7B7D', 10, 10)",
    )
    .await;
    // Duplicate (subject_kind, subject_ref) across policy domains
    f.refuse_both(
        "INSERT INTO {s}charter_subjects (policy_domain, subject_id, namespace, subject_kind, subject_ref, candidate_digest, candidate_bytes, created_at_us, updated_at_us) VALUES ('policy-b', 'subject-b', 'test', 'pull_request', 'pr-1', 'c', X'7B7D', 10, 10)",
    )
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn subjects_fk_eligible_run_deferred() {
    let Some(mut f) = ParityFixture::open("sub_fk_run").await else {
        return;
    };
    f.seed_run_stack().await;
    f.seed_subject("policy-a", "subject-b", "pull_request", "pr-2")
        .await;
    f.seed_run("policy-a", "run-b", "key-b", "subject-b", "merge", 1)
        .await;

    f.accept_tx_both(&[
        "UPDATE {s}charter_subjects SET eligible_run_id = 'run-a' WHERE subject_id = 'subject-a'",
    ])
    .await;
    f.refuse_tx_both(&[
        "UPDATE {s}charter_subjects SET eligible_run_id = 'run-b' WHERE subject_id = 'subject-a'",
    ])
    .await;
    f.refuse_tx_both(&[
        "UPDATE {s}charter_subjects SET eligible_run_id = 'missing' WHERE subject_id = 'subject-a'",
    ])
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn subjects_fk_in_flight_attempt_deferred() {
    let Some(mut f) = ParityFixture::open("sub_fk_att").await else {
        return;
    };
    f.seed_attempt_stack().await;
    f.accept_both(
        "INSERT INTO {s}charter_attempts \
         (policy_domain, attempt_id, namespace, subject_id, run_id, phase_id, state, \
          descriptor_digest, descriptor_bytes, evaluation_sequence, executor, deadline_at_us, created_at_us) \
         VALUES ('policy-a', 'att-a', 'test', 'subject-a', 'run-a', 'validate', 'claimed', \
                 'desc-1', X'7B7D', 1, 'exec', 100, 10)",
    )
    .await;

    f.accept_tx_both(&[
        "UPDATE {s}charter_subjects SET in_flight_attempt_id = 'att-a' WHERE subject_id = 'subject-a'",
    ])
    .await;
    f.refuse_tx_both(&[
        "UPDATE {s}charter_subjects SET in_flight_attempt_id = 'missing' WHERE subject_id = 'subject-a'",
    ])
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn subjects_trigger_identity_immutable_and_no_delete() {
    let Some(mut f) = ParityFixture::open("sub_imm").await else {
        return;
    };
    f.seed_subject("policy-a", "subject-a", "pull_request", "pr-1")
        .await;

    // Mutable columns may update
    f.accept_both(
        "UPDATE {s}charter_subjects SET revision = 1, subject_epoch = 1, updated_at_us = 20 WHERE subject_id = 'subject-a'",
    )
    .await;
    // Immutable columns must be refused
    for stmt in [
        "UPDATE {s}charter_subjects SET subject_id = 'subject-z' WHERE subject_id = 'subject-a'",
        "UPDATE {s}charter_subjects SET subject_kind = 'issue' WHERE subject_id = 'subject-a'",
        "UPDATE {s}charter_subjects SET subject_ref = 'pr-99' WHERE subject_id = 'subject-a'",
        "UPDATE {s}charter_subjects SET policy_domain = 'policy-b' WHERE subject_id = 'subject-a'",
        "UPDATE {s}charter_subjects SET namespace = 'other' WHERE subject_id = 'subject-a'",
        "UPDATE {s}charter_subjects SET created_at_us = 11 WHERE subject_id = 'subject-a'",
        "DELETE FROM {s}charter_subjects WHERE subject_id = 'subject-a'",
    ] {
        f.refuse_both(stmt).await;
    }
    f.cleanup().await;
}

// =============================================================================
// 4. charter_runs invariants
// =============================================================================

#[tokio::test]
async fn runs_check_run_id_non_empty() {
    let Some(mut f) = ParityFixture::open("run_id").await else {
        return;
    };
    f.seed_definition("policy-a", "merge", 1).await;
    f.seed_subject("policy-a", "subject-a", "pull_request", "pr-1")
        .await;
    f.seed_run("policy-a", "run-a", "key-a", "subject-a", "merge", 1)
        .await;
    f.refuse_both(
        "INSERT INTO {s}charter_runs (policy_domain, run_id, namespace, run_key, subject_id, subject_epoch, charter_id, definition_version, definition_digest, candidate_digest, candidate_bytes, state, created_at_us, updated_at_us) VALUES ('policy-a', '', 'test', 'key-b', 'subject-a', 0, 'merge', 1, 'merge-1', 'c', X'7B7D', 'open', 10, 10)",
    )
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn runs_check_run_key_non_empty() {
    let Some(mut f) = ParityFixture::open("run_key").await else {
        return;
    };
    f.seed_run_stack().await;
    f.refuse_both(
        "INSERT INTO {s}charter_runs (policy_domain, run_id, namespace, run_key, subject_id, subject_epoch, charter_id, definition_version, definition_digest, candidate_digest, candidate_bytes, state, created_at_us, updated_at_us) VALUES ('policy-a', 'run-b', 'test', '', 'subject-a', 0, 'merge', 1, 'merge-1', 'c', X'7B7D', 'open', 10, 10)",
    )
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn runs_check_subject_epoch_non_negative() {
    let Some(mut f) = ParityFixture::open("run_ep").await else {
        return;
    };
    f.seed_run_stack().await;
    f.refuse_both(
        "INSERT INTO {s}charter_runs (policy_domain, run_id, namespace, run_key, subject_id, subject_epoch, charter_id, definition_version, definition_digest, candidate_digest, candidate_bytes, state, created_at_us, updated_at_us) VALUES ('policy-a', 'run-b', 'test', 'key-b', 'subject-a', -1, 'merge', 1, 'merge-1', 'c', X'7B7D', 'open', 10, 10)",
    )
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn runs_check_candidate_digest_non_empty() {
    let Some(mut f) = ParityFixture::open("run_cdig").await else {
        return;
    };
    f.seed_run_stack().await;
    f.refuse_both(
        "INSERT INTO {s}charter_runs (policy_domain, run_id, namespace, run_key, subject_id, subject_epoch, charter_id, definition_version, definition_digest, candidate_digest, candidate_bytes, state, created_at_us, updated_at_us) VALUES ('policy-a', 'run-b', 'test', 'key-b', 'subject-a', 0, 'merge', 1, 'merge-1', '', X'7B7D', 'open', 10, 10)",
    )
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn runs_check_assurance_recording_only() {
    let Some(mut f) = ParityFixture::open("run_assur").await else {
        return;
    };
    f.seed_run_stack().await;
    f.refuse_both(
        "INSERT INTO {s}charter_runs (policy_domain, run_id, namespace, run_key, subject_id, subject_epoch, charter_id, definition_version, definition_digest, candidate_digest, candidate_bytes, assurance, state, created_at_us, updated_at_us) VALUES ('policy-a', 'run-b', 'test', 'key-b', 'subject-a', 0, 'merge', 1, 'merge-1', 'c', X'7B7D', 'enforced', 'open', 10, 10)",
    )
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn runs_check_state_vocabulary() {
    let Some(mut f) = ParityFixture::open("run_state").await else {
        return;
    };
    f.seed_run_stack().await;
    f.accept_both("UPDATE {s}charter_runs SET state = 'failed', terminal_outcome = 'terminated' WHERE run_id = 'run-a'")
        .await;
    f.refuse_both(
        "INSERT INTO {s}charter_runs (policy_domain, run_id, namespace, run_key, subject_id, subject_epoch, charter_id, definition_version, definition_digest, candidate_digest, candidate_bytes, state, created_at_us, updated_at_us) VALUES ('policy-a', 'run-b', 'test', 'key-b', 'subject-a', 0, 'merge', 1, 'merge-1', 'c', X'7B7D', 'terminated', 10, 10)",
    )
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn runs_check_revision_non_negative() {
    let Some(mut f) = ParityFixture::open("run_rev").await else {
        return;
    };
    f.seed_run_stack().await;
    f.refuse_both("UPDATE {s}charter_runs SET revision = -1 WHERE run_id = 'run-a'")
        .await;
    f.cleanup().await;
}

#[tokio::test]
async fn runs_check_created_at_us_non_negative() {
    let Some(mut f) = ParityFixture::open("run_cts").await else {
        return;
    };
    f.seed_run_stack().await;
    f.refuse_both(
        "INSERT INTO {s}charter_runs (policy_domain, run_id, namespace, run_key, subject_id, subject_epoch, charter_id, definition_version, definition_digest, candidate_digest, candidate_bytes, state, created_at_us, updated_at_us) VALUES ('policy-a', 'run-b', 'test', 'key-b', 'subject-a', 0, 'merge', 1, 'merge-1', 'c', X'7B7D', 'open', -1, 10)",
    )
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn runs_check_updated_at_us_ge_created_at_us() {
    let Some(mut f) = ParityFixture::open("run_uts").await else {
        return;
    };
    f.seed_run_stack().await;
    f.refuse_both(
        "INSERT INTO {s}charter_runs (policy_domain, run_id, namespace, run_key, subject_id, subject_epoch, charter_id, definition_version, definition_digest, candidate_digest, candidate_bytes, state, created_at_us, updated_at_us) VALUES ('policy-a', 'run-b', 'test', 'key-b', 'subject-a', 0, 'merge', 1, 'merge-1', 'c', X'7B7D', 'open', 10, 9)",
    )
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn runs_unique_primary_key_run_id_and_run_key() {
    let Some(mut f) = ParityFixture::open("run_uniq").await else {
        return;
    };
    f.seed_run_stack().await;
    f.seed_definition("policy-b", "merge", 1).await;

    // Duplicate run_id in another policy_domain (UNIQUE (run_id))
    f.refuse_both(
        "INSERT INTO {s}charter_runs (policy_domain, run_id, namespace, run_key, subject_id, subject_epoch, charter_id, definition_version, definition_digest, candidate_digest, candidate_bytes, state, created_at_us, updated_at_us) VALUES ('policy-b', 'run-a', 'test', 'key-b', 'subject-a', 0, 'merge', 1, 'merge-1', 'c', X'7B7D', 'open', 10, 10)",
    )
    .await;
    // Duplicate run_key with distinct run_id (UNIQUE (run_key))
    f.refuse_both(
        "INSERT INTO {s}charter_runs (policy_domain, run_id, namespace, run_key, subject_id, subject_epoch, charter_id, definition_version, definition_digest, candidate_digest, candidate_bytes, state, created_at_us, updated_at_us) VALUES ('policy-a', 'run-b', 'test', 'key-a', 'subject-a', 0, 'merge', 1, 'merge-1', 'c', X'7B7D', 'open', 10, 10)",
    )
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn runs_fk_subject_exists() {
    let Some(mut f) = ParityFixture::open("run_fk_sub").await else {
        return;
    };
    f.seed_run_stack().await;
    f.refuse_both(
        "INSERT INTO {s}charter_runs (policy_domain, run_id, namespace, run_key, subject_id, subject_epoch, charter_id, definition_version, definition_digest, candidate_digest, candidate_bytes, state, created_at_us, updated_at_us) VALUES ('policy-a', 'run-b', 'test', 'key-b', 'missing-subject', 0, 'merge', 1, 'merge-1', 'c', X'7B7D', 'open', 10, 10)",
    )
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn runs_fk_definition_pin_matches() {
    let Some(mut f) = ParityFixture::open("run_fk_def").await else {
        return;
    };
    f.seed_run_stack().await;
    // Wrong definition_digest
    f.refuse_both(
        "INSERT INTO {s}charter_runs (policy_domain, run_id, namespace, run_key, subject_id, subject_epoch, charter_id, definition_version, definition_digest, candidate_digest, candidate_bytes, state, created_at_us, updated_at_us) VALUES ('policy-a', 'run-b', 'test', 'key-b', 'subject-a', 0, 'merge', 1, 'wrong-digest', 'c', X'7B7D', 'open', 10, 10)",
    )
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn runs_fk_current_phase_deferred() {
    let Some(mut f) = ParityFixture::open("run_fk_ph").await else {
        return;
    };
    f.seed_run_stack().await;
    f.seed_phase("policy-a", "run-a", "validate", 1).await;

    f.accept_tx_both(&[
        "UPDATE {s}charter_runs SET current_phase_id = 'validate' WHERE policy_domain = 'policy-a' AND run_id = 'run-a'",
    ])
    .await;
    f.refuse_tx_both(&[
        "UPDATE {s}charter_runs SET current_phase_id = 'missing' WHERE policy_domain = 'policy-a' AND run_id = 'run-a'",
    ])
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn runs_parent_must_exist_in_same_domain_and_not_be_self() {
    let Some(mut f) = ParityFixture::open("run_parent").await else {
        return;
    };
    f.seed_run_stack().await;
    f.seed_definition("policy-b", "merge", 1).await;

    // Valid child run referencing existing parent in same policy_domain
    f.accept_both(
        "INSERT INTO {s}charter_runs (policy_domain, run_id, namespace, run_key, subject_id, subject_epoch, charter_id, definition_version, definition_digest, candidate_digest, candidate_bytes, state, parent_run_id, created_at_us, updated_at_us) VALUES ('policy-a', 'run-child', 'test', 'key-child', 'subject-a', 0, 'merge', 1, 'merge-1', 'c', X'7B7D', 'open', 'run-a', 10, 10)",
    )
    .await;
    // Missing parent
    f.refuse_both(
        "INSERT INTO {s}charter_runs (policy_domain, run_id, namespace, run_key, subject_id, subject_epoch, charter_id, definition_version, definition_digest, candidate_digest, candidate_bytes, state, parent_run_id, created_at_us, updated_at_us) VALUES ('policy-a', 'run-bad-1', 'test', 'key-bad-1', 'subject-a', 0, 'merge', 1, 'merge-1', 'c', X'7B7D', 'open', 'missing', 10, 10)",
    )
    .await;
    // Parent in another policy_domain
    f.refuse_both(
        "INSERT INTO {s}charter_runs (policy_domain, run_id, namespace, run_key, subject_id, subject_epoch, charter_id, definition_version, definition_digest, candidate_digest, candidate_bytes, state, parent_run_id, created_at_us, updated_at_us) VALUES ('policy-b', 'run-bad-2', 'test', 'key-bad-2', 'subject-a', 0, 'merge', 1, 'merge-1', 'c', X'7B7D', 'open', 'run-a', 10, 10)",
    )
    .await;
    // Self-parent
    f.refuse_both(
        "INSERT INTO {s}charter_runs (policy_domain, run_id, namespace, run_key, subject_id, subject_epoch, charter_id, definition_version, definition_digest, candidate_digest, candidate_bytes, state, parent_run_id, created_at_us, updated_at_us) VALUES ('policy-a', 'run-self', 'test', 'key-self', 'subject-a', 0, 'merge', 1, 'merge-1', 'c', X'7B7D', 'open', 'run-self', 10, 10)",
    )
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn runs_trigger_pins_immutable_and_no_delete() {
    let Some(mut f) = ParityFixture::open("run_imm").await else {
        return;
    };
    f.seed_run_stack().await;
    f.seed_run(
        "policy-a",
        "run-other",
        "key-other",
        "subject-a",
        "merge",
        1,
    )
    .await;

    // Mutable columns may update
    f.accept_both(
        "UPDATE {s}charter_runs SET state = 'completed', revision = 1, updated_at_us = 20 WHERE run_id = 'run-a'",
    )
    .await;
    // All pinned columns and DELETE must be refused
    for stmt in [
        "UPDATE {s}charter_runs SET policy_domain = 'policy-b' WHERE run_id = 'run-a'",
        "UPDATE {s}charter_runs SET run_id = 'run-z' WHERE run_id = 'run-a'",
        "UPDATE {s}charter_runs SET namespace = 'other' WHERE run_id = 'run-a'",
        "UPDATE {s}charter_runs SET run_key = 'key-z' WHERE run_id = 'run-a'",
        "UPDATE {s}charter_runs SET subject_id = 'subject-z' WHERE run_id = 'run-a'",
        "UPDATE {s}charter_runs SET subject_epoch = 1 WHERE run_id = 'run-a'",
        "UPDATE {s}charter_runs SET charter_id = 'other' WHERE run_id = 'run-a'",
        "UPDATE {s}charter_runs SET definition_version = 2 WHERE run_id = 'run-a'",
        "UPDATE {s}charter_runs SET definition_digest = 'other' WHERE run_id = 'run-a'",
        "UPDATE {s}charter_runs SET candidate_digest = 'other' WHERE run_id = 'run-a'",
        "UPDATE {s}charter_runs SET candidate_bytes = X'00' WHERE run_id = 'run-a'",
        "UPDATE {s}charter_runs SET parent_run_id = 'run-other' WHERE run_id = 'run-a'",
        "UPDATE {s}charter_runs SET created_at_us = 11 WHERE run_id = 'run-a'",
        "DELETE FROM {s}charter_runs WHERE run_id = 'run-a'",
    ] {
        f.refuse_both(stmt).await;
    }
    f.cleanup().await;
}

// =============================================================================
// 5. charter_phases invariants
// =============================================================================

#[tokio::test]
async fn phases_check_phase_id_non_empty() {
    let Some(mut f) = ParityFixture::open("ph_id").await else {
        return;
    };
    f.seed_run_stack().await;
    f.seed_phase("policy-a", "run-a", "p1", 1).await;
    f.refuse_both(
        "INSERT INTO {s}charter_phases (policy_domain, run_id, phase_id, namespace, ordinal, state, assignee_kind, assignee, round, created_at_us, updated_at_us) VALUES ('policy-a', 'run-a', '', 'test', 2, 'dormant', 'role', 'rev', 0, 10, 10)",
    )
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn phases_check_ordinal_positive() {
    let Some(mut f) = ParityFixture::open("ph_ord").await else {
        return;
    };
    f.seed_run_stack().await;
    f.seed_phase("policy-a", "run-a", "p1", 1).await;
    f.refuse_both(
        "INSERT INTO {s}charter_phases (policy_domain, run_id, phase_id, namespace, ordinal, state, assignee_kind, assignee, round, created_at_us, updated_at_us) VALUES ('policy-a', 'run-a', 'p2', 'test', 0, 'dormant', 'role', 'rev', 0, 10, 10)",
    )
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn phases_check_state_vocabulary() {
    let Some(mut f) = ParityFixture::open("ph_state").await else {
        return;
    };
    f.seed_run_stack().await;
    f.seed_phase("policy-a", "run-a", "p1", 1).await;
    f.refuse_both(
        "INSERT INTO {s}charter_phases (policy_domain, run_id, phase_id, namespace, ordinal, state, assignee_kind, assignee, round, created_at_us, updated_at_us) VALUES ('policy-a', 'run-a', 'p2', 'test', 2, 'unknown', 'role', 'rev', 0, 10, 10)",
    )
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn phases_check_assignee_kind_vocabulary() {
    let Some(mut f) = ParityFixture::open("ph_akind").await else {
        return;
    };
    f.seed_run_stack().await;
    f.seed_phase("policy-a", "run-a", "p1", 1).await;
    f.refuse_both(
        "INSERT INTO {s}charter_phases (policy_domain, run_id, phase_id, namespace, ordinal, state, assignee_kind, assignee, round, created_at_us, updated_at_us) VALUES ('policy-a', 'run-a', 'p2', 'test', 2, 'dormant', 'group', 'rev', 0, 10, 10)",
    )
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn phases_check_assignee_non_empty() {
    let Some(mut f) = ParityFixture::open("ph_assig").await else {
        return;
    };
    f.seed_run_stack().await;
    f.seed_phase("policy-a", "run-a", "p1", 1).await;
    f.refuse_both(
        "INSERT INTO {s}charter_phases (policy_domain, run_id, phase_id, namespace, ordinal, state, assignee_kind, assignee, round, created_at_us, updated_at_us) VALUES ('policy-a', 'run-a', 'p2', 'test', 2, 'dormant', 'actor', '', 0, 10, 10)",
    )
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn phases_check_round_non_null_and_non_negative() {
    let Some(mut f) = ParityFixture::open("ph_round").await else {
        return;
    };
    f.seed_run_stack().await;
    f.seed_phase("policy-a", "run-a", "p1", 1).await;
    f.accept_both("UPDATE {s}charter_phases SET round = 2 WHERE phase_id = 'p1'")
        .await;
    f.refuse_both(
        "INSERT INTO {s}charter_phases (policy_domain, run_id, phase_id, namespace, ordinal, state, assignee_kind, assignee, round, created_at_us, updated_at_us) VALUES ('policy-a', 'run-a', 'p2', 'test', 2, 'dormant', 'role', 'rev', NULL, 10, 10)",
    )
    .await;
    f.refuse_both(
        "INSERT INTO {s}charter_phases (policy_domain, run_id, phase_id, namespace, ordinal, state, assignee_kind, assignee, round, created_at_us, updated_at_us) VALUES ('policy-a', 'run-a', 'p3', 'test', 3, 'dormant', 'role', 'rev', -1, 10, 10)",
    )
    .await;
    f.refuse_both("UPDATE {s}charter_phases SET round = NULL WHERE phase_id = 'p1'")
        .await;
    f.refuse_both("UPDATE {s}charter_phases SET round = -1 WHERE phase_id = 'p1'")
        .await;
    f.cleanup().await;
}

#[tokio::test]
async fn phases_check_revision_non_negative() {
    let Some(mut f) = ParityFixture::open("ph_rev").await else {
        return;
    };
    f.seed_run_stack().await;
    f.seed_phase("policy-a", "run-a", "p1", 1).await;
    f.refuse_both("UPDATE {s}charter_phases SET revision = -1 WHERE phase_id = 'p1'")
        .await;
    f.cleanup().await;
}

#[tokio::test]
async fn phases_check_created_at_us_non_negative() {
    let Some(mut f) = ParityFixture::open("ph_cts").await else {
        return;
    };
    f.seed_run_stack().await;
    f.seed_phase("policy-a", "run-a", "p1", 1).await;
    f.refuse_both(
        "INSERT INTO {s}charter_phases (policy_domain, run_id, phase_id, namespace, ordinal, state, assignee_kind, assignee, round, created_at_us, updated_at_us) VALUES ('policy-a', 'run-a', 'p2', 'test', 2, 'dormant', 'role', 'rev', 0, -1, 10)",
    )
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn phases_check_updated_at_us_ge_created_at_us() {
    let Some(mut f) = ParityFixture::open("ph_uts").await else {
        return;
    };
    f.seed_run_stack().await;
    f.seed_phase("policy-a", "run-a", "p1", 1).await;
    f.refuse_both(
        "INSERT INTO {s}charter_phases (policy_domain, run_id, phase_id, namespace, ordinal, state, assignee_kind, assignee, round, created_at_us, updated_at_us) VALUES ('policy-a', 'run-a', 'p2', 'test', 2, 'dormant', 'role', 'rev', 0, 10, 9)",
    )
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn phases_primary_key_and_unique_ordinal() {
    let Some(mut f) = ParityFixture::open("ph_uniq").await else {
        return;
    };
    f.seed_run_stack().await;
    f.seed_phase("policy-a", "run-a", "p1", 1).await;
    // Duplicate PK (policy_domain, run_id, phase_id)
    f.refuse_both(
        "INSERT INTO {s}charter_phases (policy_domain, run_id, phase_id, namespace, ordinal, state, assignee_kind, assignee, round, created_at_us, updated_at_us) VALUES ('policy-a', 'run-a', 'p1', 'test', 2, 'dormant', 'role', 'rev', 0, 10, 10)",
    )
    .await;
    // Duplicate UNIQUE (policy_domain, run_id, ordinal)
    f.refuse_both(
        "INSERT INTO {s}charter_phases (policy_domain, run_id, phase_id, namespace, ordinal, state, assignee_kind, assignee, round, created_at_us, updated_at_us) VALUES ('policy-a', 'run-a', 'p2', 'test', 1, 'dormant', 'role', 'rev', 0, 10, 10)",
    )
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn phases_fk_run_exists() {
    let Some(mut f) = ParityFixture::open("ph_fk_run").await else {
        return;
    };
    f.seed_run_stack().await;
    f.seed_phase("policy-a", "run-a", "p1", 1).await;
    f.refuse_both(
        "INSERT INTO {s}charter_phases (policy_domain, run_id, phase_id, namespace, ordinal, state, assignee_kind, assignee, round, created_at_us, updated_at_us) VALUES ('policy-b', 'run-a', 'p1', 'test', 1, 'dormant', 'role', 'rev', 0, 10, 10)",
    )
    .await;
    f.cleanup().await;
}

// =============================================================================
// 6. charter_evidence invariants
// =============================================================================

#[tokio::test]
async fn evidence_check_sequence_positive() {
    let Some(mut f) = ParityFixture::open("ev_seq").await else {
        return;
    };
    f.seed_run_stack().await;
    f.seed_evidence("policy-a", "run-a", 1).await;
    f.refuse_both(
        "INSERT INTO {s}charter_evidence (policy_domain, run_id, sequence, namespace, kind, producer, source_identity, source_event_id, payload_digest, payload_bytes, received_at_us) VALUES ('policy-a', 'run-a', 0, 'test', 'k', 'p', 's', 'e0', 'd', X'7B7D', 10)",
    )
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn evidence_check_kind_producer_source_and_digest_non_empty() {
    let Some(mut f) = ParityFixture::open("ev_nonemp").await else {
        return;
    };
    f.seed_run_stack().await;
    f.seed_evidence("policy-a", "run-a", 1).await;
    for (kind, producer, src_id, evt_id, dig) in [
        ("", "p", "s", "e2", "d"),
        ("k", "", "s", "e3", "d"),
        ("k", "p", "", "e4", "d"),
        ("k", "p", "s", "", "d"),
        ("k", "p", "s", "e5", ""),
    ] {
        f.refuse_both(&format!(
            "INSERT INTO {{s}}charter_evidence (policy_domain, run_id, sequence, namespace, kind, producer, source_identity, source_event_id, payload_digest, payload_bytes, received_at_us) VALUES ('policy-a', 'run-a', 2, 'test', '{kind}', '{producer}', '{src_id}', '{evt_id}', '{dig}', X'7B7D', 10)"
        ))
        .await;
    }
    f.cleanup().await;
}

#[tokio::test]
async fn evidence_check_completeness_vocabulary() {
    let Some(mut f) = ParityFixture::open("ev_comp").await else {
        return;
    };
    f.seed_run_stack().await;
    f.accept_both(
        "INSERT INTO {s}charter_evidence (policy_domain, run_id, sequence, namespace, kind, producer, source_identity, source_event_id, completeness, payload_digest, payload_bytes, received_at_us) VALUES ('policy-a', 'run-a', 1, 'test', 'k', 'p', 's', 'e1', NULL, 'd', X'7B7D', 10)",
    )
    .await;
    f.refuse_both(
        "INSERT INTO {s}charter_evidence (policy_domain, run_id, sequence, namespace, kind, producer, source_identity, source_event_id, completeness, payload_digest, payload_bytes, received_at_us) VALUES ('policy-a', 'run-a', 2, 'test', 'k', 'p', 's', 'e2', 'bogus', 'd', X'7B7D', 10)",
    )
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn evidence_check_supersedes_sequence_bounds() {
    let Some(mut f) = ParityFixture::open("ev_sup").await else {
        return;
    };
    f.seed_run_stack().await;
    f.seed_evidence("policy-a", "run-a", 1).await;
    f.refuse_both(
        "INSERT INTO {s}charter_evidence (policy_domain, run_id, sequence, namespace, kind, producer, source_identity, source_event_id, payload_digest, payload_bytes, supersedes_sequence, received_at_us) VALUES ('policy-a', 'run-a', 2, 'test', 'k', 'p', 's', 'e2a', 'd', X'7B7D', 0, 10)",
    )
    .await;
    f.refuse_both(
        "INSERT INTO {s}charter_evidence (policy_domain, run_id, sequence, namespace, kind, producer, source_identity, source_event_id, payload_digest, payload_bytes, supersedes_sequence, received_at_us) VALUES ('policy-a', 'run-a', 2, 'test', 'k', 'p', 's', 'e2b', 'd', X'7B7D', 2, 10)",
    )
    .await;
    f.accept_both(
        "INSERT INTO {s}charter_evidence (policy_domain, run_id, sequence, namespace, kind, producer, source_identity, source_event_id, payload_digest, payload_bytes, supersedes_sequence, received_at_us) VALUES ('policy-a', 'run-a', 2, 'test', 'k', 'p', 's', 'e2c', 'd', X'7B7D', 1, 10)",
    )
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn evidence_check_received_at_us_non_negative() {
    let Some(mut f) = ParityFixture::open("ev_ts").await else {
        return;
    };
    f.seed_run_stack().await;
    f.refuse_both(
        "INSERT INTO {s}charter_evidence (policy_domain, run_id, sequence, namespace, kind, producer, source_identity, source_event_id, payload_digest, payload_bytes, received_at_us) VALUES ('policy-a', 'run-a', 1, 'test', 'k', 'p', 's', 'e1', 'd', X'7B7D', -1)",
    )
    .await;
    f.accept_both(
        "INSERT INTO {s}charter_evidence (policy_domain, run_id, sequence, namespace, kind, producer, source_identity, source_event_id, payload_digest, payload_bytes, received_at_us) VALUES ('policy-a', 'run-a', 1, 'test', 'k', 'p', 's', 'e1', 'd', X'7B7D', 0)",
    )
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn evidence_check_observed_window_pairing_and_order() {
    let Some(mut f) = ParityFixture::open("ev_win").await else {
        return;
    };
    f.seed_run_stack().await;
    // Half-null, negative from, and until < from all refused
    for (from, until) in [("10", "NULL"), ("NULL", "10"), ("-1", "10"), ("10", "9")] {
        f.refuse_both(&format!(
            "INSERT INTO {{s}}charter_evidence (policy_domain, run_id, sequence, namespace, kind, producer, source_identity, source_event_id, observed_from_us, observed_until_us, payload_digest, payload_bytes, received_at_us) VALUES ('policy-a', 'run-a', 1, 'test', 'k', 'p', 's', 'e1', {from}, {until}, 'd', X'7B7D', 10)"
        ))
        .await;
    }
    // Both NULL accepted, valid range accepted
    f.accept_both(
        "INSERT INTO {s}charter_evidence (policy_domain, run_id, sequence, namespace, kind, producer, source_identity, source_event_id, observed_from_us, observed_until_us, payload_digest, payload_bytes, received_at_us) VALUES ('policy-a', 'run-a', 1, 'test', 'k', 'p', 's', 'e1', NULL, NULL, 'd', X'7B7D', 10)",
    )
    .await;
    f.accept_both(
        "INSERT INTO {s}charter_evidence (policy_domain, run_id, sequence, namespace, kind, producer, source_identity, source_event_id, observed_from_us, observed_until_us, payload_digest, payload_bytes, received_at_us) VALUES ('policy-a', 'run-a', 2, 'test', 'k', 'p', 's', 'e2', 5, 10, 'd', X'7B7D', 10)",
    )
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn evidence_primary_key_and_unique_source_event() {
    let Some(mut f) = ParityFixture::open("ev_uniq").await else {
        return;
    };
    f.seed_run_stack().await;
    f.seed_evidence("policy-a", "run-a", 1).await;
    // Duplicate PK (policy_domain, run_id, sequence)
    f.refuse_both(
        "INSERT INTO {s}charter_evidence (policy_domain, run_id, sequence, namespace, kind, producer, source_identity, source_event_id, payload_digest, payload_bytes, received_at_us) VALUES ('policy-a', 'run-a', 1, 'test', 'eval', 'prod-1', 'src-1', 'evt-other', 'pay-x', X'7B7D', 10)",
    )
    .await;
    // Duplicate UNIQUE (policy_domain, run_id, producer, kind, source_identity, source_event_id)
    f.refuse_both(
        "INSERT INTO {s}charter_evidence (policy_domain, run_id, sequence, namespace, kind, producer, source_identity, source_event_id, payload_digest, payload_bytes, received_at_us) VALUES ('policy-a', 'run-a', 2, 'test', 'eval', 'prod-1', 'src-1', 'evt-1', 'pay-2', X'7B7D', 10)",
    )
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn evidence_fk_run_exists() {
    let Some(mut f) = ParityFixture::open("ev_fk_run").await else {
        return;
    };
    f.seed_run_stack().await;
    f.seed_evidence("policy-a", "run-a", 1).await;
    f.refuse_both(
        "INSERT INTO {s}charter_evidence (policy_domain, run_id, sequence, namespace, kind, producer, source_identity, source_event_id, payload_digest, payload_bytes, received_at_us) VALUES ('policy-a', 'missing-run', 1, 'test', 'eval', 'prod-1', 'src-1', 'evt-1', 'pay-1', X'7B7D', 10)",
    )
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn evidence_trigger_dense_sequence_and_concurrent_writers() {
    let Some(mut f) = ParityFixture::open("ev_dense").await else {
        return;
    };
    f.seed_run_stack().await;

    // Gap at start refused
    f.refuse_both(
        "INSERT INTO {s}charter_evidence (policy_domain, run_id, sequence, namespace, kind, producer, source_identity, source_event_id, payload_digest, payload_bytes, received_at_us) VALUES ('policy-a', 'run-a', 2, 'test', 'eval', 'prod-1', 'src-1', 'evt-2', 'pay-2', X'7B7D', 10)",
    )
    .await;
    // Sequence 1 accepted
    f.seed_evidence("policy-a", "run-a", 1).await;
    // Gap after 1 refused
    f.refuse_both(
        "INSERT INTO {s}charter_evidence (policy_domain, run_id, sequence, namespace, kind, producer, source_identity, source_event_id, payload_digest, payload_bytes, received_at_us) VALUES ('policy-a', 'run-a', 3, 'test', 'eval', 'prod-1', 'src-1', 'evt-3', 'pay-3', X'7B7D', 10)",
    )
    .await;
    // Sequence 2 accepted
    f.seed_evidence("policy-a", "run-a", 2).await;

    // Concurrent Postgres writers targeting sequence 3 serialize via the parent run row lock:
    // exactly one commits and the other is refused.
    let store_a = PostgresStore::open(&f.url, &f.schema, OpenMode::ReadWrite)
        .await
        .expect("writer A");
    let store_b = PostgresStore::open(&f.url, &f.schema, OpenMode::ReadWrite)
        .await
        .expect("writer B");
    let sql_a = render_for_postgres(
        "INSERT INTO {s}charter_evidence (policy_domain, run_id, sequence, namespace, kind, producer, source_identity, source_event_id, payload_digest, payload_bytes, received_at_us) VALUES ('policy-a', 'run-a', 3, 'test', 'eval', 'prod-a', 'src-1', 'evt-3a', 'pay-3a', X'7B7D', 10)",
        &f.schema,
    );
    let sql_b = render_for_postgres(
        "INSERT INTO {s}charter_evidence (policy_domain, run_id, sequence, namespace, kind, producer, source_identity, source_event_id, payload_digest, payload_bytes, received_at_us) VALUES ('policy-a', 'run-a', 3, 'test', 'eval', 'prod-b', 'src-1', 'evt-3b', 'pay-3b', X'7B7D', 10)",
        &f.schema,
    );
    let run_one = |mut store: PostgresStore, sql: String| async move {
        let tx = store
            .write_transaction("concurrent_ev")
            .await
            .map_err(|e| e.to_string())?;
        let res = tx.batch_execute(&sql).await;
        match res {
            Ok(()) => tx.commit().await.map_err(|e| e.to_string()),
            Err(err) => Err(err.to_string()),
        }
    };
    let (res_a, res_b) = tokio::join!(run_one(store_a, sql_a), run_one(store_b, sql_b));
    assert_eq!(
        usize::from(res_a.is_ok()) + usize::from(res_b.is_ok()),
        1,
        "exactly one concurrent append of sequence 3 must win: a={res_a:?}, b={res_b:?}"
    );

    f.cleanup().await;
}

#[tokio::test]
async fn evidence_trigger_immutable_update_and_delete() {
    let Some(mut f) = ParityFixture::open("ev_imm").await else {
        return;
    };
    f.seed_run_stack().await;
    f.seed_evidence("policy-a", "run-a", 1).await;
    f.refuse_both("UPDATE {s}charter_evidence SET payload_bytes = X'00' WHERE sequence = 1")
        .await;
    f.refuse_both("DELETE FROM {s}charter_evidence WHERE sequence = 1")
        .await;
    f.cleanup().await;
}

// =============================================================================
// 7. charter_attempts invariants
// =============================================================================

#[tokio::test]
async fn attempts_check_attempt_id_descriptor_executor_non_empty() {
    let Some(mut f) = ParityFixture::open("att_nonemp").await else {
        return;
    };
    f.seed_attempt_stack().await;
    for (aid, dig, exec) in [("", "d", "e"), ("a2", "", "e"), ("a3", "d", "")] {
        f.refuse_both(&format!(
            "INSERT INTO {{s}}charter_attempts (policy_domain, attempt_id, namespace, subject_id, run_id, phase_id, state, descriptor_digest, descriptor_bytes, evaluation_sequence, executor, deadline_at_us, created_at_us) VALUES ('policy-a', '{aid}', 'test', 'subject-a', 'run-a', 'validate', 'claimed', '{dig}', X'7B7D', 1, '{exec}', 100, 10)"
        ))
        .await;
    }
    f.accept_both(
        "INSERT INTO {s}charter_attempts (policy_domain, attempt_id, namespace, subject_id, run_id, phase_id, state, descriptor_digest, descriptor_bytes, evaluation_sequence, executor, deadline_at_us, created_at_us) VALUES ('policy-a', 'a1', 'test', 'subject-a', 'run-a', 'validate', 'claimed', 'd', X'7B7D', 1, 'e', 100, 10)",
    )
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn attempts_check_state_vocabulary() {
    let Some(mut f) = ParityFixture::open("att_state").await else {
        return;
    };
    f.seed_attempt_stack().await;
    f.refuse_both(
        "INSERT INTO {s}charter_attempts (policy_domain, attempt_id, namespace, subject_id, run_id, phase_id, state, descriptor_digest, descriptor_bytes, evaluation_sequence, executor, deadline_at_us, created_at_us) VALUES ('policy-a', 'a1', 'test', 'subject-a', 'run-a', 'validate', 'bogus', 'd', X'7B7D', 1, 'e', 100, 10)",
    )
    .await;
    f.accept_both(
        "INSERT INTO {s}charter_attempts (policy_domain, attempt_id, namespace, subject_id, run_id, phase_id, state, descriptor_digest, descriptor_bytes, evaluation_sequence, executor, deadline_at_us, created_at_us) VALUES ('policy-a', 'a1', 'test', 'subject-a', 'run-a', 'validate', 'dispatching', 'd', X'7B7D', 1, 'e', 100, 10)",
    )
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn attempts_check_deadline_revision_created_non_negative() {
    let Some(mut f) = ParityFixture::open("att_nums").await else {
        return;
    };
    f.seed_attempt_stack().await;
    for (deadline, rev, created) in [(-1, 0, 10), (100, -1, 10), (100, 0, -1)] {
        f.refuse_both(&format!(
            "INSERT INTO {{s}}charter_attempts (policy_domain, attempt_id, namespace, subject_id, run_id, phase_id, state, descriptor_digest, descriptor_bytes, evaluation_sequence, executor, deadline_at_us, revision, created_at_us) VALUES ('policy-a', 'a-bad', 'test', 'subject-a', 'run-a', 'validate', 'claimed', 'd', X'7B7D', 1, 'e', {deadline}, {rev}, {created})"
        ))
        .await;
    }
    f.accept_both(
        "INSERT INTO {s}charter_attempts (policy_domain, attempt_id, namespace, subject_id, run_id, phase_id, state, descriptor_digest, descriptor_bytes, evaluation_sequence, executor, deadline_at_us, revision, created_at_us) VALUES ('policy-a', 'a-ok', 'test', 'subject-a', 'run-a', 'validate', 'claimed', 'd', X'7B7D', 1, 'e', 0, 0, 0)",
    )
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn attempts_check_resolved_fields_consistency() {
    let Some(mut f) = ParityFixture::open("att_res").await else {
        return;
    };
    f.seed_attempt_stack().await;
    // Resolved missing outcome_bytes, missing resolved_at_us, or resolved_at_us < created_at_us
    for (state, outcome, resolved_at) in [
        ("resolved", "NULL", "20"),
        ("resolved", "X'7B7D'", "NULL"),
        ("resolved", "X'7B7D'", "9"),
        ("claimed", "X'7B7D'", "NULL"),
        ("claimed", "NULL", "20"),
    ] {
        f.refuse_both(&format!(
            "INSERT INTO {{s}}charter_attempts (policy_domain, attempt_id, namespace, subject_id, run_id, phase_id, state, descriptor_digest, descriptor_bytes, evaluation_sequence, executor, deadline_at_us, outcome_bytes, created_at_us, resolved_at_us) VALUES ('policy-a', 'a-bad', 'test', 'subject-a', 'run-a', 'validate', '{state}', 'd', X'7B7D', 1, 'e', 100, {outcome}, 10, {resolved_at})"
        ))
        .await;
    }
    // Valid resolved attempt
    f.accept_both(
        "INSERT INTO {s}charter_attempts (policy_domain, attempt_id, namespace, subject_id, run_id, phase_id, state, descriptor_digest, descriptor_bytes, evaluation_sequence, executor, deadline_at_us, outcome_bytes, created_at_us, resolved_at_us) VALUES ('policy-a', 'a-ok', 'test', 'subject-a', 'run-a', 'validate', 'resolved', 'd', X'7B7D', 1, 'e', 100, X'7B7D', 10, 10)",
    )
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn attempts_primary_key_and_unique_attempt_id() {
    let Some(mut f) = ParityFixture::open("att_uniq").await else {
        return;
    };
    f.seed_attempt_stack().await;
    f.seed_definition("policy-b", "merge", 1).await;
    f.seed_run("policy-b", "run-b", "key-b", "subject-a", "merge", 1)
        .await;
    f.seed_phase("policy-b", "run-b", "validate", 1).await;
    f.seed_evidence("policy-b", "run-b", 1).await;

    f.accept_both(
        "INSERT INTO {s}charter_attempts (policy_domain, attempt_id, namespace, subject_id, run_id, phase_id, state, descriptor_digest, descriptor_bytes, evaluation_sequence, executor, deadline_at_us, outcome_bytes, created_at_us, resolved_at_us) VALUES ('policy-a', 'att-1', 'test', 'subject-a', 'run-a', 'validate', 'resolved', 'd', X'7B7D', 1, 'e', 100, X'7B7D', 10, 10)",
    )
    .await;
    // Same attempt_id in another policy_domain refused by UNIQUE (attempt_id)
    f.refuse_both(
        "INSERT INTO {s}charter_attempts (policy_domain, attempt_id, namespace, subject_id, run_id, phase_id, state, descriptor_digest, descriptor_bytes, evaluation_sequence, executor, deadline_at_us, outcome_bytes, created_at_us, resolved_at_us) VALUES ('policy-b', 'att-1', 'test', 'subject-a', 'run-b', 'validate', 'resolved', 'd', X'7B7D', 1, 'e', 100, X'7B7D', 10, 10)",
    )
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn attempts_unique_one_unresolved_per_subject() {
    let Some(mut f) = ParityFixture::open("att_slot").await else {
        return;
    };
    f.seed_attempt_stack().await;
    f.seed_definition("policy-b", "merge", 1).await;
    f.seed_run("policy-b", "run-b", "key-b", "subject-a", "merge", 1)
        .await;
    f.seed_phase("policy-b", "run-b", "validate", 1).await;
    f.seed_evidence("policy-b", "run-b", 1).await;

    // One unresolved attempt + one resolved attempt on the same subject accepted
    f.accept_both(
        "INSERT INTO {s}charter_attempts (policy_domain, attempt_id, namespace, subject_id, run_id, phase_id, state, descriptor_digest, descriptor_bytes, evaluation_sequence, executor, deadline_at_us, created_at_us) VALUES ('policy-a', 'att-open', 'test', 'subject-a', 'run-a', 'validate', 'uncertain', 'd', X'7B7D', 1, 'e', 100, 10)",
    )
    .await;
    f.accept_both(
        "INSERT INTO {s}charter_attempts (policy_domain, attempt_id, namespace, subject_id, run_id, phase_id, state, descriptor_digest, descriptor_bytes, evaluation_sequence, executor, deadline_at_us, outcome_bytes, created_at_us, resolved_at_us) VALUES ('policy-a', 'att-done', 'test', 'subject-a', 'run-a', 'validate', 'resolved', 'd', X'7B7D', 1, 'e', 100, X'7B7D', 10, 10)",
    )
    .await;
    // Second unresolved attempt on the same subject (even in another policy_domain) refused
    f.refuse_both(
        "INSERT INTO {s}charter_attempts (policy_domain, attempt_id, namespace, subject_id, run_id, phase_id, state, descriptor_digest, descriptor_bytes, evaluation_sequence, executor, deadline_at_us, created_at_us) VALUES ('policy-b', 'att-open-2', 'test', 'subject-a', 'run-b', 'validate', 'claimed', 'd', X'7B7D', 1, 'e', 100, 10)",
    )
    .await;
    // Reopening a resolved attempt while another is unresolved is refused
    f.refuse_both(
        "UPDATE {s}charter_attempts SET state = 'claimed', outcome_bytes = NULL, resolved_at_us = NULL WHERE attempt_id = 'att-done'",
    )
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn attempts_fk_run_phase_and_evidence() {
    let Some(mut f) = ParityFixture::open("att_fks").await else {
        return;
    };
    f.seed_attempt_stack().await;
    f.seed_subject("policy-a", "subject-b", "pull_request", "pr-2")
        .await;

    // Wrong subject for run
    f.refuse_both(
        "INSERT INTO {s}charter_attempts (policy_domain, attempt_id, namespace, subject_id, run_id, phase_id, state, descriptor_digest, descriptor_bytes, evaluation_sequence, executor, deadline_at_us, created_at_us) VALUES ('policy-a', 'a1', 'test', 'subject-b', 'run-a', 'validate', 'claimed', 'd', X'7B7D', 1, 'e', 100, 10)",
    )
    .await;
    // Missing phase
    f.refuse_both(
        "INSERT INTO {s}charter_attempts (policy_domain, attempt_id, namespace, subject_id, run_id, phase_id, state, descriptor_digest, descriptor_bytes, evaluation_sequence, executor, deadline_at_us, created_at_us) VALUES ('policy-a', 'a2', 'test', 'subject-a', 'run-a', 'missing', 'claimed', 'd', X'7B7D', 1, 'e', 100, 10)",
    )
    .await;
    // Missing evidence sequence
    f.refuse_both(
        "INSERT INTO {s}charter_attempts (policy_domain, attempt_id, namespace, subject_id, run_id, phase_id, state, descriptor_digest, descriptor_bytes, evaluation_sequence, executor, deadline_at_us, created_at_us) VALUES ('policy-a', 'a3', 'test', 'subject-a', 'run-a', 'validate', 'claimed', 'd', X'7B7D', 99, 'e', 100, 10)",
    )
    .await;
    // All three valid
    f.accept_both(
        "INSERT INTO {s}charter_attempts (policy_domain, attempt_id, namespace, subject_id, run_id, phase_id, state, descriptor_digest, descriptor_bytes, evaluation_sequence, executor, deadline_at_us, created_at_us) VALUES ('policy-a', 'a-ok', 'test', 'subject-a', 'run-a', 'validate', 'claimed', 'd', X'7B7D', 1, 'e', 100, 10)",
    )
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn attempts_trigger_pins_immutable_and_no_delete() {
    let Some(mut f) = ParityFixture::open("att_imm").await else {
        return;
    };
    f.seed_attempt_stack().await;
    f.accept_both(
        "INSERT INTO {s}charter_attempts (policy_domain, attempt_id, namespace, subject_id, run_id, phase_id, state, descriptor_digest, descriptor_bytes, evaluation_sequence, executor, deadline_at_us, created_at_us) VALUES ('policy-a', 'att-a', 'test', 'subject-a', 'run-a', 'validate', 'claimed', 'd', X'7B7D', 1, 'e', 100, 10)",
    )
    .await;

    // Mutable resolution update accepted
    f.accept_both(
        "UPDATE {s}charter_attempts SET state = 'resolved', git_receipt_reference = 'rcpt-1', outcome_bytes = X'7B7D', revision = 1, resolved_at_us = 20 WHERE attempt_id = 'att-a'",
    )
    .await;
    // Immutable pinned columns and DELETE refused
    for stmt in [
        "UPDATE {s}charter_attempts SET policy_domain = 'policy-b' WHERE attempt_id = 'att-a'",
        "UPDATE {s}charter_attempts SET attempt_id = 'att-z' WHERE attempt_id = 'att-a'",
        "UPDATE {s}charter_attempts SET namespace = 'other' WHERE attempt_id = 'att-a'",
        "UPDATE {s}charter_attempts SET subject_id = 'subject-z' WHERE attempt_id = 'att-a'",
        "UPDATE {s}charter_attempts SET run_id = 'run-z' WHERE attempt_id = 'att-a'",
        "UPDATE {s}charter_attempts SET phase_id = 'phase-z' WHERE attempt_id = 'att-a'",
        "UPDATE {s}charter_attempts SET descriptor_digest = 'other' WHERE attempt_id = 'att-a'",
        "UPDATE {s}charter_attempts SET descriptor_bytes = X'00' WHERE attempt_id = 'att-a'",
        "UPDATE {s}charter_attempts SET evaluation_sequence = 2 WHERE attempt_id = 'att-a'",
        "UPDATE {s}charter_attempts SET grant_consumption_reference = 'g1' WHERE attempt_id = 'att-a'",
        "UPDATE {s}charter_attempts SET executor = 'other' WHERE attempt_id = 'att-a'",
        "UPDATE {s}charter_attempts SET deadline_at_us = 200 WHERE attempt_id = 'att-a'",
        "UPDATE {s}charter_attempts SET created_at_us = 11 WHERE attempt_id = 'att-a'",
        "DELETE FROM {s}charter_attempts WHERE attempt_id = 'att-a'",
    ] {
        f.refuse_both(stmt).await;
    }
    f.cleanup().await;
}

// =============================================================================
// 8. charter_commands invariants
// =============================================================================

#[tokio::test]
async fn commands_check_non_empty_text_and_created_at_us() {
    let Some(mut f) = ParityFixture::open("cmd_chk").await else {
        return;
    };
    for (dom, caller, req, verb, dig, disp, ts) in [
        ("", "c", "r1", "v", "d", "ok", 0),
        ("p", "", "r2", "v", "d", "ok", 0),
        ("p", "c", "", "v", "d", "ok", 0),
        ("p", "c", "r3", "", "d", "ok", 0),
        ("p", "c", "r4", "v", "", "ok", 0),
        ("p", "c", "r5", "v", "d", "", 0),
        ("p", "c", "r6", "v", "d", "ok", -1),
    ] {
        f.refuse_both(&format!(
            "INSERT INTO {{s}}charter_commands (policy_domain, caller, request_id, namespace, verb, request_digest, disposition, result_bytes, created_at_us) VALUES ('{dom}', '{caller}', '{req}', 'ns', '{verb}', '{dig}', '{disp}', X'7B7D', {ts})"
        ))
        .await;
    }
    f.accept_both(
        "INSERT INTO {s}charter_commands (policy_domain, caller, request_id, namespace, verb, request_digest, disposition, result_bytes, created_at_us) VALUES ('p', 'c', 'r-ok', 'ns', 'v', 'd', 'ok', X'7B7D', 0)",
    )
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn commands_primary_key_caller_and_request_id() {
    let Some(mut f) = ParityFixture::open("cmd_pk").await else {
        return;
    };
    f.accept_both(
        "INSERT INTO {s}charter_commands (policy_domain, caller, request_id, namespace, verb, request_digest, disposition, result_bytes, created_at_us) VALUES ('policy-a', 'caller-a', 'req-1', 'ns', 'charter.start', 'd1', 'recorded', X'7B7D', 10)",
    )
    .await;
    // Same (caller, request_id) across another domain/verb refused
    f.refuse_both(
        "INSERT INTO {s}charter_commands (policy_domain, caller, request_id, namespace, verb, request_digest, disposition, result_bytes, created_at_us) VALUES ('policy-b', 'caller-a', 'req-1', 'ns', 'charter.observe', 'd2', 'recorded', X'7B7D', 10)",
    )
    .await;
    // Different caller with same request_id accepted
    f.accept_both(
        "INSERT INTO {s}charter_commands (policy_domain, caller, request_id, namespace, verb, request_digest, disposition, result_bytes, created_at_us) VALUES ('policy-a', 'caller-b', 'req-1', 'ns', 'charter.start', 'd1', 'recorded', X'7B7D', 10)",
    )
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn commands_fk_optional_run_exists() {
    let Some(mut f) = ParityFixture::open("cmd_fk").await else {
        return;
    };
    f.seed_run_stack().await;
    f.accept_both(
        "INSERT INTO {s}charter_commands (policy_domain, caller, request_id, namespace, verb, request_digest, disposition, result_bytes, run_id, created_at_us) VALUES ('policy-a', 'caller-a', 'req-null', 'ns', 'v', 'd', 'recorded', X'7B7D', NULL, 10)",
    )
    .await;
    f.accept_both(
        "INSERT INTO {s}charter_commands (policy_domain, caller, request_id, namespace, verb, request_digest, disposition, result_bytes, run_id, created_at_us) VALUES ('policy-a', 'caller-a', 'req-run', 'ns', 'v', 'd', 'recorded', X'7B7D', 'run-a', 10)",
    )
    .await;
    f.refuse_both(
        "INSERT INTO {s}charter_commands (policy_domain, caller, request_id, namespace, verb, request_digest, disposition, result_bytes, run_id, created_at_us) VALUES ('policy-a', 'caller-a', 'req-bad', 'ns', 'v', 'd', 'recorded', X'7B7D', 'missing', 10)",
    )
    .await;
    f.refuse_both(
        "INSERT INTO {s}charter_commands (policy_domain, caller, request_id, namespace, verb, request_digest, disposition, result_bytes, run_id, created_at_us) VALUES ('policy-b', 'caller-a', 'req-dom', 'ns', 'v', 'd', 'recorded', X'7B7D', 'run-a', 10)",
    )
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn commands_trigger_immutable_update_and_delete() {
    let Some(mut f) = ParityFixture::open("cmd_imm").await else {
        return;
    };
    f.accept_both(
        "INSERT INTO {s}charter_commands (policy_domain, caller, request_id, namespace, verb, request_digest, disposition, result_bytes, created_at_us) VALUES ('policy-a', 'caller-a', 'req-1', 'ns', 'v', 'd', 'recorded', X'7B7D', 10)",
    )
    .await;
    f.refuse_both(
        "UPDATE {s}charter_commands SET request_digest = 'other' WHERE request_id = 'req-1'",
    )
    .await;
    f.refuse_both("DELETE FROM {s}charter_commands WHERE request_id = 'req-1'")
        .await;
    f.cleanup().await;
}

// =============================================================================
// 9. charter_vocabularies invariants
// =============================================================================

#[tokio::test]
async fn vocabularies_check_fields_and_primary_key() {
    let Some(mut f) = ParityFixture::open("voc_chk").await else {
        return;
    };
    for (dom, name, ver, dig, ts) in [
        ("", "v", 1, "d", 0),
        ("p", "", 1, "d", 0),
        ("p", "v", 0, "d", 0),
        ("p", "v", 1, "", 0),
        ("p", "v", 1, "d", -1),
    ] {
        f.refuse_both(&format!(
            "INSERT INTO {{s}}charter_vocabularies (policy_domain, name, version, namespace, source_digest, source_bytes, created_at_us) VALUES ('{dom}', '{name}', {ver}, 'ns', '{dig}', X'7B7D', {ts})"
        ))
        .await;
    }
    f.accept_both(
        "INSERT INTO {s}charter_vocabularies (policy_domain, name, version, namespace, source_digest, source_bytes, created_at_us) VALUES ('p', 'v', 1, 'ns', 'd', X'7B7D', 0)",
    )
    .await;
    // Duplicate PK
    f.refuse_both(
        "INSERT INTO {s}charter_vocabularies (policy_domain, name, version, namespace, source_digest, source_bytes, created_at_us) VALUES ('p', 'v', 1, 'ns', 'd2', X'7B7D', 0)",
    )
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn vocabularies_trigger_immutable_update_and_delete() {
    let Some(mut f) = ParityFixture::open("voc_imm").await else {
        return;
    };
    f.accept_both(
        "INSERT INTO {s}charter_vocabularies (policy_domain, name, version, namespace, source_digest, source_bytes, created_at_us) VALUES ('p', 'v', 1, 'ns', 'd', X'7B7D', 0)",
    )
    .await;
    f.refuse_both("UPDATE {s}charter_vocabularies SET source_digest = 'other' WHERE name = 'v'")
        .await;
    f.refuse_both("DELETE FROM {s}charter_vocabularies WHERE name = 'v'")
        .await;
    f.cleanup().await;
}

// =============================================================================
// 10. charter_waiting_changes & charter_waiting_snapshot invariants
// =============================================================================

#[tokio::test]
async fn waiting_changes_check_revision_non_negative_and_fk_run() {
    let Some(mut f) = ParityFixture::open("wait_chk").await else {
        return;
    };
    f.seed_run_stack().await;
    f.accept_both(
        "INSERT INTO {s}charter_waiting_changes (policy_domain, namespace, run_id, revision, view_bytes) VALUES ('policy-a', 'test', 'run-a', 0, '{}')",
    )
    .await;
    // Negative revision refused
    f.refuse_both(
        "INSERT INTO {s}charter_waiting_changes (policy_domain, namespace, run_id, revision, view_bytes) VALUES ('policy-a', 'test', 'run-a', -1, '{}')",
    )
    .await;
    // Missing run FK refused
    f.refuse_both(
        "INSERT INTO {s}charter_waiting_changes (policy_domain, namespace, run_id, revision, view_bytes) VALUES ('policy-a', 'test', 'missing', 0, '{}')",
    )
    .await;
    f.cleanup().await;
}

#[tokio::test]
async fn waiting_changes_triggers_and_snapshot_json_match_sqlite() {
    let Some(mut f) = ParityFixture::open("wait_snap").await else {
        return;
    };
    f.seed_run_stack().await;
    f.seed_phase("policy-a", "run-a", "validate", 1).await;

    // 1. Run update setting current_phase_id triggers a snapshot with waiting_on = NULL
    f.accept_both(
        "UPDATE {s}charter_runs SET current_phase_id = 'validate', revision = 1, updated_at_us = 20 WHERE policy_domain = 'policy-a' AND run_id = 'run-a'",
    )
    .await;

    // 2. Phase update setting waiting_on with blocked requires triggers a snapshot with failing_gate_ids
    f.accept_both(
        r#"UPDATE {s}charter_phases SET state = 'waiting_gate', round = 1, waiting_on = '{"blocked":[{"require":"ci.green"},{"action":"merge"},{"require":"review.ok"}]}', revision = 1, updated_at_us = 30 WHERE policy_domain = 'policy-a' AND run_id = 'run-a' AND phase_id = 'validate'"#,
    )
    .await;

    // 3. Non-triggering update (updated_at_us only) must not append a change row
    f.accept_both(
        "UPDATE {s}charter_runs SET updated_at_us = 40 WHERE policy_domain = 'policy-a' AND run_id = 'run-a'",
    )
    .await;

    // 4. Terminal run update triggers a snapshot with terminal_outcome in state and evaluation.status
    f.accept_both(
        "UPDATE {s}charter_runs SET state = 'failed', terminal_outcome = 'terminated', revision = 2, updated_at_us = 50 WHERE policy_domain = 'policy-a' AND run_id = 'run-a'",
    )
    .await;

    let sqlite_views: Vec<Value> = {
        let mut reader = f.sqlite.sql().reader().await.expect("sqlite reader");
        reader
            .query_all(SqlStatement::new(
                "SELECT view_bytes FROM charter_waiting_changes ORDER BY commit_order",
                vec![],
            ))
            .await
            .expect("sqlite waiting changes")
            .into_iter()
            .map(|row| serde_json::from_str(row.text("view_bytes").unwrap()).expect("valid json"))
            .collect()
    };

    let pg_views: Vec<Value> = {
        let tx = f.pg.read_transaction().await.expect("pg read tx");
        let rows = tx
            .query_typed(
                &format!(
                    "SELECT view_bytes FROM \"{}\".charter_waiting_changes ORDER BY commit_order",
                    f.schema
                ),
                &[],
            )
            .await
            .expect("pg waiting changes");
        let views = rows
            .into_iter()
            .map(|row| {
                let text: String = row.get(0);
                serde_json::from_str(&text).expect("valid json")
            })
            .collect();
        tx.commit().await.expect("commit");
        views
    };

    assert_eq!(sqlite_views.len(), 3, "expected 3 change rows");
    assert_eq!(pg_views, sqlite_views, "snapshot JSON views must match");
    assert_eq!(
        pg_views[1]["evaluation"]["failing_gate_ids"],
        serde_json::json!(["ci.green", "review.ok"])
    );
    assert_eq!(pg_views[2]["state"], "terminated");
    assert_eq!(pg_views[2]["evaluation"]["status"], "terminated");

    f.cleanup().await;
}

// =============================================================================
// 11. BEFORE TRUNCATE guards on immutable and append-only tables
// =============================================================================

async fn open_pg_charter(label: &str) -> Option<(PostgresStore, String)> {
    let url = live_url()?;
    let schema = fresh_schema(label);
    let mut store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open Postgres store");
    store
        .apply_pack_migrations(CharterPack::NAME, charter_postgres_migrations())
        .await
        .expect("apply charter Postgres migrations");
    Some((store, schema))
}

async fn pg_exec(store: &mut PostgresStore, schema: &str, template: &str) -> Result<(), String> {
    let sql = render_for_postgres(template, schema);
    let tx = store
        .write_transaction("charter_pg_exec")
        .await
        .map_err(|e| e.to_string())?;
    tx.batch_execute(&sql).await.map_err(|e| {
        e.as_db_error()
            .map(|db| db.message().to_owned())
            .unwrap_or_else(|| e.to_string())
    })?;
    tx.commit().await.map_err(|e| {
        e.as_db_error()
            .map(|db| db.message().to_owned())
            .unwrap_or_else(|| e.to_string())
    })
}

async fn pg_row_count(store: &mut PostgresStore, schema: &str, table: &str) -> i64 {
    let tx = store.read_transaction().await.expect("pg read tx");
    let rows = tx
        .query_typed(
            &format!("SELECT pg_catalog.count(*) FROM \"{schema}\".{table}"),
            &[],
        )
        .await
        .expect("count rows");
    let total: i64 = rows[0].get(0);
    tx.commit().await.expect("commit");
    total
}

async fn assert_truncate_refused_and_rows_preserved(
    store: &mut PostgresStore,
    schema: &str,
    table: &str,
    cascade: bool,
    expected_message: &str,
) {
    let before = pg_row_count(store, schema, table).await;
    assert!(
        before > 0,
        "expected seeded rows in {table} before TRUNCATE"
    );

    let stmt = if cascade {
        format!("TRUNCATE {{s}}{table} CASCADE")
    } else {
        format!("TRUNCATE {{s}}{table}")
    };
    let err = pg_exec(store, schema, &stmt)
        .await
        .expect_err(&format!("TRUNCATE on {table} must be refused"));
    assert_eq!(
        err, expected_message,
        "unexpected TRUNCATE error on {table}"
    );

    let after = pg_row_count(store, schema, table).await;
    assert_eq!(
        after, before,
        "rows in {table} must remain after refused TRUNCATE"
    );
}

async fn pg_seed_run_stack(store: &mut PostgresStore, schema: &str) {
    pg_exec(
        store,
        schema,
        "INSERT INTO {s}charter_definitions \
         (policy_domain, charter_id, version, namespace, schema_version, template_id, \
          definition_digest, definition_bytes, gate_registry_digest, action_contract_version, created_at_us) \
         VALUES ('policy-a', 'merge', 1, 'test', 1, 'tmpl/1', 'merge-1', X'7B7D', 'reg-1', 'act/1', 10)",
    )
    .await
    .expect("seed definition");
    pg_exec(
        store,
        schema,
        "INSERT INTO {s}charter_subjects \
         (policy_domain, subject_id, namespace, subject_kind, subject_ref, \
          candidate_digest, candidate_bytes, created_at_us, updated_at_us) \
         VALUES ('policy-a', 'subject-a', 'test', 'pull_request', 'pr-1', 'cand-1', X'7B7D', 10, 10)",
    )
    .await
    .expect("seed subject");
    pg_exec(
        store,
        schema,
        "INSERT INTO {s}charter_runs \
         (policy_domain, run_id, namespace, run_key, subject_id, subject_epoch, \
          charter_id, definition_version, definition_digest, candidate_digest, \
          candidate_bytes, state, created_at_us, updated_at_us) \
         VALUES ('policy-a', 'run-a', 'test', 'key-a', 'subject-a', 0, \
                 'merge', 1, 'merge-1', 'cand-1', X'7B7D', 'open', 10, 10)",
    )
    .await
    .expect("seed run");
}

#[tokio::test]
async fn definitions_trigger_no_truncate() {
    let Some((mut store, schema)) = open_pg_charter("trunc_def").await else {
        return;
    };
    pg_exec(
        &mut store,
        &schema,
        "INSERT INTO {s}charter_definitions \
         (policy_domain, charter_id, version, namespace, schema_version, template_id, \
          definition_digest, definition_bytes, gate_registry_digest, action_contract_version, created_at_us) \
         VALUES ('policy-a', 'merge', 1, 'test', 1, 'tmpl/1', 'merge-1', X'7B7D', 'reg-1', 'act/1', 10)",
    )
    .await
    .expect("seed definition");

    assert_truncate_refused_and_rows_preserved(
        &mut store,
        &schema,
        "charter_definitions",
        true,
        "charter_definitions is immutable and cannot be truncated",
    )
    .await;

    drop_schema(&mut store).await;
}

#[tokio::test]
async fn vocabularies_trigger_no_truncate() {
    let Some((mut store, schema)) = open_pg_charter("trunc_voc").await else {
        return;
    };
    pg_exec(
        &mut store,
        &schema,
        "INSERT INTO {s}charter_vocabularies \
         (policy_domain, name, version, namespace, source_digest, source_bytes, created_at_us) \
         VALUES ('policy-a', 'core', 1, 'test', 'dig-1', X'7B7D', 10)",
    )
    .await
    .expect("seed vocabulary");

    assert_truncate_refused_and_rows_preserved(
        &mut store,
        &schema,
        "charter_vocabularies",
        false,
        "charter_vocabularies is immutable and cannot be truncated",
    )
    .await;

    drop_schema(&mut store).await;
}

#[tokio::test]
async fn subjects_trigger_no_truncate() {
    let Some((mut store, schema)) = open_pg_charter("trunc_sub").await else {
        return;
    };
    pg_exec(
        &mut store,
        &schema,
        "INSERT INTO {s}charter_subjects \
         (policy_domain, subject_id, namespace, subject_kind, subject_ref, \
          candidate_digest, candidate_bytes, created_at_us, updated_at_us) \
         VALUES ('policy-a', 'subject-a', 'test', 'pull_request', 'pr-1', 'cand-1', X'7B7D', 10, 10)",
    )
    .await
    .expect("seed subject");

    assert_truncate_refused_and_rows_preserved(
        &mut store,
        &schema,
        "charter_subjects",
        true,
        "charter_subjects identity is immutable and cannot be truncated",
    )
    .await;

    drop_schema(&mut store).await;
}

#[tokio::test]
async fn runs_trigger_no_truncate() {
    let Some((mut store, schema)) = open_pg_charter("trunc_run").await else {
        return;
    };
    pg_seed_run_stack(&mut store, &schema).await;

    assert_truncate_refused_and_rows_preserved(
        &mut store,
        &schema,
        "charter_runs",
        true,
        "charter_runs identity is immutable and cannot be truncated",
    )
    .await;

    drop_schema(&mut store).await;
}

#[tokio::test]
async fn evidence_trigger_no_truncate() {
    let Some((mut store, schema)) = open_pg_charter("trunc_ev").await else {
        return;
    };
    pg_seed_run_stack(&mut store, &schema).await;
    pg_exec(
        &mut store,
        &schema,
        "INSERT INTO {s}charter_evidence \
         (policy_domain, run_id, sequence, namespace, kind, producer, \
          source_identity, source_event_id, payload_digest, payload_bytes, received_at_us) \
         VALUES ('policy-a', 'run-a', 1, 'test', 'eval', 'prod-1', \
                 'src-1', 'evt-1', 'pay-1', X'7B7D', 10)",
    )
    .await
    .expect("seed evidence");

    assert_truncate_refused_and_rows_preserved(
        &mut store,
        &schema,
        "charter_evidence",
        true,
        "charter_evidence is immutable and cannot be truncated",
    )
    .await;

    drop_schema(&mut store).await;
}

#[tokio::test]
async fn attempts_trigger_no_truncate() {
    let Some((mut store, schema)) = open_pg_charter("trunc_att").await else {
        return;
    };
    pg_seed_run_stack(&mut store, &schema).await;
    pg_exec(
        &mut store,
        &schema,
        "INSERT INTO {s}charter_phases \
         (policy_domain, run_id, phase_id, namespace, ordinal, state, \
          assignee_kind, assignee, round, created_at_us, updated_at_us) \
         VALUES ('policy-a', 'run-a', 'validate', 'test', 1, \
                 'waiting_gate', 'role', 'reviewer', 0, 10, 10)",
    )
    .await
    .expect("seed phase");
    pg_exec(
        &mut store,
        &schema,
        "INSERT INTO {s}charter_evidence \
         (policy_domain, run_id, sequence, namespace, kind, producer, \
          source_identity, source_event_id, payload_digest, payload_bytes, received_at_us) \
         VALUES ('policy-a', 'run-a', 1, 'test', 'eval', 'prod-1', \
                 'src-1', 'evt-1', 'pay-1', X'7B7D', 10)",
    )
    .await
    .expect("seed evidence");
    pg_exec(
        &mut store,
        &schema,
        "INSERT INTO {s}charter_attempts \
         (policy_domain, attempt_id, namespace, subject_id, run_id, phase_id, state, \
          descriptor_digest, descriptor_bytes, evaluation_sequence, executor, deadline_at_us, created_at_us) \
         VALUES ('policy-a', 'att-a', 'test', 'subject-a', 'run-a', 'validate', 'claimed', \
                 'desc-1', X'7B7D', 1, 'exec', 100, 10)",
    )
    .await
    .expect("seed attempt");

    assert_truncate_refused_and_rows_preserved(
        &mut store,
        &schema,
        "charter_attempts",
        true,
        "charter_attempts history is immutable and cannot be truncated",
    )
    .await;

    drop_schema(&mut store).await;
}

#[tokio::test]
async fn commands_trigger_no_truncate() {
    let Some((mut store, schema)) = open_pg_charter("trunc_cmd").await else {
        return;
    };
    pg_exec(
        &mut store,
        &schema,
        "INSERT INTO {s}charter_commands \
         (policy_domain, caller, request_id, namespace, verb, request_digest, \
          disposition, result_bytes, created_at_us) \
         VALUES ('policy-a', 'caller-a', 'req-1', 'test', 'charter.start', 'dig-1', \
                 'recorded', X'7B7D', 10)",
    )
    .await
    .expect("seed command");

    assert_truncate_refused_and_rows_preserved(
        &mut store,
        &schema,
        "charter_commands",
        false,
        "charter_commands receipts are immutable and cannot be truncated",
    )
    .await;

    drop_schema(&mut store).await;
}

// =============================================================================
// 12. Search-path independence for triggers and snapshot view
// =============================================================================

async fn exec_with_search_path(
    store: &mut PostgresStore,
    schema: &str,
    search_path_sql: &str,
    template: &str,
) -> Result<(), String> {
    let sql = render_for_postgres(template, schema);
    let tx = store
        .write_transaction("charter_search_path_test")
        .await
        .map_err(|e| e.to_string())?;
    tx.batch_execute(search_path_sql).await.map_err(|e| {
        e.as_db_error()
            .map(|db| db.message().to_owned())
            .unwrap_or_else(|| e.to_string())
    })?;
    tx.batch_execute(&sql).await.map_err(|e| {
        e.as_db_error()
            .map(|db| db.message().to_owned())
            .unwrap_or_else(|| e.to_string())
    })?;
    tx.commit().await.map_err(|e| {
        e.as_db_error()
            .map(|db| db.message().to_owned())
            .unwrap_or_else(|| e.to_string())
    })
}

#[derive(Debug, PartialEq, Eq)]
struct GuardedPathRun {
    refusals: Vec<(&'static str, String)>,
    waiting_changes: Vec<Value>,
    snapshot_views: Vec<Value>,
}

async fn exercise_guarded_paths_under_search_path(
    label: &str,
    search_path_sql: &str,
) -> Option<GuardedPathRun> {
    let (mut store, schema) = open_pg_charter(label).await?;

    // Accepted writes exercising CHECK constraints, dense evidence sequence, mutable updates,
    // and waiting-change snapshot triggers.
    for stmt in [
        "INSERT INTO {s}charter_definitions \
         (policy_domain, charter_id, version, namespace, schema_version, template_id, \
          definition_digest, definition_bytes, gate_registry_digest, action_contract_version, created_at_us) \
         VALUES ('policy-a', 'merge', 1, 'test', 1, 'tmpl/1', 'merge-1', X'7B7D', 'reg-1', 'act/1', 10)",
        "INSERT INTO {s}charter_vocabularies \
         (policy_domain, name, version, namespace, source_digest, source_bytes, created_at_us) \
         VALUES ('policy-a', 'core', 1, 'test', 'dig-1', X'7B7D', 10)",
        "INSERT INTO {s}charter_subjects \
         (policy_domain, subject_id, namespace, subject_kind, subject_ref, \
          candidate_digest, candidate_bytes, created_at_us, updated_at_us) \
         VALUES ('policy-a', 'subject-a', 'test', 'pull_request', 'pr-1', 'cand-1', X'7B7D', 10, 10)",
        "UPDATE {s}charter_subjects SET revision = 1, updated_at_us = 15 WHERE subject_id = 'subject-a'",
        "INSERT INTO {s}charter_runs \
         (policy_domain, run_id, namespace, run_key, subject_id, subject_epoch, \
          charter_id, definition_version, definition_digest, candidate_digest, \
          candidate_bytes, state, created_at_us, updated_at_us) \
         VALUES ('policy-a', 'run-a', 'test', 'key-a', 'subject-a', 0, \
                 'merge', 1, 'merge-1', 'cand-1', X'7B7D', 'open', 10, 10)",
        "INSERT INTO {s}charter_phases \
         (policy_domain, run_id, phase_id, namespace, ordinal, state, \
          assignee_kind, assignee, round, created_at_us, updated_at_us) \
         VALUES ('policy-a', 'run-a', 'validate', 'test', 1, \
                 'waiting_gate', 'role', 'reviewer', 0, 10, 10)",
        "INSERT INTO {s}charter_evidence \
         (policy_domain, run_id, sequence, namespace, kind, producer, \
          source_identity, source_event_id, payload_digest, payload_bytes, received_at_us) \
         VALUES ('policy-a', 'run-a', 1, 'test', 'eval', 'prod-1', \
                 'src-1', 'evt-1', 'pay-1', X'7B7D', 10)",
        "INSERT INTO {s}charter_evidence \
         (policy_domain, run_id, sequence, namespace, kind, producer, \
          source_identity, source_event_id, payload_digest, payload_bytes, received_at_us) \
         VALUES ('policy-a', 'run-a', 2, 'test', 'eval', 'prod-1', \
                 'src-1', 'evt-2', 'pay-2', X'7B7D', 11)",
        "INSERT INTO {s}charter_attempts \
         (policy_domain, attempt_id, namespace, subject_id, run_id, phase_id, state, \
          descriptor_digest, descriptor_bytes, evaluation_sequence, executor, deadline_at_us, created_at_us) \
         VALUES ('policy-a', 'att-a', 'test', 'subject-a', 'run-a', 'validate', 'claimed', \
                 'desc-1', X'7B7D', 1, 'exec', 100, 10)",
        "UPDATE {s}charter_attempts \
         SET state = 'resolved', outcome_bytes = X'7B7D', revision = 1, resolved_at_us = 20 \
         WHERE attempt_id = 'att-a'",
        "INSERT INTO {s}charter_commands \
         (policy_domain, caller, request_id, namespace, verb, request_digest, \
          disposition, result_bytes, run_id, created_at_us) \
         VALUES ('policy-a', 'caller-a', 'req-1', 'test', 'charter.start', 'dig-1', \
                 'recorded', X'7B7D', 'run-a', 10)",
        "UPDATE {s}charter_runs \
         SET current_phase_id = 'validate', revision = 1, updated_at_us = 20 \
         WHERE policy_domain = 'policy-a' AND run_id = 'run-a'",
        r#"UPDATE {s}charter_phases
           SET round = 1,
               waiting_on = '{"blocked":[{"require":"ci.green"},{"require":"review.ok"}]}',
               revision = 1,
               updated_at_us = 30
           WHERE policy_domain = 'policy-a' AND run_id = 'run-a' AND phase_id = 'validate'"#,
    ] {
        exec_with_search_path(&mut store, &schema, search_path_sql, stmt)
            .await
            .unwrap_or_else(|e| {
                panic!("accepted statement failed under {search_path_sql}: {stmt}\nerror: {e}")
            });
    }

    // Refused writes exercising every immutability, dense-sequence, and TRUNCATE guard.
    let refused_cases: &[(&'static str, &str, &str)] = &[
        (
            "def_update",
            "UPDATE {s}charter_definitions SET definition_bytes = X'00' WHERE charter_id = 'merge'",
            "charter definitions are immutable",
        ),
        (
            "def_delete",
            "DELETE FROM {s}charter_definitions WHERE charter_id = 'merge'",
            "charter definitions are immutable",
        ),
        (
            "def_truncate",
            "TRUNCATE {s}charter_definitions CASCADE",
            "charter_definitions is immutable and cannot be truncated",
        ),
        (
            "voc_update",
            "UPDATE {s}charter_vocabularies SET source_digest = 'other' WHERE name = 'core'",
            "charter vocabularies are immutable",
        ),
        (
            "voc_delete",
            "DELETE FROM {s}charter_vocabularies WHERE name = 'core'",
            "charter vocabularies are immutable",
        ),
        (
            "voc_truncate",
            "TRUNCATE {s}charter_vocabularies",
            "charter_vocabularies is immutable and cannot be truncated",
        ),
        (
            "sub_update",
            "UPDATE {s}charter_subjects SET subject_ref = 'pr-99' WHERE subject_id = 'subject-a'",
            "charter subject identity is immutable",
        ),
        (
            "sub_delete",
            "DELETE FROM {s}charter_subjects WHERE subject_id = 'subject-a'",
            "charter subject identity is immutable",
        ),
        (
            "sub_truncate",
            "TRUNCATE {s}charter_subjects CASCADE",
            "charter_subjects identity is immutable and cannot be truncated",
        ),
        (
            "run_update",
            "UPDATE {s}charter_runs SET charter_id = 'other' WHERE run_id = 'run-a'",
            "charter run pins are immutable",
        ),
        (
            "run_delete",
            "DELETE FROM {s}charter_runs WHERE run_id = 'run-a'",
            "charter run identity is immutable",
        ),
        (
            "run_truncate",
            "TRUNCATE {s}charter_runs CASCADE",
            "charter_runs identity is immutable and cannot be truncated",
        ),
        (
            "ev_gap",
            "INSERT INTO {s}charter_evidence \
             (policy_domain, run_id, sequence, namespace, kind, producer, \
              source_identity, source_event_id, payload_digest, payload_bytes, received_at_us) \
             VALUES ('policy-a', 'run-a', 4, 'test', 'eval', 'prod-1', \
                     'src-1', 'evt-4', 'pay-4', X'7B7D', 12)",
            "charter evidence sequence must be dense",
        ),
        (
            "ev_update",
            "UPDATE {s}charter_evidence SET payload_bytes = X'00' WHERE sequence = 1",
            "charter evidence is immutable",
        ),
        (
            "ev_delete",
            "DELETE FROM {s}charter_evidence WHERE sequence = 1",
            "charter evidence is immutable",
        ),
        (
            "ev_truncate",
            "TRUNCATE {s}charter_evidence CASCADE",
            "charter_evidence is immutable and cannot be truncated",
        ),
        (
            "att_update",
            "UPDATE {s}charter_attempts SET executor = 'other' WHERE attempt_id = 'att-a'",
            "charter attempt pins are immutable",
        ),
        (
            "att_delete",
            "DELETE FROM {s}charter_attempts WHERE attempt_id = 'att-a'",
            "charter attempt history is immutable",
        ),
        (
            "att_truncate",
            "TRUNCATE {s}charter_attempts CASCADE",
            "charter_attempts history is immutable and cannot be truncated",
        ),
        (
            "cmd_update",
            "UPDATE {s}charter_commands SET request_digest = 'other' WHERE request_id = 'req-1'",
            "charter command receipts are immutable",
        ),
        (
            "cmd_delete",
            "DELETE FROM {s}charter_commands WHERE request_id = 'req-1'",
            "charter command receipts are immutable",
        ),
        (
            "cmd_truncate",
            "TRUNCATE {s}charter_commands",
            "charter_commands receipts are immutable and cannot be truncated",
        ),
    ];

    let mut refusals = Vec::with_capacity(refused_cases.len());
    for (case, stmt, expected) in refused_cases {
        let err = exec_with_search_path(&mut store, &schema, search_path_sql, stmt)
            .await
            .expect_err(&format!(
                "expected refusal for {case} under {search_path_sql}"
            ));
        assert_eq!(
            err, *expected,
            "case {case} under {search_path_sql}: unexpected refusal message"
        );
        refusals.push((*case, err));
    }

    // Read waiting changes and query the snapshot view under the same search_path.
    let (waiting_changes, snapshot_views) = {
        let tx = store.read_transaction().await.expect("read tx");
        tx.batch_execute(search_path_sql)
            .await
            .expect("set local search_path in read tx");
        let change_rows = tx
            .query_typed(
                &format!(
                    "SELECT view_bytes FROM \"{schema}\".charter_waiting_changes ORDER BY commit_order"
                ),
                &[],
            )
            .await
            .expect("read waiting changes");
        let waiting_changes = change_rows
            .into_iter()
            .map(|r| {
                let text: String = r.get(0);
                serde_json::from_str(&text).expect("valid waiting change json")
            })
            .collect();
        let snap_rows = tx
            .query_typed(
                &format!(
                    "SELECT view_bytes FROM \"{schema}\".charter_waiting_snapshot ORDER BY run_id"
                ),
                &[],
            )
            .await
            .expect("read waiting snapshot view");
        let snapshot_views = snap_rows
            .into_iter()
            .map(|r| {
                let text: String = r.get(0);
                serde_json::from_str(&text).expect("valid snapshot json")
            })
            .collect();
        tx.commit().await.expect("commit read tx");
        (waiting_changes, snapshot_views)
    };

    drop_schema(&mut store).await;

    Some(GuardedPathRun {
        refusals,
        waiting_changes,
        snapshot_views,
    })
}

#[tokio::test]
async fn guarded_paths_behave_identically_under_pg_catalog_and_empty_search_path() {
    let Some(pg_catalog_run) =
        exercise_guarded_paths_under_search_path("sp_pgcat", "SET LOCAL search_path = pg_catalog")
            .await
    else {
        return;
    };
    let empty_run =
        exercise_guarded_paths_under_search_path("sp_empty", "SET LOCAL search_path = ''")
            .await
            .expect("live Postgres URL remained available");

    assert_eq!(pg_catalog_run.waiting_changes.len(), 2);
    assert_eq!(pg_catalog_run.snapshot_views.len(), 1);
    assert_eq!(
        pg_catalog_run.waiting_changes[1]["evaluation"]["failing_gate_ids"],
        serde_json::json!(["ci.green", "review.ok"])
    );
    assert_eq!(
        pg_catalog_run, empty_run,
        "guarded paths must behave identically under search_path = pg_catalog and search_path = ''"
    );
}
