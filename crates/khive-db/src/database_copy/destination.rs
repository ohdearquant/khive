use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};

use khive_storage::{DatabaseCopy, StorageResult};

use crate::file_identity::{
    database_file_identity, database_file_identity_from_file, DatabaseFileIdentity,
};

use super::{driver, invalid};

pub(super) fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

pub(super) struct Destination {
    path: PathBuf,
    file: File,
    identity: DatabaseFileIdentity,
    statement_started: bool,
    settled: bool,
}

impl Destination {
    pub(super) fn create(requested: &Path, source: &Path) -> StorageResult<Self> {
        Self::create_identified(requested, source, database_file_identity_from_file)
    }

    fn create_identified(
        requested: &Path,
        source: &Path,
        mut identify: impl FnMut(&File) -> std::io::Result<DatabaseFileIdentity>,
    ) -> StorageResult<Self> {
        if !requested.is_absolute() {
            return Err(invalid("database copy destination must be absolute"));
        }
        let name = requested
            .file_name()
            .ok_or_else(|| invalid("database copy destination needs a file name"))?;
        let parent = requested
            .parent()
            .ok_or_else(|| invalid("database copy destination needs a parent"))?
            .canonicalize()
            .map_err(driver)?;
        let path = parent.join(name);
        for suffix in ["", "-wal", "-shm", "-journal"] {
            if path == sidecar(source, suffix) {
                return Err(invalid(
                    "database copy destination names the source or a source sidecar",
                ));
            }
        }
        for suffix in ["", "-journal", "-wal", "-shm"] {
            let candidate = sidecar(&path, suffix);
            match std::fs::symlink_metadata(&candidate) {
                Ok(_) => {
                    return Err(invalid(format!(
                        "database copy destination exists: {}",
                        candidate.display()
                    )))
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(driver(error)),
            }
        }
        let mut options = OpenOptions::new();
        options.write(true).read(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(&path).map_err(driver)?;
        let identity = match identify(&file) {
            Ok(identity) => identity,
            Err(error) => {
                let failure = format!(
                    "cannot identify newly created copy destination {}: {error}",
                    path.display()
                );
                // One retry is only for safe cleanup, never permission to continue the copy.
                // If even the held handle cannot be identified, do not unlink by path alone.
                let identity = identify(&file).map_err(|cleanup| {
                    driver(std::io::Error::other(format!(
                        "{failure}; destination retained at {} because cleanup could not establish its identity: {cleanup}",
                        path.display()
                    )))
                })?;
                let mut created = Self {
                    path,
                    file,
                    identity,
                    statement_started: false,
                    settled: false,
                };
                return match created.cleanup() {
                    Ok(()) => Err(driver(std::io::Error::other(failure))),
                    Err(cleanup) => Err(driver(std::io::Error::other(format!(
                        "{failure}; {cleanup}"
                    )))),
                };
            }
        };
        Ok(Self {
            path,
            file,
            identity,
            statement_started: false,
            settled: false,
        })
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    fn names_owned_file(&self) -> std::io::Result<bool> {
        let metadata = match std::fs::symlink_metadata(&self.path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error),
        };
        Ok(metadata.is_file() && database_file_identity(&self.path)? == self.identity)
    }

    pub(super) fn verify(&self) -> StorageResult<()> {
        if !self.names_owned_file().map_err(driver)? {
            return Err(invalid("database copy destination identity changed"));
        }
        Ok(())
    }

    pub(super) fn complete(&mut self) -> StorageResult<DatabaseCopy> {
        self.verify()?;
        let size_bytes = self.file.metadata().map_err(driver)?.len();
        if size_bytes == 0 {
            return Err(invalid("database copy left its held destination empty"));
        }
        #[cfg(unix)]
        File::open(self.path.parent().expect("canonical parent"))
            .and_then(|directory| directory.sync_all())
            .map_err(driver)?;
        Ok(DatabaseCopy {
            destination: self.path.clone(),
            size_bytes,
        })
    }

    /// After this boundary SQLite may own the output journal. ADR-100's caller-owned
    /// directory assumption applies; this is not a hostile-directory ownership proof.
    pub(super) fn begin_statement(&mut self) {
        self.statement_started = true;
    }

    pub(super) fn retain_completed(&mut self) {
        self.settled = true;
    }

    pub(super) fn cleanup(&mut self) -> StorageResult<()> {
        self.settled = true;
        let mut failures = Vec::new();
        match self.names_owned_file() {
            Ok(true) => {
                if let Err(error) = std::fs::remove_file(&self.path) {
                    if error.kind() != std::io::ErrorKind::NotFound {
                        failures.push(format!("{}: {error}", self.path.display()));
                    }
                }
            }
            Ok(false) => {}
            Err(error) => failures.push(format!("{}: {error}", self.path.display())),
        }
        if self.statement_started {
            let journal = sidecar(&self.path, "-journal");
            if let Err(error) = std::fs::remove_file(&journal) {
                if error.kind() != std::io::ErrorKind::NotFound {
                    failures.push(format!("{}: {error}", journal.display()));
                }
            }
        }
        if failures.is_empty() {
            Ok(())
        } else {
            Err(driver(std::io::Error::other(format!(
                "database copy cleanup failed: {}",
                failures.join("; ")
            ))))
        }
    }
}

impl Drop for Destination {
    fn drop(&mut self) {
        if !self.settled {
            if let Err(error) = self.cleanup() {
                tracing::warn!(error = %error, "database copy cleanup failed during unwind");
            }
        }
    }
}

#[cfg(test)]
#[path = "destination_cleanup_tests.rs"]
mod tests;
