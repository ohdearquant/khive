use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::Instant;

use khive_storage::{tx_registry, DatabaseCopy, StorageResult};

use crate::file_identity::DatabaseFileIdentity;
use crate::pool::{ConnectionPool, StandaloneReaderPurpose};

use super::deadline::Deadline;
use super::destination::Destination;
use super::{check_deadline, driver, invalid, unsupported, HOLDER_LABEL};

static ACTIVE: LazyLock<Mutex<HashSet<DatabaseFileIdentity>>> = LazyLock::new(Mutex::default);

struct ActiveCopy(DatabaseFileIdentity);
impl ActiveCopy {
    fn acquire(identity: DatabaseFileIdentity) -> StorageResult<Self> {
        if !ACTIVE
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(identity)
        {
            return Err(invalid(
                "a database copy is already running for this source",
            ));
        }
        Ok(Self(identity))
    }
}
impl Drop for ActiveCopy {
    fn drop(&mut self) {
        ACTIVE
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&self.0);
    }
}

pub(super) fn copy(
    pool: &ConnectionPool,
    requested: PathBuf,
    deadline: Instant,
    #[cfg(test)] hooks: super::tests::Hooks,
) -> StorageResult<DatabaseCopy> {
    let source = pool
        .canonical_path()
        .ok_or_else(|| unsupported("in-memory databases cannot be copied"))?;
    if pool.config().code_map_vfs.is_some() {
        return Err(unsupported(
            "governed code maps are excluded from database copies",
        ));
    }
    check_deadline(deadline)?;
    let identity = pool
        .opened_file_identity_record()
        .ok_or_else(|| unsupported("source has no opened-file identity"))?;
    let _active = ActiveCopy::acquire(identity)?;
    let mut destination = Destination::create(&requested, source)?;
    let result = (|| {
        #[cfg(test)]
        hooks.after_create(destination.path());
        destination.verify()?;
        check_deadline(deadline)?;
        {
            let _holder = tx_registry::register_scoped(Some(HOLDER_LABEL.into()), pool.origin());
            let mut conn = pool
                .open_standalone_reader(StandaloneReaderPurpose::DatabaseCopy)
                .map_err(driver)?;
            let _timer = Deadline::start(&conn, deadline)?;
            conn.busy_timeout(deadline.saturating_duration_since(Instant::now()))
                .map_err(driver)?;
            #[cfg(test)]
            hooks.after_open(&mut conn);
            let synchronous: i64 = conn
                .pragma_query_value(None, "synchronous", |row| row.get(0))
                .map_err(driver)?;
            let query_only: bool = conn
                .pragma_query_value(None, "query_only", |row| row.get(0))
                .map_err(driver)?;
            if !(1..=3).contains(&synchronous) || query_only || !conn.is_autocommit() {
                return Err(invalid("database copy requires synchronous NORMAL/FULL/EXTRA, query_only off and no transaction"));
            }
            #[cfg(test)]
            let progress = hooks.progress.clone();
            conn.progress_handler(
                1000,
                Some(move || {
                    #[cfg(test)]
                    if let Some(progress) = &progress {
                        progress();
                    }
                    Instant::now() >= deadline
                }),
            )
            .map_err(driver)?;
            destination.verify()?;
            check_deadline(deadline)?;
            #[cfg(test)]
            hooks.before_execute(destination.path());
            destination.begin_statement();
            let copied = conn.execute(
                include_str!("../../sql/database_copy.sql"),
                [SqlitePath(destination.path())],
            );
            check_deadline(deadline)?;
            copied.map_err(driver)?;
            #[cfg(test)]
            hooks.after_statement(destination.path());
            destination.verify()?;
        }
        let completed = destination.complete()?;
        check_deadline(deadline)?;
        destination.retain_completed();
        Ok(completed)
    })();
    if let Err(error) = result {
        destination
            .cleanup()
            .map_err(|cleanup| driver(std::io::Error::other(format!("{error}; {cleanup}"))))?;
        return Err(error);
    }
    result
}

struct SqlitePath<'a>(&'a Path);

impl rusqlite::types::ToSql for SqlitePath<'_> {
    fn to_sql(&self) -> rusqlite::Result<rusqlite::types::ToSqlOutput<'_>> {
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            Ok(rusqlite::types::ToSqlOutput::Borrowed(
                rusqlite::types::ValueRef::Text(self.0.as_os_str().as_bytes()),
            ))
        }
        #[cfg(windows)]
        {
            let text = self
                .0
                .to_str()
                .ok_or_else(|| rusqlite::Error::InvalidPath(self.0.to_owned()))?;
            Ok(rusqlite::types::ToSqlOutput::Borrowed(
                rusqlite::types::ValueRef::Text(text.as_bytes()),
            ))
        }
    }
}
