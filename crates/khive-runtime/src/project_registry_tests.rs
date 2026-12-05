use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use super::{ProjectConfig, ProjectRegistry, ProjectVisibility, TextExport};

fn entry(name: &str, path: &Path) -> ProjectConfig {
    ProjectConfig {
        name: Some(name.to_string()),
        path: Some(path.display().to_string()),
        repo: Some("owner/repository".to_string()),
        visibility: Some("private".to_string()),
        canonical_repo: Some("/srv/mirrors/repository.git".to_string()),
        default_ref: Some("refs/remotes/origin/main".to_string()),
        maintainers: Some(vec!["maintainer".to_string()]),
        embed: Some(false),
        ..ProjectConfig::default()
    }
}

#[derive(Clone)]
struct LogWriter(Arc<Mutex<Vec<u8>>>);

impl Write for LogWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Run `load` with WARN logs captured; return its value and the captured text.
fn capture_warnings<T>(load: impl FnOnce() -> T) -> (T, String) {
    let logs = Arc::new(Mutex::new(Vec::new()));
    let log_buffer = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_max_level(tracing::Level::WARN)
        .with_writer(move || LogWriter(log_buffer.clone()))
        .finish();
    // Keep a second dispatcher alive so concurrent tests cannot cache the
    // rejection callsite as disabled before the capture is registered.
    let _second_dispatcher = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
    let value = tracing::subscriber::with_default(subscriber, load);
    let text = String::from_utf8(logs.lock().unwrap().clone()).unwrap();
    (value, text)
}

struct Fixture {
    _directory: tempfile::TempDir,
    base: PathBuf,
    root: PathBuf,
}

fn fixture() -> Fixture {
    let directory = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(directory.path()).unwrap();
    let root = base.join("projects");
    std::fs::create_dir(&root).unwrap();
    Fixture {
        _directory: directory,
        base,
        root,
    }
}

fn load(
    fixture: &Fixture,
    entries: &[ProjectConfig],
    protected: &[PathBuf],
) -> (ProjectRegistry, String) {
    capture_warnings(|| {
        ProjectRegistry::load(Some(fixture.root.to_str().unwrap()), entries, protected)
    })
}

#[test]
fn a_valid_entry_registers_and_its_absent_store_is_created_empty() {
    let fixture = fixture();
    let store = fixture.root.join("khive.db");

    let (registry, _) = load(&fixture, &[entry("khive", &store)], &[]);

    let project = registry.resolve("khive").unwrap();
    assert_eq!(project.path(), store.as_path());
    assert_eq!(project.repo(), "owner/repository");
    assert_eq!(project.visibility(), ProjectVisibility::Private);
    assert_eq!(project.default_ref(), "refs/remotes/origin/main");
    assert!(project.is_maintainer("maintainer"));
    assert!(!project.is_maintainer("local"));
    assert!(!project.embed());
    assert_eq!(project.text_export(), &TextExport::None);
    assert_eq!(std::fs::metadata(&store).unwrap().len(), 0);
    assert_eq!(
        registry
            .iter()
            .map(|project| project.name())
            .collect::<Vec<_>>(),
        ["khive"]
    );
}

#[test]
fn an_existing_store_is_registered_as_it_is() {
    let fixture = fixture();
    let store = fixture.root.join("khive.db");
    std::fs::write(&store, b"store").unwrap();

    let (registry, _) = load(&fixture, &[entry("khive", &store)], &[]);

    assert!(registry.resolve("khive").is_ok());
    assert_eq!(std::fs::read(&store).unwrap(), b"store");
}

#[cfg(unix)]
#[test]
fn each_rejected_entry_is_logged_and_a_valid_entry_still_lists() {
    let fixture = fixture();
    let outside_directory = fixture.base.join("elsewhere");
    std::fs::create_dir(&outside_directory).unwrap();
    let outside = outside_directory.join("outside.db");
    std::fs::write(&outside, b"").unwrap();
    let target = fixture.root.join("target.db");
    std::fs::write(&target, b"").unwrap();
    let link = fixture.root.join("link.db");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let main = fixture.root.join("main.db");
    std::fs::write(&main, b"").unwrap();

    let (registry, logs) = load(
        &fixture,
        &[
            entry("outside", &outside),
            entry("twice", &fixture.root.join("twice-a.db")),
            entry("twice", &fixture.root.join("twice-b.db")),
            entry("main", &main),
            entry("valid", &fixture.root.join("valid.db")),
            entry("linked", &link),
        ],
        std::slice::from_ref(&main),
    );

    assert!(registry.resolve("outside").is_err());
    assert!(registry.resolve("twice").is_err());
    assert!(registry.resolve("main").is_err());
    assert!(registry.resolve("linked").is_err());
    assert!(registry.resolve("valid").is_ok());
    assert_eq!(registry.len(), 1);
    assert!(
        logs.contains("canonical path is outside project_root"),
        "{logs}"
    );
    assert!(logs.contains("name is duplicated"), "{logs}");
    assert!(logs.contains("matches a production database"), "{logs}");
    assert!(logs.contains("path is a symlink"), "{logs}");
    // A duplicated name creates no store for either entry.
    assert!(!fixture.root.join("twice-a.db").exists());
    assert!(!fixture.root.join("twice-b.db").exists());
}

#[test]
fn a_sibling_directory_sharing_the_root_prefix_is_outside_the_root() {
    let fixture = fixture();
    let sibling = fixture.base.join("projects-other");
    std::fs::create_dir(&sibling).unwrap();
    let existing = sibling.join("existing.db");
    std::fs::write(&existing, b"").unwrap();
    let absent = sibling.join("absent.db");

    let (registry, logs) = load(
        &fixture,
        &[entry("existing", &existing), entry("absent", &absent)],
        &[],
    );

    assert!(registry.is_empty(), "{logs}");
    assert_eq!(
        logs.matches("canonical path is outside project_root")
            .count(),
        2,
        "{logs}"
    );
    assert!(!absent.exists());
}

#[test]
fn a_companion_of_the_main_store_is_refused() {
    let fixture = fixture();
    let main = fixture.root.join("main.db");
    std::fs::write(&main, b"").unwrap();
    let wal = fixture.root.join("main.db-wal");
    std::fs::write(&wal, b"").unwrap();

    let (registry, logs) = load(&fixture, &[entry("wal", &wal)], &[main]);

    assert!(registry.is_empty());
    assert!(logs.contains("matches a production database"), "{logs}");
}

#[test]
fn a_store_with_a_second_link_is_refused() {
    let fixture = fixture();
    let store = fixture.root.join("store.db");
    std::fs::write(&store, b"").unwrap();
    std::fs::hard_link(&store, fixture.base.join("second-link.db")).unwrap();

    let (registry, logs) = load(&fixture, &[entry("store", &store)], &[]);

    assert!(registry.is_empty());
    assert!(logs.contains("does not have exactly one link"), "{logs}");
}

#[test]
fn two_entries_naming_one_file_both_stay_unregistered() {
    let fixture = fixture();
    let store = fixture.root.join("shared.db");

    let (registry, logs) = load(
        &fixture,
        &[entry("first", &store), entry("second", &store)],
        &[],
    );

    assert!(registry.is_empty());
    assert_eq!(
        logs.matches("store file is named by another entry").count(),
        2,
        "{logs}"
    );
}

#[test]
fn an_invalid_root_registers_nothing_and_creates_nothing() {
    let fixture = fixture();
    let store = fixture.root.join("store.db");

    for root in [None, Some("relative/root"), Some("file:///srv/projects")] {
        let (registry, logs) =
            capture_warnings(|| ProjectRegistry::load(root, &[entry("store", &store)], &[]));
        assert!(registry.is_empty());
        assert!(logs.contains("project_root"), "{logs}");
    }
    assert!(!store.exists());
}

#[test]
fn each_field_rule_rejects_its_entry() {
    let fixture = fixture();
    let store = fixture.root.join("store.db");
    let mut unknown = entry("store", &store);
    unknown
        .unknown_fields
        .insert("stray".to_string(), toml::Value::Boolean(true));
    let cases = [
        (unknown, "unknown field stray"),
        (
            ProjectConfig {
                path: Some("projects/store.db".to_string()),
                ..entry("store", &store)
            },
            "path must be absolute",
        ),
        (
            ProjectConfig {
                repo: None,
                ..entry("store", &store)
            },
            "missing repo",
        ),
        (
            ProjectConfig {
                visibility: Some("internal".to_string()),
                ..entry("store", &store)
            },
            "visibility must be public or private",
        ),
        (
            ProjectConfig {
                canonical_repo: Some("mirror.git".to_string()),
                ..entry("store", &store)
            },
            "canonical_repo must be absolute",
        ),
        (
            ProjectConfig {
                default_ref: Some(" ".to_string()),
                ..entry("store", &store)
            },
            "default_ref must not be empty",
        ),
        (
            ProjectConfig {
                maintainers: Some(Vec::new()),
                ..entry("store", &store)
            },
            "maintainers must name at least one actor",
        ),
        (
            ProjectConfig {
                maintainers: Some(vec!["maintainer".to_string(), "  ".to_string()]),
                ..entry("store", &store)
            },
            "maintainers must not hold an empty actor",
        ),
        (
            ProjectConfig {
                embed: None,
                ..entry("store", &store)
            },
            "missing embed",
        ),
        (
            ProjectConfig {
                visibility: Some("public".to_string()),
                text_export: Some("repo:docs/project".to_string()),
                ..entry("store", &store)
            },
            "text_export repo: is refused on a public project",
        ),
        (
            ProjectConfig {
                text_export: Some("remote:somewhere".to_string()),
                ..entry("store", &store)
            },
            "text_export must be none, local:<dir> or repo:<path>",
        ),
        (
            ProjectConfig {
                text_export: Some("repo:/etc/khive".to_string()),
                ..entry("store", &store)
            },
            "text_export repo: must be a relative path inside the repository",
        ),
        (
            ProjectConfig {
                text_export: Some("repo:../outside".to_string()),
                ..entry("store", &store)
            },
            "text_export repo: must be a relative path inside the repository",
        ),
        (
            ProjectConfig {
                text_export: Some("repo:docs/../../outside".to_string()),
                ..entry("store", &store)
            },
            "text_export repo: must be a relative path inside the repository",
        ),
    ];

    for (config, check) in cases {
        let (registry, logs) = load(&fixture, &[config], &[]);
        assert!(registry.is_empty(), "{check}: {logs}");
        assert!(logs.contains(check), "{check}: {logs}");
    }
    assert!(!store.exists(), "a rejected entry creates no store");
}

#[test]
fn text_export_is_parsed_and_repo_loads_on_a_private_project() {
    let fixture = fixture();
    let export = fixture.base.join("export");
    let (registry, logs) = load(
        &fixture,
        &[
            ProjectConfig {
                text_export: Some("repo:docs/project".to_string()),
                ..entry("private", &fixture.root.join("private.db"))
            },
            ProjectConfig {
                visibility: Some("public".to_string()),
                text_export: Some(format!("local:{}", export.display())),
                ..entry("public", &fixture.root.join("public.db"))
            },
        ],
        &[],
    );

    assert_eq!(registry.len(), 2, "{logs}");
    assert_eq!(
        registry.resolve("private").unwrap().text_export(),
        &TextExport::Repo("docs/project".to_string())
    );
    assert_eq!(
        registry.resolve("public").unwrap().text_export(),
        &TextExport::Local(export)
    );
}

#[test]
fn the_configuration_file_declares_the_root_and_the_entries() {
    let config: crate::KhiveConfig = toml::from_str(
        "project_root = \"/var/lib/khive/projects\"\n\n\
         [[projects]]\n\
         name = \"khive\"\n\
         path = \"/var/lib/khive/projects/khive.db\"\n\
         repo = \"owner/khive\"\n\
         visibility = \"public\"\n\
         canonical_repo = \"/srv/mirrors/khive.git\"\n\
         default_ref = \"refs/remotes/origin/main\"\n\
         maintainers = [\"maintainer\"]\n\
         embed = false\n",
    )
    .unwrap();

    assert_eq!(
        config.project_root.as_deref(),
        Some("/var/lib/khive/projects")
    );
    assert_eq!(config.projects.len(), 1);
    assert_eq!(config.projects[0].name.as_deref(), Some("khive"));
    assert_eq!(
        config.projects[0].maintainers.as_deref(),
        Some(&["maintainer".to_string()][..])
    );
    assert_eq!(config.projects[0].embed, Some(false));
    assert!(config.projects[0].unknown_fields.is_empty());
}
