//! One explicit workspace-tree pass. No poller or filesystem writeback.
//!
//! Main-assigned runtimes only. Each file commits document/lexical index/edge
//! and cursor together; post-commit effect failures remain committed outcomes.
//! Tree reads are synchronous, streamed, and not an adversarial snapshot.
//! A `from_backend` runtime uses the same SQLite backend for typed stores,
//! the head query and the writer fence; secondary assignments are refused.

use std::fmt;
#[cfg(not(unix))]
use std::fs;
use std::fs::File;
use std::future::Future;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::time::{SystemTime, UNIX_EPOCH};

use khive_runtime::{BackendId, KhiveRuntime, NamespaceToken, RuntimeError, VerbRegistry};
use khive_storage::types::StorageResult;
use khive_storage::{SqlStatement, SqlValue, SqlWriter, StorageCapability, StorageError};
use khive_types::{EdgeRelation, Hash32, Id128};

use crate::{cursor, WorkspaceMirrorConfig};

#[cfg(test)]
pub(crate) const HISTORY_PAGE_SIZE: u32 = 50;

/// A selected file that exceeded the configured per-file byte limit.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OversizedWorkspaceFile {
    /// Masked path relative to the workspace root.
    pub path: PathBuf,
    /// Bytes observed before stopping; the file can contain more bytes.
    pub observed_bytes: u128,
}

/// Confirmed commits, unchanged files, and included paths skipped during a pass.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct MirrorPassSummary {
    /// Effective per-file byte limit, or `None` when reads are unlimited.
    pub max_file_bytes: Option<u64>,
    /// Selected files stopped after observing bytes beyond the configured limit.
    pub oversized_files: Vec<OversizedWorkspaceFile>,
    /// Files whose document/lexical/cursor transaction was confirmed committed.
    pub committed: usize,
    /// Files whose checksum already matched committed progress.
    pub unchanged: usize,
    /// Masked relative paths whose bytes were not UTF-8; no document or cursor was written.
    pub skipped_non_utf8: Vec<PathBuf>,
    /// Masked relative paths whose prior document has no unique current head.
    pub skipped_no_current: Vec<PathBuf>,
    /// Masked relative paths and stable codes for pre-write policy refusals.
    pub refused: Vec<(PathBuf, &'static str)>,
    /// Masked relative paths of links or entries swapped before safe opening.
    pub skipped_entries: Vec<PathBuf>,
}

/// A complete input or a proven lower bound for an oversized input.
#[derive(Debug, Eq, PartialEq)]
enum SelectedFileBytes {
    Complete(Vec<u8>),
    Oversized { observed_at_least: u128 },
}

/// Read a selected file, optionally stopping after one byte beyond the limit.
fn read_selected_file<R: Read>(
    reader: &mut R,
    max_bytes: Option<u64>,
) -> std::io::Result<SelectedFileBytes> {
    let mut raw = Vec::new();
    let Some(limit) = max_bytes else {
        reader.read_to_end(&mut raw)?;
        return Ok(SelectedFileBytes::Complete(raw));
    };

    let mut bounded = (&mut *reader).take(limit);
    bounded.read_to_end(&mut raw)?;
    if bounded.limit() != 0 {
        return Ok(SelectedFileBytes::Complete(raw));
    }

    let mut sentinel = [0_u8; 1];
    loop {
        match reader.read(&mut sentinel) {
            Ok(0) => return Ok(SelectedFileBytes::Complete(raw)),
            Ok(_) => {
                return Ok(SelectedFileBytes::Oversized {
                    observed_at_least: u128::from(limit) + 1,
                });
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
}

fn masked_diagnostic(path: &Path) -> PathBuf {
    PathBuf::from(
        khive_runtime::secret_gate::mask_for_redaction_surface(
            khive_runtime::secret_gate::RedactionSurface::WorkspaceMirror,
            &path.to_string_lossy(),
        )
        .into_owned(),
    )
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PreviousDocument {
    Absent,
    Ambiguous,
    Current(Id128),
}

/// State of the current file, separate from earlier committed files.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FileCommitState {
    /// No canonical write attempt for this file was made.
    NotAttempted,
    /// Preserve the native cause; an outer error is not a rollback receipt.
    Unconfirmed,
    /// Document, required lexical writes and cursor committed before effects failed.
    Committed(Id128),
}

#[derive(Debug)]
enum Failure {
    Runtime(RuntimeError),
    Io(std::io::Error),
}

/// Failure retaining progress, file identity and the native error cause.
#[derive(Debug)]
pub struct MirrorPassError {
    /// Confirmed commits in this pass, including later files after a deferred read failure.
    /// Includes this file for a post-commit failure.
    pub progress: MirrorPassSummary,
    /// Masked diagnostic path associated with this error, if filesystem work began.
    pub file: Option<PathBuf>,
    /// Do not infer rollback from an unconfirmed outer Runtime error.
    pub commit_state: FileCommitState,
    cause: Box<Failure>,
}

impl MirrorPassError {
    fn runtime(
        progress: &MirrorPassSummary,
        file: Option<&Path>,
        commit_state: FileCommitState,
        error: RuntimeError,
    ) -> Self {
        Self {
            progress: progress.clone(),
            file: file.map(masked_diagnostic),
            commit_state,
            cause: Box::new(Failure::Runtime(error)),
        }
    }

    fn io(progress: &MirrorPassSummary, file: &Path, error: std::io::Error) -> Self {
        Self {
            progress: progress.clone(),
            file: Some(masked_diagnostic(file)),
            commit_state: FileCommitState::NotAttempted,
            cause: Box::new(Failure::Io(error)),
        }
    }

    /// Retain typed Runtime errors, including the assigned-backend refusal.
    pub fn runtime_error(&self) -> Option<&RuntimeError> {
        match self.cause.as_ref() {
            Failure::Runtime(error) => Some(error),
            Failure::Io(_) => None,
        }
    }
}

impl fmt::Display for MirrorPassError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "workspace mirror {:?}: ", self.commit_state)?;
        match self.cause.as_ref() {
            Failure::Runtime(error) => write!(f, "{error}"),
            Failure::Io(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for MirrorPassError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self.cause.as_ref() {
            Failure::Runtime(error) => Some(error),
            Failure::Io(error) => Some(error),
        }
    }
}

/// Defer only a selected file's known local open/read failure, before storage.
/// Resource exhaustion and other unclassified I/O errors still stop the pass.
fn defer_file_io(
    progress: &MirrorPassSummary,
    path: &Path,
    error: std::io::Error,
    first: &mut Option<MirrorPassError>,
) -> Result<(), Box<MirrorPassError>> {
    let local = matches!(
        error.kind(),
        std::io::ErrorKind::NotFound
            | std::io::ErrorKind::PermissionDenied
            | std::io::ErrorKind::InvalidData
            | std::io::ErrorKind::UnexpectedEof
    );
    if !local {
        return Err(Box::new(MirrorPassError::io(progress, path, error)));
    }
    first.get_or_insert_with(|| MirrorPassError::io(progress, path, error));
    Ok(())
}

fn invalid(message: &str) -> RuntimeError {
    RuntimeError::InvalidInput(message.to_owned())
}

fn seconds(time: SystemTime) -> Result<i64, RuntimeError> {
    match time.duration_since(UNIX_EPOCH) {
        Ok(duration) => i64::try_from(duration.as_secs())
            .map_err(|_| invalid("workspace mirror timestamp overflow")),
        Err(error) => i64::try_from(error.duration().as_secs())
            .ok()
            .and_then(i64::checked_neg)
            .ok_or_else(|| invalid("workspace mirror timestamp overflow")),
    }
}

/// Percent-encoded canonical absolute path; Unix backslashes remain literal bytes.
pub(crate) fn file_uri(path: &Path) -> Option<String> {
    let raw = path.to_str()?;
    let normalized;
    let raw = if cfg!(windows) {
        normalized = raw
            .strip_prefix(r"\\?\UNC\")
            .map(|rest| format!("//{}", rest.replace('\\', "/")))
            .unwrap_or_else(|| raw.strip_prefix(r"\\?\").unwrap_or(raw).replace('\\', "/"));
        normalized.as_str()
    } else {
        raw
    };
    let mut uri = if cfg!(windows) && raw.starts_with("//") {
        String::from("file:")
    } else if raw.starts_with('/') {
        String::from("file://")
    } else {
        String::from("file:///")
    };
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for byte in raw.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~/:".contains(&byte) {
            uri.push(char::from(byte));
        } else {
            uri.push('%');
            uri.push(char::from(HEX[usize::from(byte >> 4)]));
            uri.push(char::from(HEX[usize::from(byte & 15)]));
        }
    }
    Some(uri)
}

/// Cursor slots also partition by namespace; source_uri itself stays a file identity.
pub(crate) fn cursor_key(namespace: &str, source_uri: &str) -> String {
    format!("{}:{namespace}{source_uri}", namespace.len())
}

/// Capture history presence and current-head cardinality in one read snapshot.
/// The row result is bounded to one; identifying heads may still inspect this
/// source URI's complete history and its matching supersedes edges.
async fn previous_document(
    runtime: &KhiveRuntime,
    token: &NamespaceToken,
    uri: &str,
    #[cfg(test)] hook: Option<&mut HeadReadHook>,
) -> Result<PreviousDocument, RuntimeError> {
    let namespace = token.namespace().as_str();
    // Preserve the typed entity accessor's namespace/access check.
    let _ = runtime.entities(token)?;
    let sql = runtime.sql();
    let mut reader = sql.reader().await?;
    let row = reader
        .query_row(SqlStatement {
            sql: include_str!("../sql/workspace_mirror_previous_document.sql").into(),
            params: vec![
                SqlValue::Text(namespace.to_owned()),
                SqlValue::Text("$.source_uri".to_owned()),
                SqlValue::Text(uri.to_owned()),
                SqlValue::Text(EdgeRelation::Supersedes.to_string()),
            ],
            label: Some("workspace_mirror_previous_document".into()),
        })
        .await?
        .ok_or_else(|| {
            RuntimeError::Internal("workspace mirror head query returned no row".into())
        })?;
    drop(reader);

    // The test-only seam holds a completed observation before any write attempt.
    #[cfg(test)]
    if let Some(hook) = hook {
        if let Some(reached) = hook.reached.take() {
            let _ = reached.send(());
        }
        if let Some(release) = hook.release.take() {
            release.await.map_err(|_| {
                RuntimeError::Internal("workspace mirror head test release dropped".into())
            })?;
        }
    }

    let history = match row.get("has_history") {
        Some(SqlValue::Integer(value)) if *value == 0 || *value == 1 => *value,
        _ => {
            return Err(RuntimeError::Internal(
                "workspace mirror head query returned invalid history".into(),
            ))
        }
    };
    if history == 0 {
        return Ok(PreviousDocument::Absent);
    }
    // Preserve the typed graph accessor's check for nonempty history.
    let _ = runtime.graph(token)?;
    match (row.get("head_count"), row.get("head_id")) {
        (Some(SqlValue::Integer(1)), Some(SqlValue::Text(id))) => {
            let id = id.parse::<Id128>().map_err(|_| {
                RuntimeError::Internal("workspace mirror head has an invalid id".into())
            })?;
            Ok(PreviousDocument::Current(id))
        }
        (Some(SqlValue::Integer(0 | 2)), _) => Ok(PreviousDocument::Ambiguous),
        _ => Err(RuntimeError::Internal(
            "workspace mirror head query returned invalid cardinality".into(),
        )),
    }
}

#[cfg(test)]
pub(crate) struct HeadReadHook {
    pub reached: Option<tokio::sync::oneshot::Sender<()>>,
    pub release: Option<tokio::sync::oneshot::Receiver<()>>,
}

#[cfg(test)]
pub(crate) async fn previous_document_for_test(
    runtime: &KhiveRuntime,
    token: &NamespaceToken,
    uri: &str,
) -> Result<PreviousDocument, RuntimeError> {
    previous_document(runtime, token, uri, None).await
}

struct CursorAdvance {
    key: String,
    namespace: String,
    uri: String,
    expected: Option<cursor::CursorRow>,
    hash: String,
    mtime: i64,
    synced: i64,
}

fn advance_cursor<'w>(
    writer: &'w mut dyn SqlWriter,
    update: CursorAdvance,
    created_id: Id128,
) -> Pin<Box<dyn Future<Output = StorageResult<()>> + Send + 'w>> {
    Box::pin(async move {
        let current = cursor::get_on_writer(writer, &update.key).await?;
        if current != update.expected {
            return Err(StorageError::InvalidInput {
                capability: StorageCapability::Sql,
                operation: "workspace mirror cursor fence".into(),
                message: "workspace mirror cursor changed before commit".to_owned(),
            });
        }
        let head = writer
            .query_scalar(SqlStatement {
                sql: khive_runtime::sql!("workspace_mirror_current_head").into(),
                params: vec![
                    SqlValue::Text(update.namespace),
                    SqlValue::Text("$.source_uri".into()),
                    SqlValue::Text(update.uri),
                    SqlValue::Text(created_id.to_string()),
                    SqlValue::Text(EdgeRelation::Supersedes.to_string()),
                ],
                label: None,
            })
            .await?;
        if !matches!(head, Some(SqlValue::Integer(1))) {
            return Err(StorageError::InvalidInput {
                capability: StorageCapability::Sql,
                operation: "workspace mirror head fence".into(),
                message: "workspace mirror source URI head changed before commit".to_owned(),
            });
        }
        cursor::upsert_on_writer(
            writer,
            &update.key,
            Some(update.mtime),
            Some(&update.hash),
            Some(update.synced),
        )
        .await
    })
}

struct DirectoryFrame {
    path: PathBuf,
    names: std::vec::IntoIter<std::ffi::OsString>,
    #[cfg(unix)]
    handle: File,
}

pub(crate) fn validate_root_spelling(project_root: &Path) -> std::io::Result<()> {
    let raw = project_root.as_os_str().as_encoded_bytes();
    let separator = |byte| byte == b'/' || (cfg!(windows) && byte == b'\\');
    if raw.is_empty()
        || raw.last().is_some_and(|byte| separator(*byte))
        || raw
            .split(|byte| separator(*byte))
            .any(|part| part == b"." || part == b"..")
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "workspace mirror root has a refused spelling",
        ));
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn validate_root_spelling_for_test(project_root: &Path) -> std::io::Result<()> {
    validate_root_spelling(project_root)
}

#[cfg(unix)]
fn root_frame(
    project_root: &Path,
    #[cfg(test)] before_open: &mut Option<&mut (dyn FnMut(&Path) + Send)>,
) -> std::io::Result<(PathBuf, DirectoryFrame)> {
    use std::os::unix::fs::MetadataExt;
    validate_root_spelling(project_root)?;
    let handle = File::from(khive_fs::directory_walk::open_dir_nofollow(project_root)?);
    #[cfg(test)]
    if let Some(hook) = before_open.as_deref_mut() {
        hook(project_root);
    }
    let root = std::fs::canonicalize(project_root)?;
    let pinned = khive_fs::fd_relative::stat_fd(&handle)?;
    let named = std::fs::metadata(&root)?;
    #[allow(clippy::unnecessary_cast)]
    let pinned_identity = khive_fs::fd_relative::FileIdentity {
        dev: pinned.st_dev as u64,
        ino: pinned.st_ino as u64,
    };
    if pinned_identity.dev != named.dev() || pinned_identity.ino != named.ino() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "workspace mirror root changed while pinning",
        ));
    }
    let names = khive_fs::fd_relative::list_names(&handle)?.into_iter();
    Ok((
        root.clone(),
        DirectoryFrame {
            path: root,
            names,
            handle,
        },
    ))
}

#[cfg(not(unix))]
fn root_frame(
    project_root: &Path,
    #[cfg(test)] _before_open: &mut Option<&mut (dyn FnMut(&Path) + Send)>,
) -> std::io::Result<(PathBuf, DirectoryFrame)> {
    validate_root_spelling(project_root)?;
    let metadata = fs::symlink_metadata(project_root)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "workspace mirror root must be a real directory",
        ));
    }
    let root = fs::canonicalize(project_root)?;
    let names = portable_names(&root)?.into_iter();
    Ok((root.clone(), DirectoryFrame { path: root, names }))
}

#[cfg(not(unix))]
fn portable_names(path: &Path) -> std::io::Result<Vec<std::ffi::OsString>> {
    let mut names = fs::read_dir(path)?
        .map(|entry| entry.map(|e| e.file_name()))
        .collect::<std::io::Result<Vec<_>>>()?;
    names.sort_by(|a, b| a.as_encoded_bytes().cmp(b.as_encoded_bytes()));
    Ok(names)
}

/// Mirror one tree sequentially, retaining at most one file's body at a time.
///
/// With no file limit, selected regular files are read in full; with a limit,
/// oversized files are reported and skipped. Admitted UTF-8 files are fully
/// read and hashed even when mtime is unchanged.
/// Invalid UTF-8 files are skipped and named in the summary, without writes.
/// Paths must be Unicode and symlink entries are skipped. This does not lock the tree or
/// promise ABA-proof history serialization. Known selected-file open/read errors
/// and content changes before storage defer the first error until traversal ends,
/// allowing healthy files to commit. Root/directory, infrastructure and storage
/// errors still stop the pass immediately. Inspect progress and commit_state
/// before retrying; an error never implies that the whole pass rolled back.
pub async fn mirror_directory_once(
    runtime: &KhiveRuntime,
    registry: &VerbRegistry,
    token: &NamespaceToken,
    project_root: &Path,
    config: &WorkspaceMirrorConfig,
) -> Result<MirrorPassSummary, MirrorPassError> {
    #[cfg(test)]
    {
        mirror_directory_once_inner(
            runtime,
            registry,
            token,
            project_root,
            config,
            None,
            None,
            None,
        )
        .await
    }
    #[cfg(not(test))]
    {
        mirror_directory_once_inner(runtime, registry, token, project_root, config).await
    }
}

#[cfg(test)]
pub(crate) async fn mirror_directory_once_with_hook(
    runtime: &KhiveRuntime,
    registry: &VerbRegistry,
    token: &NamespaceToken,
    project_root: &Path,
    config: &WorkspaceMirrorConfig,
    hook: &mut (dyn FnMut(&Path) + Send),
) -> Result<MirrorPassSummary, MirrorPassError> {
    mirror_directory_once_inner(
        runtime,
        registry,
        token,
        project_root,
        config,
        Some(hook),
        None,
        None,
    )
    .await
}

#[cfg(test)]
pub(crate) async fn mirror_directory_once_with_head_hook(
    runtime: &KhiveRuntime,
    registry: &VerbRegistry,
    token: &NamespaceToken,
    project_root: &Path,
    config: &WorkspaceMirrorConfig,
    hook: &mut HeadReadHook,
) -> Result<MirrorPassSummary, MirrorPassError> {
    mirror_directory_once_inner(
        runtime,
        registry,
        token,
        project_root,
        config,
        None,
        Some(hook),
        None,
    )
    .await
}

#[cfg(test)]
pub(crate) async fn mirror_directory_once_with_read_hook(
    runtime: &KhiveRuntime,
    registry: &VerbRegistry,
    token: &NamespaceToken,
    project_root: &Path,
    config: &WorkspaceMirrorConfig,
    hook: &mut (dyn FnMut(&Path) + Send),
) -> Result<MirrorPassSummary, MirrorPassError> {
    mirror_directory_once_inner(
        runtime,
        registry,
        token,
        project_root,
        config,
        None,
        None,
        Some(hook),
    )
    .await
}

#[cfg(test)]
struct ReadWithProgressHook<'a> {
    file: &'a mut File,
    path: &'a Path,
    hook: &'a mut (dyn FnMut(&Path) + Send),
    fired: bool,
}

#[cfg(test)]
impl Read for ReadWithProgressHook<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let read = self.file.read(buffer)?;
        if read != 0 && !self.fired {
            self.fired = true;
            (self.hook)(self.path);
        }
        Ok(read)
    }
}

// The three hooks exist only in test builds; a release build of this function takes five arguments.
#[cfg_attr(test, allow(clippy::too_many_arguments))]
async fn mirror_directory_once_inner(
    runtime: &KhiveRuntime,
    registry: &VerbRegistry,
    token: &NamespaceToken,
    project_root: &Path,
    config: &WorkspaceMirrorConfig,
    #[cfg(test)] mut before_open: Option<&mut (dyn FnMut(&Path) + Send)>,
    #[cfg(test)] mut head_hook: Option<&mut HeadReadHook>,
    #[cfg(test)] mut read_hook: Option<&mut (dyn FnMut(&Path) + Send)>,
) -> Result<MirrorPassSummary, MirrorPassError> {
    let mut progress = MirrorPassSummary {
        max_file_bytes: config.max_file_bytes(),
        ..MirrorPassSummary::default()
    };
    if runtime.backend_id().as_str() != BackendId::MAIN {
        return Err(MirrorPassError::runtime(
            &progress,
            None,
            FileCommitState::NotAttempted,
            invalid(&format!(
                "workspace mirror requires main backend; assigned backend is {}",
                runtime.backend_id()
            )),
        ));
    }
    #[cfg(test)]
    let (root, first) = root_frame(project_root, &mut before_open)
        .map_err(|error| MirrorPassError::io(&progress, project_root, error))?;
    #[cfg(not(test))]
    let (root, first) = root_frame(project_root)
        .map_err(|error| MirrorPassError::io(&progress, project_root, error))?;
    let mut directories = vec![first];
    let mut first_file_error = None;
    while let Some(frame) = directories.last_mut() {
        let Some(name) = frame.names.next() else {
            directories.pop();
            continue;
        };
        let path = frame.path.join(&name);
        let relative = path.strip_prefix(&root).map_err(|_| {
            MirrorPassError::runtime(
                &progress,
                Some(&path),
                FileCommitState::NotAttempted,
                invalid("workspace mirror path escaped its root"),
            )
        })?;

        #[cfg(unix)]
        let (mut file, before) = {
            use khive_fs::fd_relative::{open_at, open_dir_at, stat_at, stat_fd, FileIdentity};
            let observed = stat_at(&frame.handle, &name)
                .map_err(|error| MirrorPassError::io(&progress, &path, error))?;
            let kind = observed.st_mode & libc::S_IFMT;
            if kind == libc::S_IFLNK {
                progress.skipped_entries.push(masked_diagnostic(relative));
                continue;
            }
            if kind != libc::S_IFDIR && kind != libc::S_IFREG {
                continue;
            }
            if kind == libc::S_IFREG && !config.includes(relative) {
                continue;
            }
            #[cfg(test)]
            if let Some(hook) = before_open.as_deref_mut() {
                hook(&path);
            }
            let opened = if kind == libc::S_IFDIR {
                open_dir_at(&frame.handle, &name)
            } else {
                open_at(&frame.handle, &name, false)
            };
            let handle = match opened {
                Ok(handle) => handle,
                Err(error) => {
                    if matches!(error.raw_os_error(), Some(libc::ELOOP | libc::ENOTDIR)) {
                        progress.skipped_entries.push(masked_diagnostic(relative));
                        continue;
                    }
                    if kind == libc::S_IFREG {
                        defer_file_io(&progress, &path, error, &mut first_file_error)
                            .map_err(|error| *error)?;
                        continue;
                    }
                    return Err(MirrorPassError::io(&progress, &path, error));
                }
            };
            let actual =
                stat_fd(&handle).map_err(|error| MirrorPassError::io(&progress, &path, error))?;
            #[allow(clippy::unnecessary_cast)]
            let observed_identity = FileIdentity {
                dev: observed.st_dev as u64,
                ino: observed.st_ino as u64,
            };
            #[allow(clippy::unnecessary_cast)]
            let actual_identity = FileIdentity {
                dev: actual.st_dev as u64,
                ino: actual.st_ino as u64,
            };
            if observed_identity != actual_identity {
                progress.skipped_entries.push(masked_diagnostic(relative));
                continue;
            }
            if kind == libc::S_IFDIR {
                if actual.st_mode & libc::S_IFMT != libc::S_IFDIR {
                    progress.skipped_entries.push(masked_diagnostic(relative));
                    continue;
                }
                let names = khive_fs::fd_relative::list_names(&handle)
                    .map_err(|error| MirrorPassError::io(&progress, &path, error))?
                    .into_iter();
                directories.push(DirectoryFrame {
                    path,
                    names,
                    handle,
                });
                continue;
            }
            let before = handle
                .metadata()
                .map_err(|error| MirrorPassError::io(&progress, &path, error))?;
            if actual.st_mode & libc::S_IFMT != libc::S_IFREG || !before.is_file() {
                progress.skipped_entries.push(masked_diagnostic(relative));
                continue;
            }
            (handle, before)
        };

        #[cfg(not(unix))]
        let (mut file, before) = {
            let observed = fs::symlink_metadata(&path)
                .map_err(|error| MirrorPassError::io(&progress, &path, error))?;
            if observed.file_type().is_symlink() {
                progress.skipped_entries.push(masked_diagnostic(relative));
                continue;
            }
            if observed.is_dir() {
                #[cfg(test)]
                if let Some(hook) = before_open.as_deref_mut() {
                    hook(&path);
                }
                let names = portable_names(&path)
                    .map_err(|error| MirrorPassError::io(&progress, &path, error))?
                    .into_iter();
                directories.push(DirectoryFrame { path, names });
                continue;
            }
            if !observed.is_file() || !config.includes(relative) {
                continue;
            }
            #[cfg(test)]
            if let Some(hook) = before_open.as_deref_mut() {
                hook(&path);
            }
            let file = match khive_fs::opened_file::open_regular_file_within(&root, &path) {
                Ok(file) => file,
                Err(
                    khive_fs::opened_file::ContainedOpenError::NotRegular
                    | khive_fs::opened_file::ContainedOpenError::Resolve(_)
                    | khive_fs::opened_file::ContainedOpenError::Escapes { .. },
                ) => {
                    progress.skipped_entries.push(masked_diagnostic(relative));
                    continue;
                }
                Err(
                    khive_fs::opened_file::ContainedOpenError::Open(error)
                    | khive_fs::opened_file::ContainedOpenError::Metadata(error),
                ) => {
                    defer_file_io(&progress, &path, error, &mut first_file_error)
                        .map_err(|error| *error)?;
                    continue;
                }
            };
            let before = file
                .metadata()
                .map_err(|error| MirrorPassError::io(&progress, &path, error))?;
            (file, before)
        };

        let name = relative.to_str().ok_or_else(|| {
            MirrorPassError::runtime(
                &progress,
                Some(&path),
                FileCommitState::NotAttempted,
                invalid("workspace mirror paths must be Unicode"),
            )
        })?;
        let uri = file_uri(&path).ok_or_else(|| {
            MirrorPassError::runtime(
                &progress,
                Some(&path),
                FileCommitState::NotAttempted,
                invalid("workspace mirror paths must be Unicode"),
            )
        })?;
        let key = cursor_key(token.namespace().as_str(), &uri);
        let modified = before
            .modified()
            .map_err(|error| MirrorPassError::io(&progress, &path, error))?;
        #[cfg(test)]
        let selected = match read_hook.as_deref_mut() {
            Some(hook) => {
                let mut reader = ReadWithProgressHook {
                    file: &mut file,
                    path: &path,
                    hook,
                    fired: false,
                };
                read_selected_file(&mut reader, progress.max_file_bytes)
            }
            None => read_selected_file(&mut file, progress.max_file_bytes),
        };
        #[cfg(not(test))]
        let selected = read_selected_file(&mut file, progress.max_file_bytes);
        let raw = match selected {
            Ok(SelectedFileBytes::Complete(raw)) => raw,
            Ok(SelectedFileBytes::Oversized { observed_at_least }) => {
                progress.oversized_files.push(OversizedWorkspaceFile {
                    path: masked_diagnostic(relative),
                    observed_bytes: observed_at_least,
                });
                continue;
            }
            Err(error) => {
                defer_file_io(&progress, &path, error, &mut first_file_error)
                    .map_err(|error| *error)?;
                continue;
            }
        };
        let after = file
            .metadata()
            .map_err(|error| MirrorPassError::io(&progress, &path, error))?;
        if before.len() != after.len()
            || modified
                != after
                    .modified()
                    .map_err(|error| MirrorPassError::io(&progress, &path, error))?
        {
            first_file_error.get_or_insert_with(|| {
                MirrorPassError::runtime(
                    &progress,
                    Some(&path),
                    FileCommitState::NotAttempted,
                    invalid("workspace mirror file changed while reading"),
                )
            });
            continue;
        }
        let raw = match String::from_utf8(raw) {
            Ok(raw) => raw,
            Err(_) => {
                progress.skipped_non_utf8.push(masked_diagnostic(relative));
                continue;
            }
        };
        let checksum = Hash32::from_blake3(raw.as_bytes()).to_string();
        let masked = khive_runtime::secret_gate::mask_for_redaction_surface(
            khive_runtime::secret_gate::RedactionSurface::WorkspaceMirror,
            &raw,
        );
        let expected = {
            let mut reader = runtime.sql().reader().await.map_err(|error| {
                MirrorPassError::runtime(
                    &progress,
                    Some(&path),
                    FileCommitState::NotAttempted,
                    error.into(),
                )
            })?;
            cursor::get(&mut *reader, &key).await.map_err(|error| {
                MirrorPassError::runtime(
                    &progress,
                    Some(&path),
                    FileCommitState::NotAttempted,
                    error.into(),
                )
            })?
        };
        #[cfg(test)]
        let previous = previous_document(runtime, token, &uri, head_hook.as_deref_mut()).await;
        #[cfg(not(test))]
        let previous = previous_document(runtime, token, &uri).await;
        let previous = previous.map_err(|error| {
            MirrorPassError::runtime(&progress, Some(&path), FileCommitState::NotAttempted, error)
        })?;
        let previous = match previous {
            PreviousDocument::Ambiguous => {
                progress
                    .skipped_no_current
                    .push(masked_diagnostic(relative));
                continue;
            }
            PreviousDocument::Absent if expected.is_some() => {
                progress
                    .skipped_no_current
                    .push(masked_diagnostic(relative));
                continue;
            }
            PreviousDocument::Absent => None,
            PreviousDocument::Current(id) => Some(id),
        };
        if expected
            .as_ref()
            .is_some_and(|row| row.last_hash.as_deref() == Some(checksum.as_str()))
        {
            progress.unchanged = progress.unchanged.checked_add(1).ok_or_else(|| {
                MirrorPassError::runtime(
                    &progress,
                    Some(&path),
                    FileCommitState::NotAttempted,
                    invalid("workspace mirror counter overflow"),
                )
            })?;
            continue;
        }
        let source_type = match path.extension().and_then(|extension| extension.to_str()) {
            Some(extension)
                if extension.eq_ignore_ascii_case("md")
                    || extension.eq_ignore_ascii_case("markdown") =>
            {
                "text/markdown"
            }
            _ => "text/plain",
        };
        let update = CursorAdvance {
            key,
            namespace: token.namespace().as_str().to_owned(),
            uri: uri.clone(),
            expected,
            hash: checksum.clone(),
            mtime: seconds(modified).map_err(|error| {
                MirrorPassError::runtime(
                    &progress,
                    Some(&path),
                    FileCommitState::NotAttempted,
                    error,
                )
            })?,
            synced: seconds(SystemTime::now()).map_err(|error| {
                MirrorPassError::runtime(
                    &progress,
                    Some(&path),
                    FileCommitState::NotAttempted,
                    error,
                )
            })?,
        };
        let committed = progress.committed.checked_add(1).ok_or_else(|| {
            MirrorPassError::runtime(
                &progress,
                Some(&path),
                FileCommitState::NotAttempted,
                invalid("workspace mirror counter overflow"),
            )
        })?;
        let result = runtime
            .create_workspace_document_with_cursor(
                registry,
                token,
                (name, masked.as_ref()),
                (&uri, source_type, &checksum),
                previous,
                move |writer, created_id| advance_cursor(writer, update, created_id),
            )
            .await;
        let (id, effects) = match result {
            Ok(result) => result,
            Err(RuntimeError::CanonicalAdmission {
                op_index: 0,
                source,
            }) if matches!(source.as_ref(), RuntimeError::SecretDetected(_)) => {
                progress
                    .refused
                    .push((masked_diagnostic(relative), "SecretDetected"));
                continue;
            }
            Err(RuntimeError::SecretDetected(_)) => {
                progress
                    .refused
                    .push((masked_diagnostic(relative), "SecretDetected"));
                continue;
            }
            Err(error) => {
                return Err(MirrorPassError::runtime(
                    &progress,
                    Some(&path),
                    FileCommitState::Unconfirmed,
                    error,
                ));
            }
        };
        progress.committed = committed;
        if let Err(error) = effects {
            return Err(MirrorPassError::runtime(
                &progress,
                Some(&path),
                FileCommitState::Committed(id),
                error,
            ));
        }
    }
    if let Some(mut error) = first_file_error {
        error.progress = progress;
        return Err(error);
    }
    Ok(progress)
}

#[cfg(test)]
mod selected_file_bytes_tests {
    use super::{read_selected_file, SelectedFileBytes};
    use std::io::{self, Read};

    #[test]
    fn selected_file_resource_failures_are_not_deferred() {
        use super::{defer_file_io, MirrorPassSummary};
        let progress = MirrorPassSummary::default();
        let mut first = None;
        let missing = std::path::Path::new("first-missing.md");
        defer_file_io(
            &progress,
            missing,
            io::ErrorKind::NotFound.into(),
            &mut first,
        )
        .expect("known local failure is deferred");
        for kind in [
            io::ErrorKind::OutOfMemory,
            io::ErrorKind::TimedOut,
            io::ErrorKind::Other,
        ] {
            let fatal = std::path::Path::new("later-resource-failure.md");
            let error = defer_file_io(&progress, fatal, kind.into(), &mut first)
                .expect_err("resource or unclassified I/O failure stops the pass");
            assert_eq!(error.file.as_deref(), Some(fatal));
            assert_eq!(first.as_ref().unwrap().file.as_deref(), Some(missing));
        }
    }

    struct Counted<'a> {
        remaining: &'a [u8],
        delivered: usize,
    }

    impl Read for Counted<'_> {
        fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
            let n = output.len().min(self.remaining.len());
            output[..n].copy_from_slice(&self.remaining[..n]);
            self.remaining = &self.remaining[n..];
            self.delivered += n;
            Ok(n)
        }
    }

    fn counted(bytes: &[u8]) -> Counted<'_> {
        Counted {
            remaining: bytes,
            delivered: 0,
        }
    }

    #[test]
    fn at_limit_is_complete_and_preserves_bytes() {
        let mut input = counted(b"abc");
        assert_eq!(
            read_selected_file(&mut input, Some(3)).unwrap(),
            SelectedFileBytes::Complete(b"abc".to_vec())
        );
        assert_eq!(input.delivered, 3);
    }

    #[test]
    fn oversized_stops_after_one_extra_byte() {
        let mut input = counted(b"abcdef");
        assert_eq!(
            read_selected_file(&mut input, Some(3)).unwrap(),
            SelectedFileBytes::Oversized {
                observed_at_least: 4
            }
        );
        assert_eq!(input.delivered, 4);
    }

    #[test]
    fn zero_limit_distinguishes_empty_from_nonempty() {
        let mut empty = counted(b"");
        assert_eq!(
            read_selected_file(&mut empty, Some(0)).unwrap(),
            SelectedFileBytes::Complete(Vec::new())
        );
        let mut nonempty = counted(b"ab");
        assert_eq!(
            read_selected_file(&mut nonempty, Some(0)).unwrap(),
            SelectedFileBytes::Oversized {
                observed_at_least: 1
            }
        );
        assert_eq!(nonempty.delivered, 1);
    }

    #[test]
    fn unset_and_maximum_limit_accept_small_input() {
        let mut unlimited = counted(b"abc");
        assert_eq!(
            read_selected_file(&mut unlimited, None).unwrap(),
            SelectedFileBytes::Complete(b"abc".to_vec())
        );
        let mut maximum = counted(b"abc");
        assert_eq!(
            read_selected_file(&mut maximum, Some(u64::MAX)).unwrap(),
            SelectedFileBytes::Complete(b"abc".to_vec())
        );
    }

    struct GrowsAtProbe {
        initial: &'static [u8],
        grew: bool,
    }

    impl Read for GrowsAtProbe {
        fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
            if !self.initial.is_empty() {
                let n = output.len().min(self.initial.len());
                output[..n].copy_from_slice(&self.initial[..n]);
                self.initial = &self.initial[n..];
                return Ok(n);
            }
            if !self.grew && !output.is_empty() {
                self.grew = true;
                output[0] = b'z';
                return Ok(1);
            }
            Ok(0)
        }
    }

    #[test]
    fn growth_at_the_limit_is_observed_by_the_sentinel() {
        let mut input = GrowsAtProbe {
            initial: b"abc",
            grew: false,
        };
        assert_eq!(
            read_selected_file(&mut input, Some(3)).unwrap(),
            SelectedFileBytes::Oversized {
                observed_at_least: 4
            }
        );
        assert!(input.grew);
    }

    #[test]
    fn real_file_growth_is_observed_at_the_sentinel() {
        use std::fs::{File, OpenOptions};
        use std::io::{Seek, SeekFrom, Write};
        use std::path::PathBuf;
        use std::time::{SystemTime, UNIX_EPOCH};

        struct RemoveOnDrop {
            path: PathBuf,
            armed: bool,
        }
        impl Drop for RemoveOnDrop {
            fn drop(&mut self) {
                if self.armed {
                    let _ = std::fs::remove_file(&self.path);
                }
            }
        }

        struct GrowOnSentinel {
            reader: File,
            appender: File,
            delivered: usize,
            observed_lengths: Option<(u64, u64)>,
        }
        impl Read for GrowOnSentinel {
            fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
                if self.delivered == 3 && self.observed_lengths.is_none() && !output.is_empty() {
                    let before = self.reader.metadata()?.len();
                    self.appender.write_all(b"z")?;
                    let after = self.reader.metadata()?.len();
                    self.observed_lengths = Some((before, after));
                }
                let count = self.reader.read(output)?;
                self.delivered += count;
                Ok(count)
            }
        }

        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("khive-mirror-grow-{}-{nonce}", std::process::id()));
        let mut cleanup = RemoveOnDrop {
            path: path.clone(),
            armed: false,
        };
        let mut reader = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .unwrap();
        cleanup.armed = true;
        reader.write_all(b"abc").unwrap();
        reader.seek(SeekFrom::Start(0)).unwrap();
        assert_eq!(reader.metadata().unwrap().len(), 3);
        let appender = OpenOptions::new().append(true).open(&path).unwrap();
        let mut input = GrowOnSentinel {
            reader,
            appender,
            delivered: 0,
            observed_lengths: None,
        };
        assert_eq!(
            read_selected_file(&mut input, Some(3)).unwrap(),
            SelectedFileBytes::Oversized {
                observed_at_least: 4
            }
        );
        assert_eq!(input.observed_lengths, Some((3, 4)));
        assert_eq!(input.delivered, 4);
    }

    struct InterruptedOnProbe(u8);

    impl Read for InterruptedOnProbe {
        fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
            match self.0 {
                0 if !output.is_empty() => {
                    self.0 = 1;
                    output[0] = b'a';
                    Ok(1)
                }
                1 => {
                    self.0 = 2;
                    Err(io::Error::from(io::ErrorKind::Interrupted))
                }
                2 if !output.is_empty() => {
                    self.0 = 3;
                    output[0] = b'b';
                    Ok(1)
                }
                _ => Ok(0),
            }
        }
    }

    #[test]
    fn interrupted_sentinel_read_retries_without_losing_the_extra_byte() {
        let mut input = InterruptedOnProbe(0);
        assert_eq!(
            read_selected_file(&mut input, Some(1)).unwrap(),
            SelectedFileBytes::Oversized {
                observed_at_least: 2
            }
        );
    }

    struct FailsAfterPrefix(bool);

    impl Read for FailsAfterPrefix {
        fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
            if !self.0 && !output.is_empty() {
                self.0 = true;
                output[0] = b'a';
                Ok(1)
            } else {
                Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "read failed",
                ))
            }
        }
    }

    #[test]
    fn read_errors_are_not_converted_to_eof() {
        let mut before_limit = FailsAfterPrefix(false);
        assert_eq!(
            read_selected_file(&mut before_limit, Some(2))
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );
        let mut sentinel = FailsAfterPrefix(false);
        assert_eq!(
            read_selected_file(&mut sentinel, Some(1))
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );
    }
}
