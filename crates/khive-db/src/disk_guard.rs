use std::collections::{HashMap, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::hash::{Hash, Hasher};
use std::marker::PhantomData;
use std::panic::Location;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use khive_storage::CapacityUnavailablePhase;
use parking_lot::{Condvar, Mutex};
use sha2::{Digest, Sha256};

use crate::error::SqliteError;

const LOCK_POLL_INTERVAL: Duration = Duration::from_millis(10);
const MAX_SYMLINK_DEPTH: usize = 40;
const LOCK_DIRECTORY_ADVICE: &str = "configure another absolute directory, writable by and \
    shared by every khive process of this deployment; set KHIVE_VOLUME_LOCK_DIR when using \
    the default directory resolver, or change the caller-supplied volume-lock directory setting";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum VolumeKey {
    #[cfg(unix)]
    UnixDevice(u64),
    #[cfg(windows)]
    WindowsSerial(u32),
    #[cfg(not(any(unix, windows)))]
    Unsupported,
}

#[derive(Debug, Clone)]
pub(crate) struct VolumeIdentity {
    key: VolumeKey,
    probe_path: PathBuf,
    volume_root: Option<PathBuf>,
}

impl PartialEq for VolumeIdentity {
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key
    }
}

impl Eq for VolumeIdentity {}

impl Hash for VolumeIdentity {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.key.hash(state);
    }
}

#[cfg(test)]
thread_local! {
    static RESOLVES_ON_THIS_THREAD: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How many times [`VolumeIdentity::resolve`] has run on the calling thread.
#[cfg(test)]
pub(crate) fn resolves_on_this_thread() -> usize {
    RESOLVES_ON_THIS_THREAD.with(std::cell::Cell::get)
}

impl VolumeIdentity {
    pub(crate) fn resolve(db_path: &Path) -> Result<Self, SqliteError> {
        #[cfg(test)]
        RESOLVES_ON_THIS_THREAD.with(|count| count.set(count.get() + 1));
        let probe_path = nearest_existing_canonical_ancestor(db_path)
            .map_err(|error| identity_error(format!("cannot resolve database volume: {error}")))?;
        let (key, volume_root) = volume_key(&probe_path)
            .map_err(|error| identity_error(format!("cannot identify database volume: {error}")))?;
        #[cfg(windows)]
        let probe_path = volume_root
            .clone()
            .ok_or_else(|| identity_error("Windows volume root is unavailable"))?;
        Ok(Self {
            key,
            probe_path,
            volume_root,
        })
    }

    /// Whether `db_path` is still on this volume, answered as
    /// `VolumeIdentity::resolve(db_path)? == *self` would answer it.
    ///
    /// Equality reads only the volume key. On Unix the key of a path that
    /// exists is the device id one `stat` returns, and `stat` follows symlinks
    /// as canonicalization does. `resolve` also canonicalizes the path and
    /// stats every ancestor to find the volume root, which this comparison
    /// never reads, and the write path asks it several times per write unit.
    /// A path that cannot be stat'ed, such as a database file not created yet
    /// or a dangling symlink, takes the full `resolve`, so those cases and
    /// every error keep their existing outcome.
    pub(crate) fn still_identifies(&self, db_path: &Path) -> Result<bool, SqliteError> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if let Ok(metadata) = fs::metadata(db_path) {
                return Ok(VolumeKey::UnixDevice(metadata.dev()) == self.key);
            }
        }
        Ok(Self::resolve(db_path)? == *self)
    }

    pub(crate) fn diagnostic_key(&self) -> String {
        match self.key {
            #[cfg(unix)]
            VolumeKey::UnixDevice(device) => format!("unix-device:{device}"),
            #[cfg(windows)]
            VolumeKey::WindowsSerial(serial) => format!("windows-volume-serial:{serial}"),
            #[cfg(not(any(unix, windows)))]
            VolumeKey::Unsupported => "unsupported".to_string(),
        }
    }

    pub(crate) fn probe_path(&self) -> &Path {
        &self.probe_path
    }

    pub(crate) fn volume_root(&self) -> Option<&Path> {
        self.volume_root.as_deref()
    }

    #[cfg(all(test, any(unix, windows)))]
    pub(crate) fn different_volume_for_test(&self) -> Self {
        let mut other = self.clone();
        other.key = match self.key {
            #[cfg(unix)]
            VolumeKey::UnixDevice(device) => VolumeKey::UnixDevice(device ^ 1),
            #[cfg(windows)]
            VolumeKey::WindowsSerial(serial) => VolumeKey::WindowsSerial(serial ^ 1),
        };
        other
    }

    pub(crate) fn lock_filename(&self) -> String {
        let mut digest = Sha256::new();
        digest.update(b"khive-sqlite-volume-lease-v1\0");
        match self.key {
            #[cfg(unix)]
            VolumeKey::UnixDevice(device) => {
                digest.update(b"unix\0");
                digest.update(device.to_be_bytes());
            }
            #[cfg(windows)]
            VolumeKey::WindowsSerial(serial) => {
                digest.update(b"windows\0");
                digest.update(serial.to_be_bytes());
            }
            #[cfg(not(any(unix, windows)))]
            VolumeKey::Unsupported => unreachable!("unsupported platforms cannot resolve a volume"),
        }
        let hash = digest.finalize();
        let suffix = hash[..16]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        format!("sqlite-volume-v1-{suffix}.lock")
    }

    #[track_caller]
    pub(crate) fn acquire(
        &self,
        deadline: Duration,
        lock_dir: Option<&Path>,
    ) -> Result<VolumeLease, LeaseRefusal> {
        let lock_dir = lock_dir.ok_or_else(|| {
            LeaseRefusal::Refused(lock_error(
                "writable SQLite pool has no configured volume-lock directory",
            ))
        })?;
        if !lock_dir.is_absolute() {
            return Err(LeaseRefusal::Refused(lock_error(
                "configured volume-lock directory is not absolute",
            )));
        }
        self.acquire_classified(deadline, lock_dir)
    }

    /// [`Self::acquire_classified`] with the refusal folded into its error,
    /// for the lease fixtures that assert on the typed error alone.
    #[cfg(test)]
    #[track_caller]
    fn acquire_in(&self, timeout: Duration, lock_dir: &Path) -> Result<VolumeLease, SqliteError> {
        self.acquire_classified(timeout, lock_dir)
            .map_err(SqliteError::from)
    }

    #[track_caller]
    fn acquire_classified(
        &self,
        timeout: Duration,
        lock_dir: &Path,
    ) -> Result<VolumeLease, LeaseRefusal> {
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or_else(|| LeaseRefusal::Refused(lock_error("volume lease deadline overflow")))?;
        fs::create_dir_all(lock_dir).map_err(|error| {
            LeaseRefusal::Refused(lock_error(format!(
                "cannot create volume-lock directory {lock_dir:?}: {error}; {LOCK_DIRECTORY_ADVICE}"
            )))
        })?;
        let lock_path = lock_dir.join(self.lock_filename());
        let process = acquire_process_slot(
            ProcessSlotKey::new(self.key, lock_dir),
            deadline,
            timeout,
            Location::caller(),
        )?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(|error| {
                LeaseRefusal::Refused(lock_error(format!(
                    "cannot open volume-lock file {lock_path:?}: {error}; {LOCK_DIRECTORY_ADVICE}"
                )))
            })?;
        #[cfg(any(unix, windows))]
        {
            lock_volume_file(&file, deadline, timeout)?;
            Ok(VolumeLease {
                _held: HeldLease {
                    file: Some(file),
                    process: Some(process),
                    class: None,
                    granted: Instant::now(),
                },
                _thread_bound: PhantomData,
            })
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = (file, process, lock_path, deadline);
            Err(LeaseRefusal::Refused(lock_error(
                "this platform has no advisory file-lock support",
            )))
        }
    }
}

/// Take the advisory lock on the volume's lock file. A free lock is taken at
/// the first try whatever the deadline: the in-process slot has already
/// decided whether this request may still try, and the time spent waiting
/// there or opening the file must not turn an uncontended lock into a
/// timeout. The deadline is checked only after a try finds the lock held.
#[cfg(any(unix, windows))]
fn lock_volume_file(file: &File, deadline: Instant, timeout: Duration) -> Result<(), LeaseRefusal> {
    loop {
        match fs4::FileExt::try_lock(file) {
            Ok(()) => return Ok(()),
            Err(fs4::TryLockError::WouldBlock) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(LeaseRefusal::TimedOut(lock_contended_error(format!(
                        "timed out after {} ms waiting for volume lease",
                        timeout.as_millis()
                    ))));
                }
                std::thread::sleep(remaining.min(LOCK_POLL_INTERVAL));
            }
            Err(fs4::TryLockError::Error(error)) => {
                return Err(LeaseRefusal::Refused(lock_error(format!(
                    "cannot acquire volume lease: {error}"
                ))));
            }
        }
    }
}

fn nearest_existing_canonical_ancestor(db_path: &Path) -> std::io::Result<PathBuf> {
    let mut candidate = if db_path.is_absolute() {
        db_path.to_path_buf()
    } else {
        std::env::current_dir()?.join(db_path)
    };
    let mut symlink_depth = 0;
    loop {
        match candidate.canonicalize() {
            Ok(canonical) => return Ok(canonical),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                match fs::symlink_metadata(&candidate) {
                    Ok(metadata) if metadata.file_type().is_symlink() => {
                        if symlink_depth == MAX_SYMLINK_DEPTH {
                            return Err(std::io::Error::new(
                                std::io::ErrorKind::InvalidInput,
                                "database path exceeds the symlink resolution limit",
                            ));
                        }
                        symlink_depth += 1;
                        let target = fs::read_link(&candidate)?;
                        candidate = if target.is_absolute() {
                            target
                        } else {
                            candidate.parent().unwrap_or(Path::new("/")).join(target)
                        };
                    }
                    Ok(_) => return Err(error),
                    Err(metadata_error)
                        if metadata_error.kind() == std::io::ErrorKind::NotFound =>
                    {
                        candidate = candidate.parent().map(Path::to_path_buf).ok_or_else(|| {
                            std::io::Error::new(
                                std::io::ErrorKind::NotFound,
                                "database path has no existing ancestor",
                            )
                        })?;
                    }
                    Err(metadata_error) => return Err(metadata_error),
                }
            }
            Err(error) => return Err(error),
        }
    }
}

#[cfg(unix)]
fn volume_key(probe_path: &Path) -> std::io::Result<(VolumeKey, Option<PathBuf>)> {
    use std::os::unix::fs::MetadataExt;

    let device = fs::metadata(probe_path)?.dev();
    let mut root = probe_path.to_path_buf();
    while let Some(parent) = root.parent() {
        match fs::metadata(parent) {
            Ok(metadata) if metadata.dev() == device => root = parent.to_path_buf(),
            Ok(_) => return Ok((VolumeKey::UnixDevice(device), Some(root))),
            Err(_) => return Ok((VolumeKey::UnixDevice(device), None)),
        }
    }
    Ok((VolumeKey::UnixDevice(device), Some(root)))
}

#[cfg(windows)]
fn volume_key(probe_path: &Path) -> std::io::Result<(VolumeKey, Option<PathBuf>)> {
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows_sys::Win32::Storage::FileSystem::{GetVolumeInformationW, GetVolumePathNameW};

    let path = probe_path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect::<Vec<_>>();
    let mut root = vec![0_u16; 32_768];
    // SAFETY: both buffers are valid and NUL-terminated where required.
    if unsafe { GetVolumePathNameW(path.as_ptr(), root.as_mut_ptr(), root.len() as u32) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let root_len = root.iter().position(|unit| *unit == 0).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "Windows volume root was not NUL-terminated",
        )
    })?;
    let mut serial = 0_u32;
    // SAFETY: GetVolumePathNameW produced the NUL-terminated root buffer.
    if unsafe {
        GetVolumeInformationW(
            root.as_ptr(),
            std::ptr::null_mut(),
            0,
            &mut serial,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            0,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error());
    }
    Ok((
        VolumeKey::WindowsSerial(serial),
        Some(PathBuf::from(OsString::from_wide(&root[..root_len]))),
    ))
}

#[cfg(not(any(unix, windows)))]
fn volume_key(_probe_path: &Path) -> std::io::Result<(VolumeKey, Option<PathBuf>)> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "this platform has no stable volume identity",
    ))
}

struct ProcessRegistry {
    slots: Mutex<HashMap<ProcessSlotKey, SlotState>>,
    available: Condvar,
}

#[derive(Default)]
struct SlotState {
    holder: Option<SlotHolder>,
    // Enqueue and grant under the same mutex, so a newly arriving request
    // cannot overtake a waiter after the previous holder releases the slot.
    waiters: VecDeque<ThreadId>,
}

/// The in-process slot a lease takes. Outside the workspace test marker it is
/// the volume alone, so every database on a volume serializes in this process
/// whatever its lock directory (ADR-154 section 3). Under
/// `KHIVE_TEST_HARNESS=1` it also carries the lock directory: a test that takes
/// its own lock namespace is then isolated from the rest of its test binary in
/// process, as its own lock file already isolates it across processes.
#[derive(Clone, PartialEq, Eq, Hash)]
struct ProcessSlotKey {
    volume: VolumeKey,
    harness_namespace: Option<PathBuf>,
}

impl ProcessSlotKey {
    fn new(volume: VolumeKey, lock_dir: &Path) -> Self {
        Self {
            volume,
            harness_namespace: harness_scoped_process_leases().then(|| lock_dir.to_path_buf()),
        }
    }
}

/// Whether in-process volume leases are scoped by lock directory, which only
/// the workspace test marker turns on. Read once per process.
pub fn harness_scoped_process_leases() -> bool {
    static SCOPED: OnceLock<bool> = OnceLock::new();
    *SCOPED.get_or_init(|| std::env::var(crate::pool::TEST_HARNESS_ENV).as_deref() == Ok("1"))
}

/// Who holds a volume's in-process slot: the thread, so a request from that
/// same thread is recognised as re-entry (`None` once the lease travels with
/// an operation across threads), and the call site, so the refusal can name
/// both ends.
struct SlotHolder {
    thread: Option<ThreadId>,
    site: &'static Location<'static>,
}

fn process_registry() -> &'static ProcessRegistry {
    static REGISTRY: OnceLock<ProcessRegistry> = OnceLock::new();
    REGISTRY.get_or_init(|| ProcessRegistry {
        slots: Mutex::new(HashMap::new()),
        available: Condvar::new(),
    })
}

struct ProcessSlot(ProcessSlotKey);

#[cfg(test)]
impl ProcessSlot {
    fn detach_from_thread(&self) {
        if let Some(holder) = process_registry()
            .slots
            .lock()
            .get_mut(&self.0)
            .and_then(|slot| slot.holder.as_mut())
        {
            holder.thread = None;
        }
    }
}

impl Drop for ProcessSlot {
    fn drop(&mut self) {
        let registry = process_registry();
        let mut slots = registry.slots.lock();
        if let Some(slot) = slots.get_mut(&self.0) {
            slot.holder = None;
            if slot.waiters.is_empty() {
                slots.remove(&self.0);
            }
        }
        drop(slots);
        registry.available.notify_all();
    }
}

/// A thread that already holds a volume's lease can never be granted it a
/// second time by waiting: the holder is the caller. That nesting fails at
/// once and says so. Another thread of this process holding the slot is
/// ordinary contention and waits for the deadline.
fn acquire_process_slot(
    key: ProcessSlotKey,
    deadline: Instant,
    timeout: Duration,
    requester: &'static Location<'static>,
) -> Result<ProcessSlot, LeaseRefusal> {
    let registry = process_registry();
    let current = std::thread::current().id();
    let mut slots = registry.slots.lock();
    if Instant::now() >= deadline {
        return Err(LeaseRefusal::TimedOut(lock_contended_error(format!(
            "volume lease deadline expired while waiting for in-process slot \
             (configured budget: {} ms)",
            timeout.as_millis()
        ))));
    }
    if let Some(holder) = slots.get(&key).and_then(|slot| slot.holder.as_ref()) {
        if holder.thread == Some(current) {
            return Err(LeaseRefusal::Refused(SqliteError::VolumeLeaseReentry {
                holder_site: holder.site.to_string(),
                requester_site: requester.to_string(),
            }));
        }
    }
    if let std::collections::hash_map::Entry::Vacant(entry) = slots.entry(key.clone()) {
        // An absent slot has no earlier waiter. Preserve the allocation-free
        // queue fast path for the ordinary uncontended acquisition.
        entry.insert(SlotState {
            holder: Some(SlotHolder {
                thread: Some(current),
                site: requester,
            }),
            waiters: VecDeque::new(),
        });
        return Ok(ProcessSlot(key));
    }
    // This synchronous acquire cannot have another pending acquire on the
    // same thread. Re-entry by the current holder was refused above.
    slots
        .entry(key.clone())
        .or_default()
        .waiters
        .push_back(current);
    loop {
        if Instant::now() >= deadline {
            let slot = slots.get_mut(&key).expect("queued volume lease slot");
            slot.waiters.retain(|waiter| *waiter != current);
            if slot.holder.is_none() && slot.waiters.is_empty() {
                slots.remove(&key);
            }
            drop(slots);
            registry.available.notify_all();
            return Err(LeaseRefusal::TimedOut(lock_contended_error(format!(
                "volume lease deadline expired while waiting for in-process slot \
                 (configured budget: {} ms)",
                timeout.as_millis()
            ))));
        }
        let slot = slots.get_mut(&key).expect("queued volume lease slot");
        if slot.holder.is_none() && slot.waiters.front() == Some(&current) {
            slot.waiters.pop_front();
            slot.holder = Some(SlotHolder {
                thread: Some(current),
                site: requester,
            });
            return Ok(ProcessSlot(key));
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        registry.available.wait_for(&mut slots, remaining);
    }
}

#[cfg(all(test, any(unix, windows)))]
mod fifo_tests;
mod lease_hold;

pub(crate) use lease_hold::{effective_class, lease_class_scope, lease_hold_snapshot, LeaseClass};
pub use lease_hold::{ScopedFuture, WriteClassContext};

/// A volume lease bound to the thread that took it. Re-entry detection keys
/// on that thread, so the lease must not move: it is `!Send`, which makes
/// holding it across an `.await` in a `Send` future, or handing it to another
/// thread, a compile error. Manual atomic operations keep it on their one
/// blocking owner thread through native settlement.
pub(crate) struct VolumeLease {
    _held: HeldLease,
    _thread_bound: PhantomData<*const ()>,
}

/// Test fixture for releasing thread attribution while retaining the lease.
/// Production write owners keep their lease on the thread that acquired it.
#[cfg(test)]
pub(crate) struct DetachedVolumeLease {
    _held: HeldLease,
}

#[cfg(test)]
impl VolumeLease {
    pub(crate) fn detach_from_thread(self) -> DetachedVolumeLease {
        if let Some(process) = &self._held.process {
            process.detach_from_thread();
        }
        DetachedVolumeLease { _held: self._held }
    }

    /// A lease that holds neither the advisory file lock nor the in-process
    /// slot: the no-lease arm of the lease-latency measurement.
    pub(crate) fn unheld_for_measurement() -> Self {
        Self {
            _held: HeldLease {
                file: None,
                process: None,
                class: None,
                granted: Instant::now(),
            },
            _thread_bound: PhantomData,
        }
    }
}

/// Set only in a child process of the lease-latency measurement, for its
/// no-lease arm; every lease that process requests is then unheld.
#[cfg(test)]
pub(crate) static SKIP_VOLUME_LEASE_FOR_MEASUREMENT: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

impl VolumeLease {
    /// Names what this lease was taken for; its hold time is recorded under
    /// that class when it drops. A lease never classified records nothing.
    pub(crate) fn classify(&mut self, class: LeaseClass) {
        self._held.class = Some(class);
    }
}

struct HeldLease {
    file: Option<File>,
    process: Option<ProcessSlot>,
    class: Option<LeaseClass>,
    granted: Instant,
}

impl Drop for HeldLease {
    fn drop(&mut self) {
        let held = self.granted.elapsed();
        // The advisory lock goes first, then the in-process slot, so a
        // waiter woken by the slot finds the file lock already free.
        if let Some(file) = self.file.take() {
            // A forked or duplicated descriptor can outlive this File, so
            // closing it alone does not necessarily release the shared lock.
            #[cfg(any(unix, windows))]
            if let Err(error) = fs4::FileExt::unlock(&file) {
                tracing::warn!(%error, "failed to unlock volume lease before closing its file");
            }
            drop(file);
        }
        self.process.take();
        // Recorded after release, so the record never lengthens the hold.
        if let Some(class) = self.class {
            lease_hold::record(class, held);
        }
    }
}

/// Why a volume lease was not granted. `TimedOut` is contention: another
/// writer held the volume until the guard deadline passed. `Refused` is every
/// lease that could not be attempted or was refused outright: no lock
/// directory, an unopenable lock file, a lock error, same-thread re-entry.
/// Both carry the typed error the caller returns; only the first is counted
/// and sunk as a writer timeout.
#[derive(Debug)]
pub(crate) enum LeaseRefusal {
    TimedOut(SqliteError),
    Refused(SqliteError),
}

impl From<LeaseRefusal> for SqliteError {
    fn from(refusal: LeaseRefusal) -> Self {
        match refusal {
            LeaseRefusal::TimedOut(error) | LeaseRefusal::Refused(error) => error,
        }
    }
}

fn identity_error(message: impl Into<String>) -> SqliteError {
    SqliteError::CapacityUnavailable {
        phase: CapacityUnavailablePhase::Identity,
        message: message.into(),
    }
}

fn lock_error(message: impl Into<String>) -> SqliteError {
    SqliteError::CapacityUnavailable {
        phase: CapacityUnavailablePhase::Lock,
        message: message.into(),
    }
}

fn lock_contended_error(message: impl Into<String>) -> SqliteError {
    SqliteError::CapacityUnavailable {
        phase: CapacityUnavailablePhase::LockContended,
        message: message.into(),
    }
}

#[cfg(all(test, any(unix, windows)))]
mod tests {
    use super::*;
    use std::collections::hash_map::DefaultHasher;
    use std::process::Command;

    fn hash(identity: &VolumeIdentity) -> u64 {
        let mut hasher = DefaultHasher::new();
        identity.hash(&mut hasher);
        hasher.finish()
    }

    // The process registry intentionally serializes every writable database
    // on a physical volume. Isolate these short-deadline lease tests from
    // unrelated parallel database tests while keeping each pair's key equal.
    fn isolated_test_key(which: u64) -> VolumeKey {
        #[cfg(unix)]
        {
            VolumeKey::UnixDevice(u64::MAX - which)
        }
        #[cfg(windows)]
        {
            VolumeKey::WindowsSerial(u32::MAX - which as u32)
        }
    }

    #[test]
    fn identity_and_lock_name_depend_only_on_volume_key() {
        let dir = tempfile::tempdir().unwrap();
        let first_parent = dir.path().join("first");
        let second_parent = dir.path().join("second");
        fs::create_dir(&first_parent).unwrap();
        fs::create_dir(&second_parent).unwrap();
        let first = VolumeIdentity::resolve(&first_parent.join("a.db")).unwrap();
        let second = VolumeIdentity::resolve(&second_parent.join("b.db")).unwrap();

        assert_ne!(first.probe_path(), second.probe_path());
        assert_eq!(first.key, second.key);
        assert_eq!(first, second);
        assert_eq!(hash(&first), hash(&second));
        assert_eq!(first.lock_filename(), second.lock_filename());

        let mut altered_metadata = first.clone();
        altered_metadata.probe_path = PathBuf::from("/diagnostic/path/only");
        altered_metadata.volume_root = None;
        assert_eq!(altered_metadata, first);
        assert_eq!(hash(&altered_metadata), hash(&first));
        assert_eq!(altered_metadata.lock_filename(), first.lock_filename());
    }

    #[test]
    fn same_volume_different_parents_share_one_bounded_lease() {
        let dir = tempfile::tempdir().unwrap();
        let first_parent = dir.path().join("first");
        let second_parent = dir.path().join("second");
        fs::create_dir(&first_parent).unwrap();
        fs::create_dir(&second_parent).unwrap();
        let mut first = VolumeIdentity::resolve(&first_parent.join("a.db")).unwrap();
        let mut second = VolumeIdentity::resolve(&second_parent.join("b.db")).unwrap();
        assert_eq!(first.key, second.key);
        first.key = isolated_test_key(1);
        second.key = first.key;
        let lock_dir = dir.path().join("locks");

        let held = first
            .acquire_in(Duration::from_millis(100), &lock_dir)
            .unwrap();
        // Another thread's hold is contention. The holder's own thread is
        // re-entry, covered by `same_thread_reentry_fails_before_the_deadline`.
        let error = std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    second
                        .acquire_in(Duration::from_millis(30), &lock_dir)
                        .map(drop)
                })
                .join()
                .unwrap()
        })
        .expect_err("same-volume lease must time out");
        assert!(
            matches!(
                &error,
                SqliteError::CapacityUnavailable {
                    phase: CapacityUnavailablePhase::LockContended,
                    message,
                } if message == "volume lease deadline expired while waiting for in-process slot \
                                 (configured budget: 30 ms)"
            ),
            "{error}"
        );
        drop(held);
        second
            .acquire_in(Duration::from_millis(100), &lock_dir)
            .expect("dropping the first lease releases both lock layers");
    }

    #[cfg(unix)]
    #[test]
    fn dropped_volume_lease_unlocks_while_duplicate_descriptor_remains_open() {
        let dir = tempfile::tempdir().unwrap();
        let mut identity = VolumeIdentity::resolve(&dir.path().join("a.db")).unwrap();
        identity.key = isolated_test_key(8);
        let lock_dir = dir.path().join("locks");
        let held = identity
            .acquire_in(Duration::from_secs(5), &lock_dir)
            .unwrap();
        let duplicate = held
            ._held
            .file
            .as_ref()
            .expect("a real lease owns its lock file")
            .try_clone()
            .unwrap();
        let probe = OpenOptions::new()
            .read(true)
            .write(true)
            .open(lock_dir.join(identity.lock_filename()))
            .unwrap();
        assert!(
            matches!(
                fs4::FileExt::try_lock(&probe),
                Err(fs4::TryLockError::WouldBlock)
            ),
            "the independent probe must observe the original held lease"
        );

        drop(held);
        fs4::FileExt::try_lock(&probe)
            .expect("lease drop must unlock even while its duplicate descriptor is alive");
        fs4::FileExt::unlock(&probe).unwrap();
        let peer = identity
            .acquire_in(Duration::from_secs(5), &lock_dir)
            .expect("lease drop must also release its in-process slot");
        drop(duplicate);
        assert!(
            matches!(
                fs4::FileExt::try_lock(&probe),
                Err(fs4::TryLockError::WouldBlock)
            ),
            "closing the old duplicate must not unlock the new peer lease"
        );
        drop(peer);
        fs4::FileExt::try_lock(&probe).expect("the peer lease must release its own advisory lock");
        fs4::FileExt::unlock(&probe).unwrap();
    }

    // MUST-FAIL: checking the deadline before the first try refuses a free
    // lock once the budget was spent waiting for the in-process slot.
    #[test]
    fn a_free_volume_lock_is_taken_after_its_deadline_and_a_held_one_times_out() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("volume.lock");
        let open = || {
            OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(&path)
                .unwrap()
        };
        let holder = open();
        lock_volume_file(&holder, Instant::now(), Duration::ZERO)
            .expect("a free lock is taken whatever the deadline");

        let contender = open();
        let started = Instant::now();
        let error = lock_volume_file(&contender, Instant::now(), Duration::ZERO)
            .expect_err("a held lock past its deadline is refused");
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "an expired deadline waited {:?}",
            started.elapsed()
        );
        assert!(
            matches!(
                &error,
                LeaseRefusal::TimedOut(SqliteError::CapacityUnavailable {
                    phase: CapacityUnavailablePhase::LockContended,
                    message,
                }) if message == "timed out after 0 ms waiting for volume lease"
            ),
            "{error:?}"
        );

        drop(holder);
        lock_volume_file(&contender, Instant::now(), Duration::ZERO)
            .expect("the released lock is free again");
    }

    #[test]
    fn missing_lock_directory_is_refused_without_contention() {
        let dir = tempfile::tempdir().unwrap();
        let identity = VolumeIdentity::resolve(&dir.path().join("a.db")).unwrap();
        let error = identity
            .acquire(Duration::from_millis(100), None)
            .err()
            .expect("a missing configured lock directory cannot attempt a lease");
        assert!(
            matches!(
                &error,
                LeaseRefusal::Refused(SqliteError::CapacityUnavailable {
                    phase: CapacityUnavailablePhase::Lock,
                    message,
                }) if message == "writable SQLite pool has no configured volume-lock directory"
            ),
            "{error:?}"
        );
    }

    #[test]
    fn unusable_lock_directory_refusal_names_attempted_path_and_override() {
        let dir = tempfile::tempdir().unwrap();
        let database_path = dir.path().join("a.db");
        let identity = VolumeIdentity::resolve(&database_path).unwrap();
        let blocked = dir.path().join("not-a-directory");
        fs::write(&blocked, b"keep this file").unwrap();

        for lock_dir in [blocked.clone(), blocked.join("nested").join("locks")] {
            let cause = fs::create_dir_all(&lock_dir).unwrap_err();
            let error = identity
                .acquire(Duration::from_millis(100), Some(&lock_dir))
                .err()
                .expect("an unusable lock directory must refuse the lease");
            match error {
                LeaseRefusal::Refused(SqliteError::CapacityUnavailable {
                    phase: CapacityUnavailablePhase::Lock,
                    message,
                }) => {
                    assert!(
                        message.contains("cannot create volume-lock directory"),
                        "{message}"
                    );
                    assert!(message.contains(&format!("{lock_dir:?}")), "{message}");
                    assert!(message.contains(&cause.to_string()), "{message}");
                    assert!(message.contains("KHIVE_VOLUME_LOCK_DIR"), "{message}");
                    assert!(message.contains("default directory resolver"), "{message}");
                    assert!(message.contains("caller-supplied"), "{message}");
                    assert!(message.contains("another absolute directory"), "{message}");
                    assert!(
                        message.contains("writable by and shared by every khive process"),
                        "{message}"
                    );
                }
                other => panic!("expected a non-contention lock refusal, got {other:?}"),
            }
            assert_eq!(fs::read(&blocked).unwrap(), b"keep this file");
            assert!(
                !database_path.exists(),
                "refusal must not create a database"
            );
        }
    }

    #[test]
    fn lock_file_open_refusal_names_path_and_setting_and_releases_process_slot() {
        let dir = tempfile::tempdir().unwrap();
        let database_path = dir.path().join("a.db");
        let mut identity = VolumeIdentity::resolve(&database_path).unwrap();
        identity.key = isolated_test_key(7);
        let lock_dir = dir.path().join("caller-locks");
        let lock_path = lock_dir.join(identity.lock_filename());
        fs::create_dir_all(&lock_path).unwrap();
        let cause = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .unwrap_err();
        let error = identity
            .acquire(Duration::from_millis(100), Some(&lock_dir))
            .err()
            .expect("an existing directory at the lock-file path must refuse the lease");
        match error {
            LeaseRefusal::Refused(SqliteError::CapacityUnavailable {
                phase: CapacityUnavailablePhase::Lock,
                message,
            }) => {
                assert!(
                    message.contains("cannot open volume-lock file"),
                    "{message}"
                );
                assert!(message.contains(&format!("{lock_path:?}")), "{message}");
                assert!(message.contains(&cause.to_string()), "{message}");
                assert!(message.contains("KHIVE_VOLUME_LOCK_DIR"), "{message}");
                assert!(message.contains("default directory resolver"), "{message}");
                assert!(message.contains("caller-supplied"), "{message}");
                assert!(
                    message.contains("writable by and shared by every khive process"),
                    "{message}"
                );
            }
            other => panic!("expected a non-contention lock refusal, got {other:?}"),
        }
        assert!(lock_path.is_dir(), "refusal must preserve the obstruction");
        assert!(
            !database_path.exists(),
            "refusal must not create a database"
        );
        fs::remove_dir(&lock_path).unwrap();
        identity
            .acquire_in(Duration::from_millis(100), &lock_dir)
            .expect("failed file open must release the in-process lease slot");
    }

    // MUST-FAIL: keying the in-process slot by the volume alone under the test
    // marker makes the second namespace wait out its deadline.
    #[test]
    fn harness_lock_namespaces_do_not_share_the_in_process_slot() {
        assert!(
            harness_scoped_process_leases(),
            "cargo runs library tests under KHIVE_TEST_HARNESS=1"
        );
        let dir = tempfile::tempdir().unwrap();
        let mut identity = VolumeIdentity::resolve(&dir.path().join("a.db")).unwrap();
        identity.key = isolated_test_key(5);
        let held = identity
            .acquire_in(Duration::from_millis(100), &dir.path().join("first-locks"))
            .unwrap();
        std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    identity
                        .acquire_in(Duration::from_millis(100), &dir.path().join("second-locks"))
                        .map(drop)
                })
                .join()
                .unwrap()
        })
        .expect("under the test marker a second lock namespace takes its own in-process slot");
        drop(held);
    }

    // Without the marker the slot is the volume alone: a second lock namespace
    // on the same volume still waits in this process (ADR-154 section 3).
    #[test]
    fn without_the_marker_lock_namespaces_share_the_in_process_slot() {
        if crate::test_process::run_in_child(|command| {
            command.env_remove(crate::pool::TEST_HARNESS_ENV);
        }) {
            return;
        }
        assert!(!harness_scoped_process_leases());
        let dir = tempfile::tempdir().unwrap();
        let mut identity = VolumeIdentity::resolve(&dir.path().join("a.db")).unwrap();
        identity.key = isolated_test_key(6);
        let held = identity
            .acquire_in(Duration::from_millis(100), &dir.path().join("first-locks"))
            .unwrap();
        let error = std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    identity
                        .acquire_in(Duration::from_millis(30), &dir.path().join("second-locks"))
                        .map(drop)
                })
                .join()
                .unwrap()
        })
        .expect_err("a second lock namespace must wait on the volume's in-process slot");
        assert!(
            matches!(
                &error,
                SqliteError::CapacityUnavailable {
                    phase: CapacityUnavailablePhase::LockContended,
                    message,
                } if message.contains("in-process")
            ),
            "{error}"
        );
        drop(held);
    }

    // A thread-bound lease must not be `Send`: if it were, both impls below
    // would apply and the call would be ambiguous, so the crate would not
    // compile. The detached form must stay `Send` to travel with a unit.
    trait AmbiguousIfSend<A> {
        fn check() {}
    }
    impl<T: ?Sized> AmbiguousIfSend<()> for T {}
    impl<T: ?Sized + Send> AmbiguousIfSend<u8> for T {}
    const _: fn() = || {
        <VolumeLease as AmbiguousIfSend<_>>::check();
        fn travels<T: Send>() {}
        travels::<DetachedVolumeLease>();
    };

    #[test]
    fn same_thread_reentry_fails_before_the_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let mut identity = VolumeIdentity::resolve(&dir.path().join("a.db")).unwrap();
        identity.key = isolated_test_key(3);
        let lock_dir = dir.path().join("locks");
        let held = identity
            .acquire_in(Duration::from_secs(5), &lock_dir)
            .unwrap();
        let started = Instant::now();
        let error = identity
            .acquire_in(Duration::from_secs(5), &lock_dir)
            .err()
            .expect("nesting on one thread must be refused");
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "re-entry waited {:?} instead of failing at once",
            started.elapsed()
        );
        let (holder_site, requester_site) = match &error {
            SqliteError::VolumeLeaseReentry {
                holder_site,
                requester_site,
            } => (holder_site.clone(), requester_site.clone()),
            other => panic!("re-entry must be its own typed error, not contention: {other}"),
        };
        assert!(holder_site.contains(file!()), "{holder_site}");
        assert!(requester_site.contains(file!()), "{requester_site}");
        assert_ne!(holder_site, requester_site);
        drop(held);
        identity
            .acquire_in(Duration::from_millis(100), &lock_dir)
            .expect("the refused request must not disturb the holder's release");
    }

    #[test]
    fn cross_process_child() {
        let Some(db_path) = std::env::var_os("KHIVE_DISK_GUARD_TEST_CHILD_DB") else {
            return;
        };
        let lock_dir =
            PathBuf::from(std::env::var_os("KHIVE_DISK_GUARD_TEST_CHILD_LOCKS").unwrap());
        let expected = std::env::var("KHIVE_DISK_GUARD_TEST_CHILD_EXPECT").unwrap();
        let mut identity = VolumeIdentity::resolve(Path::new(&db_path)).unwrap();
        identity.key = isolated_test_key(2);
        let result = identity.acquire_in(Duration::from_millis(75), &lock_dir);
        match expected.as_str() {
            "timeout" => assert!(matches!(
                result,
                Err(SqliteError::CapacityUnavailable {
                    phase: CapacityUnavailablePhase::LockContended,
                    ..
                })
            )),
            "acquired" => assert!(result.is_ok()),
            other => panic!("unexpected child expectation: {other}"),
        }
    }

    #[test]
    fn advisory_lease_is_shared_across_processes_and_times_out() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("db.sqlite");
        let lock_dir = dir.path().join("locks");
        let mut identity = VolumeIdentity::resolve(&db_path).unwrap();
        identity.key = isolated_test_key(2);
        let held = identity
            .acquire_in(Duration::from_millis(100), &lock_dir)
            .unwrap();

        let child = |expected: &str| {
            let output = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "disk_guard::tests::cross_process_child",
                    "--nocapture",
                ])
                .env("KHIVE_DISK_GUARD_TEST_CHILD_DB", &db_path)
                .env("KHIVE_DISK_GUARD_TEST_CHILD_LOCKS", &lock_dir)
                .env("KHIVE_DISK_GUARD_TEST_CHILD_EXPECT", expected)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "child {expected} failed: {}",
                String::from_utf8_lossy(&output.stdout)
            );
            assert!(
                String::from_utf8_lossy(&output.stdout).contains("1 passed"),
                "child test did not run: {}",
                String::from_utf8_lossy(&output.stdout)
            );
        };

        child("timeout");
        drop(held);
        child("acquired");
    }

    #[cfg(unix)]
    #[test]
    fn existing_database_file_is_the_identity_and_capacity_probe_target() {
        use std::os::unix::fs::{symlink, MetadataExt};
        let fixture = tempfile::tempdir().unwrap();
        let database = fixture.path().join("existing.db");
        fs::write(&database, []).unwrap();
        let alias = fixture.path().join("alias.db");
        symlink(&database, &alias).unwrap();
        let identity = VolumeIdentity::resolve(&alias).unwrap();
        assert_eq!(identity.probe_path(), database.canonicalize().unwrap());
        assert_eq!(
            identity.key,
            VolumeKey::UnixDevice(fs::metadata(&database).unwrap().dev())
        );
        assert_ne!(identity.probe_path(), database.parent().unwrap());
        let missing = VolumeIdentity::resolve(&fixture.path().join("missing/new.db")).unwrap();
        assert_eq!(missing.probe_path(), fixture.path().canonicalize().unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn dangling_file_symlink_resolves_target_volume() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        let target = dir.path().join("target");
        fs::create_dir(&source).unwrap();
        fs::create_dir(&target).unwrap();
        symlink(target.join("new.db"), source.join("alias.db")).unwrap();
        let aliased = VolumeIdentity::resolve(&source.join("alias.db")).unwrap();
        let direct = VolumeIdentity::resolve(&target.join("new.db")).unwrap();
        assert_eq!(aliased.probe_path(), direct.probe_path());
    }

    #[cfg(unix)]
    #[test]
    fn still_identifies_answers_as_a_fresh_resolve_and_resolves_only_unstatable_paths() {
        use std::os::unix::fs::symlink;

        let fixture = tempfile::tempdir().unwrap();
        let database = fixture.path().join("existing.db");
        fs::write(&database, []).unwrap();
        let alias = fixture.path().join("alias.db");
        symlink(&database, &alias).unwrap();
        let dangling = fixture.path().join("dangling.db");
        symlink(fixture.path().join("absent/target.db"), &dangling).unwrap();
        let missing = fixture.path().join("missing/new.db");

        // (path, the path can be stat'ed)
        for (path, statable) in [
            (&database, true),
            (&alias, true),
            (&dangling, false),
            (&missing, false),
        ] {
            let identity = VolumeIdentity::resolve(path).unwrap();
            let other = identity.different_volume_for_test();
            for (expected, same) in [(&identity, true), (&other, false)] {
                let before = super::resolves_on_this_thread();
                let answer = expected.still_identifies(path).unwrap();
                let resolves = super::resolves_on_this_thread() - before;
                assert_eq!(answer, same, "{}", path.display());
                assert_eq!(
                    answer,
                    VolumeIdentity::resolve(path).unwrap() == *expected,
                    "{}",
                    path.display()
                );
                assert_eq!(resolves, usize::from(!statable), "{}", path.display());
            }
        }

        // An identity captured before the database file existed still
        // identifies the file once it is created.
        let fresh = fixture.path().join("fresh.db");
        let captured = VolumeIdentity::resolve(&fresh).unwrap();
        fs::write(&fresh, []).unwrap();
        let before = super::resolves_on_this_thread();
        assert!(captured.still_identifies(&fresh).unwrap());
        assert_eq!(super::resolves_on_this_thread(), before);
    }
}

#[cfg(test)]
pub(crate) fn observe_close_with_lease(
    conn: &rusqlite::Connection,
    lock_path: PathBuf,
) -> std::sync::Arc<std::sync::atomic::AtomicUsize> {
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    struct CloseWitness {
        lock_path: PathBuf,
        observed: Arc<AtomicUsize>,
    }
    impl Drop for CloseWitness {
        fn drop(&mut self) {
            // This runs in SQLite's function destructor, where a panic aborts
            // the whole test process; a missing lock file (no lease was ever
            // taken) is recorded as its own status instead.
            let status = match OpenOptions::new()
                .read(true)
                .write(true)
                .open(&self.lock_path)
            {
                Err(_) => 4,
                Ok(file) => match fs4::FileExt::try_lock(&file) {
                    Err(fs4::TryLockError::WouldBlock) => 1,
                    Ok(()) => 2,
                    Err(_) => 3,
                },
            };
            self.observed.store(status, Ordering::SeqCst);
        }
    }
    let observed = Arc::new(AtomicUsize::new(0));
    let witness = CloseWitness {
        lock_path,
        observed: Arc::clone(&observed),
    };
    conn.create_scalar_function(
        "lease_close_witness",
        0,
        rusqlite::functions::FunctionFlags::SQLITE_UTF8,
        move |_| {
            let _ = &witness;
            Ok(0_i64)
        },
    )
    .unwrap();
    observed
}
