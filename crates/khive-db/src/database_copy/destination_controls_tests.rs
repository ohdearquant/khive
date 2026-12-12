#[cfg(target_os = "linux")]
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::symlink;

use super::*;

#[tokio::test]
async fn copied_database_is_owner_only_under_a_permissive_umask() {
    use std::os::unix::fs::PermissionsExt;

    if crate::test_process::run_in_child(|command| {
        let executable = std::env::current_exe().unwrap();
        assert!(executable.is_absolute());
        *command = std::process::Command::new("/bin/sh");
        command
            .arg("-c")
            .arg("umask 000 && exec \"$@\"")
            .arg("copy-private-mode")
            .arg(executable);
    }) {
        return;
    }

    let fixture = Fixture::new();
    let control = fixture.output("permissive-control");
    std::fs::File::create(&control).unwrap();
    assert_eq!(
        std::fs::metadata(control).unwrap().permissions().mode() & 0o777,
        0o666,
        "the isolated child must actually inherit a permissive umask"
    );
    let output = fixture.output("private-copy.db");
    let hooks = Hooks {
        after_create: Some(Arc::new(|path| {
            assert_eq!(
                std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o600,
                "the held destination must be private before SQLite writes"
            );
        })),
        ..Default::default()
    };
    let result = fixture.copy(output.clone(), hooks).await.unwrap();
    assert_eq!(result.destination, output.canonicalize().unwrap());
    assert_eq!(
        std::fs::metadata(&output).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_valid_copy(&output);
    fixture.no_holder();
}

#[tokio::test]
async fn symlinked_parent_cannot_name_any_source_sidecar() {
    let fixture = Fixture::new();
    let alias = fixture.output("parent-alias");
    symlink(fixture.directory.path(), &alias).unwrap();
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let error = fixture
            .copy(alias.join(format!("source.db{suffix}")), Hooks::default())
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains("source or a source sidecar"),
            "{error}"
        );
        fixture.no_holder();
    }
}

#[tokio::test]
async fn replaced_destination_links_and_files_are_neither_written_nor_removed() {
    let fixture = Fixture::new();
    for link in [true, false] {
        let output = fixture.output(if link { "link.db" } else { "replacement.db" });
        let saved = fixture.output(if link { "held-link.db" } else { "held-file.db" });
        let foreign = fixture.output(if link {
            "target-link.db"
        } else {
            "target-file.db"
        });
        std::fs::write(&foreign, b"untouched external fixture").unwrap();
        let replaced = foreign.clone();
        let hook: PathHook = Arc::new(move |path| {
            std::fs::rename(path, &saved).unwrap();
            if link {
                symlink(&replaced, path).unwrap();
            } else {
                std::fs::copy(&replaced, path).unwrap();
            }
        });
        let hooks = if link {
            Hooks {
                before_execute: Some(hook),
                ..Default::default()
            }
        } else {
            Hooks {
                after_create: Some(hook),
                ..Default::default()
            }
        };
        assert!(fixture.copy(output.clone(), hooks).await.is_err());
        assert_eq!(
            std::fs::read(&foreign).unwrap(),
            b"untouched external fixture"
        );
        assert_eq!(
            std::fs::read(&output).unwrap(),
            b"untouched external fixture"
        );
        assert_eq!(
            std::fs::symlink_metadata(&output)
                .unwrap()
                .file_type()
                .is_symlink(),
            link
        );
        fixture.no_holder();
    }
}

#[tokio::test]
async fn restored_empty_held_file_cannot_claim_a_completed_copy() {
    let fixture = Fixture::new();
    let output = fixture.output("restored.db");
    let held = fixture.output("held-empty.db");
    let replacement = fixture.output("copied-replacement.db");
    let held_before = held.clone();
    let held_after = held.clone();
    let replacement_after = replacement.clone();
    let hooks = Hooks {
        before_execute: Some(Arc::new(move |path| {
            std::fs::rename(path, &held_before).unwrap();
            std::fs::File::create(path).unwrap();
        })),
        after_statement: Some(Arc::new(move |path| {
            std::fs::rename(path, &replacement_after).unwrap();
            std::fs::rename(&held_after, path).unwrap();
        })),
        ..Default::default()
    };
    let error = fixture.copy(output.clone(), hooks).await.unwrap_err();
    assert!(
        error.to_string().contains("held destination empty"),
        "{error}"
    );
    assert!(!output.exists());
    assert!(std::fs::metadata(replacement).unwrap().len() > 0);
    fixture.no_holder();
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn destination_parameters_preserve_native_non_utf8_bytes() {
    let fixture = Fixture::new();
    let output = fixture
        .directory
        .path()
        .join(std::ffi::OsString::from_vec(b"copy-\xff.db".to_vec()));
    // Production copy connections have no authorizer. Test builds register a delegating
    // authorizer on every opened connection, and rusqlite panics when SQLite passes it the
    // non-UTF-8 `VACUUM INTO` target, so clear it to exercise the production path.
    let hooks = Hooks {
        after_open: Some(Arc::new(|conn: &mut Connection| {
            conn.authorizer(
                None::<fn(rusqlite::hooks::AuthContext<'_>) -> rusqlite::hooks::Authorization>,
            )
            .unwrap();
        })),
        ..Default::default()
    };
    let result = fixture.copy(output.clone(), hooks).await.unwrap();
    assert_eq!(result.destination, output.canonicalize().unwrap());
    assert_valid_copy(&output);
}

#[tokio::test]
async fn existing_destination_symlinks_and_sidecar_symlinks_are_preserved() {
    let fixture = Fixture::new();
    let foreign = fixture.output("existing-target.db");
    std::fs::write(&foreign, b"existing link target").unwrap();
    for (index, suffix) in ["", "-journal", "-wal", "-shm"].into_iter().enumerate() {
        let output = fixture.output(&format!("existing-link-{index}.db"));
        let link = sidecar(&output, suffix);
        symlink(&foreign, &link).unwrap();
        let before = fixture
            .pool
            .reader_acquisition_snapshot()
            .infrastructure_standalone_opens;
        let error = fixture
            .copy(output.clone(), Hooks::default())
            .await
            .unwrap_err();
        assert!(error.to_string().contains("exists"), "{error}");
        assert!(std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(std::fs::read(&foreign).unwrap(), b"existing link target");
        if !suffix.is_empty() {
            assert!(!output.exists());
        }
        assert_eq!(
            fixture
                .pool
                .reader_acquisition_snapshot()
                .infrastructure_standalone_opens,
            before
        );
        fixture.no_holder();
    }
}
