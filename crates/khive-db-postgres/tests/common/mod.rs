#![cfg(feature = "postgres")]
#![allow(dead_code)]

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use khive_db_postgres::{PostgresStore, PostgresStores};
use khive_storage::PostgresUrl;

pub fn live_url() -> Option<PostgresUrl> {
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

/// A database on the server of [`live_url`] that does not have the pgvector extension, opened by a
/// role that cannot create it. Unset means the tests that need it are skipped, unless
/// `KHIVE_TEST_POSTGRES_REQUIRED=1` asks for every live test to run.
pub fn live_url_without_vector() -> Option<PostgresUrl> {
    match std::env::var("KHIVE_TEST_POSTGRES_NO_VECTOR_URL") {
        Ok(text) if !text.is_empty() => Some(
            PostgresUrl::parse(&text).expect("KHIVE_TEST_POSTGRES_NO_VECTOR_URL is a Postgres URL"),
        ),
        _ => {
            assert!(
                std::env::var("KHIVE_TEST_POSTGRES_REQUIRED").as_deref() != Ok("1"),
                "KHIVE_TEST_POSTGRES_REQUIRED=1 is set and KHIVE_TEST_POSTGRES_NO_VECTOR_URL is not"
            );
            None
        }
    }
}

/// A schema name no other test or run uses.
pub fn fresh_schema(label: &str) -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.subsec_nanos())
        .unwrap_or(0);
    format!(
        "khive_test_{label}_{}_{nanos}_{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

pub async fn drop_schema(store: &mut PostgresStore) {
    let statement = format!("DROP SCHEMA IF EXISTS \"{}\" CASCADE", store.schema());
    let transaction = store
        .write_transaction("test_cleanup")
        .await
        .expect("cleanup");
    transaction
        .batch_execute(&statement)
        .await
        .expect("drop the schema");
    transaction.commit().await.expect("commit the drop");
}

pub async fn count(store: &mut PostgresStore, query: &str) -> i64 {
    let transaction = store.read_transaction().await.expect("read");
    let rows = transaction.query_typed(query, &[]).await.expect(query);
    let value: i64 = rows[0].get(0);
    transaction.commit().await.expect("commit the read");
    value
}

/// Take a writer claim on `stores` for `project` with `label` and a generous test lease.
pub async fn take_test_claim(stores: &PostgresStores, project: &str, label: &str) {
    stores
        .take_writer_claim(project, label, Duration::from_secs(60))
        .await
        .expect("take test writer claim");
}
