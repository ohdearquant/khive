//! `PostgresStore::create` against a live Postgres: it creates and migrates an absent schema and
//! refuses one that exists, whatever it holds. These tests read the database URL from
//! `KHIVE_TEST_POSTGRES_URL`; without it they return at once, unless
//! `KHIVE_TEST_POSTGRES_REQUIRED=1` is set, which makes a missing URL fail every test so a
//! skipped run cannot pass. Each test drops every schema it made.

#![cfg(feature = "postgres")]

mod common;

use common::{count, drop_schema, fresh_schema, live_url};
use khive_db_postgres::{OpenMode, OpenOptions, PostgresStore, LEDGER_TABLE, MIGRATIONS};
use khive_storage::StorageError;

fn assert_exists_refusal(result: Result<PostgresStore, StorageError>) {
    match result {
        Err(StorageError::Conflict {
            operation, message, ..
        }) => {
            assert_eq!(operation, "postgres_create_schema");
            assert_eq!(message, "the schema already exists");
        }
        Err(other) => panic!("expected the create refusal, got {other}"),
        Ok(_) => panic!("create opened a schema that already existed"),
    }
}

/// Run `statements` in one committed transaction on `admin`.
async fn execute(admin: &mut PostgresStore, statements: &str) {
    let transaction = admin
        .write_transaction("test_setup")
        .await
        .expect("setup transaction");
    transaction
        .batch_execute(statements)
        .await
        .expect("setup statements");
    transaction.commit().await.expect("commit the setup");
}

async fn tables_in(admin: &mut PostgresStore, schema: &str) -> i64 {
    count(
        admin,
        &format!("SELECT count(*) FROM information_schema.tables WHERE table_schema = '{schema}'"),
    )
    .await
}

#[tokio::test]
async fn create_makes_an_absent_schema_and_applies_every_migration() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("create_new");
    let mut store = PostgresStore::create(&url, &schema, &OpenOptions::default())
        .await
        .expect("create an absent schema");
    let held = store.applied_migrations().await.expect("ledger");
    let expected: Vec<(i64, String)> = MIGRATIONS
        .iter()
        .map(|migration| (migration.version, migration.checksum()))
        .collect();
    assert_eq!(held, expected);
    drop_schema(&mut store).await;
}

#[tokio::test]
async fn create_refuses_a_khive_schema_and_changes_nothing() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("create_khive");
    let mut existing = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open the schema first");
    let ledger_rows = format!("SELECT count(*) FROM \"{schema}\".{LEDGER_TABLE}");
    let before = count(&mut existing, &ledger_rows).await;
    assert_exists_refusal(PostgresStore::create(&url, &schema, &OpenOptions::default()).await);
    assert_eq!(count(&mut existing, &ledger_rows).await, before);
    drop_schema(&mut existing).await;
}

#[tokio::test]
async fn create_refuses_a_foreign_schema_and_leaves_its_table_untouched() {
    let Some(url) = live_url() else { return };
    let mut admin = PostgresStore::open(&url, &fresh_schema("create_admin"), OpenMode::ReadWrite)
        .await
        .expect("admin store");
    let foreign = fresh_schema("create_foreign");
    execute(
        &mut admin,
        &format!(
            "CREATE SCHEMA \"{foreign}\"; CREATE TABLE \"{foreign}\".kept (value integer); \
             INSERT INTO \"{foreign}\".kept VALUES (7)"
        ),
    )
    .await;
    assert_exists_refusal(PostgresStore::create(&url, &foreign, &OpenOptions::default()).await);
    assert_eq!(
        tables_in(&mut admin, &foreign).await,
        1,
        "no ledger or core table appeared"
    );
    assert_eq!(
        count(
            &mut admin,
            &format!("SELECT sum(value)::int8 FROM \"{foreign}\".kept")
        )
        .await,
        7
    );
    execute(&mut admin, &format!("DROP SCHEMA \"{foreign}\" CASCADE")).await;
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn create_refuses_an_empty_schema() {
    let Some(url) = live_url() else { return };
    let mut admin = PostgresStore::open(&url, &fresh_schema("create_admin"), OpenMode::ReadWrite)
        .await
        .expect("admin store");
    let empty = fresh_schema("create_empty");
    execute(&mut admin, &format!("CREATE SCHEMA \"{empty}\"")).await;
    assert_exists_refusal(PostgresStore::create(&url, &empty, &OpenOptions::default()).await);
    assert_eq!(
        tables_in(&mut admin, &empty).await,
        0,
        "nothing was migrated"
    );
    execute(&mut admin, &format!("DROP SCHEMA \"{empty}\"")).await;
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn two_concurrent_creates_give_one_store_and_one_refusal() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("create_race");
    let options = OpenOptions::default();
    let (first, second) = tokio::join!(
        PostgresStore::create(&url, &schema, &options),
        PostgresStore::create(&url, &schema, &options)
    );
    let (mut store, refused) = match (first, second) {
        (Ok(store), refused) | (refused, Ok(store)) => (store, refused),
        (Err(first), Err(second)) => panic!("both creates failed: {first}; {second}"),
    };
    assert_exists_refusal(refused);
    let rows = count(
        &mut store,
        &format!("SELECT count(*) FROM \"{schema}\".{LEDGER_TABLE}"),
    )
    .await;
    assert_eq!(rows, MIGRATIONS.len() as i64);
    drop_schema(&mut store).await;
}

#[tokio::test]
async fn the_create_refusal_carries_no_part_of_the_url() {
    let Some(url) = live_url() else { return };
    let raw = std::env::var("KHIVE_TEST_POSTGRES_URL").expect("the URL live_url read");
    let schema = fresh_schema("create_quiet");
    let mut existing = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open the schema first");
    let error = match PostgresStore::create(&url, &schema, &OpenOptions::default()).await {
        Err(error) => error,
        Ok(_) => panic!("create opened a schema that already existed"),
    };
    let shown = format!("{error} {error:?}");
    assert!(!shown.contains(&raw), "the refusal printed the URL");
    assert!(!shown.contains("postgres://") && !shown.contains("postgresql://"));
    drop_schema(&mut existing).await;
}
