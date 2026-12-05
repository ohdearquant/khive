use std::fs::{self, File, OpenOptions, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

pub(super) const RETENTION_MAX_BYTES: u64 = 256 * 1024 * 1024;

/// The directory lock file, created owner-only.
pub(super) const LOCK_FILE_NAME: &str = ".writer_timeouts.lock";

/// How long a writer waits for the directory lock before it gives up on the
/// row. A holder that never lets go (a stopped process, another principal
/// that opened the lock file) then costs dropped rows, never a stuck writer
/// thread or a close that cannot finish.
pub(super) const LOCK_WAIT: Duration = Duration::from_millis(200);
const LOCK_POLL: Duration = Duration::from_millis(5);

/// The lock serializes rotation, pruning and regular-file appends across
/// writers in this directory. It is never taken on the database caller path,
/// and it is waited for at most [`LOCK_WAIT`].
pub(super) struct DirectoryRetention {
    dir: PathBuf,
    lock_file: File,
    max_bytes: u64,
}

impl DirectoryRetention {
    pub(super) fn open(dir: &Path, max_bytes: u64) -> io::Result<Self> {
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let lock_file = options.open(dir.join(LOCK_FILE_NAME))?;
        // A lock file left by an earlier build may be readable by others, and
        // any principal that can open it can hold the lock.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = lock_file.metadata()?.permissions().mode();
            if mode & 0o077 != 0 {
                lock_file.set_permissions(fs::Permissions::from_mode(0o600))?;
            }
        }
        Ok(Self {
            dir: dir.to_owned(),
            lock_file,
            max_bytes,
        })
    }

    /// Take the directory lock, waiting at most [`LOCK_WAIT`]. A lock still
    /// held elsewhere when the wait ends is `ErrorKind::TimedOut`.
    pub(super) fn lock(&self) -> io::Result<LockedRetention<'_>> {
        let deadline = Instant::now() + LOCK_WAIT;
        loop {
            match self.lock_file.try_lock() {
                Ok(()) => return Ok(LockedRetention(self)),
                Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                    thread::sleep(LOCK_POLL);
                }
                Err(TryLockError::WouldBlock) => {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "the writer timeout directory lock is held elsewhere",
                    ));
                }
                Err(TryLockError::Error(error)) => return Err(error),
            }
        }
    }
}

pub(super) struct LockedRetention<'a>(&'a DirectoryRetention);

impl LockedRetention<'_> {
    /// Make room for a whole row. Every regular sink file counts, including
    /// live files owned by other writers. Rotated files and live files left
    /// by exited writers can be evicted, oldest modification time first.
    pub(super) fn make_room(&self, incoming_bytes: u64) -> io::Result<bool> {
        let DirectoryRetention { dir, max_bytes, .. } = self.0;
        if incoming_bytes > *max_bytes {
            return Ok(false);
        }
        let mut total = u128::from(incoming_bytes);
        let mut evictable = Vec::new();
        let mut live = Vec::new();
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
            let candidate = (metadata.modified()?, entry.path(), bytes);
            match kind {
                SinkFileKind::Rotated => evictable.push(candidate),
                SinkFileKind::Live => live.push(candidate),
            }
        }
        let limit = u128::from(*max_bytes);
        if total <= limit {
            return Ok(true);
        }
        evictable.extend(
            live.into_iter()
                .filter(|(_, path, _)| writer_has_exited(path)),
        );
        evictable.sort_unstable();
        for (_, path, bytes) in evictable {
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

/// Lock a live sink file for as long as its writer appends to it. The
/// operating system releases the lock when the process exits, which is how
/// [`writer_has_exited`] tells a running writer's file from an abandoned one.
/// Called under the directory lock, before any peer can probe the new file.
pub(super) fn hold_live_file(file: &File) {
    // A file system without advisory locks leaves the file unlocked and
    // unprobeable, so peers keep it, as they did before locks were taken.
    let _ = file.try_lock();
}

/// A live file whose lock can be taken has no running writer. A file that
/// cannot be opened or probed is kept, and so is anything that is not a
/// regular file by the time it is opened: the name was listed as a regular
/// file, but it may since have been replaced, and the probe runs under the
/// directory lock, so it must never wait on what it opens.
fn writer_has_exited(path: &Path) -> bool {
    let Ok(file) = open_for_probe(path) else {
        return false;
    };
    if !file.metadata().is_ok_and(|metadata| metadata.is_file()) {
        return false;
    }
    file.try_lock().is_ok()
}

/// Open without blocking on a FIFO and without following a symbolic link.
#[cfg(unix)]
fn open_for_probe(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)
}

#[cfg(not(unix))]
fn open_for_probe(path: &Path) -> io::Result<File> {
    File::open(path)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lock_held_elsewhere_times_out_after_the_wait() {
        let temp = tempfile::tempdir().unwrap();
        let retention = DirectoryRetention::open(temp.path(), 1024).unwrap();
        drop(retention.lock().expect("an uncontended lock is acquired"));
        // A read-only handle is enough to hold the lock.
        let holder = File::open(temp.path().join(LOCK_FILE_NAME)).unwrap();
        holder.lock().unwrap();
        let started = Instant::now();
        let error = retention.lock().err().expect("the lock is held elsewhere");
        let waited = started.elapsed();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(waited >= LOCK_WAIT, "waited {waited:?}");
        assert!(waited < Duration::from_secs(5), "waited {waited:?}");
        holder.unlock().unwrap();
        assert!(retention.lock().is_ok(), "taken once released");
    }

    #[cfg(unix)]
    #[test]
    fn the_lock_file_is_owner_only_and_an_older_one_is_tightened() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(LOCK_FILE_NAME);
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        DirectoryRetention::open(temp.path(), 1024).unwrap();
        assert_eq!(mode(&path), 0o600);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(mode(&path), 0o644);
        DirectoryRetention::open(temp.path(), 1024).unwrap();
        assert_eq!(mode(&path), 0o600);
    }

    #[cfg(unix)]
    #[test]
    fn the_probe_never_waits_on_a_fifo_or_follows_a_link() {
        use std::os::unix::ffi::OsStrExt;
        let temp = tempfile::tempdir().unwrap();
        let fifo = temp.path().join("writer_timeouts.1.ndjson");
        let c_path = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
        // SAFETY: `c_path` is NUL-terminated; mkfifo creates a new node.
        let rc = unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) };
        assert_eq!(rc, 0, "mkfifo failed: {}", io::Error::last_os_error());
        let unlocked = temp.path().join("writer_timeouts.2.ndjson");
        fs::write(&unlocked, b"row\n").unwrap();
        let link = temp.path().join("writer_timeouts.3.ndjson");
        std::os::unix::fs::symlink(&unlocked, &link).unwrap();
        let (sender, receiver) = std::sync::mpsc::channel();
        let probed = [fifo, link, unlocked];
        thread::spawn(move || {
            let exited: Vec<bool> = probed.iter().map(|path| writer_has_exited(path)).collect();
            let _ = sender.send(exited);
        });
        let exited = receiver
            .recv_timeout(Duration::from_secs(5))
            .expect("the probe returns without waiting on what it opens");
        // The FIFO and the link are kept; the unlocked regular file is the
        // control, a file whose writer has exited.
        assert_eq!(exited, [false, false, true]);
    }
}
