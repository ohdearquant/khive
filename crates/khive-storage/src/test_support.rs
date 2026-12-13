//! Shared test-only fixtures for storage-adjacent crates.
//!
//! Gated behind the `test-support` feature so it never ships in a default
//! build; consumers pull it in as a dev-dependency.

use std::process::Command;

/// Freeze any lingering `-wal`/`-shm` sidecars for `path` by making them
/// read-only. Fixtures that close their SQLite connection asynchronously can
/// leave a writable sidecar behind; read-only admission rejects a writable
/// `-shm` as potentially live, so tests that reopen the file read-only freeze
/// the sidecars first to land on the documented frozen-snapshot form.
#[cfg(unix)]
pub fn freeze_snapshot_sidecars(path: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    for suffix in ["-wal", "-shm"] {
        let mut name = path.file_name().expect("db file name").to_os_string();
        name.push(suffix);
        let sidecar = path.parent().expect("db parent dir").join(name);
        if sidecar.exists() {
            let mut permissions = std::fs::metadata(&sidecar)
                .expect("sidecar metadata")
                .permissions();
            permissions.set_mode(0o444);
            std::fs::set_permissions(&sidecar, permissions).expect("freeze sidecar");
        }
    }
}

/// Run the calling test as the only test of a re-executed copy of the test
/// binary, so changes to the process environment never reach sibling tests.
///
/// The parent re-runs `current_exe()` with `--exact <test name> --nocapture
/// --test-threads=1` (plus `--include-ignored` when `include_ignored` is set),
/// names the test in the `marker` environment variable, and requires the child
/// to exit successfully after printing `test result: ok. 1 passed; 0 failed;`.
/// `configure` runs on the child command before the arguments and the marker
/// are applied, so a caller can set up or scrub the child environment but can
/// never displace either.
///
/// Returns `true` in the parent once the child passed: the caller returns from
/// its test. Returns `false` in the child, which continues with the real test
/// body. A child whose marker names this test but whose arguments differ from
/// the ones above panics before the test body runs.
pub fn run_exact_test_in_child(
    marker: &str,
    include_ignored: bool,
    configure: impl FnOnce(&mut Command),
) -> bool {
    let thread = std::thread::current();
    let name = thread.name().expect("libtest names its test threads");
    let mut arguments = vec!["--exact", name];
    if include_ignored {
        arguments.push("--include-ignored");
    }
    arguments.extend(["--nocapture", "--test-threads=1"]);
    if std::env::var(marker).ok().as_deref() == Some(name) {
        assert_eq!(
            std::env::args().skip(1).collect::<Vec<_>>(),
            arguments,
            "isolated child must run exactly its one named test"
        );
        return false;
    }

    let mut command = Command::new(std::env::current_exe().expect("current test executable"));
    configure(&mut command);
    let output = command
        .args(arguments)
        .env(marker, name)
        .output()
        .expect("spawn isolated test");
    assert!(
        output.status.success()
            && String::from_utf8_lossy(&output.stdout)
                .contains("test result: ok. 1 passed; 0 failed;"),
        "isolated test must execute exactly one passing case:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    true
}

/// Files backing a runtime query in a pack's SQL directory.
pub enum QueryFiles {
    /// One .sql template rendered for both dialects.
    Shared,
    /// A .sql statement and its .pgsql twin.
    Twin,
    /// A .pgsql file with a shared or builder-produced SQLite form.
    PostgresOnly,
}

/// Check the pack's registry against the actual files and exercise both selectors without a store.
/// Pass the calling pack's manifest directory and only its declared SQLite schema statements.
pub fn assert_query_inventory<Q: Copy + Eq + std::fmt::Debug>(
    manifest: &str,
    schema: &[&str],
    all: &[Q],
    name: fn(Q) -> &'static str,
    from_name: fn(&str) -> Option<Q>,
    select: fn(Q, crate::SqlDialect) -> std::borrow::Cow<'static, str>,
    files: fn(Q) -> QueryFiles,
) {
    use crate::{render_sql, SqlDialect};
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::Path;

    fn read(dir: &Path, ext: &str) -> BTreeMap<String, String> {
        std::fs::read_dir(dir)
            .unwrap_or_else(|err| panic!("cannot read {}: {err}", dir.display()))
            .filter_map(|entry| {
                let path = entry.expect("SQL directory entry").path();
                if path.extension()?.to_str() != Some(ext) {
                    return None;
                }
                let stem = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .expect("UTF-8 query name");
                let text = std::fs::read_to_string(&path)
                    .unwrap_or_else(|err| panic!("cannot read {}: {err}", path.display()));
                Some((stem.to_owned(), text))
            })
            .collect()
    }

    let dir = Path::new(manifest).join("sql");
    let mut sql = read(&dir, "sql");
    let mut pg = read(&dir.join("postgres/queries"), "pgsql");
    let mut names = BTreeSet::new();
    for &query in all {
        let key = name(query);
        assert!(names.insert(key), "duplicate query name {key}");
        assert_eq!(from_name(key), Some(query));
        let sqlite = select(query, SqlDialect::Sqlite);
        let template = select(query, SqlDialect::Postgres);
        assert!(
            !sqlite.trim().is_empty() && !sqlite.contains("{schema}"),
            "bad SQLite SQL for {key}"
        );
        assert!(template.contains("{schema}."), "missing schema for {key}");
        let rendered = render_sql(&template, SqlDialect::Postgres, Some("s"))
            .unwrap_or_else(|err| panic!("rendering {key}: {err}"));
        assert!(
            rendered.contains("\"s\".") && !rendered.contains("{schema}"),
            "bad Postgres SQL for {key}"
        );

        let layout = files(query);
        if !matches!(layout, QueryFiles::Shared) {
            assert_eq!(
                pg.remove(key).as_deref(),
                Some(template.as_ref()),
                "{key}.pgsql"
            );
        }
        if !matches!(layout, QueryFiles::PostgresOnly) {
            let source = sql
                .remove(key)
                .unwrap_or_else(|| panic!("missing {key}.sql"));
            let expected = if matches!(layout, QueryFiles::Shared) {
                let shared = render_sql(&template, SqlDialect::Sqlite, None)
                    .unwrap_or_else(|err| panic!("rendering shared {key}: {err}"));
                assert_eq!(sqlite.as_ref(), shared, "wrong SQLite rendering for {key}");
                template.as_ref()
            } else {
                sqlite.as_ref()
            };
            // khive_runtime::sql! trims trailing ASCII whitespace. include_str! preserves it.
            assert!(
                source == expected || source.trim_ascii_end() == expected,
                "wrong source for {key}.sql"
            );
        }
    }
    assert!(pg.is_empty(), "unlisted Postgres files: {:?}", pg.keys());
    let mut remaining: Vec<_> = sql.values().map(String::as_str).collect();
    let mut ddl = schema.to_vec();
    remaining.sort_unstable();
    ddl.sort_unstable();
    assert!(
        remaining == ddl,
        "expected only declared schema files, found {:?}",
        sql.keys()
    );
}
