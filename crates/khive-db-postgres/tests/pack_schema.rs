//! Live tests for pack-owned Postgres migrations and statement rendering
//! against Postgres and a transaction-mode pooler.

#![cfg(feature = "postgres")]

mod common;

use common::{count, drop_schema, fresh_schema, live_url};
use khive_db_postgres::{
    OpenMode, PostgresStore, PACK_LEDGER_TABLE, PACK_MIGRATE, PACK_SCHEMA_VERSION_CHECK,
};
use khive_storage::{
    render_sql, PackPostgresMigration, PostgresUrl, SqlDialect, StorageCapability, StorageError,
};
use serde_json::json;
use tokio_postgres::types::Type;

const ALPHA_V1: &[PackPostgresMigration] = &[PackPostgresMigration {
    version: 1,
    name: "alpha_init",
    text: "CREATE TABLE {schema}.alpha_items (id TEXT PRIMARY KEY, label TEXT NOT NULL);",
}];

const ALPHA_V1_V2: &[PackPostgresMigration] = &[
    ALPHA_V1[0],
    PackPostgresMigration {
        version: 2,
        name: "alpha_add_weight",
        text: "ALTER TABLE {schema}.alpha_items ADD COLUMN weight BIGINT NOT NULL DEFAULT 0;",
    },
];

const ALPHA_V1_CHANGED: &[PackPostgresMigration] = &[PackPostgresMigration {
    version: 1,
    name: "alpha_init",
    text:
        "CREATE TABLE {schema}.alpha_items (id TEXT PRIMARY KEY, label TEXT NOT NULL, extra TEXT);",
}];

const BETA_V1: &[PackPostgresMigration] = &[PackPostgresMigration {
    version: 1,
    name: "beta_init",
    text: "CREATE TABLE {schema}.beta_events (id BIGINT PRIMARY KEY, body TEXT NOT NULL);",
}];

#[tokio::test]
async fn two_packs_apply_to_a_fresh_schema_and_share_one_ledger() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("pack_two");
    let mut store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open");

    store
        .apply_pack_migrations("alpha", ALPHA_V1)
        .await
        .expect("apply alpha");
    store
        .apply_pack_migrations("beta", BETA_V1)
        .await
        .expect("apply beta");

    let alpha_rows = store
        .applied_pack_migrations("alpha")
        .await
        .expect("alpha ledger");
    assert_eq!(alpha_rows.len(), 1);
    assert_eq!(alpha_rows[0].pack, "alpha");
    assert_eq!(alpha_rows[0].version, 1);
    assert_eq!(alpha_rows[0].name, "alpha_init");
    assert_eq!(alpha_rows[0].checksum.len(), 64);

    let beta_rows = store
        .applied_pack_migrations("beta")
        .await
        .expect("beta ledger");
    assert_eq!(beta_rows.len(), 1);
    assert_eq!(beta_rows[0].pack, "beta");
    assert_eq!(beta_rows[0].version, 1);
    assert_eq!(beta_rows[0].name, "beta_init");

    let total = count(
        &mut store,
        &format!("SELECT count(*) FROM \"{schema}\".{PACK_LEDGER_TABLE}"),
    )
    .await;
    assert_eq!(total, 2);

    drop_schema(&mut store).await;
}

#[tokio::test]
async fn reopen_with_same_pack_migrations_is_a_no_op() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("pack_noop");
    let mut first = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("first open");
    first
        .apply_pack_migrations("alpha", ALPHA_V1)
        .await
        .expect("first apply");

    let mut second = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("second open");
    // ALPHA_V1 uses `CREATE TABLE` without `IF NOT EXISTS`, so re-executing it would fail.
    second
        .apply_pack_migrations("alpha", ALPHA_V1)
        .await
        .expect("re-open apply must be a no-op");
    drop(second);

    let rows = count(
        &mut first,
        &format!("SELECT count(*) FROM \"{schema}\".{PACK_LEDGER_TABLE} WHERE pack = 'alpha'"),
    )
    .await;
    assert_eq!(rows, 1);

    drop_schema(&mut first).await;
}

#[tokio::test]
async fn adding_version_two_applies_only_version_two() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("pack_v2");
    let mut first = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("first open");
    first
        .apply_pack_migrations("alpha", ALPHA_V1)
        .await
        .expect("apply v1");

    let mut second = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("second open");
    second
        .apply_pack_migrations("alpha", ALPHA_V1_V2)
        .await
        .expect("apply v1+v2");

    let held = second
        .applied_pack_migrations("alpha")
        .await
        .expect("ledger");
    let versions: Vec<(u32, &str)> = held
        .iter()
        .map(|row| (row.version, row.name.as_str()))
        .collect();
    assert_eq!(versions, vec![(1, "alpha_init"), (2, "alpha_add_weight")]);

    let has_weight = count(
        &mut second,
        &format!(
            "SELECT count(*) FROM information_schema.columns \
             WHERE table_schema = '{schema}' AND table_name = 'alpha_items' \
             AND column_name = 'weight'"
        ),
    )
    .await;
    assert_eq!(has_weight, 1);

    drop(second);
    drop_schema(&mut first).await;
}

#[tokio::test]
async fn changed_text_for_version_one_refuses_naming_pack_and_version() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("pack_tamper");
    let mut store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open");
    store
        .apply_pack_migrations("alpha", ALPHA_V1)
        .await
        .expect("apply v1");

    for mode in [OpenMode::ReadWrite, OpenMode::ReadOnly] {
        let mut reopened = PostgresStore::open(&url, &schema, mode)
            .await
            .expect("reopen");
        match reopened
            .apply_pack_migrations("alpha", ALPHA_V1_CHANGED)
            .await
        {
            Err(StorageError::Conflict {
                capability: StorageCapability::Sql,
                operation,
                message,
            }) => {
                assert_eq!(operation, PACK_SCHEMA_VERSION_CHECK);
                assert!(message.contains("alpha"), "{message}");
                assert!(message.contains('1'), "{message}");
                assert!(message.contains("other text"), "{message}");
            }
            other => panic!("expected checksum conflict in {mode:?}, got {other:?}"),
        }
    }

    drop_schema(&mut store).await;
}

#[tokio::test]
async fn ledger_row_with_unknown_version_refuses_naming_pack_and_version() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("pack_unknown");
    let mut store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open");
    store
        .apply_pack_migrations("alpha", ALPHA_V1_V2)
        .await
        .expect("apply v1+v2");

    for mode in [OpenMode::ReadWrite, OpenMode::ReadOnly] {
        let mut reopened = PostgresStore::open(&url, &schema, mode)
            .await
            .expect("reopen");
        match reopened.apply_pack_migrations("alpha", ALPHA_V1).await {
            Err(StorageError::Conflict {
                capability: StorageCapability::Sql,
                operation,
                message,
            }) => {
                assert_eq!(operation, PACK_SCHEMA_VERSION_CHECK);
                assert!(message.contains("alpha"), "{message}");
                assert!(message.contains('2'), "{message}");
                assert!(message.contains("does not know"), "{message}");
            }
            other => panic!("expected unknown-version conflict in {mode:?}, got {other:?}"),
        }
    }

    drop_schema(&mut store).await;
}

#[tokio::test]
async fn two_concurrent_opens_apply_each_pack_migration_once() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("pack_race");

    let run = || {
        let url = url.clone();
        let schema = schema.clone();
        async move {
            let mut store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite).await?;
            store.apply_pack_migrations("alpha", ALPHA_V1_V2).await?;
            Ok::<PostgresStore, StorageError>(store)
        }
    };

    let (first, second) = tokio::join!(run(), run());
    let mut first = first.expect("first concurrent runner");
    second.expect("second concurrent runner");

    let rows = count(
        &mut first,
        &format!("SELECT count(*) FROM \"{schema}\".{PACK_LEDGER_TABLE} WHERE pack = 'alpha'"),
    )
    .await;
    assert_eq!(rows, 2);

    drop_schema(&mut first).await;
}

#[tokio::test]
async fn read_only_open_without_pack_ledger_refuses_and_creates_nothing() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("pack_ro_absent");
    let mut writer = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open core schema");

    let mut reader = PostgresStore::open(&url, &schema, OpenMode::ReadOnly)
        .await
        .expect("read-only open");
    match reader.apply_pack_migrations("alpha", ALPHA_V1).await {
        Err(StorageError::Conflict {
            capability: StorageCapability::Sql,
            operation,
            message,
        }) => {
            assert_eq!(operation, PACK_SCHEMA_VERSION_CHECK);
            assert!(message.contains("alpha"), "{message}");
            assert!(message.contains('1'), "{message}");
            assert!(message.contains("open it read-write once"), "{message}");
        }
        other => panic!("expected missing-ledger refusal, got {other:?}"),
    }
    drop(reader);

    let tables = count(
        &mut writer,
        &format!(
            "SELECT count(*) FROM information_schema.tables \
             WHERE table_schema = '{schema}' \
             AND table_name IN ('{PACK_LEDGER_TABLE}', 'alpha_items')"
        ),
    )
    .await;
    assert_eq!(
        tables, 0,
        "read-only open must not create ledger or pack tables"
    );

    drop_schema(&mut writer).await;
}

#[tokio::test]
async fn read_only_open_after_read_write_open_verifies_and_succeeds() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("pack_ro_ok");
    let mut writer = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open rw");
    writer
        .apply_pack_migrations("alpha", ALPHA_V1_V2)
        .await
        .expect("apply rw");

    let mut reader = PostgresStore::open(&url, &schema, OpenMode::ReadOnly)
        .await
        .expect("open ro");
    reader
        .apply_pack_migrations("alpha", ALPHA_V1_V2)
        .await
        .expect("read-only verification must succeed");
    let held = reader
        .applied_pack_migrations("alpha")
        .await
        .expect("read ledger");
    assert_eq!(held.len(), 2);

    drop(reader);
    drop_schema(&mut writer).await;
}

#[tokio::test]
async fn round_trip_bigint_bytea_jsonb_through_rendered_pack_statements() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("pack_roundtrip");
    let mut store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open");

    const ROUNDTRIP_MIGRATIONS: &[PackPostgresMigration] = &[PackPostgresMigration {
        version: 1,
        name: "create_artifacts",
        text: "\
CREATE TABLE {schema}.pack_artifacts (
    id TEXT PRIMARY KEY,
    created_at_us BIGINT NOT NULL,
    raw_bytes BYTEA NOT NULL,
    metadata JSONB NOT NULL
);",
    }];

    store
        .apply_pack_migrations("artifacts", ROUNDTRIP_MIGRATIONS)
        .await
        .expect("apply roundtrip migration");

    let insert_sql = render_sql(
        "INSERT INTO {schema}.pack_artifacts (id, created_at_us, raw_bytes, metadata) \
         VALUES (?1, ?2, ?3, ?4)",
        SqlDialect::Postgres,
        Some(&schema),
    )
    .expect("render insert");
    let select_sql = render_sql(
        "SELECT id, created_at_us, raw_bytes, metadata \
         FROM {schema}.pack_artifacts WHERE id = ?1",
        SqlDialect::Postgres,
        Some(&schema),
    )
    .expect("render select");

    let id = "art-001".to_owned();
    let created_at_us: i64 = 1_765_441_234_567_890;
    let raw_bytes: Vec<u8> = vec![0x00, 0x01, 0x7f, 0x80, 0xfe, 0xff];
    let metadata = json!({
        "kind": "snapshot",
        "version": 3,
        "tags": ["a", "b"],
        "nested": { "ok": true }
    });

    {
        let tx = store
            .write_transaction("pack_roundtrip_insert")
            .await
            .expect("write tx");
        tx.query_typed(
            &insert_sql,
            &[
                (&id, Type::TEXT),
                (&created_at_us, Type::INT8),
                (&raw_bytes, Type::BYTEA),
                (&metadata, Type::JSONB),
            ],
        )
        .await
        .expect("insert row");
        tx.commit().await.expect("commit insert");
    }

    {
        let tx = store.read_transaction().await.expect("read tx");
        let rows = tx
            .query_typed(&select_sql, &[(&id, Type::TEXT)])
            .await
            .expect("select row");
        assert_eq!(rows.len(), 1);
        let got_id: String = rows[0].get(0);
        let got_ts: i64 = rows[0].get(1);
        let got_bytes: Vec<u8> = rows[0].get(2);
        let got_meta: serde_json::Value = rows[0].get(3);
        assert_eq!(got_id, id);
        assert_eq!(got_ts, created_at_us);
        assert_eq!(got_bytes, raw_bytes);
        assert_eq!(got_meta, metadata);
        tx.commit().await.expect("commit read");
    }

    drop_schema(&mut store).await;
}

const GAMMA_V1: &[PackPostgresMigration] = &[PackPostgresMigration {
    version: 1,
    name: "gamma_init",
    text: "CREATE TABLE {schema}.gamma_items (id TEXT PRIMARY KEY);\n\
           CREATE FUNCTION {schema}.gamma_probe() RETURNS BIGINT LANGUAGE plpgsql AS $body$\n\
           DECLARE n BIGINT;\n\
           BEGIN\n\
             n := 40;\n\
             n := n + length('?;');\n\
             RETURN n;\n\
           END;\n\
           $body$;\n\
           CREATE INDEX gamma_items_id ON {schema}.gamma_items (id);",
}];

#[tokio::test]
async fn migration_with_a_dollar_quoted_body_reaches_the_server_whole() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("pack_dollar");
    let mut store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open");

    store
        .apply_pack_migrations("gamma", GAMMA_V1)
        .await
        .expect("apply gamma");

    let probe = count(&mut store, &format!("SELECT \"{schema}\".gamma_probe()")).await;
    assert_eq!(probe, 42, "the body's statements and literal ran unchanged");

    let index = count(
        &mut store,
        &format!(
            "SELECT count(*) FROM pg_indexes \
             WHERE schemaname = '{schema}' AND indexname = 'gamma_items_id'"
        ),
    )
    .await;
    assert_eq!(index, 1, "the statement after the body also ran");

    drop_schema(&mut store).await;
}

const DELTA_V1: &[PackPostgresMigration] = &[PackPostgresMigration {
    version: 1,
    name: "delta_function_body",
    text: "CREATE TABLE {schema}.delta_log (\n\
               id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,\n\
               label TEXT NOT NULL\n\
           );\n\
           CREATE FUNCTION {schema}.delta_record(p_label TEXT) RETURNS TEXT LANGUAGE plpgsql AS $body$\n\
           DECLARE\n\
             inserted_oid oid;\n\
             actual_schema TEXT;\n\
           BEGIN\n\
             INSERT INTO {schema}.delta_log (label) VALUES (p_label) RETURNING tableoid INTO inserted_oid;\n\
             SELECT n.nspname INTO actual_schema\n\
             FROM pg_catalog.pg_class c\n\
             JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace\n\
             WHERE c.oid = inserted_oid;\n\
             RETURN actual_schema;\n\
           END;\n\
           $body$;",
}];

#[tokio::test]
async fn migration_function_body_substitutes_schema_and_inserts_into_its_own_schema() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("pack_fn_body");
    let mut store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open");

    store
        .apply_pack_migrations("delta", DELTA_V1)
        .await
        .expect("apply delta");

    let label = "inserted-in-own-schema".to_owned();
    let returned_schema: String = {
        let tx = store
            .write_transaction("pack_fn_body_call")
            .await
            .expect("write tx");
        let rows = tx
            .query_typed(
                &format!("SELECT \"{schema}\".delta_record($1)"),
                &[(&label, Type::TEXT)],
            )
            .await
            .expect("call delta_record");
        assert_eq!(rows.len(), 1);
        let target: String = rows[0].get(0);
        tx.commit().await.expect("commit call");
        target
    };
    assert_eq!(
        returned_schema, schema,
        "function body must substitute {{schema}} and insert into the store's own schema"
    );

    let landed = count(
        &mut store,
        &format!("SELECT count(*) FROM \"{schema}\".delta_log WHERE label = '{label}'"),
    )
    .await;
    assert_eq!(landed, 1, "inserted row must live in the test's own schema");

    drop_schema(&mut store).await;
}

/// Count the relations named `relation` in schema `namespace`.
async fn relations_named(store: &mut PostgresStore, namespace: &str, relation: &str) -> i64 {
    count(
        store,
        &format!(
            "SELECT count(*) FROM pg_catalog.pg_class c \
             JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
             WHERE n.nspname = '{namespace}' AND c.relname = '{relation}'"
        ),
    )
    .await
}

#[tokio::test]
async fn a_migration_creating_an_object_in_another_schema_is_refused_and_rolled_back() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("pack_cross");
    let target = fresh_schema("pack_cross_target");
    let mut other = PostgresStore::open(&url, &target, OpenMode::ReadWrite)
        .await
        .expect("open the other schema");
    let mut store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open");

    // The view names its schema in full, so the `{schema}` check alone would pass it.
    let text: &'static str = Box::leak(
        format!(
            "CREATE TABLE {{schema}}.private_data (id BIGINT PRIMARY KEY);\n\
             CREATE VIEW \"{target}\".exposed AS SELECT * FROM {{schema}}.private_data;"
        )
        .into_boxed_str(),
    );
    let migrations = [PackPostgresMigration {
        version: 1,
        name: "cross_schema_view",
        text,
    }];
    khive_storage::validate_pack_postgres_migrations(&migrations)
        .expect("the text passes the static checks, so the refusal below is the catalog check's");

    let error = store
        .apply_pack_migrations("cross", &migrations)
        .await
        .expect_err("a view in another schema must be refused");
    match &error {
        StorageError::InvalidInput {
            capability: StorageCapability::Sql,
            message,
            ..
        } => {
            assert!(
                message.contains(&format!("view {target}.exposed")),
                "{message}"
            );
            assert!(message.contains("cross_schema_view"), "{message}");
        }
        other => panic!("expected an invalid-input refusal, got {other:?}"),
    }

    assert_eq!(
        relations_named(&mut store, &target, "exposed").await,
        0,
        "the view must not survive the refusal"
    );
    assert_eq!(
        relations_named(&mut store, &schema, "private_data").await,
        0,
        "the whole migration rolls back"
    );
    assert!(store
        .applied_pack_migrations("cross")
        .await
        .expect("ledger")
        .is_empty());

    drop_schema(&mut store).await;
    drop_schema(&mut other).await;
}

const UNQUALIFIED_V1: &[PackPostgresMigration] = &[PackPostgresMigration {
    version: 1,
    name: "unqualified_create",
    text: "CREATE TABLE {schema}.kept (id BIGINT);\n\
           CREATE TABLE khive_pack_unqualified_probe (id BIGINT);",
}];

#[tokio::test]
async fn an_unqualified_table_in_a_migration_is_created_nowhere() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("pack_unqualified");
    let mut store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open");

    store
        .apply_pack_migrations("unqualified", UNQUALIFIED_V1)
        .await
        .expect_err("an unqualified table must not be created");

    let anywhere = count(
        &mut store,
        "SELECT count(*) FROM pg_catalog.pg_class WHERE relname = 'khive_pack_unqualified_probe'",
    )
    .await;
    assert_eq!(anywhere, 0, "no schema holds the unqualified table");
    assert_eq!(
        relations_named(&mut store, &schema, "kept").await,
        0,
        "the whole migration rolls back"
    );
    assert!(store
        .applied_pack_migrations("unqualified")
        .await
        .expect("ledger")
        .is_empty());

    drop_schema(&mut store).await;
}

/// Apply `text_for(target)` as migration 1 of pack `cross` on a fresh store while a second
/// schema `target` exists, expect the catalog check to refuse it, and return the store, the
/// second schema's store, `target` and the refusal message.
async fn refuse_cross_schema_text(
    url: &PostgresUrl,
    label: &str,
    name: &'static str,
    text_for: impl Fn(&str) -> String,
) -> (PostgresStore, PostgresStore, String, String) {
    let schema = fresh_schema(label);
    let target = fresh_schema(&format!("{label}_target"));
    let other = PostgresStore::open(url, &target, OpenMode::ReadWrite)
        .await
        .expect("open the other schema");
    let mut store = PostgresStore::open(url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open");
    let text: &'static str = Box::leak(text_for(&target).into_boxed_str());
    let migrations = [PackPostgresMigration {
        version: 1,
        name,
        text,
    }];
    khive_storage::validate_pack_postgres_migrations(&migrations)
        .expect("the text passes the static checks, so the refusal below is the catalog check's");
    let error = store
        .apply_pack_migrations("cross", &migrations)
        .await
        .expect_err("a change in another schema must be refused");
    let message = match error {
        StorageError::InvalidInput {
            capability: StorageCapability::Sql,
            message,
            ..
        } => message,
        other => panic!("expected an invalid-input refusal, got {other:?}"),
    };
    assert!(message.contains(name), "{message}");
    assert!(store
        .applied_pack_migrations("cross")
        .await
        .expect("ledger")
        .is_empty());
    (store, other, target, message)
}

#[tokio::test]
async fn a_table_created_in_another_schema_inside_an_exception_block_is_refused() {
    let Some(url) = live_url() else { return };
    let (mut store, mut other, target, message) = refuse_cross_schema_text(
        &url,
        "pack_cross_sub",
        "cross_schema_subtransaction",
        |target| {
            format!(
                "CREATE TABLE {{schema}}.kept_sub (id BIGINT);\n\
                 DO $$ BEGIN \
                     CREATE TABLE \"{target}\".escaped (id BIGINT); \
                 EXCEPTION WHEN duplicate_table THEN NULL; \
                 END $$;"
            )
        },
    )
    .await;
    assert!(
        message.contains(&format!("table {target}.escaped")),
        "{message}"
    );
    assert_eq!(
        relations_named(&mut store, &target, "escaped").await,
        0,
        "the table must not survive the refusal"
    );
    drop_schema(&mut store).await;
    drop_schema(&mut other).await;
}

#[tokio::test]
async fn a_collation_created_in_another_schema_is_refused() {
    let Some(url) = live_url() else { return };
    let (mut store, mut other, target, message) = refuse_cross_schema_text(
        &url,
        "pack_cross_coll",
        "cross_schema_collation",
        |target| {
            format!(
                "CREATE TABLE {{schema}}.kept_coll (id BIGINT);\n\
                 CREATE COLLATION \"{target}\".escaped_coll FROM \"C\";"
            )
        },
    )
    .await;
    assert!(
        message.contains(&format!("collation {target}.escaped_coll")),
        "{message}"
    );
    let left = count(
        &mut store,
        &format!(
            "SELECT count(*) FROM pg_catalog.pg_collation k \
             JOIN pg_catalog.pg_namespace n ON n.oid = k.collnamespace \
             WHERE n.nspname = '{target}' AND k.collname = 'escaped_coll'"
        ),
    )
    .await;
    assert_eq!(left, 0, "the collation must not survive the refusal");
    drop_schema(&mut store).await;
    drop_schema(&mut other).await;
}

const EVERY_KIND_V1: &[PackPostgresMigration] = &[PackPostgresMigration {
    version: 1,
    name: "every_kind",
    text: "CREATE TYPE {schema}.mood AS ENUM ('calm', 'busy');\n\
           CREATE TYPE {schema}.span AS RANGE (subtype = bigint);\n\
           CREATE DOMAIN {schema}.positive_int AS INT CHECK (VALUE > 0);\n\
           CREATE TYPE {schema}.pair AS (left_val INT, right_val INT);\n\
           CREATE TABLE {schema}.kinds (\n\
               id BIGSERIAL PRIMARY KEY,\n\
               mood {schema}.mood NOT NULL DEFAULT 'calm',\n\
               label TEXT\n\
           );\n\
           CREATE TABLE {schema}.kinds_detail (\n\
               id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,\n\
               kind_id BIGINT NOT NULL REFERENCES {schema}.kinds(id),\n\
               amount {schema}.positive_int NOT NULL DEFAULT 1 CHECK (amount < 1000),\n\
               doubled INT GENERATED ALWAYS AS (amount * 2) STORED\n\
           );\n\
           CREATE INDEX kinds_label ON {schema}.kinds (label);\n\
           CREATE STATISTICS {schema}.kinds_stats ON id, label FROM {schema}.kinds;\n\
           COMMENT ON TABLE {schema}.kinds IS 'one of each kind';\n\
           CREATE VIEW {schema}.kinds_view AS SELECT id, label FROM {schema}.kinds;\n\
           CREATE MATERIALIZED VIEW {schema}.kinds_mview AS SELECT id, label FROM {schema}.kinds;\n\
           CREATE FUNCTION {schema}.kinds_count() RETURNS bigint LANGUAGE sql \
               AS $$ SELECT count(*) FROM {schema}.kinds $$;\n\
           CREATE FUNCTION {schema}.kinds_noop_trigger() RETURNS trigger LANGUAGE plpgsql \
               AS $$ BEGIN RETURN NEW; END; $$;\n\
           CREATE TRIGGER kinds_detail_trig \
               BEFORE INSERT ON {schema}.kinds_detail \
               FOR EACH ROW EXECUTE FUNCTION {schema}.kinds_noop_trigger();\n\
           ALTER TABLE {schema}.kinds_detail ENABLE ROW LEVEL SECURITY;\n\
           CREATE POLICY kinds_detail_pol ON {schema}.kinds_detail FOR SELECT USING (amount > 0);\n\
           CREATE RULE kinds_detail_rule AS ON DELETE TO {schema}.kinds_detail DO NOTHING;\n\
           CREATE FUNCTION {schema}.pair_add({schema}.pair, {schema}.pair) RETURNS {schema}.pair \
               LANGUAGE sql \
               AS $$ SELECT ROW($1.left_val + $2.left_val, $1.right_val + $2.right_val)::{schema}.pair $$;\n\
           CREATE OPERATOR {schema}.+ (\n\
               LEFTARG = {schema}.pair,\n\
               RIGHTARG = {schema}.pair,\n\
               FUNCTION = {schema}.pair_add\n\
           );\n\
           CREATE AGGREGATE {schema}.pair_sum ({schema}.pair) (\n\
               SFUNC = {schema}.pair_add,\n\
               STYPE = {schema}.pair\n\
           );\n\
           CREATE TEXT SEARCH CONFIGURATION {schema}.kinds_ts (COPY = pg_catalog.english);\n\
           CREATE TABLE {schema}.kinds_part (id BIGINT, at DATE) PARTITION BY RANGE (at);\n\
           CREATE COLLATION {schema}.kinds_c FROM \"C\";\n\
           DO $$ BEGIN \
               CREATE TABLE {schema}.kinds_sub (id BIGINT); \
           EXCEPTION WHEN duplicate_table THEN NULL; \
           END $$;",
}];

#[tokio::test]
async fn objects_of_many_kinds_in_the_store_schema_pass_the_catalog_check() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("pack_every_kind");
    let mut store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open");

    store
        .apply_pack_migrations("every_kind", EVERY_KIND_V1)
        .await
        .expect("objects in the store's own schema are accepted");
    assert_eq!(
        store
            .applied_pack_migrations("every_kind")
            .await
            .expect("ledger")
            .len(),
        1
    );
    assert_eq!(relations_named(&mut store, &schema, "kinds_sub").await, 1);
    assert_eq!(relations_named(&mut store, &schema, "kinds_mview").await, 1);

    drop_schema(&mut store).await;
}

/// Open a second schema `target`, run `setup_for(&target)` inside it, then apply
/// `text_for(&target)` as migration 1 of pack `cross` on a fresh store and expect the catalog
/// check to refuse it with nothing recorded in the ledger.
async fn refuse_cross_schema_with_setup(
    url: &PostgresUrl,
    label: &str,
    name: &'static str,
    setup_for: impl Fn(&str) -> String,
    text_for: impl Fn(&str) -> String,
) -> (PostgresStore, PostgresStore, String, String) {
    let schema = fresh_schema(label);
    let target = fresh_schema(&format!("{label}_target"));
    let mut other = PostgresStore::open(url, &target, OpenMode::ReadWrite)
        .await
        .expect("open the other schema");
    {
        let setup_sql = setup_for(&target);
        let tx = other
            .write_transaction("pack_cross_setup")
            .await
            .expect("setup tx");
        tx.batch_execute(&setup_sql)
            .await
            .expect("setup objects in target schema");
        tx.commit().await.expect("commit setup");
    }
    let mut store = PostgresStore::open(url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open");
    let text: &'static str = Box::leak(text_for(&target).into_boxed_str());
    let migrations = [PackPostgresMigration {
        version: 1,
        name,
        text,
    }];
    khive_storage::validate_pack_postgres_migrations(&migrations)
        .expect("the text passes the static checks, so the refusal below is the catalog check's");
    let error = store
        .apply_pack_migrations("cross", &migrations)
        .await
        .expect_err("a change in another schema must be refused");
    let message = match error {
        StorageError::InvalidInput {
            capability: StorageCapability::Sql,
            operation,
            message,
        } => {
            assert_eq!(operation, PACK_MIGRATE);
            message
        }
        other => panic!("expected an invalid-input refusal, got {other:?}"),
    };
    assert!(message.contains(name), "{message}");
    assert!(store
        .applied_pack_migrations("cross")
        .await
        .expect("ledger")
        .is_empty());
    (store, other, target, message)
}

#[tokio::test]
async fn a_trigger_on_a_table_in_another_schema_is_refused() {
    let Some(url) = live_url() else { return };
    let (mut store, mut other, target, message) = refuse_cross_schema_with_setup(
        &url,
        "pack_cross_trig",
        "cross_schema_trigger",
        |target| format!("CREATE TABLE \"{target}\".watched (id BIGINT PRIMARY KEY);"),
        |target| {
            format!(
                "CREATE FUNCTION {{schema}}.escaped_trig_fn() RETURNS trigger LANGUAGE plpgsql \
                     AS $$ BEGIN RETURN NEW; END; $$;\n\
                 CREATE TRIGGER escaped_trig \
                     BEFORE INSERT ON \"{target}\".watched \
                     FOR EACH ROW EXECUTE FUNCTION {{schema}}.escaped_trig_fn();"
            )
        },
    )
    .await;
    assert!(
        message.contains(&format!("trigger escaped_trig on {target}.watched")),
        "{message}"
    );
    let left_triggers = count(
        &mut store,
        &format!(
            "SELECT count(*) FROM pg_catalog.pg_trigger t \
             JOIN pg_catalog.pg_class c ON c.oid = t.tgrelid \
             JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
             WHERE n.nspname = '{target}' AND t.tgname = 'escaped_trig'"
        ),
    )
    .await;
    assert_eq!(left_triggers, 0, "the trigger must not survive the refusal");
    let schema = store.schema().to_owned();
    let left_fn = count(
        &mut store,
        &format!(
            "SELECT count(*) FROM pg_catalog.pg_proc p \
             JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace \
             WHERE n.nspname = '{schema}' AND p.proname = 'escaped_trig_fn'"
        ),
    )
    .await;
    assert_eq!(left_fn, 0, "the whole migration rolls back");
    drop_schema(&mut store).await;
    drop_schema(&mut other).await;
}

#[tokio::test]
async fn a_policy_on_a_table_in_another_schema_is_refused() {
    let Some(url) = live_url() else { return };
    let (mut store, mut other, target, message) = refuse_cross_schema_with_setup(
        &url,
        "pack_cross_pol",
        "cross_schema_policy",
        |target| {
            format!(
                "CREATE TABLE \"{target}\".guarded (id BIGINT PRIMARY KEY);\n\
                 ALTER TABLE \"{target}\".guarded ENABLE ROW LEVEL SECURITY;"
            )
        },
        |target| {
            format!(
                "CREATE TABLE {{schema}}.kept_pol (id BIGINT);\n\
                 CREATE POLICY escaped_pol ON \"{target}\".guarded FOR SELECT USING (true);"
            )
        },
    )
    .await;
    assert!(
        message.contains(&format!("policy escaped_pol on {target}.guarded")),
        "{message}"
    );
    let left_policies = count(
        &mut store,
        &format!(
            "SELECT count(*) FROM pg_catalog.pg_policy p \
             JOIN pg_catalog.pg_class c ON c.oid = p.polrelid \
             JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
             WHERE n.nspname = '{target}' AND p.polname = 'escaped_pol'"
        ),
    )
    .await;
    assert_eq!(left_policies, 0, "the policy must not survive the refusal");
    let schema = store.schema().to_owned();
    assert_eq!(
        relations_named(&mut store, &schema, "kept_pol").await,
        0,
        "the whole migration rolls back"
    );
    drop_schema(&mut store).await;
    drop_schema(&mut other).await;
}

#[tokio::test]
async fn a_default_added_to_a_column_in_another_schema_is_refused() {
    let Some(url) = live_url() else { return };
    let (mut store, mut other, target, message) = refuse_cross_schema_with_setup(
        &url,
        "pack_cross_def",
        "cross_schema_default",
        |target| format!("CREATE TABLE \"{target}\".configured (id BIGINT PRIMARY KEY, val INT);"),
        |target| {
            format!(
                "CREATE TABLE {{schema}}.kept_def (id BIGINT);\n\
                 ALTER TABLE \"{target}\".configured ALTER COLUMN val SET DEFAULT 7;"
            )
        },
    )
    .await;
    assert!(
        message.contains(&format!("default value for {target}.configured.val")),
        "{message}"
    );
    let left_defaults = count(
        &mut store,
        &format!(
            "SELECT count(*) FROM pg_catalog.pg_attrdef d \
             JOIN pg_catalog.pg_class c ON c.oid = d.adrelid \
             JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
             WHERE n.nspname = '{target}' AND c.relname = 'configured'"
        ),
    )
    .await;
    assert_eq!(
        left_defaults, 0,
        "the column default must not survive the refusal"
    );
    let schema = store.schema().to_owned();
    assert_eq!(
        relations_named(&mut store, &schema, "kept_def").await,
        0,
        "the whole migration rolls back"
    );
    drop_schema(&mut store).await;
    drop_schema(&mut other).await;
}

#[tokio::test]
async fn a_cast_between_two_types_in_another_schema_is_refused() {
    let Some(url) = live_url() else { return };
    let (mut store, mut other, target, message) = refuse_cross_schema_with_setup(
        &url,
        "pack_cross_cast",
        "cross_schema_cast",
        |target| {
            format!(
                "CREATE TYPE \"{target}\".src_t AS (x INT);\n\
                 CREATE TYPE \"{target}\".dst_t AS (x INT);\n\
                 CREATE FUNCTION \"{target}\".src_to_dst(\"{target}\".src_t) \
                     RETURNS \"{target}\".dst_t LANGUAGE sql \
                     AS $$ SELECT ROW(($1).x)::\"{target}\".dst_t $$;"
            )
        },
        |target| {
            format!(
                "CREATE TABLE {{schema}}.kept_cast (id BIGINT);\n\
                 CREATE CAST (\"{target}\".src_t AS \"{target}\".dst_t) \
                     WITH FUNCTION \"{target}\".src_to_dst(\"{target}\".src_t);"
            )
        },
    )
    .await;
    assert!(
        message.contains(&format!("cast ({target}.src_t AS {target}.dst_t)")),
        "{message}"
    );
    let left_casts = count(
        &mut store,
        &format!(
            "SELECT count(*) FROM pg_catalog.pg_cast k \
             JOIN pg_catalog.pg_type ts ON ts.oid = k.castsource \
             JOIN pg_catalog.pg_namespace ns ON ns.oid = ts.typnamespace \
             JOIN pg_catalog.pg_type tt ON tt.oid = k.casttarget \
             JOIN pg_catalog.pg_namespace nt ON nt.oid = tt.typnamespace \
             WHERE ns.nspname = '{target}' AND ts.typname = 'src_t' \
               AND nt.nspname = '{target}' AND tt.typname = 'dst_t'"
        ),
    )
    .await;
    assert_eq!(left_casts, 0, "the cast must not survive the refusal");
    let schema = store.schema().to_owned();
    assert_eq!(
        relations_named(&mut store, &schema, "kept_cast").await,
        0,
        "the whole migration rolls back"
    );
    drop_schema(&mut store).await;
    drop_schema(&mut other).await;
}

#[tokio::test]
async fn a_cast_with_one_type_outside_the_store_schema_is_refused() {
    let Some(url) = live_url() else { return };
    let (mut store, mut other, target, message) = refuse_cross_schema_with_setup(
        &url,
        "pack_half_cast",
        "half_cross_schema_cast",
        |target| format!("CREATE TYPE \"{target}\".ext_t AS (x INT);"),
        |target| {
            format!(
                "CREATE TYPE {{schema}}.own_t AS (x INT);\n\
                 CREATE FUNCTION {{schema}}.own_to_ext({{schema}}.own_t) \
                     RETURNS \"{target}\".ext_t LANGUAGE sql \
                     AS $$ SELECT ROW(($1).x)::\"{target}\".ext_t $$;\n\
                 CREATE CAST ({{schema}}.own_t AS \"{target}\".ext_t) \
                     WITH FUNCTION {{schema}}.own_to_ext({{schema}}.own_t);"
            )
        },
    )
    .await;
    let schema = store.schema().to_owned();
    assert!(
        message.contains(&format!("cast ({schema}.own_t AS {target}.ext_t)")),
        "{message}"
    );
    let left_casts = count(
        &mut store,
        &format!(
            "SELECT count(*) FROM pg_catalog.pg_cast k \
             JOIN pg_catalog.pg_type tt ON tt.oid = k.casttarget \
             JOIN pg_catalog.pg_namespace nt ON nt.oid = tt.typnamespace \
             WHERE nt.nspname = '{target}' AND tt.typname = 'ext_t'"
        ),
    )
    .await;
    assert_eq!(left_casts, 0, "the cast must not survive the refusal");
    drop_schema(&mut store).await;
    drop_schema(&mut other).await;
}

#[tokio::test]
async fn a_rule_on_a_table_in_another_schema_is_refused() {
    let Some(url) = live_url() else { return };
    let (mut store, mut other, target, message) = refuse_cross_schema_with_setup(
        &url,
        "pack_cross_rule",
        "cross_schema_rule",
        |target| format!("CREATE TABLE \"{target}\".ruled (id BIGINT PRIMARY KEY);"),
        |target| {
            format!(
                "CREATE TABLE {{schema}}.kept_rule (id BIGINT);\n\
                 CREATE RULE escaped_rule AS ON DELETE TO \"{target}\".ruled DO NOTHING;"
            )
        },
    )
    .await;
    assert!(
        message.contains(&format!("rule escaped_rule on {target}.ruled")),
        "{message}"
    );
    let left_rules = count(
        &mut store,
        &format!(
            "SELECT count(*) FROM pg_catalog.pg_rewrite r \
             JOIN pg_catalog.pg_class c ON c.oid = r.ev_class \
             JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
             WHERE n.nspname = '{target}' AND r.rulename = 'escaped_rule'"
        ),
    )
    .await;
    assert_eq!(left_rules, 0, "the rule must not survive the refusal");
    let schema = store.schema().to_owned();
    assert_eq!(
        relations_named(&mut store, &schema, "kept_rule").await,
        0,
        "the whole migration rolls back"
    );
    drop_schema(&mut store).await;
    drop_schema(&mut other).await;
}

#[tokio::test]
async fn a_large_object_created_in_a_migration_is_refused_and_rolled_back() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("pack_lo");
    let mut store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open");

    const LO_MIGRATIONS: &[PackPostgresMigration] = &[PackPostgresMigration {
        version: 1,
        name: "create_large_object",
        text: "CREATE TABLE {schema}.kept_lo (id BIGINT);\n\
               SELECT pg_catalog.lo_create(0);",
    }];

    let error = store
        .apply_pack_migrations("lo_pack", LO_MIGRATIONS)
        .await
        .expect_err("a schema-less large object must be refused");
    match error {
        StorageError::InvalidInput {
            capability: StorageCapability::Sql,
            operation,
            message,
        } => {
            assert_eq!(operation, PACK_MIGRATE);
            assert!(message.contains("large object"), "{message}");
            assert!(message.contains("create_large_object"), "{message}");
        }
        other => panic!("expected an invalid-input refusal, got {other:?}"),
    }
    assert_eq!(
        relations_named(&mut store, &schema, "kept_lo").await,
        0,
        "the whole migration rolls back"
    );
    assert!(store
        .applied_pack_migrations("lo_pack")
        .await
        .expect("ledger")
        .is_empty());

    drop_schema(&mut store).await;
}

#[tokio::test]
async fn a_schema_name_requiring_quoting_passes_the_catalog_check() {
    let Some(url) = live_url() else { return };
    // `asymmetric` is a Postgres reserved keyword made of lowercase ASCII letters, so
    // `validate_postgres_schema_name` accepts it while `pg_identify_object` returns `"asymmetric"`
    // with double quotes in both `.schema` and `.identity`.
    let schema = "asymmetric";
    let mut store = PostgresStore::open(&url, schema, OpenMode::ReadWrite)
        .await
        .expect("open reserved-keyword schema");

    let quoted: String = {
        let tx = store.read_transaction().await.expect("read tx");
        let rows = tx
            .query_typed(
                "SELECT pg_catalog.quote_ident($1)",
                &[(&schema, Type::TEXT)],
            )
            .await
            .expect("quote_ident");
        let value: String = rows[0].get(0);
        tx.commit().await.expect("commit read");
        value
    };
    assert_eq!(
        quoted,
        format!("\"{schema}\""),
        "test schema name must be one Postgres quotes"
    );

    const QUOTED_SCHEMA_V1: &[PackPostgresMigration] = &[PackPostgresMigration {
        version: 1,
        name: "quoted_schema_objects",
        text: "CREATE TABLE {schema}.items (id BIGINT PRIMARY KEY, val INT NOT NULL DEFAULT 1);\n\
               CREATE VIEW {schema}.items_v AS SELECT id, val FROM {schema}.items;\n\
               COMMENT ON SCHEMA \"asymmetric\" IS 'reserved keyword schema';",
    }];

    store
        .apply_pack_migrations("quoted_pack", QUOTED_SCHEMA_V1)
        .await
        .expect("objects in a schema requiring quoting must compare by raw name");
    assert_eq!(
        store
            .applied_pack_migrations("quoted_pack")
            .await
            .expect("ledger")
            .len(),
        1
    );
    assert_eq!(relations_named(&mut store, schema, "items_v").await, 1);

    drop_schema(&mut store).await;
}
