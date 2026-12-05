//! The project registry (ADR-226 Decision 1): one store file per registered
//! project, under an operator-declared `project_root`, loaded from daemon
//! configuration with the code-map registry's checks (ADR-139).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::path::{Component, Path, PathBuf};

use serde::Deserialize;

use crate::code_map_runtime::{
    collect_protected_identities, has_uri_syntax, next_registration_generation, open_identity_file,
    opened_file_identity, opened_file_link_count,
};
use crate::{FileIdentity, KhiveRuntime, RegistrationGeneration, RuntimeError};

/// Operator declaration of one project, a `[[projects]]` entry in the daemon
/// configuration. The registry loader validates it, so one rejected entry
/// does not prevent the others from loading. A known key whose TOML value has
/// the wrong type stays a configuration error.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct ProjectConfig {
    /// The project name callers use, unique across entries.
    #[serde(default)]
    pub name: Option<String>,
    /// Absolute path of the store file, inside `project_root`.
    #[serde(default)]
    pub path: Option<String>,
    /// Forge slug of the repository the project describes.
    #[serde(default)]
    pub repo: Option<String>,
    /// `public` or `private`.
    #[serde(default)]
    pub visibility: Option<String>,
    /// Absolute path of one local clone or bare mirror of the repository.
    #[serde(default)]
    pub canonical_repo: Option<String>,
    /// The ref resolved in `canonical_repo`, for example `refs/remotes/origin/main`.
    #[serde(default)]
    pub default_ref: Option<String>,
    /// Actor ids holding the maintainer role; at least one.
    #[serde(default)]
    pub maintainers: Option<Vec<String>>,
    /// A registered code-map name (ADR-139), optional.
    #[serde(default)]
    pub code_map: Option<String>,
    /// Whether the store embeds. Every entry states it.
    #[serde(default)]
    pub embed: Option<bool>,
    /// `none`, `local:<dir>` or `repo:<path>`; `none` when absent.
    #[serde(default)]
    pub text_export: Option<String>,
    /// Unknown keys are kept so the loader rejects the entry that carries them.
    #[serde(default, flatten)]
    pub unknown_fields: BTreeMap<String, toml::Value>,
}

/// Who may read a project's text when it is written out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectVisibility {
    /// The repository is public.
    Public,
    /// The repository is private.
    Private,
}

/// Where `projects.export` writes a project's text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextExport {
    /// Nowhere.
    None,
    /// A local directory.
    Local(PathBuf),
    /// A path inside the repository.
    Repo(String),
}

/// A validated project entry held by the registry.
#[derive(Debug, Clone)]
pub struct RegisteredProject {
    name: String,
    path: PathBuf,
    repo: String,
    visibility: ProjectVisibility,
    canonical_repo: PathBuf,
    default_ref: String,
    maintainers: Vec<String>,
    code_map: Option<String>,
    embed: bool,
    text_export: TextExport,
    identity: FileIdentity,
    generation: RegistrationGeneration,
}

impl RegisteredProject {
    /// The project name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The canonical store path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The forge slug of the repository.
    pub fn repo(&self) -> &str {
        &self.repo
    }

    /// Whether the repository is public.
    pub fn visibility(&self) -> ProjectVisibility {
        self.visibility
    }

    /// The clone `lint` reads.
    pub fn canonical_repo(&self) -> &Path {
        &self.canonical_repo
    }

    /// The ref `lint` resolves against.
    pub fn default_ref(&self) -> &str {
        &self.default_ref
    }

    /// The actors holding the maintainer role.
    pub fn maintainers(&self) -> &[String] {
        &self.maintainers
    }

    /// Whether `actor` holds the maintainer role.
    pub fn is_maintainer(&self, actor: &str) -> bool {
        self.maintainers
            .iter()
            .any(|maintainer| maintainer == actor)
    }

    /// The registered code map the entry names, if any.
    pub fn code_map(&self) -> Option<&str> {
        self.code_map.as_deref()
    }

    /// Whether the store embeds.
    pub fn embed(&self) -> bool {
        self.embed
    }

    /// Where the project's text is written.
    pub fn text_export(&self) -> &TextExport {
        &self.text_export
    }

    /// The identity of the store file captured at load.
    pub fn identity(&self) -> FileIdentity {
        self.identity
    }

    /// The generation assigned when the entry registered.
    pub fn generation(&self) -> RegistrationGeneration {
        self.generation
    }
}

/// The projects registered from daemon configuration, by name.
#[derive(Debug, Default)]
pub struct ProjectRegistry {
    entries: BTreeMap<String, RegisteredProject>,
}

impl ProjectRegistry {
    /// Load the valid entries, creating an absent store file empty, and log
    /// each rejected entry with the check it failed without aborting the load.
    ///
    /// `protected_databases` lists the production database paths whose files
    /// and SQLite companions no project store may be.
    pub fn load(
        project_root: Option<&str>,
        entries: &[ProjectConfig],
        protected_databases: &[PathBuf],
    ) -> Self {
        if entries.is_empty() {
            if project_root.is_some() {
                if let Err(check) = canonical_root(project_root) {
                    tracing::warn!(check = %check, "project_root is invalid");
                }
            }
            return Self::default();
        }
        let root = canonical_root(project_root);
        let protected = collect_protected_identities(protected_databases);

        let mut name_counts = HashMap::<&str, usize>::new();
        for entry in entries {
            if let Some(name) = entry.name.as_deref() {
                *name_counts.entry(name).or_default() += 1;
            }
        }

        let mut validated = Vec::new();
        for entry in entries {
            let result = match (&root, &protected) {
                (Err(reason), _) | (_, Err(reason)) => Err(reason.clone()),
                (Ok(_), Ok(_))
                    if entry
                        .name
                        .as_deref()
                        .is_some_and(|name| name_counts.get(name).copied().unwrap_or(0) > 1) =>
                {
                    Err("name is duplicated".to_string())
                }
                (Ok(root), Ok(protected)) => validate_project(entry, root, protected),
            };
            match result {
                Ok(project) => validated.push(project),
                Err(check) => reject(entry.name.as_deref(), &check),
            }
        }

        // Two entries naming one file would share a store: neither registers.
        let mut identity_counts = HashMap::<FileIdentity, usize>::new();
        for project in &validated {
            *identity_counts.entry(project.identity).or_default() += 1;
        }
        let mut registered = BTreeMap::new();
        for project in validated {
            if identity_counts[&project.identity] > 1 {
                reject(Some(&project.name), "store file is named by another entry");
            } else {
                registered.insert(project.name.clone(), project);
            }
        }
        Self {
            entries: registered,
        }
    }

    /// Load with the production databases of `runtime` protected: its own file,
    /// the configured and anchored database paths, and the events database
    /// beside each.
    pub fn load_for_runtime(
        runtime: &KhiveRuntime,
        project_root: Option<&str>,
        entries: &[ProjectConfig],
    ) -> Self {
        let runtime_db_path = runtime.backend().pool().canonical_path().map(PathBuf::from);
        Self::load(
            project_root,
            entries,
            &crate::code_map_runtime::protected_database_paths(runtime.config(), runtime_db_path),
        )
    }

    /// Resolve a registered project by name.
    pub fn resolve(&self, name: &str) -> Result<&RegisteredProject, RuntimeError> {
        self.entries
            .get(name)
            .ok_or_else(|| RuntimeError::InvalidInput(format!("unknown project {name:?}")))
    }

    /// The registered projects, ordered by name.
    pub fn iter(&self) -> impl Iterator<Item = &RegisteredProject> {
        self.entries.values()
    }

    /// The number of registered projects.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether no project registered.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

fn reject(name: Option<&str>, check: &str) {
    tracing::warn!(
        project = %name.unwrap_or("<missing>"),
        check = %check,
        "project entry rejected during configuration load"
    );
}

fn canonical_root(root: Option<&str>) -> Result<PathBuf, String> {
    let root = root.ok_or_else(|| "project_root is missing".to_string())?;
    if has_uri_syntax(root) {
        return Err("project_root uses URI syntax".to_string());
    }
    let path = Path::new(root);
    if !path.is_absolute() {
        return Err("project_root must be absolute".to_string());
    }
    let canonical = fs::canonicalize(path)
        .map_err(|_| "project_root does not exist or cannot be canonicalized".to_string())?;
    if !canonical.is_dir() {
        return Err("project_root is not a directory".to_string());
    }
    Ok(canonical)
}

fn required<'a>(value: &'a Option<String>, key: &str) -> Result<&'a str, String> {
    match value.as_deref() {
        None => Err(format!("missing {key}")),
        Some(text) if text.trim().is_empty() => Err(format!("{key} must not be empty")),
        Some(text) => Ok(text),
    }
}

fn absolute(value: &str, key: &str) -> Result<PathBuf, String> {
    if has_uri_syntax(value) {
        return Err(format!("{key} uses URI syntax"));
    }
    let path = PathBuf::from(value);
    if !path.is_absolute() {
        return Err(format!("{key} must be absolute"));
    }
    Ok(path)
}

/// A `repo:` export path names a place inside the project's repository, so it
/// is relative and never climbs out: an absolute path, a root or a prefix, or a
/// `..` component is refused.
fn repo_relative(value: &str) -> Result<String, String> {
    let path = Path::new(value);
    let inside = !path.is_absolute()
        && path
            .components()
            .all(|part| matches!(part, Component::Normal(_) | Component::CurDir));
    if !inside {
        return Err(
            "text_export repo: must be a relative path inside the repository, without .. components"
                .to_string(),
        );
    }
    Ok(value.to_owned())
}

fn validate_project(
    entry: &ProjectConfig,
    root: &Path,
    protected: &HashSet<FileIdentity>,
) -> Result<RegisteredProject, String> {
    if let Some(field) = entry.unknown_fields.keys().next() {
        return Err(format!("unknown field {field}"));
    }
    let name = required(&entry.name, "name")?;
    let path = absolute(required(&entry.path, "path")?, "path")?;
    let repo = required(&entry.repo, "repo")?;
    let visibility = match required(&entry.visibility, "visibility")? {
        "public" => ProjectVisibility::Public,
        "private" => ProjectVisibility::Private,
        _ => return Err("visibility must be public or private".to_string()),
    };
    let canonical_repo = absolute(
        required(&entry.canonical_repo, "canonical_repo")?,
        "canonical_repo",
    )?;
    let default_ref = required(&entry.default_ref, "default_ref")?;
    let maintainers = entry
        .maintainers
        .clone()
        .ok_or_else(|| "missing maintainers".to_string())?;
    if maintainers.is_empty() {
        return Err("maintainers must name at least one actor".to_string());
    }
    if maintainers.iter().any(|actor| actor.trim().is_empty()) {
        return Err("maintainers must not hold an empty actor".to_string());
    }
    let code_map = match entry.code_map.as_deref() {
        Some(map) if map.trim().is_empty() => return Err("code_map must not be empty".to_string()),
        map => map.map(str::to_owned),
    };
    let embed = entry
        .embed
        .ok_or_else(|| "missing embed: every entry states whether its store embeds".to_string())?;
    let text_export = match entry.text_export.as_deref() {
        None | Some("none") => TextExport::None,
        Some(value) => match value.split_once(':') {
            Some(("local", dir)) => TextExport::Local(absolute(dir, "text_export local")?),
            Some(("repo", path)) if !path.trim().is_empty() => {
                if visibility == ProjectVisibility::Public {
                    return Err("text_export repo: is refused on a public project".to_string());
                }
                TextExport::Repo(repo_relative(path)?)
            }
            _ => return Err("text_export must be none, local:<dir> or repo:<path>".to_string()),
        },
    };

    let canonical_path = store_file(&path, root)?;
    let file = open_identity_file(&canonical_path)
        .map_err(|_| "path could not be opened without following a symlink".to_string())?;
    let metadata = file
        .metadata()
        .map_err(|_| "opened path metadata could not be read".to_string())?;
    if !metadata.file_type().is_file() {
        return Err("opened path is not a regular file".to_string());
    }
    let identity = opened_file_identity(&file)?;
    if protected.contains(&identity) {
        return Err("file identity matches a production database or companion".to_string());
    }
    // Canonicalization does not resolve hard links: a second link inside the
    // root can name a file outside it (ADR-139 Amendment 2).
    if opened_file_link_count(&file)? != 1 {
        return Err("store file does not have exactly one link".to_string());
    }
    drop(file);

    let generation = next_registration_generation()
        .ok_or_else(|| "registration generation counter is exhausted".to_string())?;
    Ok(RegisteredProject {
        name: name.to_owned(),
        path: canonical_path,
        repo: repo.to_owned(),
        visibility,
        canonical_repo,
        default_ref: default_ref.to_owned(),
        maintainers,
        code_map,
        embed,
        text_export,
        identity,
        generation,
    })
}

/// Resolve the store file inside `root`, creating it empty when it does not
/// exist. Containment is judged by whole path components.
fn store_file(path: &Path, root: &Path) -> Result<PathBuf, String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() {
                return Err("path is a symlink".to_string());
            }
            if !metadata.file_type().is_file() {
                return Err("path is not a regular file".to_string());
            }
            let canonical =
                fs::canonicalize(path).map_err(|_| "path cannot be canonicalized".to_string())?;
            if !canonical.starts_with(root) {
                return Err("canonical path is outside project_root".to_string());
            }
            Ok(canonical)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let (Some(parent), Some(file_name)) = (path.parent(), path.file_name()) else {
                return Err("path names no file".to_string());
            };
            let parent = fs::canonicalize(parent)
                .map_err(|_| "parent directory does not exist".to_string())?;
            if !parent.starts_with(root) {
                return Err("canonical path is outside project_root".to_string());
            }
            let canonical = parent.join(file_name);
            create_new(&canonical).map_err(|_| "store file could not be created".to_string())?;
            tracing::info!(path = %canonical.display(), "project store file created");
            Ok(canonical)
        }
        Err(_) => Err("path cannot be inspected".to_string()),
    }
}

/// Create an empty file, refusing any existing name, a symlink included.
fn create_new(path: &Path) -> std::io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW);
    }
    options.open(path).map(drop)
}

#[cfg(test)]
#[path = "project_registry_tests.rs"]
mod tests;
