//! Live Postgres schema parity and constraint tests for the `knowledge` pack.
//!
//! Reads `KHIVE_TEST_POSTGRES_URL` from the environment; when unset, live tests
//! return early unless `KHIVE_TEST_POSTGRES_REQUIRED=1`, which fails every live
//! test so a skipped run cannot pass. Every live test creates a fresh schema
//! with a random suffix and drops it at the end.

#![cfg(feature = "postgres")]

use std::collections::{BTreeMap, BTreeSet};

use khive_db::StorageBackend;
use khive_db_postgres::{OpenMode, PostgresStore, PACK_LEDGER_TABLE};
use khive_pack_knowledge::KnowledgePack;
use khive_storage::{validate_pack_postgres_migrations, PostgresUrl};
use khive_types::{Pack, PackSchemaPlan};
use uuid::Uuid;

/// SQLite virtual tables, FTS5 shadow tables, and ANN index tables tied to
/// knowledge search that intentionally have no Postgres migration counterpart
/// because text and vector search use the Postgres store's own search surface.
const EXCLUDED_SQLITE_VIRTUAL_AND_ANN_TABLES: &[&str] = &[
    "fts_knowledge",
    "fts_knowledge_config",
    "fts_knowledge_data",
    "fts_knowledge_docsize",
    "fts_knowledge_idx",
    "fts_sections",
    "fts_sections_config",
    "fts_sections_data",
    "fts_sections_docsize",
    "fts_sections_idx",
    "retrieval_snapshots",
    "ann_write_log",
    "ann_consumer_watermark",
    "ann_consumer_pending",
];

/// SQLite triggers that exist solely to maintain the excluded FTS5 virtual
/// tables (`fts_knowledge` and `fts_sections`).
const EXCLUDED_SQLITE_FTS_TRIGGERS: &[&str] = &[
    "fts_knowledge_ai",
    "fts_knowledge_ad",
    "fts_knowledge_au",
    "fts_sections_ai",
    "fts_sections_ad",
    "fts_sections_au",
];

/// Expected non-virtual knowledge tables created by the pack's Postgres
/// migrations and mirrored on SQLite.
const KNOWLEDGE_TABLES: &[&str] = &[
    "atom_weights",
    "knowledge_atoms",
    "knowledge_domains",
    "knowledge_eval_runs",
    "knowledge_sections",
    "weight_events",
];

/// Expected indexes on the knowledge tables across SQLite and Postgres.
const KNOWLEDGE_INDEXES: &[&str] = &[
    "idx_knowledge_atoms_ns",
    "idx_knowledge_atoms_ns_created",
    "idx_knowledge_atoms_ns_slug",
    "idx_knowledge_atoms_ns_status",
    "idx_knowledge_atoms_ns_live_counts",
    "idx_knowledge_atoms_cursor",
    "idx_knowledge_domains_ns",
    "idx_knowledge_domains_ns_slug",
    "idx_knowledge_domains_ns_status",
    "idx_knowledge_domains_cursor",
    "idx_knowledge_sections_atom",
    "idx_knowledge_sections_ns_atom",
    "idx_knowledge_sections_ns_type",
    "idx_knowledge_sections_status",
    "idx_knowledge_eval_runs_ns_run_at",
];

fn knowledge_plan() -> PackSchemaPlan {
    <KnowledgePack as Pack>::SCHEMA_PLAN.expect("knowledge pack declares a schema plan")
}

fn live_url() -> Option<PostgresUrl> {
    match std::env::var("KHIVE_TEST_POSTGRES_URL") {
        Ok(text) if !text.is_empty() => {
            Some(PostgresUrl::parse(&text).expect("KHIVE_TEST_POSTGRES_URL must be valid"))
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
    format!("khive_kn_{label}_{}", &suffix[..12])
}

async fn open_with_knowledge_schema(url: &PostgresUrl, schema: &str) -> PostgresStore {
    let plan = knowledge_plan();
    let mut store = PostgresStore::open(url, schema, OpenMode::ReadWrite)
        .await
        .expect("open postgres store");
    store
        .apply_pack_migrations(plan.pack, plan.postgres)
        .await
        .expect("apply knowledge postgres migrations");
    store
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

fn open_sqlite_with_knowledge_schema() -> StorageBackend {
    let plan = knowledge_plan();
    let backend = StorageBackend::memory().expect("in-memory sqlite backend");
    backend
        .prepare_core_schema()
        .expect("prepare sqlite core schema");
    backend
        .apply_pack_schema(
            plan.statements,
            <KnowledgePack as Pack>::SCHEMA_COLUMN_ADDITIONS,
            <KnowledgePack as Pack>::SCHEMA_TABLE_REPLACEMENTS,
        )
        .expect("apply knowledge sqlite schema plan");
    backend
}

async fn pg_exec(store: &mut PostgresStore, sql: &str) -> Result<(), String> {
    let transaction = store
        .write_transaction("schema_invariant")
        .await
        .map_err(|e| e.to_string())?;
    match transaction.batch_execute(sql).await {
        Ok(()) => {
            transaction.commit().await.map_err(|e| e.to_string())?;
            Ok(())
        }
        Err(error) => {
            drop(transaction);
            Err(error.to_string())
        }
    }
}

fn sqlite_exec(backend: &StorageBackend, sql: &str) -> Result<(), String> {
    let writer = backend.pool().writer().expect("sqlite writer");
    writer
        .autocommit(|conn| Ok(conn.execute_batch(sql)?))
        .map_err(|e| e.to_string())
}

/// Runs `setup`, then checks that `accepted` succeeds and `refused` fails on
/// both SQLite and Postgres, using the same SQL statements (with `{schema}.`
/// substituted for Postgres and stripped for SQLite).
async fn assert_paired_invariant(label: &str, setup: &str, accepted: &str, refused: &str) {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema(label);
    let mut pg = open_with_knowledge_schema(&url, &schema).await;
    let sqlite = open_sqlite_with_knowledge_schema();

    let pg_prefix = format!("\"{schema}\".");
    let pg_setup = setup.replace("{schema}.", &pg_prefix);
    let pg_accept = accepted.replace("{schema}.", &pg_prefix);
    let pg_refuse = refused.replace("{schema}.", &pg_prefix);

    let sq_setup = setup.replace("{schema}.", "");
    let sq_accept = accepted.replace("{schema}.", "");
    let sq_refuse = refused.replace("{schema}.", "");

    if !setup.trim().is_empty() {
        sqlite_exec(&sqlite, &sq_setup).expect("sqlite setup must succeed");
        pg_exec(&mut pg, &pg_setup)
            .await
            .expect("postgres setup must succeed");
    }

    let sq_accept_res = sqlite_exec(&sqlite, &sq_accept);
    let pg_accept_res = pg_exec(&mut pg, &pg_accept).await;
    assert!(
        sq_accept_res.is_ok(),
        "SQLite must accept valid row for {label}: {sq_accept_res:?}"
    );
    assert!(
        pg_accept_res.is_ok(),
        "Postgres must accept valid row for {label}: {pg_accept_res:?}"
    );

    let sq_refuse_res = sqlite_exec(&sqlite, &sq_refuse);
    let pg_refuse_res = pg_exec(&mut pg, &pg_refuse).await;
    assert!(
        sq_refuse_res.is_err(),
        "SQLite must refuse invalid row for {label}"
    );
    assert!(
        pg_refuse_res.is_err(),
        "Postgres must refuse invalid row for {label}"
    );

    drop_schema(&mut pg).await;
}

#[derive(Debug, PartialEq, Eq)]
struct TableShape {
    columns: Vec<(String, bool)>,
    primary_key: Vec<String>,
}

fn read_sqlite_shapes(backend: &StorageBackend, tables: &[String]) -> BTreeMap<String, TableShape> {
    let writer = backend.pool().writer().expect("sqlite writer");
    writer
        .autocommit(|conn| {
            let mut shapes = BTreeMap::new();
            for table in tables {
                let mut stmt = conn.prepare(&format!(
                    "SELECT name, \"notnull\", pk FROM pragma_table_info('{table}') ORDER BY cid"
                ))?;
                let rows = stmt.query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                })?;
                let mut columns = Vec::new();
                let mut pk_cols: Vec<(i64, String)> = Vec::new();
                for entry in rows {
                    let (name, notnull, pk) = entry?;
                    // SQLite's `TEXT PRIMARY KEY` without explicit `NOT NULL` reports
                    // `notnull = 0` in pragma_table_info, whereas Postgres always
                    // marks primary-key columns NOT NULL.
                    let effective_not_null = notnull != 0 || pk > 0;
                    columns.push((name.clone(), effective_not_null));
                    if pk > 0 {
                        pk_cols.push((pk, name));
                    }
                }
                pk_cols.sort_by_key(|(pos, _)| *pos);
                let primary_key = pk_cols.into_iter().map(|(_, name)| name).collect();
                shapes.insert(
                    table.clone(),
                    TableShape {
                        columns,
                        primary_key,
                    },
                );
            }
            Ok(shapes)
        })
        .expect("read sqlite table shapes")
}

async fn read_postgres_tables(store: &mut PostgresStore) -> BTreeSet<String> {
    let schema = store.schema().to_owned();
    let transaction = store.read_transaction().await.expect("read tables");
    let rows = transaction
        .query_typed(
            &format!(
                "SELECT table_name FROM information_schema.tables \
                 WHERE table_schema = '{schema}' AND table_type = 'BASE TABLE' \
                 ORDER BY table_name"
            ),
            &[],
        )
        .await
        .expect("query information_schema.tables");
    let tables = rows
        .into_iter()
        .map(|row| row.get::<_, String>(0))
        .collect();
    transaction.commit().await.expect("commit table read");
    tables
}

async fn read_postgres_shapes(
    store: &mut PostgresStore,
    tables: &[String],
) -> BTreeMap<String, TableShape> {
    let schema = store.schema().to_owned();
    let transaction = store.read_transaction().await.expect("read shapes");
    let mut shapes = BTreeMap::new();
    for table in tables {
        let col_rows = transaction
            .query_typed(
                &format!(
                    "SELECT column_name, is_nullable FROM information_schema.columns \
                     WHERE table_schema = '{schema}' AND table_name = '{table}' \
                     ORDER BY ordinal_position"
                ),
                &[],
            )
            .await
            .expect("query information_schema.columns");
        let columns: Vec<(String, bool)> = col_rows
            .into_iter()
            .map(|row| {
                let name: String = row.get(0);
                let is_nullable: String = row.get(1);
                (name, is_nullable == "NO")
            })
            .collect();

        let pk_rows = transaction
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
            .expect("query primary key columns");
        let primary_key: Vec<String> = pk_rows
            .into_iter()
            .map(|row| row.get::<_, String>(0))
            .collect();

        shapes.insert(
            table.clone(),
            TableShape {
                columns,
                primary_key,
            },
        );
    }
    transaction.commit().await.expect("commit shapes read");
    shapes
}

#[test]
fn knowledge_postgres_migrations_pass_validation() {
    let plan = knowledge_plan();
    assert_eq!(plan.pack, "knowledge");
    assert!(
        !plan.postgres.is_empty(),
        "knowledge pack must declare Postgres migrations"
    );
    validate_pack_postgres_migrations(plan.postgres)
        .expect("knowledge Postgres migrations must satisfy validation rules");
}

#[tokio::test]
async fn applying_knowledge_postgres_migrations_twice_is_idempotent_and_recorded() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("idempotent");
    let plan = knowledge_plan();

    let mut store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open postgres store");
    store
        .apply_pack_migrations(plan.pack, plan.postgres)
        .await
        .expect("first apply");
    store
        .apply_pack_migrations(plan.pack, plan.postgres)
        .await
        .expect("second apply must be a no-op");

    let mut reopened = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("reopen postgres store");
    reopened
        .apply_pack_migrations(plan.pack, plan.postgres)
        .await
        .expect("reopened apply must be a no-op");
    drop(reopened);

    let applied = store
        .applied_pack_migrations(plan.pack)
        .await
        .expect("read pack ledger");
    assert_eq!(applied.len(), plan.postgres.len());
    for (row, migration) in applied.iter().zip(plan.postgres.iter()) {
        assert_eq!(row.pack, plan.pack);
        assert_eq!(row.version, migration.version);
        assert_eq!(row.name, migration.name);
        assert_eq!(row.checksum.len(), 64);
    }

    let ledger_count: i64 = {
        let tx = store.read_transaction().await.expect("count ledger");
        let rows = tx
            .query_typed(
                &format!(
                    "SELECT count(*) FROM \"{schema}\".{PACK_LEDGER_TABLE} \
                     WHERE pack = '{}'",
                    plan.pack
                ),
                &[],
            )
            .await
            .expect("query ledger count");
        let n = rows[0].get(0);
        tx.commit().await.expect("commit count");
        n
    };
    assert_eq!(ledger_count, plan.postgres.len() as i64);

    drop_schema(&mut store).await;
}

#[tokio::test]
async fn knowledge_postgres_schema_matches_sqlite_end_state_shape() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("shape");
    let plan = knowledge_plan();

    let mut store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open postgres store");
    let core_pg_tables = read_postgres_tables(&mut store).await;

    store
        .apply_pack_migrations(plan.pack, plan.postgres)
        .await
        .expect("apply knowledge postgres migrations");
    let after_pg_tables = read_postgres_tables(&mut store).await;

    let pg_pack_tables: BTreeSet<String> = after_pg_tables
        .difference(&core_pg_tables)
        .filter(|name| name.as_str() != PACK_LEDGER_TABLE)
        .cloned()
        .collect();
    let expected_tables: BTreeSet<String> =
        KNOWLEDGE_TABLES.iter().map(|s| (*s).to_owned()).collect();
    assert_eq!(
        pg_pack_tables, expected_tables,
        "Postgres knowledge migrations must create exactly the expected tables"
    );

    let sqlite = open_sqlite_with_knowledge_schema();
    let sqlite_all_tables: BTreeSet<String> = {
        let writer = sqlite.pool().writer().expect("sqlite writer");
        writer
            .autocommit(|conn| {
                let mut stmt =
                    conn.prepare("SELECT name FROM sqlite_master WHERE type = 'table'")?;
                let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
                let mut out = BTreeSet::new();
                for r in rows {
                    out.insert(r?);
                }
                Ok(out)
            })
            .expect("list sqlite tables")
    };

    // Every explicitly excluded virtual/shadow/ANN table must genuinely exist on SQLite.
    for excluded in EXCLUDED_SQLITE_VIRTUAL_AND_ANN_TABLES {
        assert!(
            sqlite_all_tables.contains(*excluded),
            "excluded SQLite virtual/ANN table {excluded} must exist in the fresh SQLite database"
        );
    }

    // Every knowledge-domain table present in SQLite must either match a Postgres table
    // or appear in the explicit exclusion list.
    let excluded_set: BTreeSet<&str> = EXCLUDED_SQLITE_VIRTUAL_AND_ANN_TABLES
        .iter()
        .copied()
        .collect();
    let sqlite_knowledge_tables: BTreeSet<String> = sqlite_all_tables
        .iter()
        .filter(|name| {
            name.starts_with("knowledge_")
                || name.starts_with("fts_knowledge")
                || name.starts_with("fts_sections")
                || matches!(
                    name.as_str(),
                    "atom_weights"
                        | "weight_events"
                        | "retrieval_snapshots"
                        | "ann_write_log"
                        | "ann_consumer_watermark"
                        | "ann_consumer_pending"
                )
        })
        .filter(|name| !excluded_set.contains(name.as_str()))
        .cloned()
        .collect();
    assert_eq!(
        pg_pack_tables, sqlite_knowledge_tables,
        "Postgres pack tables must match non-excluded SQLite knowledge tables"
    );

    let ordered_tables: Vec<String> = pg_pack_tables.into_iter().collect();
    let sqlite_shapes = read_sqlite_shapes(&sqlite, &ordered_tables);
    let postgres_shapes = read_postgres_shapes(&mut store, &ordered_tables).await;
    assert_eq!(
        postgres_shapes, sqlite_shapes,
        "column names, NOT NULL flags, and primary keys must match between SQLite and Postgres"
    );

    // Verify all expected indexes exist on both SQLite and Postgres.
    let sqlite_indexes: BTreeSet<String> = {
        let writer = sqlite.pool().writer().expect("sqlite writer");
        writer
            .autocommit(|conn| {
                let mut stmt = conn.prepare(
                    "SELECT name FROM sqlite_master \
                     WHERE type = 'index' AND name LIKE 'idx_knowledge_%'",
                )?;
                let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
                let mut out = BTreeSet::new();
                for r in rows {
                    out.insert(r?);
                }
                Ok(out)
            })
            .expect("list sqlite indexes")
    };
    let postgres_indexes: BTreeSet<String> = {
        let tx = store.read_transaction().await.expect("read pg indexes");
        let rows = tx
            .query_typed(
                &format!(
                    "SELECT indexname FROM pg_catalog.pg_indexes \
                     WHERE schemaname = '{schema}' AND indexname LIKE 'idx_knowledge_%'"
                ),
                &[],
            )
            .await
            .expect("query pg_indexes");
        let out = rows.into_iter().map(|r| r.get::<_, String>(0)).collect();
        tx.commit().await.expect("commit pg indexes read");
        out
    };
    let expected_indexes: BTreeSet<String> =
        KNOWLEDGE_INDEXES.iter().map(|s| (*s).to_owned()).collect();
    assert_eq!(sqlite_indexes, expected_indexes);
    assert_eq!(postgres_indexes, expected_indexes);

    // Verify no non-FTS trigger exists on any of the knowledge tables in SQLite.
    let sqlite_triggers: BTreeSet<String> = {
        let writer = sqlite.pool().writer().expect("sqlite writer");
        writer
            .autocommit(|conn| {
                let mut stmt = conn.prepare(
                    "SELECT name FROM sqlite_master WHERE type = 'trigger' \
                     AND tbl_name IN ('knowledge_atoms', 'knowledge_domains', \
                                      'knowledge_sections', 'knowledge_eval_runs', \
                                      'atom_weights', 'weight_events')",
                )?;
                let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
                let mut out = BTreeSet::new();
                for r in rows {
                    out.insert(r?);
                }
                Ok(out)
            })
            .expect("list sqlite triggers")
    };
    let expected_fts_triggers: BTreeSet<String> = EXCLUDED_SQLITE_FTS_TRIGGERS
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    assert_eq!(
        sqlite_triggers, expected_fts_triggers,
        "only the excluded FTS5 sync triggers exist on knowledge tables in SQLite"
    );

    drop_schema(&mut store).await;
}

#[tokio::test]
async fn knowledge_atoms_primary_key_id() {
    assert_paired_invariant(
        "atom_pk",
        "INSERT INTO {schema}.knowledge_atoms \
         (id, namespace, slug, name, created_at, updated_at) \
         VALUES ('atom-1', 'ns-a', 'slug-1', 'Atom One', 1, 1);",
        "INSERT INTO {schema}.knowledge_atoms \
         (id, namespace, slug, name, created_at, updated_at) \
         VALUES ('atom-2', 'ns-a', 'slug-2', 'Atom Two', 2, 2);",
        "INSERT INTO {schema}.knowledge_atoms \
         (id, namespace, slug, name, created_at, updated_at) \
         VALUES ('atom-1', 'ns-b', 'slug-other', 'Duplicate ID', 3, 3);",
    )
    .await;
}

#[tokio::test]
async fn knowledge_atoms_unique_namespace_slug() {
    assert_paired_invariant(
        "atom_ns_slug",
        "INSERT INTO {schema}.knowledge_atoms \
         (id, namespace, slug, name, created_at, updated_at) \
         VALUES ('atom-1', 'ns-a', 'shared-slug', 'Atom One', 1, 1);",
        "INSERT INTO {schema}.knowledge_atoms \
         (id, namespace, slug, name, created_at, updated_at) \
         VALUES ('atom-2', 'ns-b', 'shared-slug', 'Other Namespace', 2, 2);",
        "INSERT INTO {schema}.knowledge_atoms \
         (id, namespace, slug, name, created_at, updated_at) \
         VALUES ('atom-3', 'ns-a', 'shared-slug', 'Duplicate Slug', 3, 3);",
    )
    .await;
}

#[tokio::test]
async fn knowledge_domains_primary_key_id() {
    assert_paired_invariant(
        "dom_pk",
        "INSERT INTO {schema}.knowledge_domains \
         (id, namespace, slug, name, created_at, updated_at) \
         VALUES ('dom-1', 'ns-a', 'slug-1', 'Domain One', 1, 1);",
        "INSERT INTO {schema}.knowledge_domains \
         (id, namespace, slug, name, created_at, updated_at) \
         VALUES ('dom-2', 'ns-a', 'slug-2', 'Domain Two', 2, 2);",
        "INSERT INTO {schema}.knowledge_domains \
         (id, namespace, slug, name, created_at, updated_at) \
         VALUES ('dom-1', 'ns-b', 'slug-other', 'Duplicate ID', 3, 3);",
    )
    .await;
}

#[tokio::test]
async fn knowledge_domains_unique_namespace_slug() {
    assert_paired_invariant(
        "dom_ns_slug",
        "INSERT INTO {schema}.knowledge_domains \
         (id, namespace, slug, name, created_at, updated_at) \
         VALUES ('dom-1', 'ns-a', 'shared-slug', 'Domain One', 1, 1);",
        "INSERT INTO {schema}.knowledge_domains \
         (id, namespace, slug, name, created_at, updated_at) \
         VALUES ('dom-2', 'ns-b', 'shared-slug', 'Other Namespace', 2, 2);",
        "INSERT INTO {schema}.knowledge_domains \
         (id, namespace, slug, name, created_at, updated_at) \
         VALUES ('dom-3', 'ns-a', 'shared-slug', 'Duplicate Slug', 3, 3);",
    )
    .await;
}

#[tokio::test]
async fn knowledge_sections_primary_key_id() {
    assert_paired_invariant(
        "sec_pk",
        "INSERT INTO {schema}.knowledge_atoms \
         (id, namespace, slug, name, created_at, updated_at) \
         VALUES ('atom-1', 'ns-a', 'slug-1', 'Atom One', 1, 1); \
         INSERT INTO {schema}.knowledge_sections \
         (id, atom_id, namespace, section_type, content_hash, created_at, updated_at) \
         VALUES ('sec-1', 'atom-1', 'ns-a', 'overview', 'hash-1', 1, 1);",
        "INSERT INTO {schema}.knowledge_sections \
         (id, atom_id, namespace, section_type, content_hash, created_at, updated_at) \
         VALUES ('sec-2', 'atom-1', 'ns-a', 'overview', 'hash-2', 2, 2);",
        "INSERT INTO {schema}.knowledge_sections \
         (id, atom_id, namespace, section_type, content_hash, created_at, updated_at) \
         VALUES ('sec-1', 'atom-1', 'ns-a', 'examples', 'hash-3', 3, 3);",
    )
    .await;
}

#[tokio::test]
async fn knowledge_sections_foreign_key_atom_id() {
    assert_paired_invariant(
        "sec_fk",
        "INSERT INTO {schema}.knowledge_atoms \
         (id, namespace, slug, name, created_at, updated_at) \
         VALUES ('atom-1', 'ns-a', 'slug-1', 'Atom One', 1, 1);",
        "INSERT INTO {schema}.knowledge_sections \
         (id, atom_id, namespace, section_type, content_hash, created_at, updated_at) \
         VALUES ('sec-1', 'atom-1', 'ns-a', 'overview', 'hash-1', 1, 1);",
        "INSERT INTO {schema}.knowledge_sections \
         (id, atom_id, namespace, section_type, content_hash, created_at, updated_at) \
         VALUES ('sec-orphan', 'missing-atom', 'ns-a', 'overview', 'hash-2', 2, 2);",
    )
    .await;
}

#[tokio::test]
async fn knowledge_sections_foreign_key_blocks_parent_atom_delete() {
    assert_paired_invariant(
        "sec_fk_del",
        "INSERT INTO {schema}.knowledge_atoms \
         (id, namespace, slug, name, created_at, updated_at) \
         VALUES ('atom-with-sec', 'ns-a', 'slug-1', 'With Section', 1, 1), \
                ('atom-bare', 'ns-a', 'slug-2', 'Bare Atom', 2, 2); \
         INSERT INTO {schema}.knowledge_sections \
         (id, atom_id, namespace, section_type, content_hash, created_at, updated_at) \
         VALUES ('sec-1', 'atom-with-sec', 'ns-a', 'overview', 'hash-1', 1, 1);",
        "DELETE FROM {schema}.knowledge_atoms WHERE id = 'atom-bare';",
        "DELETE FROM {schema}.knowledge_atoms WHERE id = 'atom-with-sec';",
    )
    .await;
}

#[tokio::test]
async fn knowledge_sections_unique_atom_id_content_hash() {
    assert_paired_invariant(
        "sec_hash",
        "INSERT INTO {schema}.knowledge_atoms \
         (id, namespace, slug, name, created_at, updated_at) \
         VALUES ('atom-1', 'ns-a', 'slug-1', 'Atom One', 1, 1), \
                ('atom-2', 'ns-a', 'slug-2', 'Atom Two', 2, 2); \
         INSERT INTO {schema}.knowledge_sections \
         (id, atom_id, namespace, section_type, content_hash, created_at, updated_at) \
         VALUES ('sec-1', 'atom-1', 'ns-a', 'overview', 'same-hash', 1, 1);",
        "INSERT INTO {schema}.knowledge_sections \
         (id, atom_id, namespace, section_type, content_hash, created_at, updated_at) \
         VALUES ('sec-2', 'atom-2', 'ns-a', 'overview', 'same-hash', 2, 2);",
        "INSERT INTO {schema}.knowledge_sections \
         (id, atom_id, namespace, section_type, content_hash, created_at, updated_at) \
         VALUES ('sec-3', 'atom-1', 'ns-a', 'examples', 'same-hash', 3, 3);",
    )
    .await;
}

#[tokio::test]
async fn knowledge_eval_runs_primary_key_id() {
    assert_paired_invariant(
        "eval_pk",
        "INSERT INTO {schema}.knowledge_eval_runs \
         (id, namespace, run_at, query_set, total_queries, precision_at_5, recall_at_5, mrr) \
         VALUES ('run-1', 'ns-a', 100, '/tmp/q.toml', 5, 0.8, 0.6, 0.7);",
        "INSERT INTO {schema}.knowledge_eval_runs \
         (id, namespace, run_at, query_set, total_queries, precision_at_5, recall_at_5, mrr) \
         VALUES ('run-2', 'ns-a', 200, '/tmp/q.toml', 5, 0.9, 0.7, 0.8);",
        "INSERT INTO {schema}.knowledge_eval_runs \
         (id, namespace, run_at, query_set, total_queries, precision_at_5, recall_at_5, mrr) \
         VALUES ('run-1', 'ns-b', 300, '/tmp/q.toml', 5, 0.5, 0.5, 0.5);",
    )
    .await;
}

#[tokio::test]
async fn atom_weights_primary_key_namespace_atom_id() {
    assert_paired_invariant(
        "wt_pk",
        "INSERT INTO {schema}.atom_weights \
         (namespace, atom_id, weight, updated_at, version) \
         VALUES ('ns-a', 'atom-1', 1.25, 100, 1);",
        "INSERT INTO {schema}.atom_weights \
         (namespace, atom_id, weight, updated_at, version) \
         VALUES ('ns-b', 'atom-1', 0.75, 200, 1);",
        "INSERT INTO {schema}.atom_weights \
         (namespace, atom_id, weight, updated_at, version) \
         VALUES ('ns-a', 'atom-1', 1.50, 300, 2);",
    )
    .await;
}
