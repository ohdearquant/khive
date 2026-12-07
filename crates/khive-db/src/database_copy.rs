//! ADR-100's bounded database copy. Scheduling and backup configuration stay host-owned.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use khive_storage::{DatabaseCopy, StorageCapability, StorageError, StorageResult};

use crate::pool::ConnectionPool;

const OPERATION: &str = "copy_database";
const HOLDER_LABEL: &str = "database-copy";

#[cfg(any(unix, windows))]
mod deadline;
#[cfg(any(unix, windows))]
mod destination;
#[cfg(any(unix, windows))]
mod run;
#[cfg(all(test, any(unix, windows)))]
mod tests;

pub(crate) async fn copy(
    pool: Arc<ConnectionPool>,
    destination: PathBuf,
    deadline: Instant,
) -> StorageResult<DatabaseCopy> {
    #[cfg(any(unix, windows))]
    {
        #[cfg(test)]
        let hooks = tests::take_hooks();
        tokio::task::spawn_blocking(move || {
            run::copy(
                &pool,
                destination,
                deadline,
                #[cfg(test)]
                hooks,
            )
        })
        .await
        .map_err(|error| StorageError::driver(StorageCapability::Sql, OPERATION, error))?
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (pool, destination, deadline);
        Err(unsupported(
            "database copies require opened-file identity support",
        ))
    }
}

fn unsupported(message: &str) -> StorageError {
    StorageError::Unsupported {
        capability: StorageCapability::Sql,
        operation: OPERATION.into(),
        message: message.into(),
    }
}

fn invalid(message: impl Into<String>) -> StorageError {
    StorageError::InvalidInput {
        capability: StorageCapability::Sql,
        operation: OPERATION.into(),
        message: message.into(),
    }
}

fn check_deadline(deadline: Instant) -> StorageResult<()> {
    if Instant::now() >= deadline {
        Err(StorageError::Timeout {
            operation: OPERATION.into(),
        })
    } else {
        Ok(())
    }
}

fn driver(error: impl std::error::Error + Send + Sync + 'static) -> StorageError {
    StorageError::driver(StorageCapability::Sql, OPERATION, error)
}
