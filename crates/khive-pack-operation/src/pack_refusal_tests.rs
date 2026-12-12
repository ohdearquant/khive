//! A refusal raised inside a unit comes back as that refusal whichever writer ran the unit: the
//! SQLite writer wraps the unit's error in its report of the request it rolled back, and the
//! Postgres writer gives the unit's error back as it is.

use khive_types::ErrorKind;

use super::*;
use crate::definition::Refusal;

fn held() -> Refusal {
    Refusal::new(
        "operation_present",
        "the operation is held in this namespace",
    )
}

/// The refusal as `run_unit` gives it: an invalid input naming the verb and carrying the code.
fn assert_given(error: &StorageError) {
    let unit = unit_refusal(error).unwrap_or_else(|| panic!("recovered from {error:?}"));
    assert_eq!(unit.verb, "operation.import_records");
    assert_eq!(unit.refusal, held());
    let RuntimeError::Khive(raised) = refusal_error(&unit.verb, unit.refusal.clone()) else {
        panic!("a structured invalid input");
    };
    assert_eq!(raised.kind(), ErrorKind::InvalidInput);
    assert_eq!(
        raised.details().and_then(|details| details.get("refusal")),
        Some("operation_present")
    );
}

/// The unit's own error, as the Postgres writer returns it.
#[test]
fn the_unit_error_returned_as_it_is_is_the_refusal() {
    assert_given(&refuse("operation.import_records", held()));
}

/// Any other storage error is no refusal.
#[test]
fn a_storage_failure_is_no_refusal() {
    let error = StorageError::driver(
        StorageCapability::Sql,
        "operation.import_records".to_owned(),
        std::io::Error::other("connection reset"),
    );
    assert!(unit_refusal(&error).is_none(), "{error:?}");
}

#[cfg(feature = "postgres")]
mod postgres {
    use std::time::Duration;

    use khive_db_postgres::{OpenMode, OpenOptions, PostgresStore, PostgresStores};
    use khive_storage::{AtomicUnitOp, PostgresUrl};

    use super::*;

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

    async fn schema_exists(store: &mut PostgresStore) -> bool {
        // The schema name comes from the test's UUID and passes store validation.
        let query = format!(
            "SELECT EXISTS (SELECT 1 FROM pg_catalog.pg_namespace WHERE nspname = '{}')",
            store.schema()
        );
        let tx = store.read_transaction().await.expect("read the catalog");
        let rows = tx
            .query_typed(&query, &[])
            .await
            .expect("check the test schema");
        tx.commit().await.expect("finish the catalog read");
        rows[0].get(0)
    }

    async fn run_refusal(
        url: PostgresUrl,
        before_claim: fn(),
    ) -> Result<StorageError, tokio::task::JoinError> {
        let schema = format!("khive_op_refusal_{}", uuid::Uuid::new_v4().simple());
        // Own a fresh schema and its cleanup connection before any writer setup can panic.
        let mut cleanup = PostgresStore::create(&url, &schema, &OpenOptions::default())
            .await
            .expect("create the test schema");
        let target = schema.clone();
        let outcome = tokio::spawn(async move {
            let store = PostgresStore::open(&url, &target, OpenMode::ReadWrite)
                .await
                .expect("open the store");
            let stores = PostgresStores::new(store);
            before_claim();
            stores
                .take_writer_claim(&target, "refusal-test", Duration::from_secs(60))
                .await
                .expect("writer claim");
            let op: AtomicUnitOp = Box::new(|_writer| {
                Box::pin(async move { Err(refuse("operation.import_records", held())) })
            });
            let Err(error) = stores.sql_access().atomic_unit(op).await else {
                panic!("the unit refused and the writer committed it");
            };
            error
        })
        .await;

        // The worker has released its store, including on unwind. Keep its result
        // intact until the supervisor has dropped the schema and checked the catalog.
        cleanup
            .drop_schema_checked(&schema)
            .await
            .expect("drop the schema");
        assert!(
            !schema_exists(&mut cleanup).await,
            "test schema survived cleanup"
        );
        outcome
    }

    /// The Postgres writer rolls back the unit and returns its original refusal.
    #[tokio::test]
    async fn a_refusal_inside_a_postgres_unit_is_the_refusal() {
        let Some(url) = live_url() else {
            return;
        };
        let error = run_refusal(url, || {})
            .await
            .unwrap_or_else(|error| std::panic::resume_unwind(error.into_panic()));
        assert_given(&error);
    }

    #[tokio::test]
    async fn a_panic_before_the_writer_claim_leaves_no_test_schema() {
        struct ClaimSetup;
        let Some(url) = live_url() else {
            return;
        };
        let error = run_refusal(url, || std::panic::panic_any(ClaimSetup))
            .await
            .expect_err("the claim setup must panic");
        assert!(error.into_panic().is::<ClaimSetup>());
    }
}
