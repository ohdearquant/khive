use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

pub(super) const RETENTION_MAX_BYTES: u64 = 256 * 1024 * 1024;

/// The lock serializes rotation, pruning and regular-file appends across
/// writers in this directory. It is never taken on the database caller path.
pub(super) struct DirectoryRetention {
    dir: PathBuf,
    lock_file: File,
    max_bytes: u64,
}

impl DirectoryRetention {
    pub(super) fn open(dir: &Path, max_bytes: u64) -> io::Result<Self> {
        let lock_file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join(".writer_timeouts.lock"))?;
        Ok(Self {
            dir: dir.to_owned(),
            lock_file,
            max_bytes,
        })
    }

    pub(super) fn lock(&self) -> io::Result<LockedRetention<'_>> {
        self.lock_file.lock()?;
        Ok(LockedRetention(self))
    }
}

pub(super) struct LockedRetention<'a>(&'a DirectoryRetention);

impl LockedRetention<'_> {
    /// Make room for a whole row. Every regular sink file counts, including
    /// live files owned by other writers. Only rotated files can be evicted.
    pub(super) fn make_room(&self, incoming_bytes: u64) -> io::Result<bool> {
        let DirectoryRetention { dir, max_bytes, .. } = self.0;
        if incoming_bytes > *max_bytes {
            return Ok(false);
        }
        let mut total = u128::from(incoming_bytes);
        let mut rotated = Vec::new();
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(kind) = name.to_str().and_then(sink_file_kind) else {
                continue;
            };
            let metadata = match entry.metadata() {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            if !metadata.is_file() {
                continue;
            }
            let bytes = u128::from(metadata.len());
            total += bytes;
            if kind == SinkFileKind::Rotated {
                rotated.push((metadata.modified()?, entry.path(), bytes));
            }
        }
        let limit = u128::from(*max_bytes);
        if total <= limit {
            return Ok(true);
        }
        rotated.sort_unstable();
        for (_, path, bytes) in rotated {
            match fs::remove_file(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound && !path.try_exists()? => {}
                Err(error) => return Err(error),
            }
            total -= bytes;
            if total <= limit {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

impl Drop for LockedRetention<'_> {
    fn drop(&mut self) {
        let _ = self.0.lock_file.unlock();
    }
}

#[derive(PartialEq, Eq)]
enum SinkFileKind {
    Live,
    Rotated,
}

fn sink_file_kind(name: &str) -> Option<SinkFileKind> {
    let stem = name
        .strip_prefix("writer_timeouts.")?
        .strip_suffix(".ndjson")?;
    if let Some((pid, rotation)) = stem.split_once(".r") {
        (decimal(pid) && decimal(rotation)).then_some(SinkFileKind::Rotated)
    } else {
        decimal(stem).then_some(SinkFileKind::Live)
    }
}

fn decimal(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit())
}
