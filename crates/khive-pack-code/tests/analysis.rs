use std::path::{Path, PathBuf};
use std::process::Command;

use khive_pack_code::CodePack;
use khive_pack_kg::KgPack;
use khive_runtime::{
    CodeMapConfig, KhiveRuntime, RuntimeConfig, RuntimeError, VerbRegistry, VerbRegistryBuilder,
};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use tempfile::TempDir;
use uuid::Uuid;

fn private_home_child() -> bool {
    const CHILD: &str = "KHIVE_CODE_ANALYSIS_TEST_CHILD";
    let thread = std::thread::current();
    let name = thread.name().expect("named integration test");
    if std::env::var(CHILD).ok().as_deref() == Some(name) {
        let home = PathBuf::from(std::env::var_os("HOME").expect("private child HOME"));
        assert_eq!(
            khive_runtime::config::resolve_db_anchor(None),
            Some(home.join(".khive/khive.db"))
        );
        return false;
    }
    let home = tempfile::tempdir_in(std::env::temp_dir().canonicalize().unwrap()).unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--nocapture", "--test-threads=1"])
        .env(CHILD, name)
        .env("HOME", home.path())
        .env("KHIVE_DB", "")
        .output()
        .expect("isolated analysis test child");
    assert!(
        output.status.success()
            && String::from_utf8_lossy(&output.stdout)
                .contains("test result: ok. 1 passed; 0 failed;"),
        "isolated analysis test failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    true
}

/// A runtime whose only code map is `workspace`, naming `map` under `root`.
fn registry(root: &Path, map: &Path, protected: Vec<PathBuf>) -> VerbRegistry {
    let runtime = KhiveRuntime::new(RuntimeConfig {
        db_path: None,
        packs: vec!["kg".into(), "code".into()],
        brain_profile: None,
        actor_id: None,
        code_map_root: Some(root.display().to_string()),
        code_maps: vec![CodeMapConfig {
            name: Some("workspace".into()),
            path: Some(map.display().to_string()),
            source_root: Some(root.display().to_string()),
            ..CodeMapConfig::default()
        }],
        code_map_protected_database_paths: protected,
        ..RuntimeConfig::no_embeddings()
    })
    .unwrap();
    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(runtime.clone()));
    builder.register(CodePack::new(runtime.clone()));
    let registry = builder.build().unwrap();
    runtime.install_edge_rules(registry.all_edge_rules());
    registry
}

fn id(number: u128) -> String {
    Uuid::from_u128(number).to_string()
}

struct Fixture {
    db: PathBuf,
    connection: Connection,
    registry: VerbRegistry,
    root: TempDir,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir_in(std::env::temp_dir().canonicalize().unwrap()).unwrap();
        let db = root.path().join("map.db");
        let connection = Connection::open(&db).unwrap();
        connection.execute_batch(
            "PRAGMA journal_mode=DELETE;
             CREATE TABLE entities(id TEXT PRIMARY KEY, kind TEXT, entity_type TEXT, name TEXT, deleted_at INTEGER);
             CREATE TABLE graph_edges(id TEXT PRIMARY KEY, source_id TEXT, target_id TEXT, relation TEXT, deleted_at INTEGER, target_backend TEXT);",
        ).unwrap();
        let registry = registry(root.path(), &db, Vec::new());
        Self {
            root,
            db,
            connection,
            registry,
        }
    }

    fn entity(
        &self,
        number: u128,
        kind: &str,
        entity_type: Option<&str>,
        name: &str,
        deleted: bool,
    ) {
        self.connection
            .execute(
                "INSERT INTO entities(id,kind,entity_type,name,deleted_at) VALUES (?1,?2,?3,?4,?5)",
                params![id(number), kind, entity_type, name, deleted.then_some(1)],
            )
            .unwrap();
    }

    fn module(&self, number: u128, deleted: bool) {
        self.entity(
            number,
            "concept",
            Some("module"),
            &format!("module-{number}"),
            deleted,
        );
    }

    fn edge(&self, number: u128, source: u128, relation: &str, target: u128, deleted: bool) {
        self.connection.execute(
            "INSERT INTO graph_edges(id,source_id,target_id,relation,deleted_at) VALUES (?1,?2,?3,?4,?5)",
            params![id(number), id(source), id(target), relation, deleted.then_some(1)],
        ).unwrap();
    }

    async fn read(&self, verb: &str, mut args: Value) -> Value {
        args["map"] = json!("workspace");
        let mut result = self.registry.dispatch(verb, args).await.unwrap();
        // Every analysis result names the map it read.
        let echoed = result
            .as_object_mut()
            .and_then(|object| object.remove("map"));
        assert_eq!(echoed, Some(json!("workspace")), "{verb}: {result}");
        result
    }

    fn snapshot(&self) -> (Vec<u8>, Vec<PathBuf>) {
        let mut files: Vec<_> = std::fs::read_dir(self.root.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        files.sort();
        (std::fs::read(&self.db).unwrap(), files)
    }

    async fn refuse(&self, verb: &str, args: Value, field: &str) {
        let error = self
            .registry
            .dispatch(verb, args)
            .await
            .expect_err("invalid analysis request");
        assert!(
            matches!(&error, RuntimeError::InvalidInput(message) if message.contains(field)),
            "{verb}: {error:?}"
        );
    }
}

fn row(number: u128, name: &str, fan_in: u64, fan_out: u64) -> Value {
    json!({"entity_id": id(number), "name": name, "fan_in": fan_in, "fan_out": fan_out})
}

fn member(number: u128) -> Value {
    json!({"entity_id": id(number), "name": format!("module-{number}")})
}

fn counted_map() -> Fixture {
    let f = Fixture::new();
    for (number, name) in [
        (101, "Beta"),
        (102, "Alpha"),
        (103, "Gamma"),
        (104, "Empty"),
        (105, "Deleted-only"),
    ] {
        f.entity(number, "project", None, name, false);
    }
    for number in 1..=6 {
        f.module(number, number == 6);
    }
    for (edge, project, module, deleted) in [
        (201, 101, 1, false),
        (202, 101, 2, false),
        (203, 102, 3, false),
        (204, 103, 4, false),
        (205, 103, 5, false),
        (206, 105, 6, false),
        (207, 104, 4, true),
    ] {
        f.edge(edge, project, "contains", module, deleted);
    }
    for (edge, source, target, deleted) in [
        (301, 1, 2, false),
        (302, 2, 3, false),
        (303, 1, 3, false),
        (304, 101, 102, false),
        (305, 4, 5, false),
        (306, 5, 4, false),
        (307, 6, 1, false),
        (308, 3, 6, false),
        (309, 3, 1, true),
    ] {
        f.edge(edge, source, "depends_on", target, deleted);
    }
    f.edge(310, 3, "depends_on", 1, false);
    f.connection
        .execute(
            "UPDATE graph_edges SET target_backend='other-map' WHERE id=?1",
            [id(310)],
        )
        .unwrap();
    f.edge(401, 1, "extends", 2, false);
    f
}

#[tokio::test]
async fn coupling_and_health_share_live_counts_and_distinct_project_neighbors() {
    if private_home_child() {
        return;
    }
    let f = counted_map();
    let before = f.snapshot();
    let modules = json!([
        row(1, "module-1", 0, 2),
        row(2, "module-2", 1, 1),
        row(3, "module-3", 2, 0),
        row(4, "module-4", 1, 1),
        row(5, "module-5", 1, 1)
    ]);
    assert_eq!(
        f.read("code.coupling", json!({})).await,
        json!({"level": "module", "rows": modules})
    );
    let projects = json!({"level": "project", "rows": [
        row(102, "Alpha", 1, 0), row(101, "Beta", 0, 1), row(103, "Gamma", 0, 0)
    ]});
    assert_eq!(
        f.read("code.coupling", json!({"level": "project"})).await,
        projects
    );
    assert_eq!(
        f.read("code.coupling", json!({"level": "project"})).await,
        projects
    );
    assert_eq!(
        f.read("code.coupling", json!({"top_n": 500})).await,
        json!({"level": "module", "rows": modules})
    );
    let health = f.read("code.health", json!({"top_n": 2})).await;
    assert_eq!(
        health,
        json!({
            "entities_by_kind": {"concept": 5, "project": 5},
            "edges_by_relation": {"contains": 5, "depends_on": 6, "extends": 1},
            "coupling_outliers": [modules[0].clone(), modules[1].clone()],
            "dead_module_candidate_count": 1,
            "cyclic_component_count": 1
        })
    );
    assert_eq!(
        health["coupling_outliers"],
        f.read("code.coupling", json!({"top_n": 2})).await["rows"]
    );
    assert_eq!(
        f.snapshot(),
        before,
        "analysis must not write the map or sidecars"
    );
}

#[tokio::test]
async fn cycles_keep_full_component_sizes_and_drop_tombstoned_closing_edges() {
    if private_home_child() {
        return;
    }
    let f = Fixture::new();
    for number in 1..=7 {
        f.module(number, false);
    }
    for (edge, source, target, deleted) in [
        (1, 1, 2, false),
        (2, 2, 3, false),
        (3, 3, 1, false),
        (4, 4, 4, false),
        (5, 5, 6, false),
        (6, 6, 5, true),
    ] {
        f.edge(edge, source, "depends_on", target, deleted);
    }
    let before = f.snapshot();
    assert_eq!(
        f.read("code.cycles", json!({})).await,
        json!({"components": [
            {"member_count": 3, "truncated": false, "members": [member(1),member(2),member(3)]},
            {"member_count": 1, "truncated": false, "members": [member(4)]}
        ]})
    );
    assert_eq!(
        f.read("code.cycles", json!({"limit": 1, "max_members": 2}))
            .await,
        json!({"components": [
            {"member_count": 3, "truncated": true, "members": [member(1),member(2)]}
        ]})
    );
    assert_eq!(
        f.read("code.health", json!({})).await["cyclic_component_count"],
        2
    );
    assert_eq!(f.snapshot(), before);
    f.connection
        .execute(
            "UPDATE graph_edges SET deleted_at=1 WHERE id IN (?1,?2)",
            params![id(3), id(4)],
        )
        .unwrap();
    let dag_before = f.snapshot();
    assert_eq!(
        f.read("code.cycles", json!({})).await,
        json!({"components": []})
    );
    assert_eq!(
        f.read("code.health", json!({})).await["cyclic_component_count"],
        0
    );
    assert_eq!(f.snapshot(), dag_before);
}

#[tokio::test]
async fn analysis_reads_only_registered_maps_and_validates_bounds_before_open() {
    if private_home_child() {
        return;
    }
    let f = Fixture::new();
    let missing = f.root.path().join("missing.db");
    let missing_text = missing.to_str().unwrap();
    let before = f.snapshot();
    // A map entry naming a protected production database never registers.
    let protected = registry(f.root.path(), &f.db, vec![f.db.clone()]);
    for verb in ["code.coupling", "code.health", "code.cycles"] {
        let error = protected
            .dispatch(verb, json!({"map": "workspace"}))
            .await
            .expect_err("a map naming a production store must not register");
        assert!(
            matches!(&error, RuntimeError::InvalidInput(message)
                if message.contains("unknown code map")),
            "{verb}: {error:?}"
        );
        f.refuse(verb, json!({}), "map").await;
        f.refuse(verb, json!({"map": " "}), "map").await;
        f.refuse(verb, json!({"map": "absent"}), "unknown code map")
            .await;
        // A filesystem path is not a map name, and `db` is not an argument.
        f.refuse(verb, json!({"map": missing}), "unknown code map")
            .await;
        for args in [
            json!({"db": missing}),
            json!({"map": "absent", "db": missing}),
            json!({"map": "workspace", "db": missing}),
        ] {
            let error = f.registry.dispatch(verb, args).await.unwrap_err();
            assert!(
                matches!(&error, RuntimeError::InvalidInput(message)
                    if message.contains("\"db\"") && !message.contains(missing_text)),
                "{verb}: {error:?}"
            );
        }
    }
    f.refuse(
        "code.coupling",
        json!({"map": "workspace", "level": "symbol"}),
        "level",
    )
    .await;
    for (verb, parameter, maximum) in [
        ("code.coupling", "top_n", 500),
        ("code.health", "top_n", 100),
        ("code.cycles", "limit", 100),
        ("code.cycles", "max_members", 1000),
    ] {
        for invalid in [
            json!(0),
            json!(-1),
            json!(maximum + 1),
            json!(1.5),
            json!("2"),
            json!(true),
            json!(null),
        ] {
            let mut args = json!({"map": "absent"});
            args[parameter] = invalid;
            let error = f.registry.dispatch(verb, args).await.unwrap_err();
            assert!(
                matches!(&error, RuntimeError::InvalidInput(message)
                if message.contains(parameter) && message.contains(&maximum.to_string())),
                "numeric validation must precede resolving the map: {error:?}"
            );
        }
        for boundary in [1, maximum] {
            let mut args = json!({});
            args[parameter] = json!(boundary);
            f.read(verb, args).await;
        }
    }
    assert_eq!(
        f.read("code.coupling", json!({})).await,
        json!({"level": "module", "rows": []})
    );
    assert_eq!(
        f.read("code.cycles", json!({})).await,
        json!({"components": []})
    );
    assert_eq!(
        f.read("code.health", json!({})).await,
        json!({
            "entities_by_kind": {}, "edges_by_relation": {}, "coupling_outliers": [],
            "dead_module_candidate_count": 0, "cyclic_component_count": 0
        })
    );
    assert_eq!(f.snapshot(), before);
    assert!(!missing.exists());
}
