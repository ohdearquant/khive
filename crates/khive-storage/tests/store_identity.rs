use std::any::Any;

use async_trait::async_trait;
use khive_storage::{
    same_store, AtomicUnitOp, SqlAccess, SqlReader, SqlWriter, StorageCapability, StorageError,
    StorageResult,
};

fn unavailable(operation: &'static str) -> StorageError {
    StorageError::Unsupported {
        capability: StorageCapability::Sql,
        operation: operation.into(),
        message: "fixture has no database".into(),
    }
}

/// A store that names the identity it is given.
struct Named(Option<&'static str>);

#[async_trait]
impl SqlAccess for Named {
    fn store_identity(&self) -> Option<String> {
        self.0.map(str::to_owned)
    }

    async fn reader(&self) -> StorageResult<Box<dyn SqlReader>> {
        Err(unavailable("reader"))
    }

    async fn writer(&self) -> StorageResult<Box<dyn SqlWriter>> {
        Err(unavailable("writer"))
    }

    async fn atomic_unit(&self, _op: AtomicUnitOp) -> StorageResult<Box<dyn Any + Send>> {
        Err(unavailable("atomic_unit"))
    }
}

/// A store that keeps the trait's default identity.
struct Unnamed;

#[async_trait]
impl SqlAccess for Unnamed {
    async fn reader(&self) -> StorageResult<Box<dyn SqlReader>> {
        Err(unavailable("reader"))
    }

    async fn writer(&self) -> StorageResult<Box<dyn SqlWriter>> {
        Err(unavailable("writer"))
    }

    async fn atomic_unit(&self, _op: AtomicUnitOp) -> StorageResult<Box<dyn Any + Send>> {
        Err(unavailable("atomic_unit"))
    }
}

#[test]
fn equal_identities_are_one_store_and_a_missing_identity_is_never_the_same() {
    let a = Named(Some("postgres://db.example:5432/khive#tenant_a"));
    let a_again = Named(Some("postgres://db.example:5432/khive#tenant_a"));
    let b = Named(Some("postgres://db.example:5432/khive#tenant_b"));
    let none = Named(None);

    assert!(same_store(&a, &a));
    assert!(same_store(&a, &a_again));
    assert!(!same_store(&a, &b));
    assert!(!same_store(&a, &none));
    assert!(!same_store(&none, &a));
    assert!(
        !same_store(&none, &none),
        "a store that names no identity is not the same store even as itself"
    );

    let unnamed = Unnamed;
    assert_eq!(
        unnamed.store_identity(),
        None,
        "the trait default names none"
    );
    assert!(!same_store(&unnamed, &unnamed));
    assert!(!same_store(&unnamed, &a));
}
