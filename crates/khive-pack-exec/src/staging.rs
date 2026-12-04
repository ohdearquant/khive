//! The executable a networked run executes (ADR-181 Amendment 14 item 1).
//!
//! A row that declares `network` pins its executable's bytes as
//! `executable_digest`, and its run executes a copy of the registered file
//! made for that run: an APFS clone where the file and the staging directory
//! share a volume that supports clones, a byte copy otherwise. The copy is
//! digested and the caller compares that digest with the stored one before the
//! tree is loaded, so the bytes compared are the bytes run. A file on the
//! read-only root snapshot runs in place, digested at its path, because no run
//! and no unprivileged process can change what that path resolves to.
//!
//! Opening the source, the clone or copy and the digest spend one Amendment
//! 10 budget, whose deadline starts before the source is opened. A worker
//! thread does the file work and checks the deadline between steps. The
//! deadline owner, an async wait, refuses at the deadline whether or not the
//! worker has returned, and admits a successful digest only when its own read
//! of the budget clock is before the deadline. The staging directory belongs to
//! the value that names it: it is removed when the last holder lets go, on
//! every return, including a worker that finishes after the owner refused.

use std::fs::File;
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::{
    BinaryDigestError, BinaryDigestErrorKind, BinaryDigestProgress, MAX_TOOL_BINARY_BYTES,
};
use crate::sandbox::{self, Resolved};

/// The name of the staged copy inside its staging directory.
const STAGED_NAME: &str = "executable";

/// A run's staging directory, removed when the last holder drops it.
#[derive(Debug)]
pub(super) struct StagingDir {
    path: PathBuf,
}

impl Drop for StagingDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// The file a networked run executes, and the digest of its bytes.
#[derive(Debug)]
pub(super) struct Executable {
    /// The path the run executes: the staged copy, or the registered path
    /// when the file runs in place.
    pub(super) path: PathBuf,
    /// BLAKE3 of the bytes at `path`, 64 lowercase hexadecimal characters.
    pub(super) digest: String,
    /// Held so the staging directory lives exactly as long as this value;
    /// `None` for a file that runs in place.
    staging: Option<Arc<StagingDir>>,
}

impl Executable {
    /// The staging directory the copy sits in, which the run's profile
    /// grants as a read-only root; `None` for a file that runs in place.
    pub(super) fn staging_dir(&self) -> Option<&Path> {
        self.staging
            .as_deref()
            .map(|staging| staging.path.as_path())
    }
}

/// Why the executable was not prepared.
pub(super) enum Refusal {
    /// The Amendment 10 budget refused, or the file could not be read.
    Digest(BinaryDigestError),
    /// The staging directory could not be made where no run can write.
    Staging(String),
}

enum Failure {
    Digest(BinaryDigestErrorKind, Option<String>),
    Staging(String),
}

impl From<std::io::Error> for Failure {
    fn from(error: std::io::Error) -> Self {
        Failure::Digest(BinaryDigestErrorKind::Read, Some(error.to_string()))
    }
}

/// The budget's clock: the time since the budget started, and a wait until a
/// given time since then. A test seam replaces it with a clock the test moves.
#[derive(Clone)]
enum Clock {
    Wall(Instant),
    #[cfg(test)]
    Manual(Arc<seams::ManualClock>),
}

impl Clock {
    fn elapsed(&self) -> Duration {
        match self {
            Clock::Wall(started) => started.elapsed(),
            #[cfg(test)]
            Clock::Manual(clock) => clock.now(),
        }
    }

    async fn until(&self, at: Duration) {
        match self {
            Clock::Wall(started) => {
                tokio::time::sleep_until(tokio::time::Instant::from_std(*started + at)).await
            }
            #[cfg(test)]
            Clock::Manual(clock) => clock.until(at).await,
        }
    }
}

struct Budget {
    clock: Clock,
    deadline: Duration,
    max_bytes: u64,
}

impl Budget {
    fn check(&self) -> Result<(), Failure> {
        if self.clock.elapsed() >= self.deadline {
            return Err(Failure::Digest(BinaryDigestErrorKind::TimeLimit, None));
        }
        Ok(())
    }

    fn error(
        &self,
        kind: BinaryDigestErrorKind,
        progress: &BinaryDigestProgress,
        cause: Option<String>,
    ) -> BinaryDigestError {
        BinaryDigestError {
            kind,
            elapsed_ms: u64::try_from(self.clock.elapsed().as_millis()).unwrap_or(u64::MAX),
            bytes_read: progress.bytes_read.load(Ordering::Relaxed),
            byte_cap: self.max_bytes,
            time_cap_ms: u64::try_from(self.deadline.as_millis()).unwrap_or(u64::MAX),
            path_class: *progress.path_class.lock().unwrap(),
            cause,
        }
    }
}

/// Points where a test seam can hold the work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Point {
    /// The source is open and its handle not yet returned.
    Open,
    /// The source handle is returned and the clone not yet made.
    Clone,
    /// The clone is made and not yet checked against the deadline.
    CloneDone,
    /// Before each read of the source in a byte copy.
    CopyRead,
    /// The staged read that reached the end of the staged copy.
    FinalStagedRead,
    /// Every staged read is done and the digest not yet finalized.
    Finalize,
    /// The worker's last check is done and its result not yet handed over.
    Handoff,
}

#[cfg(test)]
type SeamRef = Option<Arc<seams::Seam>>;

/// Outside tests there is no seam; the work's hold points do nothing.
#[cfg(not(test))]
#[derive(Clone)]
struct NoSeam;
#[cfg(not(test))]
type SeamRef = NoSeam;

#[cfg(test)]
fn seam_for(cfg: &Resolved) -> SeamRef {
    seams::find(cfg)
}

#[cfg(not(test))]
fn seam_for(_cfg: &Resolved) -> SeamRef {
    NoSeam
}

fn hold(seam: &SeamRef, point: Point) {
    #[cfg(test)]
    if let Some(seam) = seam {
        seam.hold(point);
    }
    #[cfg(not(test))]
    let _ = (seam, point);
}

/// Prepare the file a networked run of `registered` executes. `canonical` is
/// the registered path resolved, the file a staged copy is made from. Run
/// after the conditions of Amendment 14 item 5 hold.
pub(super) async fn prepare(
    cfg: &Resolved,
    run_id: &str,
    registered: &str,
    canonical: &Path,
    timeout: Duration,
) -> Result<Executable, Refusal> {
    let seam = seam_for(cfg);
    // The deadline starts here, before anything is opened.
    #[cfg(test)]
    let clock = match seam.as_ref().and_then(|seam| seam.clock()) {
        Some(clock) => Clock::Manual(clock),
        None => Clock::Wall(Instant::now()),
    };
    #[cfg(not(test))]
    let clock = Clock::Wall(Instant::now());
    #[cfg(test)]
    let max_bytes = seam
        .as_ref()
        .and_then(|seam| seam.max_bytes())
        .unwrap_or(MAX_TOOL_BINARY_BYTES);
    #[cfg(not(test))]
    let max_bytes = MAX_TOOL_BINARY_BYTES;
    let budget = Arc::new(Budget {
        clock: clock.clone(),
        deadline: timeout,
        max_bytes,
    });
    let progress = Arc::new(BinaryDigestProgress::default());
    let job = Job {
        root: cfg.root.clone(),
        read_roots: cfg.read_roots.clone(),
        cache_roots: cfg.cache_roots.clone(),
        run_id: run_id.to_string(),
        registered: registered.to_string(),
        canonical: canonical.to_path_buf(),
    };
    let (sender, receiver) = tokio::sync::oneshot::channel();
    let worker_budget = Arc::clone(&budget);
    let worker_progress = Arc::clone(&progress);
    let worker_seam = seam.clone();
    // Detached: a worker that outlives the deadline finishes on its own, and
    // the staging directory it made goes when its result is dropped.
    drop(tokio::task::spawn_blocking(move || {
        let result = work(&job, &worker_budget, &worker_progress, &worker_seam);
        hold(&worker_seam, Point::Handoff);
        let _ = sender.send(result);
        #[cfg(test)]
        if let Some(seam) = &worker_seam {
            seam.worker_finished();
        }
    }));
    #[cfg(test)]
    if let Some(seam) = &seam {
        seam.hold_owner(&clock).await;
    }
    let outcome = tokio::select! {
        biased;
        result = receiver => Some(result),
        () = clock.until(budget.deadline) => None,
    };
    match outcome {
        // Admission reads the clock itself: a result that is ready is
        // admitted only before the deadline, however early it finished.
        Some(Ok(Ok(executable))) if clock.elapsed() < budget.deadline => Ok(executable),
        Some(Ok(Ok(_))) | None => Err(Refusal::Digest(budget.error(
            BinaryDigestErrorKind::TimeLimit,
            &progress,
            None,
        ))),
        Some(Ok(Err(Failure::Digest(kind, cause)))) => {
            Err(Refusal::Digest(budget.error(kind, &progress, cause)))
        }
        Some(Ok(Err(Failure::Staging(reason)))) => Err(Refusal::Staging(reason)),
        Some(Err(_)) => Err(Refusal::Digest(budget.error(
            BinaryDigestErrorKind::Worker,
            &progress,
            Some("the digest worker ended without a result".into()),
        ))),
    }
}

struct Job {
    root: PathBuf,
    read_roots: Vec<PathBuf>,
    cache_roots: Vec<PathBuf>,
    run_id: String,
    registered: String,
    canonical: PathBuf,
}

fn work(
    job: &Job,
    budget: &Budget,
    progress: &BinaryDigestProgress,
    seam: &SeamRef,
) -> Result<Executable, Failure> {
    #[cfg(test)]
    for (target, count) in super::HASH_PROBE.lock().unwrap().iter() {
        if *target == job.canonical {
            count.fetch_add(1, Ordering::SeqCst);
        }
    }
    budget.check()?;
    if on_root_snapshot(&job.registered) {
        #[cfg(test)]
        if let Some(seam) = seam {
            seam.record_branch("in_place");
        }
        let path = PathBuf::from(&job.registered);
        let source = open_source(&path, budget, progress, seam)?;
        let digest = digest_file(source, budget, progress, seam)?;
        return Ok(Executable {
            path,
            digest,
            staging: None,
        });
    }
    let staging = Arc::new(make_staging_dir(job)?);
    budget.check()?;
    let staged = staging.path.join(STAGED_NAME);
    let mut source = open_source(&job.canonical, budget, progress, seam)?;
    hold(seam, Point::Clone);
    budget.check()?;
    #[cfg(test)]
    let clones = seam
        .as_ref()
        .is_none_or(|seam| !seam.clones_unavailable.load(Ordering::SeqCst));
    #[cfg(not(test))]
    let clones = true;
    let cloned = clones && clone_file(&source, &staged)?;
    if cloned {
        hold(seam, Point::CloneDone);
    }
    budget.check()?;
    if cloned {
        std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o500))?;
    } else {
        byte_copy(&mut source, &staged, budget, progress, seam)?;
    }
    #[cfg(test)]
    if let Some(seam) = seam {
        seam.record_branch(if cloned { "clone" } else { "copy" });
    }
    drop(source);
    let copy = khive_fs::opened_file::open_readonly_file_nofollow(&staged)?;
    let digest = digest_file(copy, budget, progress, seam)?;
    Ok(Executable {
        path: staged,
        digest,
        staging: Some(staging),
    })
}

/// A `0700` directory beside the run directory, `<root>/<run id>.stage`:
/// outside the run directory, its temporary directory and every cache root,
/// the roots a run's profile can write.
fn make_staging_dir(job: &Job) -> Result<StagingDir, Failure> {
    let unwritable = |error: std::io::Error| {
        Failure::Staging(format!(
            "the staging directory under {} could not be made: {error}",
            job.root.display()
        ))
    };
    std::fs::create_dir_all(&job.root).map_err(unwritable)?;
    let root = std::fs::canonicalize(&job.root).map_err(unwritable)?;
    let path = root.join(format!("{}.stage", job.run_id));
    let cache_roots = sandbox::resolve_cache_roots(&root, &job.read_roots, &job.cache_roots)
        .map_err(Failure::Staging)?;
    if let Some(cache_root) = cache_roots.iter().find(|root| path.starts_with(root)) {
        return Err(Failure::Staging(format!(
            "the staging directory {} would sit inside the cache root {}, which a run can write",
            path.display(),
            cache_root.display()
        )));
    }
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&path)
        .map_err(unwritable)?;
    Ok(StagingDir { path })
}

fn open_source(
    path: &Path,
    budget: &Budget,
    progress: &BinaryDigestProgress,
    seam: &SeamRef,
) -> Result<File, Failure> {
    let file = khive_fs::opened_file::open_readonly_file_nofollow(path)?;
    hold(seam, Point::Open);
    budget.check()?;
    let metadata = file.metadata()?;
    let class = if metadata.is_file() {
        "regular_file"
    } else if metadata.is_dir() {
        "directory"
    } else {
        "other"
    };
    *progress.path_class.lock().unwrap() = Some(class);
    if !metadata.is_file() {
        return Err(Failure::Digest(
            BinaryDigestErrorKind::Read,
            Some("registered tool is not a regular file".into()),
        ));
    }
    Ok(file)
}

/// Clone `source` to `staged`. `Ok(false)` when the volume pair cannot clone,
/// so the caller copies the bytes instead.
#[cfg(target_os = "macos")]
fn clone_file(source: &File, staged: &Path) -> Result<bool, Failure> {
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;
    // <sys/clonefile.h>
    const CLONE_NOFOLLOW: u32 = 0x0001;
    const CLONE_NOOWNERCOPY: u32 = 0x0002;
    let target = std::ffi::CString::new(staged.as_os_str().as_bytes())
        .map_err(|error| Failure::Staging(error.to_string()))?;
    // SAFETY: the source descriptor is open for the call, and the target is a
    // NUL-terminated path the call reads and does not keep.
    let rc = unsafe {
        libc::fclonefileat(
            source.as_raw_fd(),
            libc::AT_FDCWD,
            target.as_ptr(),
            CLONE_NOFOLLOW | CLONE_NOOWNERCOPY,
        )
    };
    if rc == 0 {
        return Ok(true);
    }
    let error = std::io::Error::last_os_error();
    match error.raw_os_error() {
        Some(libc::EXDEV | libc::ENOTSUP | libc::EOPNOTSUPP) => Ok(false),
        _ => Err(error.into()),
    }
}

#[cfg(not(target_os = "macos"))]
fn clone_file(_source: &File, _staged: &Path) -> Result<bool, Failure> {
    Ok(false)
}

/// Copy at most the byte budget plus one byte, so an over-limit or growing
/// source is refused without being read to its end.
fn byte_copy(
    source: &mut File,
    staged: &Path,
    budget: &Budget,
    progress: &BinaryDigestProgress,
    seam: &SeamRef,
) -> Result<(), Failure> {
    let mut out = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(staged)?;
    let mut chunk = [0_u8; 64 * 1024];
    let mut total = 0_u64;
    loop {
        budget.check()?;
        hold(seam, Point::CopyRead);
        let remaining = budget.max_bytes.saturating_sub(total).saturating_add(1);
        let len = chunk
            .len()
            .min(usize::try_from(remaining).unwrap_or(chunk.len()));
        let read = source.read(&mut chunk[..len])?;
        #[cfg(test)]
        if let Some(seam) = seam {
            seam.source_bytes.fetch_add(read as u64, Ordering::SeqCst);
        }
        total += read as u64;
        progress.bytes_read.store(total, Ordering::Relaxed);
        budget.check()?;
        if read == 0 {
            break;
        }
        if total > budget.max_bytes {
            return Err(Failure::Digest(BinaryDigestErrorKind::ByteLimit, None));
        }
        out.write_all(&chunk[..read])?;
    }
    out.set_permissions(std::fs::Permissions::from_mode(0o500))?;
    Ok(())
}

fn digest_file(
    mut file: File,
    budget: &Budget,
    progress: &BinaryDigestProgress,
    seam: &SeamRef,
) -> Result<String, Failure> {
    let mut hasher = blake3::Hasher::new();
    let mut chunk = [0_u8; 64 * 1024];
    let mut total = 0_u64;
    loop {
        budget.check()?;
        let remaining = budget.max_bytes.saturating_sub(total).saturating_add(1);
        let len = chunk
            .len()
            .min(usize::try_from(remaining).unwrap_or(chunk.len()));
        let read = file.read(&mut chunk[..len])?;
        total += read as u64;
        progress.bytes_read.store(total, Ordering::Relaxed);
        if read == 0 {
            hold(seam, Point::FinalStagedRead);
            budget.check()?;
            break;
        }
        budget.check()?;
        if total > budget.max_bytes {
            return Err(Failure::Digest(BinaryDigestErrorKind::ByteLimit, None));
        }
        hasher.update(&chunk[..read]);
    }
    hold(seam, Point::Finalize);
    let digest = hasher.finalize().to_hex().to_string();
    // The worker's last check, after finalization.
    budget.check()?;
    Ok(digest)
}

/// Whether `registered` runs in place: an absolute path with no empty, `.` or
/// `..` component and no symbolic link, whose file and every directory from
/// `/` down to its parent report the mount point `/`, mounted read-only from a
/// snapshot.
#[cfg(target_os = "macos")]
pub(crate) fn on_root_snapshot(registered: &str) -> bool {
    let Some(rest) = registered.strip_prefix('/') else {
        return false;
    };
    let components: Vec<&str> = rest.split('/').collect();
    if components
        .iter()
        .any(|component| component.is_empty() || *component == "." || *component == "..")
    {
        return false;
    }
    let mut path = PathBuf::from("/");
    if !root_snapshot_mount(&path) {
        return false;
    }
    for component in components {
        path.push(component);
        match std::fs::symlink_metadata(&path) {
            Ok(metadata) if !metadata.file_type().is_symlink() => {}
            _ => return false,
        }
        if !root_snapshot_mount(&path) {
            return false;
        }
    }
    true
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn on_root_snapshot(_registered: &str) -> bool {
    false
}

#[cfg(target_os = "macos")]
fn root_snapshot_mount(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(name) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `statfs` is plain data, and the call fills it for the path.
    let mut stat: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: `name` is NUL-terminated and `stat` is valid for writes.
    if unsafe { libc::statfs(name.as_ptr(), &mut stat) } != 0 {
        return false;
    }
    // SAFETY: the kernel NUL-terminates `f_mntonname`.
    let mount = unsafe { std::ffi::CStr::from_ptr(stat.f_mntonname.as_ptr()) };
    let flags = stat.f_flags;
    mount.to_bytes() == b"/"
        && flags & libc::MNT_RDONLY as u32 != 0
        && flags & libc::MNT_SNAPSHOT as u32 != 0
}

#[cfg(test)]
pub(crate) mod seams {
    //! Test seams keyed by the exec root: a budget clock the test moves, a
    //! smaller byte budget, clones turned off, points that hold the work, and
    //! counts of what the work did.

    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::Duration;

    use super::{Clock, Point};
    use crate::sandbox::Resolved;

    /// A clock that moves only when the test sets it. Its value is the time
    /// since the budget started.
    pub(crate) struct ManualClock {
        now: tokio::sync::watch::Sender<Duration>,
    }

    impl ManualClock {
        pub(crate) fn new() -> Arc<Self> {
            Arc::new(Self {
                now: tokio::sync::watch::Sender::new(Duration::ZERO),
            })
        }

        pub(crate) fn now(&self) -> Duration {
            *self.now.borrow()
        }

        pub(crate) fn set(&self, at: Duration) {
            self.now.send_replace(at);
        }

        pub(super) async fn until(&self, at: Duration) {
            let mut now = self.now.subscribe();
            while *now.borrow_and_update() < at {
                if now.changed().await.is_err() {
                    return;
                }
            }
        }
    }

    #[derive(Default)]
    pub(crate) struct Hold {
        entered: AtomicBool,
        released: Mutex<bool>,
        signal: Condvar,
    }

    impl Hold {
        pub(crate) fn entered(&self) -> bool {
            self.entered.load(Ordering::SeqCst)
        }

        pub(crate) fn release(&self) {
            *self.released.lock().unwrap() = true;
            self.signal.notify_all();
        }
    }

    #[derive(Default)]
    pub(crate) struct Seam {
        pub(crate) clock: Mutex<Option<Arc<ManualClock>>>,
        pub(crate) max_bytes: Mutex<Option<u64>>,
        pub(crate) clones_unavailable: AtomicBool,
        holds: Mutex<Vec<(Point, Arc<Hold>)>>,
        /// The owner's wait is held until the clock reaches this time and,
        /// when `owner_waits_for_worker` is set, until the worker finished.
        pub(crate) owner_until: Mutex<Option<Duration>>,
        pub(crate) owner_waits_for_worker: AtomicBool,
        pub(crate) workers_finished: AtomicUsize,
        finished: tokio::sync::Notify,
        /// Bytes the byte copy read from the source.
        pub(crate) source_bytes: AtomicU64,
        /// How each prepared executable was made: `in_place`, `clone`, `copy`.
        pub(crate) branches: Mutex<Vec<&'static str>>,
        /// Holds a run after the digest comparison and before the spawn.
        pub(crate) before_spawn: Mutex<Option<Arc<Pause>>>,
        /// Fails the spawn, as a `sandbox-exec` that cannot be launched would.
        pub(crate) fail_spawn: AtomicBool,
        /// The program each run reaching the spawn would hand `sandbox-exec`.
        pub(crate) spawned: Mutex<Vec<PathBuf>>,
    }

    /// An async hold: the run waits here, without blocking a thread, until
    /// the test releases it.
    pub(crate) struct Pause {
        entered: AtomicBool,
        released: tokio::sync::watch::Sender<bool>,
    }

    impl Pause {
        // Only the macOS tests hold a run: a run on another host is refused
        // before it reaches the seam.
        #[cfg(target_os = "macos")]
        pub(crate) fn new() -> Arc<Self> {
            Arc::new(Self {
                entered: AtomicBool::new(false),
                released: tokio::sync::watch::Sender::new(false),
            })
        }

        #[cfg(target_os = "macos")]
        pub(crate) fn entered(&self) -> bool {
            self.entered.load(Ordering::SeqCst)
        }

        #[cfg(target_os = "macos")]
        pub(crate) fn release(&self) {
            self.released.send_replace(true);
        }

        async fn wait(&self) {
            let mut released = self.released.subscribe();
            self.entered.store(true, Ordering::SeqCst);
            while !*released.borrow_and_update() {
                if released.changed().await.is_err() {
                    return;
                }
            }
        }
    }

    /// The point in `execute` after the digest comparison and before the
    /// spawn of `program`: recorded, held while the seam's pause is, then
    /// failed when the seam says the spawn fails.
    pub(crate) async fn before_spawn(
        cfg: &Resolved,
        program: &std::path::Path,
    ) -> Result<(), String> {
        let Some(seam) = find(cfg) else {
            return Ok(());
        };
        seam.spawned.lock().unwrap().push(program.to_path_buf());
        let pause = seam.before_spawn.lock().unwrap().clone();
        if let Some(pause) = pause {
            pause.wait().await;
        }
        if seam.fail_spawn.load(Ordering::SeqCst) {
            return Err("the launch failed (a test seam)".into());
        }
        Ok(())
    }

    impl Seam {
        pub(super) fn clock(&self) -> Option<Arc<ManualClock>> {
            self.clock.lock().unwrap().clone()
        }

        pub(super) fn max_bytes(&self) -> Option<u64> {
            *self.max_bytes.lock().unwrap()
        }

        /// Hold the work at `point` from now on, until the hold is released.
        pub(crate) fn hold_at(&self, point: Point) -> Arc<Hold> {
            let hold = Arc::new(Hold::default());
            self.holds.lock().unwrap().push((point, Arc::clone(&hold)));
            hold
        }

        pub(super) fn hold(&self, point: Point) {
            let hold = self
                .holds
                .lock()
                .unwrap()
                .iter()
                .find(|(at, _)| *at == point)
                .map(|(_, hold)| Arc::clone(hold));
            let Some(hold) = hold else { return };
            hold.entered.store(true, Ordering::SeqCst);
            let released = hold.released.lock().unwrap();
            let _released = hold
                .signal
                .wait_timeout_while(released, Duration::from_secs(30), |released| !*released)
                .unwrap();
        }

        pub(super) async fn hold_owner(&self, clock: &Clock) {
            let until = *self.owner_until.lock().unwrap();
            if let Some(until) = until {
                clock.until(until).await;
            }
            if self.owner_waits_for_worker.load(Ordering::SeqCst) {
                while self.workers_finished.load(Ordering::SeqCst) == 0 {
                    let notified = self.finished.notified();
                    if self.workers_finished.load(Ordering::SeqCst) > 0 {
                        break;
                    }
                    notified.await;
                }
            }
        }

        pub(super) fn worker_finished(&self) {
            self.workers_finished.fetch_add(1, Ordering::SeqCst);
            self.finished.notify_waiters();
        }

        pub(super) fn record_branch(&self, branch: &'static str) {
            self.branches.lock().unwrap().push(branch);
        }

        /// Wait until the worker has finished, its staging directory dropped.
        pub(crate) async fn worker_done(&self) {
            for _ in 0..3000 {
                if self.workers_finished.load(Ordering::SeqCst) > 0 {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("the staging worker did not finish");
        }
    }

    static SEAMS: Mutex<Vec<(PathBuf, Arc<Seam>)>> = Mutex::new(Vec::new());

    /// Install a seam for the runtime whose exec root is `root`.
    pub(crate) fn install(root: PathBuf) -> Arc<Seam> {
        let seam = Arc::new(Seam::default());
        SEAMS.lock().unwrap().push((root, Arc::clone(&seam)));
        seam
    }

    pub(super) fn find(cfg: &Resolved) -> Option<Arc<Seam>> {
        SEAMS
            .lock()
            .unwrap()
            .iter()
            .find(|(root, _)| *root == cfg.root)
            .map(|(_, seam)| Arc::clone(seam))
    }
}
