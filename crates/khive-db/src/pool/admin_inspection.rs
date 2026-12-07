use std::fs;
use std::path::Path;

use rusqlite::Connection;

use super::connection_setup::{reader_open_flags, sqlite_header_uses_wal, sqlite_sidecar_path};
use super::{mint_db_identity, open_read_only_snapshot_connection};
use crate::admin_inspection::{AdminInspectionAccess, AdminInspectionError, AdminRecoveryReason};
use crate::error::SqliteError;

fn metadata(path: &Path) -> Result<Option<fs::Metadata>, AdminInspectionError> {
    match fs::metadata(path) {
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(SqliteError::Io(error).into()),
    }
}

pub(crate) fn open_admin_inspection_connection(
    path: &Path,
) -> Result<(Connection, AdminInspectionAccess), AdminInspectionError> {
    let (_, physical_path) = mint_db_identity(path)?;
    if sqlite_header_uses_wal(&physical_path)? {
        let wal = sqlite_sidecar_path(&physical_path, "-wal");
        let shm = sqlite_sidecar_path(&physical_path, "-shm");
        let wal_metadata = metadata(&wal)?;
        let shm_metadata = metadata(&shm)?;
        if wal_metadata.as_ref().is_some_and(|value| !value.is_file()) {
            return Err(SqliteError::InvalidData(format!(
                "WAL inspection of {} requires a regular WAL sidecar at {}",
                physical_path.display(),
                wal.display(),
            ))
            .into());
        }
        let wal_has_bytes = wal_metadata.as_ref().is_some_and(|value| value.len() > 0);
        let usable_shm = shm_metadata.as_ref().is_some_and(|value| {
            value.is_file() && value.len() > 0 && fs::File::open(&shm).is_ok()
        });
        if wal_has_bytes && !usable_shm {
            return Err(AdminInspectionError::RecoveryRequired {
                path: physical_path,
                reason: if shm_metadata.is_none() {
                    AdminRecoveryReason::MissingSharedMemory
                } else {
                    AdminRecoveryReason::UnusableSharedMemory
                },
            });
        }
        if usable_shm
            && shm_metadata
                .as_ref()
                .is_some_and(|value| !value.permissions().readonly())
        {
            if !wal_metadata.as_ref().is_some_and(fs::Metadata::is_file) {
                return Err(SqliteError::InvalidData(format!(
                    "WAL inspection of {} requires its existing regular WAL sidecar {}",
                    physical_path.display(),
                    wal.display(),
                ))
                .into());
            }
            let conn = super::register_test_hooks(
                Connection::open_with_flags(&physical_path, reader_open_flags())
                    .map_err(SqliteError::from)?,
            )
            .map_err(SqliteError::from)?;
            #[cfg(any(unix, windows))]
            super::opened_sqlite_file_identity(&conn, &physical_path)?;
            #[cfg(feature = "namespace-trigram-proto")]
            super::connection_setup::register_namespace_trigram(&conn)?;
            return Ok((conn, AdminInspectionAccess::WalReader));
        }
    }
    Ok((
        open_read_only_snapshot_connection(&physical_path)?,
        AdminInspectionAccess::Snapshot,
    ))
}
