use std::{fs, process::Command};

#[test]
fn sync_refuses_invalid_discovered_config_before_target_writes() {
    let scratch = tempfile::tempdir().unwrap();
    let repo = scratch.path().join("repo");
    let source = repo.join(".khive/kg");
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("entities.ndjson"), "").unwrap();

    let state = scratch.path().join("state");
    fs::create_dir_all(state.join(".khive")).unwrap();
    let config = state.join(".khive/config.toml");
    fs::write(&config, "engines = [\n").unwrap();
    let db = state.join("target.db");
    let old = b"prior target bytes";
    for has_prior in [false, true] {
        if has_prior {
            fs::write(&db, old).unwrap();
        }
        let output = Command::new(env!("CARGO_BIN_EXE_kkernel"))
            .current_dir(&repo)
            .env_remove("KHIVE_CONFIG")
            .env_remove("HOME")
            .arg("sync")
            .arg("--repo")
            .arg(&repo)
            .arg("--db")
            .arg(&db)
            .output()
            .unwrap();
        let diagnostic = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{diagnostic}");
        assert!(output.stdout.is_empty(), "{:?}", output.stdout);
        assert!(
            diagnostic.contains("load sync embedding configuration"),
            "{diagnostic}"
        );
        assert!(diagnostic.contains("config.toml"), "{diagnostic}");
        assert!(!state.join("target.db.sync.lock").exists());
        if has_prior {
            assert_eq!(fs::read(&db).unwrap(), old);
        } else {
            assert!(!db.exists());
        }
    }
}
