//! `kkernel exec --namespace <ns>` sends `namespace=<ns>` with every operation that names none
//! (ADR-007 Rule 0): the write lands in `<ns>` and reads back there, an operation's own
//! namespace wins, and `local` sends the operations unchanged.

use super::*;
use clap::Parser;
use serde_json::Value;

#[test]
fn the_local_flag_sends_the_operations_unchanged() {
    let ops = r#"[create(kind="concept", name="x"), list(kind="concept")]"#.to_string();
    assert_eq!(fill_inline_namespace(ops.clone(), "local").unwrap(), ops);
}

#[test]
fn a_flag_that_is_not_a_namespace_is_refused() {
    assert!(fill_inline_namespace("stats()".to_string(), "not a namespace").is_err());
}

#[test]
fn the_flag_is_added_only_where_an_operation_names_none() {
    let filled = fill_inline_namespace(
        r#"[stats(), list(kind="concept", namespace="project:own")]"#.to_string(),
        "project:fill",
    )
    .unwrap();
    let request = khive_request::parse_request(&filled).unwrap();
    let namespaces: Vec<_> = request
        .ops
        .iter()
        .map(|op| op.args["namespace"].as_value().cloned())
        .collect();
    assert_eq!(
        namespaces,
        [
            Some(Value::from("project:fill")),
            Some(Value::from("project:own"))
        ]
    );
}

struct Store {
    root: tempfile::TempDir,
    db: String,
    config: String,
}

impl Store {
    fn new() -> Self {
        let root = tempfile::tempdir().expect("store directory");
        let db = root.path().join("fill.db").to_str().unwrap().to_owned();
        let config = root.path().join("fill.toml");
        std::fs::write(&config, "engines = []\n").expect("write config");
        let config = config.to_str().unwrap().to_owned();
        Self { root, db, config }
    }

    /// Runs one operation through `run_exec` in process and returns its result row.
    async fn exec(&self, label: &str, ops: &str, namespace: Option<&str>) -> Value {
        let output = self.root.path().join(format!("{label}.jsonl"));
        let mut argv = vec![
            "exec",
            ops,
            "--db",
            &self.db,
            "--config",
            &self.config,
            "--save-file",
            output.to_str().unwrap(),
            "--output-format",
            "json",
        ];
        if let Some(namespace) = namespace {
            argv.extend(["--namespace", namespace]);
        }
        let args = ExecArgs::try_parse_from(argv).expect("exec arguments");
        run_exec(args)
            .await
            .unwrap_or_else(|error| panic!("{label}: {error}"));
        let text = std::fs::read_to_string(&output).expect("saved result");
        let mut rows = text.lines();
        let row: Value = serde_json::from_str(rows.next().expect("one row")).expect("row");
        assert!(rows.next().is_none(), "{label}: one row per operation");
        assert_eq!(row["ok"], true, "{label}: {row}");
        row
    }

    async fn names(&self, label: &str, namespace: Option<&str>) -> Vec<String> {
        let row = self.exec(label, r#"list(kind="concept")"#, namespace).await;
        row["result"]["items"]
            .as_array()
            .unwrap_or_else(|| panic!("{label}: listed items: {row}"))
            .iter()
            .map(|item| item["name"].as_str().unwrap_or_default().to_owned())
            .collect()
    }
}

#[tokio::test]
async fn the_flag_fills_ops_file_lines_that_name_no_namespace() {
    if crate::test_process::run_in_child() {
        return;
    }
    let store = Store::new();
    let ops_file = store.root.path().join("batch.jsonl");
    std::fs::write(
        &ops_file,
        concat!(
            r#"{"tool":"create","args":{"kind":"concept","name":"file-probe"}}"#,
            "\n",
            r#"{"tool":"create","args":{"kind":"concept","name":"file-own-probe","namespace":"project:own"}}"#,
            "\n",
        ),
    )
    .expect("write ops file");
    let args = ExecArgs::try_parse_from([
        "exec",
        "--ops-file",
        ops_file.to_str().unwrap(),
        "--db",
        &store.db,
        "--config",
        &store.config,
        "--namespace",
        "project:fill",
        "--strict",
    ])
    .expect("exec arguments");
    run_exec(args).await.expect("ops file runs");

    let in_flag = store.names("file-list-flag", Some("project:fill")).await;
    assert!(in_flag.contains(&"file-probe".to_owned()), "{in_flag:?}");
    assert!(
        !in_flag.contains(&"file-own-probe".to_owned()),
        "{in_flag:?}"
    );
    let in_own = store.names("file-list-own", Some("project:own")).await;
    assert!(in_own.contains(&"file-own-probe".to_owned()), "{in_own:?}");
    let in_local = store.names("file-list-local", None).await;
    assert!(!in_local.contains(&"file-probe".to_owned()), "{in_local:?}");
}

#[tokio::test]
async fn the_flag_routes_writes_and_reads_to_the_named_namespace() {
    if crate::test_process::run_in_child() {
        return;
    }
    let store = Store::new();

    // Flag only: the write lands in the named namespace, reads back there, and is absent
    // from local.
    store
        .exec(
            "create-flag",
            r#"create(kind="concept", name="flag-probe")"#,
            Some("project:fill"),
        )
        .await;
    let in_flag = store.names("list-flag", Some("project:fill")).await;
    assert!(in_flag.contains(&"flag-probe".to_owned()), "{in_flag:?}");
    let in_local = store.names("list-local", None).await;
    assert!(!in_local.contains(&"flag-probe".to_owned()), "{in_local:?}");

    // Flag and a namespace on the operation: the operation's own wins.
    store
        .exec(
            "create-own",
            r#"create(kind="concept", name="own-probe", namespace="project:own")"#,
            Some("project:fill"),
        )
        .await;
    let in_own = store.names("list-own", Some("project:own")).await;
    assert!(in_own.contains(&"own-probe".to_owned()), "{in_own:?}");
    let in_flag = store.names("list-flag-again", Some("project:fill")).await;
    assert!(!in_flag.contains(&"own-probe".to_owned()), "{in_flag:?}");

    // `--namespace local` sends nothing, so the write takes the default path to local.
    store
        .exec(
            "create-local",
            r#"create(kind="concept", name="local-probe")"#,
            Some("local"),
        )
        .await;
    let in_local = store.names("list-local-again", None).await;
    assert!(in_local.contains(&"local-probe".to_owned()), "{in_local:?}");
    assert!(!in_local.contains(&"flag-probe".to_owned()), "{in_local:?}");
    assert!(!in_local.contains(&"own-probe".to_owned()), "{in_local:?}");
}

#[tokio::test]
async fn a_configured_actor_without_the_flag_leaves_ops_file_writes_in_local() {
    if crate::test_process::run_in_child() {
        return;
    }
    let store = Store::new();
    std::fs::write(
        &store.config,
        "engines = []\n\n[actor]\nid = \"lambda:configured\"\n",
    )
    .expect("write configured actor");
    let ops_file = store.root.path().join("batch.jsonl");
    std::fs::write(
        &ops_file,
        concat!(
            r#"{"tool":"create","args":{"kind":"concept","name":"config-probe"}}"#,
            "\n",
        ),
    )
    .expect("write ops file");
    let args = ExecArgs::try_parse_from([
        "exec",
        "--ops-file",
        ops_file.to_str().unwrap(),
        "--db",
        &store.db,
        "--config",
        &store.config,
        "--strict",
    ])
    .expect("exec arguments");
    run_exec(args).await.expect("ops file runs");

    let listed = |namespace: &str| format!(r#"list(kind="concept", namespace="{namespace}")"#);
    let in_local = store
        .exec("config-list-local", &listed("local"), None)
        .await;
    let in_local = in_local["result"]["items"].to_string();
    assert!(in_local.contains("config-probe"), "{in_local}");
    let in_actor = store
        .exec("config-list-actor", &listed("lambda:configured"), None)
        .await;
    assert!(in_actor["result"]["items"].is_array(), "{in_actor}");
    let in_actor = in_actor["result"]["items"].to_string();
    assert!(!in_actor.contains("config-probe"), "{in_actor}");
}
