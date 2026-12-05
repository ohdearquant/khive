use std::any::Any;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Instant;

use async_trait::async_trait;
use khive_storage::{
    AtomicUnitOp, SqlAccess, SqlReader, SqlWriter, StorageCapability, StorageError, StorageResult,
};

#[derive(Default)]
struct MinimalSqlAccess {
    acquisitions: AtomicUsize,
}

impl MinimalSqlAccess {
    fn unavailable(&self, operation: &'static str) -> StorageError {
        self.acquisitions.fetch_add(1, Ordering::SeqCst);
        StorageError::Unsupported {
            capability: StorageCapability::Sql,
            operation: operation.into(),
            message: "fixture has no database".into(),
        }
    }
}

#[async_trait]
impl SqlAccess for MinimalSqlAccess {
    async fn reader(&self) -> StorageResult<Box<dyn SqlReader>> {
        Err(self.unavailable("reader"))
    }

    async fn writer(&self) -> StorageResult<Box<dyn SqlWriter>> {
        Err(self.unavailable("writer"))
    }

    async fn atomic_unit(&self, _op: AtomicUnitOp) -> StorageResult<Box<dyn Any + Send>> {
        Err(self.unavailable("atomic_unit"))
    }
}

#[tokio::test]
async fn optional_copy_default_refuses_without_acquiring_database_handles() {
    let concrete = Arc::new(MinimalSqlAccess::default());
    let sql: Arc<dyn SqlAccess> = concrete.clone();
    let error = sql
        .copy_database(Path::new("unused-destination.db"), Instant::now())
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        StorageError::Unsupported {
            capability: StorageCapability::Sql,
            operation,
            ..
        } if operation == "copy_database"
    ));
    assert_eq!(concrete.acquisitions.load(Ordering::SeqCst), 0);
}
