//! The `project` selector (ADR-226 Decision 3): read parity and store
//! separation (arm 3), the closed verb list (arm 9), each with its control,
//! and the maintainer, key and fusion rules.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use khive_runtime::{KhiveRuntime, Namespace, ProjectConfig, ProjectRegistry, RuntimeConfig};
use serde_json::{json, Map, Value};

use super::{
    fuse_by_rank, is_project_capable, refuse_pack_owned_keys, stamp_changeset, stamp_create,
    ProjectInstall, ProjectServing,
};
use crate::server::KhiveMcpServer;
use crate::tools::request::RequestParams;

include!("project_embedding_tests.rs");

const MAINTAINER: &str = "maintainer";
const PROJECT_DENIED: &str = "caller does not hold the maintainer role";
const LIST_REFUSAL: &str = "the verbs that take project are";

struct Fixture {
    _directory: tempfile::TempDir,
    root: PathBuf,
    main: KhiveRuntime,
}

fn fixture(actor: &str) -> Fixture {
    fixture_with_packs(actor, &["kg"])
}

fn fixture_with_packs(actor: &str, packs: &[&str]) -> Fixture {
    // SAFETY: the claimed-file observer is installed before this test opens
    // any store, as in the other claimed-store tests of this crate.
    unsafe { khive_db::pool::initialize_claimed_file_observer().unwrap() };
    let directory = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(directory.path()).unwrap();
    let root = base.join("projects");
    let locks = base.join("locks");
    std::fs::create_dir(&root).unwrap();
    std::fs::create_dir(&locks).unwrap();
    let main = KhiveRuntime::new(RuntimeConfig {
        db_path: Some(base.join("main.db")),
        default_namespace: Namespace::parse("test").unwrap(),
        embedding_model: None,
        additional_embedding_models: vec![],
        packs: packs.iter().map(|pack| (*pack).to_string()).collect(),
        actor_id: Some(actor.to_string()),
        volume_lock_dir: Some(locks),
        ..RuntimeConfig::default()
    })
    .unwrap();
    Fixture {
        _directory: directory,
        root,
        main,
    }
}

fn entry(name: &str, root: &Path) -> ProjectConfig {
    ProjectConfig {
        name: Some(name.to_string()),
        path: Some(root.join(format!("{name}.db")).display().to_string()),
        repo: Some(format!("owner/{name}")),
        visibility: Some("private".to_string()),
        canonical_repo: Some(format!("/srv/mirrors/{name}.git")),
        default_ref: Some("refs/remotes/origin/main".to_string()),
        maintainers: Some(vec![MAINTAINER.to_string()]),
        embed: Some(false),
        ..ProjectConfig::default()
    }
}

fn registry(fixture: &Fixture, names: &[&str]) -> ProjectRegistry {
    let entries: Vec<ProjectConfig> = names
        .iter()
        .map(|name| entry(name, &fixture.root))
        .collect();
    let registry = ProjectRegistry::load_for_runtime(
        &fixture.main,
        Some(fixture.root.to_str().unwrap()),
        &entries,
    );
    assert_eq!(
        registry.len(),
        names.len(),
        "every fixture project registers"
    );
    registry
}

fn serving(fixture: &Fixture, names: &[&str]) -> Arc<ProjectServing> {
    let installs: Vec<ProjectInstall> = registry(fixture, names)
        .iter()
        .map(|project| crate::serve::project_install(project.clone(), &fixture.main).unwrap())
        .collect();
    Arc::new(ProjectServing::new(installs))
}

fn server(fixture: &Fixture, serving: Arc<ProjectServing>) -> KhiveMcpServer {
    KhiveMcpServer::new(fixture.main.clone())
        .unwrap()
        .with_projects(serving)
}

async fn raw_reply(server: &KhiveMcpServer, ops: &str) -> String {
    server
        .dispatch_request_local(RequestParams {
            plan: None,
            ops: ops.into(),
            presentation: Some("verbose".into()),
            presentation_per_op: None,
            save_to: None,
            format: Some("json".into()),
            format_per_op: None,
            request_id: None,
        })
        .await
        .unwrap()
}

async fn request(server: &KhiveMcpServer, ops: &str) -> Value {
    let body: Value = serde_json::from_str(&raw_reply(server, ops).await).unwrap();
    body["results"][0].clone()
}

async fn create_concept(server: &KhiveMcpServer, name: &str, project: Option<&str>) -> String {
    let selector = project
        .map(|project| format!(", project=\"{project}\""))
        .unwrap_or_default();
    let created = request(
        server,
        &format!(r#"create(kind="entity", entity_kind="concept", name="{name}"{selector})"#),
    )
    .await;
    assert_eq!(created["ok"], true, "{created}");
    created["result"]["id"].as_str().unwrap().to_string()
}

fn hit_ids(answer: &Value) -> Vec<String> {
    answer["result"]
        .as_array()
        .unwrap_or_else(|| panic!("search answered with a list: {answer}"))
        .iter()
        .map(|hit| hit["id"].as_str().unwrap().to_string())
        .collect()
}

fn record_keys(record: &Value) -> Vec<String> {
    let mut keys: Vec<String> = record
        .as_object()
        .unwrap()
        .keys()
        .filter(|key| key.as_str() != "properties")
        .cloned()
        .collect();
    keys.sort();
    keys
}

fn refused_with(answer: &Value, text: &str) -> bool {
    answer["ok"] == false && answer.to_string().contains(text)
}

#[test]
fn both_named_routes_use_only_the_shared_project_admission() {
    use syn::visit::{self, Visit};

    #[derive(Default)]
    struct Calls {
        shared: usize,
        direct: usize,
    }
    impl<'ast> Visit<'ast> for Calls {
        fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
            if let syn::Expr::Path(path) = call.func.as_ref() {
                let mut tail = path.path.segments.iter().rev();
                let method = tail.next().unwrap();
                if tail.next().is_some_and(|s| s.ident == "ProjectServing") {
                    if method.ident == "admit_maintainer" {
                        self.shared += 1;
                    } else {
                        self.direct += 1;
                    }
                }
            }
            visit::visit_expr_call(self, call);
        }
        fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
            match call.method.to_string().as_str() {
                "is_maintainer" | "unserved_stage" | "installs" | "unserved" | "names" => {
                    self.direct += 1
                }
                "get" if !matches!(call.args.first(), Some(syn::Expr::Lit(_))) => self.direct += 1,
                _ => {}
            }
            visit::visit_expr_method_call(self, call);
        }
    }
    let census = |source: &str| {
        let mut file = syn::parse_file(source).unwrap();
        // projects.list enumerates entries and filters them independently.
        file.items
            .retain(|item| !matches!(item, syn::Item::Fn(f) if f.sig.ident == "list"));
        let mut calls = Calls::default();
        calls.visit_file(&file);
        (calls.shared, calls.direct)
    };
    let control =
        "fn route() { ProjectServing::admit_maintainer(s,n,a,v); s.get(n); s.unserved_stage(n); }";
    assert_eq!(census(control), (1, 2));
    for source in [
        include_str!("project_selector.rs"),
        include_str!("../../../khive-pack-projects/src/handlers.rs"),
    ] {
        assert_eq!(census(source), (1, 0));
    }
}

#[tokio::test]
async fn a_project_read_answers_from_the_project_store_as_main_answers_from_main() {
    let fixture = fixture(MAINTAINER);
    let server = server(&fixture, serving(&fixture, &["alpha"]));
    let in_project = create_concept(&server, "Gamma Lattice", Some("alpha")).await;
    let in_main = create_concept(&server, "Gamma Lattice", None).await;

    let project_get = request(
        &server,
        &format!(r#"get(id="{in_project}", project="alpha")"#),
    )
    .await;
    let main_get = request(&server, &format!(r#"get(id="{in_main}")"#)).await;
    assert_eq!(project_get["ok"], true, "{project_get}");
    assert_eq!(main_get["ok"], true, "{main_get}");
    assert_eq!(
        record_keys(&project_get["result"]),
        record_keys(&main_get["result"]),
        "a project read returns the record shape a main read returns"
    );
    assert_eq!(project_get["result"]["properties"]["layer"], "curated");

    let main_asked_for_project_row = request(&server, &format!(r#"get(id="{in_project}")"#)).await;
    assert_eq!(
        main_asked_for_project_row["ok"], false,
        "{main_asked_for_project_row}"
    );
    let project_asked_for_main_row =
        request(&server, &format!(r#"get(id="{in_main}", project="alpha")"#)).await;
    assert_eq!(
        project_asked_for_main_row["ok"], false,
        "{project_asked_for_main_row}"
    );

    let project_search = request(
        &server,
        r#"search(query="Gamma Lattice", kind="entity", project="alpha")"#,
    )
    .await;
    let main_search = request(&server, r#"search(query="Gamma Lattice", kind="entity")"#).await;
    assert_eq!(hit_ids(&project_search), vec![in_project]);
    assert_eq!(hit_ids(&main_search), vec![in_main]);
}

/// Control for arm 3: an install built over the main runtime writes the main
/// store, so the separation assertion above fails against it.
#[tokio::test]
async fn control_an_install_over_the_main_runtime_writes_the_main_store() {
    let fixture = fixture(MAINTAINER);
    let project = registry(&fixture, &["alpha"])
        .iter()
        .next()
        .unwrap()
        .clone();
    let over_main = ProjectInstall::new(
        project,
        Arc::new(fixture.main.clone()),
        crate::serve::kg_registry_over(&fixture.main).unwrap(),
    );
    let server = server(&fixture, Arc::new(ProjectServing::new([over_main])));
    let in_project = create_concept(&server, "Gamma Lattice", Some("alpha")).await;
    let main_get = request(&server, &format!(r#"get(id="{in_project}")"#)).await;
    assert_eq!(main_get["ok"], true, "{main_get}");
}

fn unlisted_kg_verbs(fixture: &Fixture) -> Vec<&'static str> {
    let registry = crate::serve::kg_registry_over(&fixture.main).unwrap();
    let verbs: Vec<&'static str> = registry
        .pack_verbs("kg")
        .unwrap()
        .iter()
        .map(|handler| handler.name)
        .filter(|name| !is_project_capable(name))
        .collect();
    assert!(!verbs.is_empty(), "the kg table has verbs outside the list");
    verbs
}

#[tokio::test]
async fn project_on_every_unlisted_kg_verb_is_refused_naming_the_list() {
    let fixture = fixture(MAINTAINER);
    let server = server(&fixture, serving(&fixture, &["alpha"]));
    let mut answered = Vec::new();
    for verb in unlisted_kg_verbs(&fixture) {
        let answer = request(&server, &format!(r#"{verb}(project="alpha")"#)).await;
        if !refused_with(&answer, LIST_REFUSAL) {
            answered.push(format!("{verb}: {answer}"));
        }
    }
    assert!(
        answered.is_empty(),
        "unlisted verbs not refused: {answered:#?}"
    );

    let projects_on_get = request(
        &server,
        r#"get(id="00000000-0000-0000-0000-000000000000", projects=["alpha", "beta"])"#,
    )
    .await;
    assert!(
        refused_with(&projects_on_get, "projects is taken by search alone"),
        "{projects_on_get}"
    );
}

/// Control for arm 9: the same walk sent past the selector, straight to the
/// registry, finds verbs that do not refuse naming the list.
#[tokio::test]
async fn control_the_walk_past_the_selector_finds_unrefused_verbs() {
    let fixture = fixture(MAINTAINER);
    let registry = crate::serve::kg_registry_over(&fixture.main).unwrap();
    let mut answered = Vec::new();
    for verb in unlisted_kg_verbs(&fixture) {
        let outcome = registry
            .dispatch_with_disposition(verb, json!({"project": "alpha"}), None)
            .await;
        if !format!("{outcome:?}").contains(LIST_REFUSAL) {
            answered.push(verb);
        }
    }
    assert!(!answered.is_empty());
}

#[tokio::test]
async fn an_actor_outside_maintainers_is_refused() {
    let fixture = fixture("outsider");
    let server = server(&fixture, serving(&fixture, &["alpha"]));
    for ops in [
        r#"search(query="anything", project="alpha")"#,
        r#"create(kind="entity", entity_kind="concept", name="x", project="alpha")"#,
    ] {
        let answer = request(&server, ops).await;
        assert!(
            refused_with(&answer, "does not hold the maintainer role"),
            "{ops}: {answer}"
        );
    }
}

#[tokio::test]
async fn an_identity_without_an_actor_is_not_the_server_actor() {
    let fixture = fixture(MAINTAINER);
    let serving = serving(&fixture, &["alpha"]);
    let registry = crate::serve::kg_registry_over(&fixture.main).unwrap();
    let args = json!({"kind": "entity", "query": "anything", "project": "alpha"});
    let no_actor = khive_runtime::RequestIdentity {
        namespace: "local".into(),
        ..Default::default()
    };
    match super::dispatch_via_project(Some(&serving), &registry, "search", &args, Some(&no_actor))
        .await
    {
        Some(Err(failure)) => assert!(
            format!("{failure:?}").contains("does not hold the maintainer role"),
            "{failure:?}"
        ),
        Some(Ok(_)) => panic!("an identity with no actor was admitted as the server's actor"),
        None => panic!("the selector did not take a request naming project"),
    }
    // Control: with no identity the server's own actor stands, and it is a
    // maintainer of alpha.
    let admitted =
        super::dispatch_via_project(Some(&serving), &registry, "search", &args, None).await;
    match admitted {
        Some(Ok(_)) => {}
        Some(Err(failure)) => panic!("no identity: not admitted: {failure:?}"),
        None => panic!("no identity: the selector did not take the request"),
    }
}

#[tokio::test]
#[cfg(feature = "pack-git")]
async fn a_verb_of_another_pack_that_declares_project_keeps_it() {
    let fixture = fixture_with_packs(MAINTAINER, &["kg", "git"]);
    let server = server(&fixture, serving(&fixture, &["alpha"]));
    // Both git verbs take a project anchor of their own: the git pack answers
    // them, whatever it makes of the value, and the selector stays out.
    for ops in [
        r#"git.ingest_cursor(project="00000000-0000-4000-8000-000000000000", source_kind="commits")"#,
        r#"git.digest(source="not-a-repository", project="alpha")"#,
    ] {
        let answer = request(&server, ops).await;
        let text = answer.to_string();
        assert!(
            !text.contains(LIST_REFUSAL) && !text.contains(PROJECT_DENIED),
            "{ops}: {answer}"
        );
    }
}

#[tokio::test]
async fn unknown_projects_and_pack_owned_keys_are_refused() {
    let fixture = fixture(MAINTAINER);
    let server = server(&fixture, serving(&fixture, &["alpha"]));
    let unknown = request(&server, r#"search(query="x", project="nope")"#).await;
    assert!(refused_with(&unknown, PROJECT_DENIED), "{unknown}");
    for key in ["layer", "inbox_state"] {
        let answer = request(
            &server,
            &format!(
                r#"create(kind="entity", entity_kind="concept", name="x", properties={{"{key}": "inbox"}}, project="alpha")"#
            ),
        )
        .await;
        assert!(
            refused_with(&answer, "is written by the projects pack"),
            "{key}: {answer}"
        );
    }
    let attached = request(
        &server,
        r#"create(kind="entity", entity_kind="concept", name="x", attachment={"role": "r"}, project="alpha")"#,
    )
    .await;
    assert!(
        refused_with(&attached, "a project store holds no attachments"),
        "{attached}"
    );
}

#[tokio::test]
async fn search_over_projects_fuses_by_rank_and_names_each_hit_project() {
    let fixture = fixture(MAINTAINER);
    let server = server(&fixture, serving(&fixture, &["alpha", "beta"]));
    let in_alpha = create_concept(&server, "Shared Lattice", Some("alpha")).await;
    let in_beta = create_concept(&server, "Shared Lattice", Some("beta")).await;

    let fused = request(
        &server,
        r#"search(query="Shared Lattice", kind="entity", projects=["alpha", "beta"])"#,
    )
    .await;
    assert_eq!(fused["ok"], true, "{fused}");
    let named: Vec<(String, String)> = fused["result"]
        .as_array()
        .unwrap()
        .iter()
        .map(|hit| {
            (
                hit["id"].as_str().unwrap().to_string(),
                hit["project"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    assert_eq!(
        named,
        vec![
            (in_alpha, "alpha".to_string()),
            (in_beta, "beta".to_string())
        ]
    );

    for (ops, text) in [
        (
            r#"search(query="x", projects=["alpha"])"#,
            "projects takes 2 to 8 names",
        ),
        (
            r#"search(query="x", projects=["alpha", "alpha"])"#,
            "is named twice",
        ),
        (
            r#"search(query="x", projects=["alpha", "nope"])"#,
            PROJECT_DENIED,
        ),
        (
            r#"search(query="x", project="alpha", projects=["alpha", "beta"])"#,
            "not both",
        ),
    ] {
        let answer = request(&server, ops).await;
        assert!(refused_with(&answer, text), "{ops}: {answer}");
    }
}

#[test]
fn fusion_orders_by_rank_then_by_the_order_of_projects() {
    let fused = fuse_by_rank(
        vec![
            ("alpha", vec![json!({"id": "a1"}), json!({"id": "a2"})]),
            ("beta", vec![json!({"id": "b1"})]),
        ],
        10,
    );
    let order: Vec<(&str, &str)> = fused
        .iter()
        .map(|hit| {
            (
                hit["id"].as_str().unwrap(),
                hit["project"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        order,
        vec![("a1", "alpha"), ("b1", "beta"), ("a2", "alpha")]
    );
    let limited = fuse_by_rank(
        vec![("alpha", vec![json!({"id": "a1"}), json!({"id": "a2"})])],
        1,
    );
    assert_eq!(limited.len(), 1);
}

#[test]
fn a_changeset_create_is_stamped_curated_and_every_other_line_is_kept() {
    let envelope = r#"{"format":"changeset"}"#;
    let create = json!({"op": "create", "id": "c1", "namespace": "test", "target": {"kind": "entity", "name": "n"}});
    let link = json!({"op": "link", "id": "l1"});
    let mut args = Map::new();
    args.insert(
        "delta".to_string(),
        Value::String(format!("{envelope}\n{create}\n{link}\n")),
    );
    stamp_changeset("apply_changeset", &mut args).unwrap();
    let delta = args["delta"].as_str().unwrap();
    assert!(delta.ends_with('\n'));
    let lines: Vec<&str> = delta.lines().collect();
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0], envelope);
    let stamped: Value = serde_json::from_str(lines[1]).unwrap();
    assert_eq!(stamped["target"]["properties"]["layer"], "curated");
    assert_eq!(serde_json::from_str::<Value>(lines[2]).unwrap(), link);
}

#[test]
fn a_pack_owned_key_inside_a_changeset_line_is_refused() {
    let line = json!({"op": "update", "id": "u1", "properties": {"inbox_state": "open"}});
    let mut fields = Map::new();
    fields.insert(
        "delta".to_string(),
        Value::String(format!("{{\"format\":\"changeset\"}}\n{line}\n")),
    );
    assert!(refuse_pack_owned_keys("apply_changeset", &fields).is_err());
    let mut clean = Map::new();
    clean.insert("properties".to_string(), json!({"topic": "x"}));
    assert!(refuse_pack_owned_keys("create", &clean).is_ok());
}

fn object(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        other => panic!("not an object: {other}"),
    }
}

/// Every form of create that could reach the store without its layer is
/// refused; the forms that carry it are stamped.
#[test]
fn a_create_whose_properties_cannot_carry_the_layer_is_refused() {
    for (form, args) in [
        (
            "a string holding a list",
            json!({"name": "x", "properties": "[1]"}),
        ),
        (
            "a string that is not JSON",
            json!({"name": "x", "properties": "topic"}),
        ),
        ("a number", json!({"name": "x", "properties": 3})),
        ("a list", json!({"name": "x", "properties": [1]})),
        ("a boolean", json!({"name": "x", "properties": true})),
        (
            "an item's properties",
            json!({"items": [{"name": "x"}, {"name": "y", "properties": 3}]}),
        ),
        ("an item that is not an object", json!({"items": ["x"]})),
        ("items that are not a list", json!({"items": {"name": "x"}})),
    ] {
        assert!(
            stamp_create("create", &mut object(args)).is_err(),
            "{form} is refused"
        );
    }
    for args in [
        json!({"name": "x"}),
        json!({"name": "x", "properties": null}),
        json!({"name": "x", "properties": "{\"topic\": \"t\"}"}),
        json!({"name": "x", "items": null}),
        json!({"items": [{"name": "x"}, {"name": "y", "properties": {"topic": "t"}}]}),
    ] {
        let mut args = object(args);
        stamp_create("create", &mut args).unwrap();
        let records = match args.get("items") {
            Some(Value::Array(items)) => items.clone(),
            _ => vec![Value::Object(args.clone())],
        };
        for record in records {
            assert_eq!(record["properties"]["layer"], "curated", "{record}");
        }
    }
}

#[test]
fn a_changeset_create_whose_properties_cannot_carry_the_layer_is_refused() {
    let envelope = r#"{"format":"changeset"}"#;
    let delta = |create: Value| {
        let mut args = Map::new();
        args.insert(
            "delta".to_string(),
            Value::String(format!("{envelope}\n{create}\n")),
        );
        args
    };
    let create =
        |target: Value| json!({"op": "create", "id": "c1", "namespace": "test", "target": target});
    for (form, line) in [
        (
            "a number",
            create(json!({"kind": "entity", "name": "n", "properties": 3})),
        ),
        (
            "a string",
            create(json!({"kind": "entity", "name": "n", "properties": "{}"})),
        ),
        (
            "a list",
            create(json!({"kind": "entity", "name": "n", "properties": []})),
        ),
        ("a target that is not an object", create(json!("entity"))),
        (
            "no target",
            json!({"op": "create", "id": "c1", "namespace": "test"}),
        ),
    ] {
        assert!(
            stamp_changeset("apply_changeset", &mut delta(line)).is_err(),
            "{form} is refused"
        );
    }
    let mut null_properties = delta(create(
        json!({"kind": "entity", "name": "n", "properties": null}),
    ));
    stamp_changeset("apply_changeset", &mut null_properties).unwrap();
    let stamped: Value = serde_json::from_str(
        null_properties["delta"]
            .as_str()
            .unwrap()
            .lines()
            .nth(1)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(stamped["target"]["properties"]["layer"], "curated");
}

/// The WAL checkpoint task and the session sweep read
/// `secondary_pools_for_checkpoint`; a project store must be on that list, so
/// that its WAL is checkpointed like the main store's.
#[tokio::test]
async fn a_project_store_is_handed_to_the_checkpoint_task_and_its_writes_are_checkpointed() {
    use khive_runtime::daemon::DaemonDispatch;
    let fixture = fixture(MAINTAINER);
    let projects = serving(&fixture, &["alpha"]);
    let project_pool = projects
        .get("alpha")
        .unwrap()
        .runtime()
        .backend()
        .pool_arc();
    let bare = KhiveMcpServer::new(fixture.main.clone()).unwrap();
    assert!(
        !bare
            .secondary_pools_for_checkpoint()
            .iter()
            .any(|pool| pool.origin() == project_pool.origin()),
        "control: a server without projects does not hand the project store"
    );
    let server = server(&fixture, Arc::clone(&projects));
    let handed: Vec<_> = server
        .secondary_pools_for_checkpoint()
        .into_iter()
        .filter(|pool| pool.origin() == project_pool.origin())
        .collect();
    assert_eq!(handed.len(), 1, "the project store is handed once");
    let main_pool = fixture.main.backend().pool_arc();
    assert_ne!(handed[0].origin(), main_pool.origin());

    create_concept(&server, "Checkpointed", Some("alpha")).await;
    let result = handed[0]
        .try_checkpoint_nowait()
        .unwrap()
        .passive()
        .unwrap();
    assert!(
        result.log_frames > 0,
        "the project write reached the project WAL: {result:?}"
    );
    assert_eq!(
        result.checkpointed_frames, result.log_frames,
        "the pool handed to the checkpoint task backfills the project WAL: {result:?}"
    );
}

/// Seventeen of the listed verbs are kg verbs, which the project registry
/// holds; the three code reads go through the main registry.
#[tokio::test]
async fn every_listed_verb_but_the_code_reads_is_a_kg_verb_of_the_project_registry() {
    let fixture = fixture(MAINTAINER);
    let projects = serving(&fixture, &["alpha"]);
    let kg: Vec<&str> = projects
        .get("alpha")
        .unwrap()
        .registry()
        .pack_verbs("kg")
        .unwrap()
        .iter()
        .map(|handler| handler.name)
        .collect();
    let listed: Vec<&str> = super::project_capable_verbs().collect();
    assert_eq!(listed.len(), 20);
    let missing: Vec<&str> = listed
        .iter()
        .copied()
        .filter(|verb| !super::CODE_VERBS.contains(verb) && !kg.contains(verb))
        .collect();
    assert!(missing.is_empty(), "listed but not registered: {missing:?}");
    assert!(super::CODE_VERBS.iter().all(|verb| !kg.contains(verb)));
}

#[tokio::test]
async fn unstampable_creates_paged_fusion_and_unserved_projects_are_refused() {
    let fixture = fixture(MAINTAINER);
    let registered = registry(&fixture, &["alpha", "beta", "gamma"]);
    let installs: Vec<ProjectInstall> = registered
        .iter()
        .filter(|project| project.name() != "beta")
        .map(|project| crate::serve::project_install(project.clone(), &fixture.main).unwrap())
        .collect();
    let beta = registered
        .iter()
        .find(|project| project.name() == "beta")
        .unwrap()
        .clone();
    let serving = ProjectServing::new(installs).with_unserved([(beta, "store open")]);
    let server = server(&fixture, Arc::new(serving));

    let unstampable = request(
        &server,
        r#"create(kind="entity", entity_kind="concept", name="x", properties=3, project="alpha")"#,
    )
    .await;
    assert!(
        refused_with(&unstampable, "properties must be an object under project"),
        "{unstampable}"
    );

    let paged = request(
        &server,
        r#"search(kind="entity", query="x", projects=["alpha", "gamma"], offset=10)"#,
    )
    .await;
    assert!(
        refused_with(&paged, "offset is not taken with projects"),
        "{paged}"
    );
    let unpaged = request(
        &server,
        r#"search(kind="entity", query="x", projects=["alpha", "gamma"])"#,
    )
    .await;
    assert_eq!(unpaged["ok"], true, "control: {unpaged}");

    let unserved = request(
        &server,
        r#"search(kind="entity", query="x", project="beta")"#,
    )
    .await;
    assert!(
        refused_with(
            &unserved,
            "is registered, not served: its install failed at store open"
        ),
        "{unserved}"
    );
    let unknown = request(&server, r#"search(query="x", project="nope")"#).await;
    assert!(
        refused_with(&unknown, PROJECT_DENIED) && !unknown.to_string().contains("not served"),
        "{unknown}"
    );
}

#[cfg(feature = "pack-projects")]
#[path = "projects_pack_tests.rs"]
mod projects_pack;
