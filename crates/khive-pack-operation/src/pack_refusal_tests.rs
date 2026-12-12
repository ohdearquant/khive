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

    use khive_db_postgres::{OpenMode, PostgresStore, PostgresStores};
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

    /// A unit run by the Postgres writer that refuses inside its transaction: the writer rolls
    /// the transaction back and returns the unit's error, which is the refusal.
    #[tokio::test]
    async fn a_refusal_inside_a_postgres_unit_is_the_refusal() {
        let Some(url) = live_url() else {
            return;
        };
        let schema = format!("khive_op_refusal_{}", uuid::Uuid::new_v4().simple());
        let store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open the store");
        let stores = PostgresStores::new(store);
        stores
            .take_writer_claim(&schema, "refusal-test", Duration::from_secs(60))
            .await
            .expect("writer claim");
        let op: AtomicUnitOp = Box::new(|_writer| {
            Box::pin(async move { Err(refuse("operation.import_records", held())) })
        });
        let outcome = stores.sql_access().atomic_unit(op).await;

        drop(stores);
        let mut cleanup = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open the store to drop the schema");
        let drop_schema = format!("DROP SCHEMA IF EXISTS \"{schema}\" CASCADE");
        let transaction = cleanup
            .write_transaction("test_cleanup")
            .await
            .expect("cleanup transaction");
        transaction
            .batch_execute(&drop_schema)
            .await
            .expect("drop the schema");
        transaction.commit().await.expect("commit the drop");

        let Err(error) = outcome else {
            panic!("the unit refused and the writer committed it");
        };
        assert_given(&error);
    }
}
