//! Compiled capability reporting does not acquire a database or a route binding.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

use serde_json::{json, Value};

fn run(root: &Path, db: &Path, human: bool) -> String {
    let mut command = Command::new(env!("CARGO_BIN_EXE_kkernel"));
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("KHIVE_") {
            command.env_remove(key);
        }
    }
    command
        .current_dir(root)
        .env("HOME", root)
        .env("KHIVE_LOAD_DOTENV", "0")
        .env("KHIVE_NO_DAEMON", "1")
        .env("KHIVE_NO_EMBED", "true")
        .env_remove("LATTICE_MODEL_CACHE")
        .args([
            "vector",
            "capabilities",
            "--engine",
            "display-only-label",
            "--db",
        ])
        .arg(db);
    if human {
        command.arg("--human");
    }
    let output = command
        .output()
        .expect("run actual vector capabilities CLI");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("UTF-8 capabilities output")
}

#[test]
fn json_reports_independent_entity_filter_support_without_creating_a_database() {
    let root = tempfile::tempdir().unwrap();
    let parent = root.path().join("not-created");
    let db = parent.join("vectors.db");
    let actual: Value = serde_json::from_str(&run(root.path(), &db, false)).unwrap();
    assert_eq!(
        actual,
        json!({
            "engine_name": "display-only-label",
            "supports_filter": false,
            "supports_entity_filter": true,
            "supports_batch_search": true,
            "supports_quantization": false,
            "supports_update": false,
            "supports_orphan_sweep": true,
            "supports_multi_field": false,
            "supports_vector_read": true,
            "max_dimensions": 8192,
            "index_kinds": ["sqlite_vec"]
        })
    );
    assert!(
        !parent.exists(),
        "capability reporting must not prepare a database path"
    );
}

#[test]
fn human_report_matches_json_and_ignores_an_unusable_database_target() {
    let root = tempfile::tempdir().unwrap();
    let db = root.path().join("database-is-a-directory");
    std::fs::create_dir(&db).unwrap();
    let actual: Value = serde_json::from_str(&run(root.path(), &db, false)).unwrap();
    let human = run(root.path(), &db, true);
    let fields: BTreeMap<_, _> = human
        .lines()
        .map(|line| {
            let (key, value) = line.split_once(':').expect("one named capability per line");
            (key.trim(), value.trim())
        })
        .collect();
    assert_eq!(fields.len(), actual.as_object().unwrap().len());
    assert_eq!(fields["engine"], "display-only-label");
    assert_eq!(fields["supports_filter"], "false");
    assert_eq!(fields["supports_entity_filter"], "true");
    for (key, value) in actual.as_object().unwrap() {
        let (key, expected) = match key.as_str() {
            "engine_name" => ("engine", value.as_str().unwrap().to_owned()),
            "index_kinds" => (
                key.as_str(),
                value
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|kind| kind.as_str().unwrap())
                    .collect::<Vec<_>>()
                    .join(", "),
            ),
            _ => (key.as_str(), value.to_string()),
        };
        assert_eq!(fields[key], expected, "{key}");
    }
    assert!(db.is_dir());
    assert_eq!(
        std::fs::read_dir(db).unwrap().count(),
        0,
        "no database artifacts"
    );
}
