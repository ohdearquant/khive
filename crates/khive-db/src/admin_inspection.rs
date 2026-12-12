//! Admin reads with explicit WAL shared-memory effects, separate from frozen-snapshot reads.

use std::path::{Path, PathBuf};

use rusqlite::Connection;
use thiserror::Error;

use crate::error::SqliteError;
use crate::migrations::{
    latest_schema_version, read_integrity, read_page_accounting, read_schema_version,
    validate_schema_is_current,
};
use crate::PageAccounting;

/// The opening policy used for this inspection, not proof that a writer is present or absent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdminInspectionAccess {
    /// Existing frozen-snapshot rules; rollback-journal files still use ordinary locking.
    Snapshot,
    /// Ordinary read-only WAL access after observing an existing writable shared-memory file.
    /// SQLite may update its reader slots. The shared-memory bytes are not immutable.
    WalReader,
}

/// A WAL cannot safely be inspected until its shared-memory index is supplied or recovered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdminRecoveryReason {
    /// Committed WAL contents may exist, but the shared-memory file is absent.
    MissingSharedMemory,
    /// The shared-memory path is not a nonempty readable regular file.
    UnusableSharedMemory,
}

/// An opening or schema-version failure. Callers can report one failed backend and continue.
#[derive(Debug, Error)]
pub enum AdminInspectionError {
    /// Neither ignoring the WAL nor rebuilding its index is permitted by this inspector.
    #[error("database {path:?} needs WAL recovery ({reason:?}); supply a complete frozen snapshot or recover a writable copy")]
    RecoveryRequired {
        /// The canonical database path whose WAL was observed.
        path: PathBuf,
        /// A structured refusal reason, independent of display wording.
        reason: AdminRecoveryReason,
    },
    /// Another file, SQLite, or schema-version failure; this never means version zero.
    #[error(transparent)]
    Unavailable(#[from] SqliteError),
}

/// Observations from one connection. Later diagnostic failures preserve the readable version.
#[derive(Debug)]
pub struct AdminInspection {
    /// The actual opening policy.
    pub access: AdminInspectionAccess,
    /// Zero only when SQLite successfully reports an absent or empty migration ledger.
    pub schema_version: u32,
    /// Canonical validation is attempted only at this build's current schema version.
    pub schema_validation_error: Option<SqliteError>,
    /// A page-accounting failure does not discard the schema result.
    pub pages: Result<PageAccounting, SqliteError>,
    /// Absent when not requested; a refused integrity read is retained as its own error.
    pub integrity: Option<Result<Vec<String>, SqliteError>>,
}

/// Inspect an existing database without migrations, checkpoints, or database/WAL writes.
///
/// # Process boundary
///
/// Run this path-based inspector in an external admin process that holds no SQLite connection
/// to the database or its sidecars, including through another path alias. This is a required
/// caller precondition, not a condition this function detects. The header and sidecar probes
/// open and close ordinary file handles; on POSIX, closing one can release that process's
/// SQLite locks on the same inode. Do not call this API from a daemon on its own open store.
/// A separate process may keep a writer open while the admin process inspects it.
///
/// A WAL file with an existing readable, writable shared-memory index uses SQLite's ordinary
/// read-only flags, never immutable mode. SQLite may update shared-memory reader slots; unlike
/// the existing snapshot inspectors, this API does not promise unchanged live SHM bytes.
/// Nonempty WAL without a usable SHM is refused before SQLite opens it. Other admitted cases
/// retain the existing snapshot opener's rules.
///
/// Sidecar checks observe filesystem metadata before open, not a lock on the directory or proof
/// of writer liveness. Concurrent replacement can race those observations. The `WalReader`
/// branch uses ordinary locking and reports open/read failures; the snapshot branch retains
/// its existing frozen-file requirement where it uses immutable mode. A writer can also commit
/// between diagnostic reads, so this report is not an atomic cross-diagnostic or cross-backend
/// snapshot.
pub fn inspect_database(
    path: &Path,
    include_integrity: bool,
) -> Result<AdminInspection, AdminInspectionError> {
    let (conn, access) = crate::pool::open_admin_inspection_connection(path)?;
    inspect_connection(&conn, access, include_integrity)
}

pub(crate) fn inspect_connection(
    conn: &Connection,
    access: AdminInspectionAccess,
    include_integrity: bool,
) -> Result<AdminInspection, AdminInspectionError> {
    let schema_version = read_schema_version(conn)?;
    let schema_validation_error = (schema_version == latest_schema_version())
        .then(|| validate_schema_is_current(conn).err())
        .flatten();
    Ok(AdminInspection {
        access,
        schema_version,
        schema_validation_error,
        pages: read_page_accounting(conn),
        integrity: include_integrity.then(|| read_integrity(conn)),
    })
}
