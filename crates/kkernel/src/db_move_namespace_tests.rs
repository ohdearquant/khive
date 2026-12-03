use super::*;
use khive_storage::note::Note;
use tempfile::TempDir;
use uuid::Uuid;

fn current_store(path: &Path) {
    khive_db::StorageBackend::sqlite_for_test(path)
        .expect("open fixture backend")
        .prepare_core_schema()
        .expect("current schema");
}

async fn seed(path: &Path, namespace: &str, kind: &str) -> Uuid {
    let backend = khive_db::StorageBackend::sqlite_for_test(path).expect("open fixture backend");
    let note = Note::new(namespace, kind, format!("{kind} fixture"));
    let id = note.id;
    backend
        .notes()
        .expect("note store")
        .upsert_note(note)
        .await
        .expect("seed note");
    id
}

async fn namespace_of(path: &Path, id: Uuid) -> String {
    let backend = khive_db::StorageBackend::sqlite_for_test(path).expect("open fixture backend");
    backend
        .notes()
        .expect("note store")
        .get_note_including_deleted(id)
        .await
        .expect("read note")
        .expect("note is stored")
        .namespace
}

fn args(routes: &[&str]) -> DbMoveNamespaceArgs {
    DbMoveNamespaceArgs {
        db: None,
        config: None,
        backend: None,
        source: "source".to_string(),
        routes: routes.iter().map(|route| route.to_string()).collect(),
        human: false,
    }
}

fn target(name: &str, path: &Path) -> (String, Option<PathBuf>) {
    (name.to_string(), Some(path.to_path_buf()))
}

#[test]
fn the_command_line_requires_a_source_and_at_least_one_route() {
    use clap::Parser;

    #[derive(clap::Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: DbMoveNamespaceArgs,
    }

    assert!(Wrapper::try_parse_from(["move-namespace", "--source", "a"]).is_err());
    assert!(Wrapper::try_parse_from(["move-namespace", "--route", "edge=b"]).is_err());
    let parsed = Wrapper::try_parse_from([
        "move-namespace",
        "--source",
        "a",
        "--route",
        "note:observation=b",
        "--route",
        "edge=c",
    ])
    .expect("source and two routes");
    assert_eq!(parsed.args.routes, ["note:observation=b", "edge=c"]);
}

#[test]
fn a_malformed_request_is_refused_before_any_backend_is_opened() {
    let refusal = |source: &str, route: &str| {
        parse_request(source, &[route.to_string()])
            .expect_err("malformed request")
            .to_string()
    };
    assert!(refusal("source", "note:observation").contains("expected <class>=<target namespace>"));
    assert!(refusal("source", "nota:observation=target").contains("no subject class named"));
    assert!(refusal("source", "note:observation=target:").contains("--route"));
    assert!(refusal("", "note:observation=target").contains("--source"));

    let request = parse_request(
        "source",
        &[
            "note:observation=a".to_string(),
            "edge:extends=b".to_string(),
        ],
    )
    .expect("well-formed request");
    assert_eq!(request.source, "source");
    assert_eq!(
        request
            .routes
            .iter()
            .map(|route| (route.class.render(), route.target.as_str()))
            .collect::<Vec<_>>(),
        [
            ("note:observation".to_string(), "a"),
            ("edge:extends".to_string(), "b"),
        ]
    );
}

#[tokio::test]
async fn an_unrouted_class_refuses_by_name_and_moves_nothing() {
    let tmp = TempDir::new().expect("temp dir");
    let db = tmp.path().join("main.db");
    current_store(&db);
    let observation = seed(&db, "source", "observation").await;
    let insight = seed(&db, "source", "insight").await;

    let executed = execute(
        &args(&["note:observation=target"]),
        vec![target("main", &db)],
    )
    .await
    .expect("the request parses");
    assert_eq!(executed.stopped_at.as_deref(), Some("main"));
    assert_eq!(executed.report["complete"], false);
    let backend = &executed.report["backends"][0];
    assert_eq!(backend["status"], "refused");
    assert_eq!(backend["refusal"], "unrouted_class");
    let error = backend["error"].as_str().expect("error text");
    assert!(error.contains("note:insight has 1 row(s)"), "{error}");
    assert!(
        executed.lines[0].starts_with("main: refused (unrouted_class): note:insight"),
        "{}",
        executed.lines[0]
    );

    // The routed note stays too: the refusal comes before the first write.
    assert_eq!(namespace_of(&db, observation).await, "source");
    assert_eq!(namespace_of(&db, insight).await, "source");

    let error = run(
        args(&["note:observation=target"]),
        vec![target("main", &db)],
    )
    .await
    .expect_err("a refusal exits nonzero");
    assert!(
        error.to_string().contains("stopped at backend main"),
        "{error}"
    );
}

#[tokio::test]
async fn a_move_reports_counts_and_running_it_again_moves_nothing() {
    let tmp = TempDir::new().expect("temp dir");
    let db = tmp.path().join("main.db");
    current_store(&db);
    let first = seed(&db, "source", "observation").await;
    let second = seed(&db, "source", "observation").await;
    let bystander = seed(&db, "elsewhere", "observation").await;

    let executed = execute(
        &args(&["note:observation=target"]),
        vec![target("main", &db)],
    )
    .await
    .expect("the request parses");
    assert_eq!(executed.stopped_at, None);
    assert_eq!(executed.report["complete"], true);
    let backend = &executed.report["backends"][0];
    assert_eq!(backend["status"], "moved", "{backend}");
    assert_eq!(backend["subjects"]["note:observation"], 2, "{backend}");
    assert_eq!(namespace_of(&db, first).await, "target");
    assert_eq!(namespace_of(&db, second).await, "target");
    assert_eq!(namespace_of(&db, bystander).await, "elsewhere");

    // The same command again finds nothing left in the source and succeeds.
    let executed = execute(
        &args(&["note:observation=target"]),
        vec![target("main", &db)],
    )
    .await
    .expect("the request parses");
    let backend = &executed.report["backends"][0];
    assert_eq!(backend["status"], "moved", "{backend}");
    assert_eq!(backend["subjects"]["note:observation"], 0, "{backend}");
    run(
        args(&["note:observation=target"]),
        vec![target("main", &db)],
    )
    .await
    .expect("a re-run over a moved backend exits zero");
}

#[tokio::test]
async fn the_first_backend_that_cannot_move_stops_the_ones_after_it() {
    let tmp = TempDir::new().expect("temp dir");
    let first = tmp.path().join("first.db");
    let missing = tmp.path().join("missing.db");
    let third = tmp.path().join("third.db");
    current_store(&first);
    current_store(&third);
    let moved = seed(&first, "source", "observation").await;
    let unmoved = seed(&third, "source", "observation").await;

    let executed = execute(
        &args(&["note:observation=target"]),
        vec![
            target("first", &first),
            target("missing", &missing),
            target("third", &third),
        ],
    )
    .await
    .expect("the request parses");
    assert_eq!(executed.stopped_at.as_deref(), Some("missing"));
    let backends = &executed.report["backends"];
    assert_eq!(backends[0]["status"], "moved");
    assert_eq!(backends[0]["subjects"]["note:observation"], 1);
    assert_eq!(backends[1]["status"], "failed");
    assert!(
        backends[1]["error"]
            .as_str()
            .is_some_and(|error| error.contains("does not exist")),
        "{}",
        backends[1]
    );
    assert_eq!(backends[2]["status"], "not_run");
    assert_eq!(namespace_of(&first, moved).await, "target");
    assert_eq!(namespace_of(&third, unmoved).await, "source");
    assert!(!missing.exists(), "the command never creates a database");
}

#[tokio::test]
async fn a_backend_behind_the_current_schema_is_neither_migrated_nor_moved() {
    let tmp = TempDir::new().expect("temp dir");
    let db = tmp.path().join("unmigrated.db");
    drop(khive_db::StorageBackend::sqlite_for_test(&db).expect("unmigrated sqlite file"));
    let schema_version = || {
        let conn = rusqlite::Connection::open(&db).expect("open fixture");
        khive_db::read_schema_version(&conn).expect("read version")
    };
    let before = schema_version();
    assert!(before < khive_db::migrations::latest_schema_version());

    let executed = execute(&args(&["edge=target"]), vec![target("main", &db)])
        .await
        .expect("the request parses");
    let backend = &executed.report["backends"][0];
    assert_eq!(backend["status"], "failed");
    assert!(
        backend["error"]
            .as_str()
            .is_some_and(|error| error.contains("run `kkernel db migrate` first")),
        "{backend}"
    );
    assert_eq!(schema_version(), before);
}

#[tokio::test]
async fn an_in_memory_backend_is_refused() {
    let executed = execute(&args(&["edge=target"]), vec![("main".to_string(), None)])
        .await
        .expect("the request parses");
    let backend = &executed.report["backends"][0];
    assert_eq!(backend["status"], "failed");
    assert!(
        backend["error"]
            .as_str()
            .is_some_and(|error| error.contains("in-memory")),
        "{backend}"
    );
}
