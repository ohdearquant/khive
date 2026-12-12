//! The exec startup report exposes only the effective public-write rule count.

use std::path::Path;
use std::process::{Command, Output};

use tempfile::TempDir;

const RULES: &str = r#"
[[git_write.public_write_rules]]
id = "fixture_title_rule"
fields = ["title"]
contains = "synthetic title marker"

[[git_write.public_write_rules]]
id = "fixture_body_rule"
fields = ["body"]
contains = "synthetic body marker"
ascii_case_insensitive = true
"#;

fn command(home: &TempDir) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_kkernel"));
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("KHIVE_") {
            command.env_remove(name);
        }
    }
    command
        .arg("exec")
        .current_dir(home.path())
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .env("XDG_CONFIG_HOME", home.path().join("xdg"))
        .env("KHIVE_VOLUME_LOCK_DIR", home.path().join("volume-locks"))
        .env("KHIVE_NO_DAEMON", "1")
        .env("KHIVE_PACKS", "kg")
        .env("RUST_LOG", "warn")
        .args(["--db", ":memory:", "--strict"]);
    command
}

fn invoke(home: &TempDir, config: Option<&Path>, ops_file: bool) -> Output {
    let mut command = command(home);
    if let Some(config) = config {
        command.arg("--config").arg(config);
    }
    if ops_file {
        let path = home.path().join("ops.jsonl");
        std::fs::write(&path, "{\"tool\":\"whoami\",\"args\":{}}\n").unwrap();
        command.arg("--ops-file").arg(path);
    } else {
        command.arg("whoami()");
    }
    command.output().expect("run isolated exec")
}

fn assert_no_rule_text(output: &Output) {
    for stream in [&output.stdout, &output.stderr] {
        let text = String::from_utf8_lossy(stream);
        for private in [
            "fixture_title_rule",
            "fixture_body_rule",
            "synthetic title marker",
            "synthetic body marker",
        ] {
            assert!(!text.contains(private), "rule text reached exec output");
        }
    }
}

#[test]
fn inline_and_ops_file_report_only_the_effective_rule_count() {
    for (table, expected) in [
        ("", 0),
        ("[git_write]\npublic_write_rules = []\n", 0),
        (RULES, 2),
    ] {
        let home = TempDir::new().expect("isolated home and cwd");
        let config = home.path().join("selected.toml");
        std::fs::write(&config, format!("[embed]\nauto_embed = false\n{table}")).unwrap();
        for ops_file in [false, true] {
            let output = invoke(&home, Some(&config), ops_file);
            assert!(
                output.status.success(),
                "exec failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            let stderr = String::from_utf8_lossy(&output.stderr);
            let lines: Vec<_> = stderr
                .lines()
                .filter(|line| line.starts_with("public write rules:"))
                .collect();
            assert_eq!(lines, vec![format!("public write rules: {expected}")]);
            assert_no_rule_text(&output);
        }
        assert!(!home.path().join(".khive/khive.db").exists());
    }
}

#[test]
fn discovered_rules_refuse_before_exec_and_same_file_explicitly_selected_succeeds() {
    let home = TempDir::new().expect("isolated home and cwd");
    let directory = home.path().join(".khive");
    std::fs::create_dir(&directory).unwrap();
    let config = directory.join("config.toml");
    std::fs::write(&config, format!("[embed]\nauto_embed = false\n{RULES}")).unwrap();

    let refused = invoke(&home, None, false);
    assert!(!refused.status.success(), "discovered rules must refuse");
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("public_write_rules"),
        "the refusal must identify the invalid configuration field"
    );
    assert_no_rule_text(&refused);
    assert!(!directory.join("khive.db").exists());

    let allowed = invoke(&home, Some(&config), false);
    assert!(
        allowed.status.success(),
        "the same host-selected configuration must succeed: {}",
        String::from_utf8_lossy(&allowed.stderr)
    );
    assert!(String::from_utf8_lossy(&allowed.stderr)
        .lines()
        .any(|line| line == "public write rules: 2"));
    assert_no_rule_text(&allowed);
    assert!(!directory.join("khive.db").exists());
}
