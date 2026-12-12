//! Descriptor-relative filesystem helpers for Unix.
//!
//! Each helper resolves one path component against an already open directory
//! descriptor instead of walking a pathname from the filesystem root, so a caller that holds
//! a verified directory handle is not steered elsewhere by a symlink swapped in afterwards.
//! The helpers return the raw `io::Error` of the failing call and attach no context;
//! callers map the error into their own types.
//!
//! The thread `errno` accessors live here as well. `readdir` reports a read error only
//! through `errno`, and every platform spells the accessor differently.

use std::ffi::{CStr, CString, OsStr, OsString};
use std::fmt;
use std::fs::File;
use std::io;
use std::os::fd::BorrowedFd;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::io::{AsRawFd, FromRawFd, IntoRawFd};

/// Convert one path component into a NUL-terminated C string.
///
/// Every helper in this module hands the name to an `*at` system call, which reads it as a path.
/// A name that is not one component is therefore refused with `ErrorKind::InvalidInput` before
/// any system call: an empty name and a name containing `/`. A name starting with `/` would
/// ignore the parent descriptor, and in `a/b` the no-follow flags apply to `b` only.
///
/// `.` and `..` are single components and are accepted: `list_names` reopens a directory through
/// `.`, and a directory walk steps up through `..`. What `..` means is the caller's policy.
///
/// A name with an interior NUL byte is refused the same way, because the kernel would otherwise
/// see a shorter name than the caller meant.
pub fn c_name(name: &OsStr) -> io::Result<CString> {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.contains(&b'/') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "path component must be a single name",
        ));
    }
    CString::new(bytes)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in path component"))
}

/// `fstat` on an open file.
pub fn stat_fd(file: &File) -> io::Result<libc::stat> {
    let mut stat = std::mem::MaybeUninit::uninit();
    // SAFETY: `file` owns a live descriptor and `stat` is a writable out-parameter.
    if unsafe { libc::fstat(file.as_raw_fd(), stat.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a successful `fstat` initialized the entire structure.
    Ok(unsafe { stat.assume_init() })
}

/// `fstatat` of `name` relative to `parent`, without following a symlink at `name`.
///
/// A symlink is reported as a symlink, never as the file it points to.
pub fn stat_at(parent: &File, name: &OsStr) -> io::Result<libc::stat> {
    let name = c_name(name)?;
    let mut stat = std::mem::MaybeUninit::uninit();
    // SAFETY: `parent` is a live descriptor, `name` is NUL-terminated for the call, and `stat`
    // is a writable out-parameter.
    let rc = unsafe {
        libc::fstatat(
            parent.as_raw_fd(),
            name.as_ptr(),
            stat.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a successful `fstatat` initialized the entire structure.
    Ok(unsafe { stat.assume_init() })
}

/// Device and inode identity in the unsigned representation used by Unix `MetadataExt`.
///
/// Equality compares the object observed by each call, not its contents. It does not
/// prevent later replacement, inode reuse, or changes to the object.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileIdentity {
    pub dev: u64,
    pub ino: u64,
}

impl FileIdentity {
    /// Read identity from the open handle using the standard library's metadata path.
    pub fn of(file: &File) -> io::Result<Self> {
        use std::os::unix::fs::MetadataExt;
        let metadata = file.metadata()?;
        Ok(Self {
            dev: metadata.dev(),
            ino: metadata.ino(),
        })
    }

    /// Read identity relative to `parent`, identifying a final symlink itself.
    ///
    /// Name validation and errors are those of [`stat_at`], including its native
    /// `fstatat` representation limits. No path containment policy is added.
    #[allow(clippy::unnecessary_cast)] // The native field widths and signedness vary by Unix target.
    pub fn at(parent: &File, name: &OsStr) -> io::Result<Self> {
        let stat = stat_at(parent, name)?;
        Ok(Self {
            dev: stat.st_dev as u64,
            ino: stat.st_ino as u64,
        })
    }
}

/// Open `name` read-only relative to `parent`, refusing a symlink at the final component.
///
/// The open is close-on-exec and non-blocking. With `directory` set it also requires the
/// entry to be a directory.
pub fn open_at(parent: &File, name: &OsStr, directory: bool) -> io::Result<File> {
    let name = c_name(name)?;
    let flags = libc::O_RDONLY
        | libc::O_CLOEXEC
        | libc::O_NOFOLLOW
        | libc::O_NONBLOCK
        | if directory { libc::O_DIRECTORY } else { 0 };
    // SAFETY: `parent` is a live descriptor and `name` is NUL-terminated for the call.
    let fd = unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), flags) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd` was just returned by a successful `openat` and is owned here.
    Ok(unsafe { File::from_raw_fd(fd) })
}

/// Remove a file or symlink entry relative to `parent`; directories are refused.
///
/// The name follows [`c_name`]'s single-component policy. A symlink target is
/// never removed. This does not sync the directory after the removal.
pub fn unlink_at(parent: &File, name: &OsStr) -> io::Result<()> {
    let name = c_name(name)?;
    // SAFETY: parent is live and the validated name is NUL-terminated for the call.
    if unsafe { libc::unlinkat(parent.as_raw_fd(), name.as_ptr(), 0) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Rename an entry between independently held directory handles.
///
/// Both names pass [`c_name`] before any mutation. The kernel's ordinary rename
/// replacement and error semantics apply; this neither follows a final symlink
/// nor syncs either directory after the rename.
pub fn rename_at(
    from_parent: &File,
    from_name: &OsStr,
    to_parent: &File,
    to_name: &OsStr,
) -> io::Result<()> {
    let from_name = c_name(from_name)?;
    let to_name = c_name(to_name)?;
    // SAFETY: both parents are live and both validated names remain NUL-terminated.
    let rc = unsafe {
        libc::renameat(
            from_parent.as_raw_fd(),
            from_name.as_ptr(),
            to_parent.as_raw_fd(),
            to_name.as_ptr(),
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Creation policy for a descriptor-relative writable open.
#[derive(Debug, Clone, Copy)]
pub enum Create {
    /// Open an existing entry; do not create one.
    No,
    /// Create the entry if it is missing, preserving existing contents otherwise.
    IfMissing,
    /// Create a new entry, refusing any existing entry.
    Exclusive,
}

/// Options for [`open_file_at`]. Opens never truncate existing contents.
#[derive(Debug, Clone, Copy)]
pub struct OpenFileOptions {
    /// Open read-write when true, or write-only when false.
    pub read_write: bool,
    pub create: Create,
    /// Add `O_NONBLOCK` to the open.
    pub nonblock: bool,
    /// Creation permissions, filtered by the process umask; ignored for existing entries.
    pub mode: u32,
}

/// Open one writable entry relative to a borrowed directory descriptor.
///
/// Always uses `O_NOFOLLOW | O_CLOEXEC`. The name passes through [`c_name`], with
/// an additional refusal of `.` and `..`; the older read/directory helpers keep
/// their existing dot-component policy. This does not require a regular file.
pub fn open_file_at(
    parent: BorrowedFd<'_>,
    name: impl AsRef<OsStr>,
    opts: OpenFileOptions,
) -> io::Result<File> {
    let name = c_name(name.as_ref())?;
    if matches!(name.to_bytes(), b"." | b"..") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "dot components are not writable names",
        ));
    }
    let access = if opts.read_write {
        libc::O_RDWR
    } else {
        libc::O_WRONLY
    };
    let create = match opts.create {
        Create::No => 0,
        Create::IfMissing => libc::O_CREAT,
        Create::Exclusive => libc::O_CREAT | libc::O_EXCL,
    };
    let flags = access
        | create
        | libc::O_NOFOLLOW
        | libc::O_CLOEXEC
        | if opts.nonblock { libc::O_NONBLOCK } else { 0 };
    // SAFETY: parent is borrowed and live, the validated name is NUL-terminated,
    // and mode is passed as the promoted unsigned integer required by openat's varargs.
    let fd = unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), flags, opts.mode) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the successful openat returned a new descriptor owned by this File.
    Ok(unsafe { File::from_raw_fd(fd) })
}

/// Open `name` as a directory relative to `parent`, refusing a symlink at the final component.
///
/// The returned handle is close-on-exec and bound to that exact inode.
pub fn open_dir_at(parent: &File, name: &OsStr) -> io::Result<File> {
    let name = c_name(name)?;
    // SAFETY: `parent` is a live descriptor and `name` is NUL-terminated for the call.
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd` was just returned by a successful `openat` and is owned here.
    Ok(unsafe { File::from_raw_fd(fd) })
}

/// Open flag for a directory handle that only resolves the next component. On Apple
/// targets use `O_SEARCH` and Linux uses `O_PATH`, so traversal does not need the
/// right to list ancestors. Other targets keep the read-only open [`open_dir_at`] uses.
#[cfg(target_vendor = "apple")]
const SEARCH_ONLY: libc::c_int = libc::O_SEARCH;
#[cfg(target_os = "linux")]
const SEARCH_ONLY: libc::c_int = libc::O_PATH;
#[cfg(not(any(target_vendor = "apple", target_os = "linux")))]
const SEARCH_ONLY: libc::c_int = libc::O_RDONLY;

/// Open `name` relative to `parent` as a search-only directory handle, refusing a
/// symlink at the final component.
///
/// The handle serves as the directory of a later descriptor-relative call and for
/// `fstat`; on Apple targets and Linux it cannot list the directory. It is close-on-exec.
pub fn open_search_dir_at(parent: &File, name: &OsStr) -> io::Result<File> {
    let name = c_name(name)?;
    // SAFETY: `parent` is a live descriptor and `name` is NUL-terminated for the call.
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            SEARCH_ONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd` was just returned by a successful `openat` and is owned here.
    Ok(unsafe { File::from_raw_fd(fd) })
}

/// The filesystem root as a search-only directory handle, the start of a walk made
/// with [`open_search_dir_at`].
pub fn open_search_root() -> io::Result<File> {
    open_search_anchor(c"/")
}

pub(crate) fn open_search_cwd() -> io::Result<File> {
    open_search_anchor(c".")
}

fn open_search_anchor(path: &std::ffi::CStr) -> io::Result<File> {
    // SAFETY: path points to a NUL-terminated C string for the duration of the call.
    let fd = unsafe {
        libc::open(
            path.as_ptr(),
            SEARCH_ONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd` was just returned by a successful `open` and is owned here.
    Ok(unsafe { File::from_raw_fd(fd) })
}

/// Pointer to the calling thread's `errno` cell.
#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "tvos",
    target_os = "watchos",
    target_os = "visionos",
    target_os = "freebsd"
))]
pub fn errno_location() -> *mut libc::c_int {
    // SAFETY: the accessor returns the live `errno` cell of the calling thread.
    unsafe { libc::__error() }
}

/// Pointer to the calling thread's `errno` cell.
#[cfg(any(
    target_os = "linux",
    target_os = "dragonfly",
    target_os = "emscripten",
    target_os = "redox",
    target_os = "hurd"
))]
pub fn errno_location() -> *mut libc::c_int {
    // SAFETY: the accessor returns the live `errno` cell of the calling thread.
    unsafe { libc::__errno_location() }
}

/// Pointer to the calling thread's `errno` cell.
#[cfg(any(
    target_os = "netbsd",
    target_os = "openbsd",
    target_os = "android",
    target_os = "cygwin",
    target_os = "nuttx"
))]
pub fn errno_location() -> *mut libc::c_int {
    // SAFETY: the accessor returns the live `errno` cell of the calling thread.
    unsafe { libc::__errno() }
}

/// Pointer to the calling thread's `errno` cell.
#[cfg(any(target_os = "solaris", target_os = "illumos"))]
pub fn errno_location() -> *mut libc::c_int {
    // SAFETY: the accessor returns the live `errno` cell of the calling thread.
    unsafe { libc::___errno() }
}

/// Pointer to the calling thread's `errno` cell.
#[cfg(target_os = "aix")]
pub fn errno_location() -> *mut libc::c_int {
    // SAFETY: the accessor returns the live `errno` cell of the calling thread.
    unsafe { libc::_Errno() }
}

/// Pointer to the calling thread's `errno` cell.
#[cfg(target_os = "haiku")]
pub fn errno_location() -> *mut libc::c_int {
    // SAFETY: the accessor returns the live `errno` cell of the calling thread.
    unsafe { libc::_errnop() }
}

/// Zero `errno` on the current thread.
///
/// `readdir` never clears `errno` itself on success, so this must run immediately before
/// each call for the NULL-return ambiguity to be resolvable afterward.
pub fn clear_errno() {
    // SAFETY: `errno_location` returns a valid, live thread-local `c_int` cell for the
    // duration of this call.
    unsafe { *errno_location() = 0 };
}

/// The current thread's `errno`.
pub fn current_errno() -> libc::c_int {
    // SAFETY: see `clear_errno`.
    unsafe { *errno_location() }
}

struct DirStream(*mut libc::DIR);

impl Drop for DirStream {
    fn drop(&mut self) {
        // SAFETY: this wrapper uniquely owns the successful `fdopendir` result.
        unsafe { libc::closedir(self.0) };
    }
}

/// List the entry names of `directory`, skipping `.` and `..`, sorted by byte order.
///
/// The directory is reopened through `.` so the listing has its own position and leaves the
/// position of the caller's descriptor alone; a duplicate would share it. `errno` is cleared
/// before every `readdir`, so a NULL return with a nonzero `errno` is reported as an error
/// instead of ending the listing early.
pub fn list_names(directory: &File) -> io::Result<Vec<OsString>> {
    read_names(directory, None).map_err(|error| match error {
        ListNamesError::Io(source) => source,
        error => io::Error::other(error),
    })
}

/// A directory read failed or encountered more entries than the caller permits.
#[derive(Debug)]
pub enum ListNamesError {
    Io(io::Error),
    LimitExceeded { max: usize },
}

impl fmt::Display for ListNamesError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => error.fmt(formatter),
            Self::LimitExceeded { max } => {
                write!(formatter, "directory entry limit {max} exceeded")
            }
        }
    }
}

impl std::error::Error for ListNamesError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::LimitExceeded { .. } => None,
        }
    }
}

impl From<io::Error> for ListNamesError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// List sorted UTF-8 names, refusing rather than truncating above `max` entries.
///
/// Every non-dot entry counts before conversion, including hidden names, links and
/// non-UTF-8 names. Non-UTF-8 names are omitted from the successful String result.
/// Zero permits only an empty directory. The caller's directory position is unchanged.
pub fn list_names_bounded(directory: &File, max: usize) -> Result<Vec<String>, ListNamesError> {
    Ok(list_names_raw_bounded(directory, max)?
        .into_iter()
        .filter_map(|name| name.into_string().ok())
        .collect())
}

/// List a bounded UTF-8 prefix in native directory order, without sorting.
///
/// Every non-dot entry counts before conversion, including hidden names, links and
/// non-UTF-8 names. The result may therefore contain fewer than `max` strings.
/// `true` requires an actual extra non-dot entry, which is not included; an exact
/// cap at EOF is not truncated. Zero distinguishes an empty from a nonempty directory.
/// The listing uses an independent open of the held directory's `.` and leaves the
/// caller's position unchanged. Native I/O errors are returned without context.
pub fn list_names_prefix_bounded(directory: &File, max: usize) -> io::Result<(Vec<String>, bool)> {
    let collected = read_directory_names(directory, |next| collect_names(next, Some(max)))?
        .map_err(|error| error.source)?;
    Ok(collected.into_prefix())
}

pub(crate) fn list_names_raw_bounded(
    directory: &File,
    max: usize,
) -> Result<Vec<OsString>, ListNamesError> {
    read_names(directory, Some(max))
}

fn read_names(directory: &File, max: Option<usize>) -> Result<Vec<OsString>, ListNamesError> {
    read_names_detailed(directory, max).map_err(|error| match error.kind {
        DetailedListErrorKind::Io(source) => ListNamesError::Io(source),
        DetailedListErrorKind::LimitExceeded { max, .. } => ListNamesError::LimitExceeded { max },
    })
}

/// Private progress needed by reported discovery, without changing the old listing errors.
#[derive(Debug)]
pub(crate) struct DetailedListError {
    pub(crate) observed: usize,
    pub(crate) kind: DetailedListErrorKind,
}

#[derive(Debug)]
pub(crate) enum DetailedListErrorKind {
    Io(io::Error),
    LimitExceeded { max: usize, excess: OsString },
}

pub(crate) fn read_names_detailed(
    directory: &File,
    max: Option<usize>,
) -> Result<Vec<OsString>, DetailedListError> {
    read_directory_names(directory, |next| collect_names_detailed(next, max)).map_err(|source| {
        DetailedListError {
            observed: 0,
            kind: DetailedListErrorKind::Io(source),
        }
    })?
}

fn read_directory_names<T>(
    directory: &File,
    collect: impl FnOnce(&mut dyn FnMut() -> io::Result<Option<OsString>>) -> T,
) -> io::Result<T> {
    let fd = open_at(directory, OsStr::new("."), true)?.into_raw_fd();
    // SAFETY: `fd` is uniquely owned and `fdopendir` takes ownership of it on success.
    let stream = unsafe { libc::fdopendir(fd) };
    if stream.is_null() {
        let error = io::Error::last_os_error();
        // SAFETY: `fdopendir` failed, so ownership of `fd` remains here.
        unsafe { libc::close(fd) };
        return Err(error);
    }
    let stream = DirStream(stream);
    let mut next = || {
        clear_errno();
        // SAFETY: `stream` holds a live `DIR*` until collection returns.
        let entry = unsafe { libc::readdir(stream.0) };
        if entry.is_null() {
            let error = io::Error::last_os_error();
            return if error.raw_os_error() != Some(0) {
                Err(error)
            } else {
                Ok(None)
            };
        }
        // SAFETY: `d_name` is NUL-terminated and copied before the next readdir.
        let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) }.to_bytes();
        Ok(Some(OsString::from_vec(name.to_vec())))
    };
    Ok(collect(&mut next))
}

// Keep accounting on the production collection path. A supplied next observation also
// lets tests deterministically cover a read error after progress, without a second reader.
fn collect_names_detailed(
    next: impl FnMut() -> io::Result<Option<OsString>>,
    max: Option<usize>,
) -> Result<Vec<OsString>, DetailedListError> {
    let collected = collect_names(next, max).map_err(|error| DetailedListError {
        observed: error.observed,
        kind: DetailedListErrorKind::Io(error.source),
    })?;
    if let Some(excess) = collected.excess {
        return Err(DetailedListError {
            observed: collected.names.len().saturating_add(1),
            kind: DetailedListErrorKind::LimitExceeded {
                max: max.expect("an excess witness requires a bound"),
                excess,
            },
        });
    }
    let mut names = collected.names;
    names.sort();
    Ok(names)
}

#[derive(Debug)]
struct CollectedNames {
    names: Vec<OsString>,
    excess: Option<OsString>,
}

impl CollectedNames {
    fn into_prefix(self) -> (Vec<String>, bool) {
        let truncated = self.excess.is_some();
        let names = self
            .names
            .into_iter()
            .filter_map(|name| name.into_string().ok())
            .collect();
        (names, truncated)
    }
}

#[derive(Debug)]
struct NameReadError {
    observed: usize,
    source: io::Error,
}

fn collect_names(
    mut next: impl FnMut() -> io::Result<Option<OsString>>,
    max: Option<usize>,
) -> Result<CollectedNames, NameReadError> {
    let mut names = Vec::new();
    while let Some(name) = next().map_err(|source| NameReadError {
        observed: names.len(),
        source,
    })? {
        if name == OsStr::new(".") || name == OsStr::new("..") {
            continue;
        }
        if max.is_some_and(|max| names.len() == max) {
            return Ok(CollectedNames {
                names,
                excess: Some(name),
            });
        }
        names.push(name);
    }
    Ok(CollectedNames {
        names,
        excess: None,
    })
}

#[cfg(test)]
mod detailed_listing_tests {
    use super::*;

    #[test]
    fn partial_native_error_retains_raw_progress_and_stops_reading() {
        let mut observations = [
            Ok(OsString::from(".")),
            Ok(OsString::from(".hidden")),
            Ok(OsString::from_vec(b"raw-\xff".to_vec())),
            Err(io::Error::from_raw_os_error(libc::EIO)),
            Ok(OsString::from("must-not-read")),
        ]
        .into_iter();
        let error = collect_names_detailed(|| observations.next().transpose(), None).unwrap_err();
        assert_eq!(error.observed, 2);
        let DetailedListErrorKind::Io(source) = error.kind else {
            panic!("partial native read failure must remain an I/O error");
        };
        assert_eq!(source.raw_os_error(), Some(libc::EIO));
        assert_eq!(
            observations.next().unwrap().unwrap(),
            OsStr::new("must-not-read")
        );
    }

    #[test]
    fn excess_witness_is_the_native_observation_and_stops_before_sorting() {
        let mut observations = ["z", "a", "b", "must-not-read"].into_iter();
        let error = collect_names_detailed(|| Ok(observations.next().map(OsString::from)), Some(2))
            .unwrap_err();
        assert_eq!(error.observed, 3);
        assert!(
            matches!(error.kind, DetailedListErrorKind::LimitExceeded { max: 2, excess }
            if excess == OsStr::new("b"))
        );
        assert_eq!(observations.next(), Some("must-not-read"));
    }

    #[test]
    fn exact_cap_sorts_only_a_complete_listing_and_dot_names_do_not_count() {
        let mut observations = ["z", ".", "..", "a"].into_iter();
        let names = collect_names_detailed(|| Ok(observations.next().map(OsString::from)), Some(2))
            .unwrap();
        assert_eq!(names, [OsString::from("a"), OsString::from("z")]);
        assert!(collect_names_detailed(|| Ok(None), Some(0))
            .unwrap()
            .is_empty());
    }
}

#[cfg(test)]
mod prefix_listing_tests {
    use super::*;

    #[test]
    fn native_prefix_keeps_order_and_stops_at_the_first_real_excess() {
        let mut observations = ["z", "a", "excess", "must-not-read"].into_iter();
        let collected =
            collect_names(|| Ok(observations.next().map(OsString::from)), Some(2)).unwrap();
        assert_eq!(collected.names, [OsString::from("z"), OsString::from("a")]);
        assert_eq!(collected.excess.as_deref(), Some(OsStr::new("excess")));
        assert_eq!(
            collected.into_prefix(),
            (vec!["z".to_string(), "a".to_string()], true)
        );
        assert_eq!(observations.next(), Some("must-not-read"));
    }

    #[test]
    fn native_prefix_counts_non_utf8_before_converting_the_result() {
        let mut observations = [
            OsString::from_vec(b"raw-\xff".to_vec()),
            OsString::from("z"),
            OsString::from("excess"),
            OsString::from("must-not-read"),
        ]
        .into_iter();
        let collected = collect_names(|| Ok(observations.next()), Some(2)).unwrap();
        assert_eq!(collected.names.len(), 2);
        assert_eq!(collected.into_prefix(), (vec!["z".to_string()], true));
        assert_eq!(observations.next(), Some(OsString::from("must-not-read")));
    }

    #[test]
    fn native_prefix_distinguishes_zero_exact_cap_and_overflow() {
        let mut dots = [".", ".."].into_iter();
        assert_eq!(
            collect_names(|| Ok(dots.next().map(OsString::from)), Some(0))
                .unwrap()
                .into_prefix(),
            (Vec::<String>::new(), false)
        );
        let mut nonempty = [".", "first", "must-not-read"].into_iter();
        assert_eq!(
            collect_names(|| Ok(nonempty.next().map(OsString::from)), Some(0))
                .unwrap()
                .into_prefix(),
            (Vec::<String>::new(), true)
        );
        assert_eq!(nonempty.next(), Some("must-not-read"));
        let mut exact = ["z", ".", "..", "a"].into_iter();
        assert_eq!(
            collect_names(|| Ok(exact.next().map(OsString::from)), Some(2))
                .unwrap()
                .into_prefix(),
            (vec!["z".to_string(), "a".to_string()], false)
        );
    }

    #[test]
    fn native_prefix_preserves_read_errors_even_after_the_cap_is_filled() {
        let first =
            collect_names(|| Err(io::Error::from_raw_os_error(libc::EACCES)), Some(0)).unwrap_err();
        assert_eq!(first.observed, 0);
        assert_eq!(first.source.raw_os_error(), Some(libc::EACCES));
        let mut observations = [
            Ok(OsString::from("z")),
            Ok(OsString::from("a")),
            Err(io::Error::from_raw_os_error(libc::EIO)),
            Ok(OsString::from("must-not-read")),
        ]
        .into_iter();
        let error = collect_names(|| observations.next().transpose(), Some(2)).unwrap_err();
        assert_eq!(error.observed, 2);
        assert_eq!(error.source.raw_os_error(), Some(libc::EIO));
        assert_eq!(
            observations.next().unwrap().unwrap(),
            OsStr::new("must-not-read")
        );
    }
}
