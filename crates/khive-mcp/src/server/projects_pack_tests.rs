//! The projects pack over the installs the server records on the main
//! runtime: `projects.list`, `projects.describe`, and the boot that records
//! the installs once and anchors each store.

use std::sync::Arc;

use khive_runtime::{KhiveConfig, KhiveRuntime, Namespace, ProjectConfig, ProjectRegistry};
use khive_storage::note::Note;
use serde_json::{json, Value};

use super::{
    entry, fixture_with_packs, raw_reply, refused_with, request, server, Fixture, ProjectInstall,
    ProjectServing, MAINTAINER, PROJECT_DENIED,
};

const PACKS: &[&str] = &["kg", "projects"];

/// alpha and gamma served, beta registered and not served; gamma is
/// maintained by someone else. The serving is recorded on the main runtime,
/// where the pack reads it, and handed to the server, as the boot does.
fn three_projects(fixture: &Fixture) -> Arc<ProjectServing> {
    let mut gamma = entry("gamma", &fixture.root);
    gamma.maintainers = Some(vec!["someone-else".to_string()]);
    let entries: Vec<ProjectConfig> = vec![
        entry("alpha", &fixture.root),
        entry("beta", &fixture.root),
        gamma,
    ];
    let registered = ProjectRegistry::load_for_runtime(
        &fixture.main,
        Some(fixture.root.to_str().unwrap()),
        &entries,
    );
    assert_eq!(registered.len(), 3, "every fixture project registers");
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
    let serving = Arc::new(ProjectServing::new(installs).with_unserved([(beta, "store open")]));
    fixture
        .main
        .set_project_serving(Arc::clone(&serving))
        .unwrap();
    serving
}

fn names(listed: &Value) -> Vec<&str> {
    listed["result"]["projects"]
        .as_array()
        .unwrap_or_else(|| panic!("projects.list answered with a list: {listed}"))
        .iter()
        .map(|entry| entry["name"].as_str().unwrap())
        .collect()
}

fn token(runtime: &KhiveRuntime) -> khive_runtime::NamespaceToken {
    runtime
        .authorize(Namespace::parse("test").unwrap())
        .unwrap()
}

#[tokio::test]
async fn list_names_the_projects_the_caller_maintains_served_or_not() {
    let fixture = fixture_with_packs(MAINTAINER, PACKS);
    let mine = server(&fixture, three_projects(&fixture));

    let listed = request(&mine, "projects.list()").await;
    assert_eq!(listed["ok"], true, "{listed}");
    assert_eq!(names(&listed), vec!["alpha", "beta"], "{listed}");
    let alpha = &listed["result"]["projects"][0];
    assert_eq!(alpha["repo"], "owner/alpha");
    assert_eq!(alpha["visibility"], "private");
    assert_eq!(alpha["served"], true);
    assert!(alpha["schema_version"].as_u64().unwrap() > 0, "{alpha}");
    let beta = &listed["result"]["projects"][1];
    assert_eq!(beta["served"], false);
    assert_eq!(beta["unserved_stage"], "store open");

    // Control: gamma is served, and listed to its own maintainer.
    let other = fixture_with_packs("someone-else", PACKS);
    let other_server = server(&other, three_projects(&other));
    let theirs = request(&other_server, "projects.list()").await;
    assert_eq!(names(&theirs), vec!["gamma"], "{theirs}");
}

#[tokio::test]
async fn describe_counts_each_layer_open_inbox_notes_and_proposals() {
    let fixture = fixture_with_packs(MAINTAINER, PACKS);
    let serving = three_projects(&fixture);
    let server = server(&fixture, Arc::clone(&serving));

    // A maintainer write under project lands in the curated layer.
    let created = request(
        &server,
        r#"create(kind="entity", entity_kind="concept", name="Gamma Lattice", project="alpha")"#,
    )
    .await;
    assert_eq!(created["ok"], true, "{created}");
    // The other layers are the pack's own writes in later steps; the store
    // is written here directly.
    let alpha = serving.get("alpha").unwrap().runtime();
    // A create through the server with no namespace writes `local`, and
    // the caller reads it there; these notes go beside it.
    let alpha_token = alpha.authorize(Namespace::local()).unwrap();
    for (kind, properties) in [
        ("observation", Some(json!({"layer": "inbox"}))),
        ("question", Some(json!({"layer": "inbox"}))),
        ("observation", Some(json!({"layer": "machine"}))),
        ("observation", None),
    ] {
        alpha
            .create_note(&alpha_token, kind, None, "a note", None, properties, vec![])
            .await
            .unwrap();
    }

    let described = request(&server, r#"projects.describe(project="alpha")"#).await;
    assert_eq!(described["ok"], true, "{described}");
    let result = &described["result"];
    assert_eq!(result["name"], "alpha");
    assert_eq!(
        result["entities"],
        json!({"total": 1, "curated": 1, "machine": 0, "inbox": 0, "unlayered": 0})
    );
    assert_eq!(
        result["notes"],
        json!({"total": 4, "curated": 0, "machine": 1, "inbox": 2, "unlayered": 1})
    );
    assert_eq!(result["open_inbox"]["total"], 2);
    assert_eq!(
        result["open_inbox"]["by_kind"],
        json!({"friction": 0, "observation": 1, "question": 1})
    );
    assert!(
        result["open_inbox"]["oldest_created_at"].is_string(),
        "{result}"
    );
    assert!(
        result["open_inbox"]["oldest_age_seconds"].is_u64(),
        "{result}"
    );
    assert_eq!(result["open_proposals"], 0);

    // Control: the main store's own records are not counted for a project.
    let in_main = request(
        &server,
        r#"create(kind="entity", entity_kind="concept", name="Main Only")"#,
    )
    .await;
    assert_eq!(in_main["ok"], true, "{in_main}");
    let again = request(&server, r#"projects.describe(project="alpha")"#).await;
    assert_eq!(again["result"]["entities"]["total"], 1, "{again}");
}

#[tokio::test]
async fn describe_oldest_inbox_note_matches_default_order_and_excludes_archived_notes() {
    let fixture = fixture_with_packs(MAINTAINER, PACKS);
    let serving = three_projects(&fixture);
    let server = server(&fixture, Arc::clone(&serving));
    let alpha = serving.get("alpha").unwrap().runtime();
    let token = alpha.authorize(Namespace::local()).unwrap();
    let store = alpha.notes(&token).unwrap();

    // Fixed times through the ordinary store API keep this independent of
    // scheduler timing. Insert order deliberately differs from time order.
    let day = 86_400_000_000i64;
    let epoch = 946_684_800_000_000i64;
    let mut oldest = Note::new("local", "observation", "older open inbox note");
    oldest.created_at = epoch + day;
    oldest.updated_at = oldest.created_at;
    oldest.properties = Some(json!({"layer": "inbox", "inbox_state": "open"}));
    let mut newest = Note::new("local", "question", "newer open inbox note");
    newest.created_at = epoch + 2 * day;
    newest.updated_at = newest.created_at;
    newest.properties = Some(json!({"layer": "inbox", "inbox_state": "open"}));
    for note in [&newest, &oldest] {
        assert!(store.insert_note_if_absent(note.clone()).await.unwrap());
    }
    // An archived note at either end must affect neither the default note
    // list nor the oldest open note. Their layer still counts as inbox.
    for created_at in [epoch, epoch + 3 * day] {
        let mut archived = Note::new("local", "observation", "triaged inbox note");
        archived.created_at = created_at;
        archived.updated_at = created_at;
        archived.status = "archived".into();
        archived.properties = Some(json!({"layer": "inbox", "inbox_state": "dismissed"}));
        assert!(store.insert_note_if_absent(archived).await.unwrap());
    }

    let listed = request(&server, r#"list(kind="note", project="alpha")"#).await;
    assert_eq!(listed["ok"], true, "{listed}");
    let items = listed["result"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 2, "{listed}");
    assert_eq!(items[0]["id"], newest.id.to_string(), "{listed}");
    assert_eq!(items[1]["id"], oldest.id.to_string(), "{listed}");

    let described = request(&server, r#"projects.describe(project="alpha")"#).await;
    assert_eq!(described["ok"], true, "{described}");
    let result = &described["result"];
    assert_eq!(result["notes"]["total"], 4, "{described}");
    assert_eq!(result["notes"]["inbox"], 4, "{described}");
    assert_eq!(result["open_inbox"]["total"], 2, "{described}");
    assert_eq!(
        result["open_inbox"]["oldest_created_at"],
        khive_runtime::micros_to_iso(oldest.created_at),
        "{described}"
    );
    assert_eq!(
        result["open_inbox"]["oldest_created_at"], items[1]["created_at"],
        "the diagnostic names the last row of the default newest-first list"
    );

    oldest.status = "archived".into();
    oldest.properties = Some(json!({"layer": "inbox", "inbox_state": "dismissed"}));
    store.upsert_note(oldest).await.unwrap();
    let after = request(&server, r#"projects.describe(project="alpha")"#).await;
    assert_eq!(after["ok"], true, "{after}");
    assert_eq!(after["result"]["open_inbox"]["total"], 1, "{after}");
    assert_eq!(
        after["result"]["open_inbox"]["oldest_created_at"],
        khive_runtime::micros_to_iso(newest.created_at),
        "{after}"
    );
    newest.status = "archived".into();
    newest.properties = Some(json!({"layer": "inbox", "inbox_state": "dismissed"}));
    store.upsert_note(newest).await.unwrap();
    let empty = request(&server, r#"projects.describe(project="alpha")"#).await;
    assert_eq!(empty["ok"], true, "{empty}");
    assert_eq!(empty["result"]["open_inbox"]["total"], 0, "{empty}");
    assert_eq!(
        empty["result"]["open_inbox"]["oldest_created_at"],
        Value::Null
    );
    assert_eq!(
        empty["result"]["open_inbox"]["oldest_age_seconds"],
        Value::Null
    );
}

#[tokio::test]
async fn fresh_project_proposal_count_tracks_propose_and_withdraw_without_counting_main() {
    let fixture = fixture_with_packs(MAINTAINER, PACKS);
    let server = server(&fixture, three_projects(&fixture));
    // This is the first read of a newly installed project. No proposal
    // handler or test SQL has created the proposals_open table beforehand.
    let fresh = request(&server, r#"projects.describe(project="alpha")"#).await;
    assert_eq!(fresh["ok"], true, "{fresh}");
    assert_eq!(fresh["result"]["open_proposals"], 0, "{fresh}");

    let proposed = request(
        &server,
        r#"propose(title="Project change", description="Count this open project proposal", changeset={"kind":"add_entity","entity":{"kind":"concept","name":"Proposed project concept"}}, project="alpha")"#,
    )
    .await;
    assert_eq!(proposed["ok"], true, "{proposed}");
    assert_eq!(proposed["result"]["status"], "open", "{proposed}");
    let id = proposed["result"]["full_id"].as_str().unwrap();
    let main = request(
        &server,
        r#"propose(title="Main change", description="Do not count this main proposal for alpha", changeset={"kind":"add_entity","entity":{"kind":"concept","name":"Proposed main concept"}})"#,
    )
    .await;
    assert_eq!(main["ok"], true, "{main}");
    let open = request(&server, r#"projects.describe(project="alpha")"#).await;
    assert_eq!(open["ok"], true, "{open}");
    assert_eq!(open["result"]["open_proposals"], 1, "{open}");

    let withdrawn = request(&server, &format!(r#"withdraw(id="{id}", project="alpha")"#)).await;
    assert_eq!(withdrawn["ok"], true, "{withdrawn}");
    let closed = request(&server, r#"projects.describe(project="alpha")"#).await;
    assert_eq!(closed["ok"], true, "{closed}");
    assert_eq!(closed["result"]["open_proposals"], 0, "{closed}");
    let main_open = request(&server, r#"list(kind="proposal", status="open")"#).await;
    assert_eq!(main_open["ok"], true, "{main_open}");
    let items = main_open["result"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{main_open}");
    assert_eq!(items[0]["id"], main["result"]["full_id"], "{main_open}");
}

#[tokio::test]
async fn describe_refuses_an_unknown_an_unserved_and_an_unmaintained_project() {
    let fixture = fixture_with_packs(MAINTAINER, PACKS);
    let server = server(&fixture, three_projects(&fixture));

    let unknown = request(&server, r#"projects.describe(project="nope")"#).await;
    assert!(refused_with(&unknown, PROJECT_DENIED), "{unknown}");
    let unserved = request(&server, r#"projects.describe(project="beta")"#).await;
    assert!(
        refused_with(
            &unserved,
            "is registered, not served: its install failed at store open"
        ),
        "{unserved}"
    );
    let unmaintained = request(&server, r#"projects.describe(project="gamma")"#).await;
    assert!(
        refused_with(&unmaintained, "does not hold the maintainer role"),
        "{unmaintained}"
    );
    // Control: the same caller is answered for a project it maintains.
    let maintained = request(&server, r#"projects.describe(project="alpha")"#).await;
    assert_eq!(maintained["ok"], true, "{maintained}");
}

#[tokio::test]
async fn project_denials_are_identical_for_each_named_route() {
    let own = fixture_with_packs(MAINTAINER, PACKS);
    let maintainer = server(&own, three_projects(&own));
    let other = fixture_with_packs("someone-else", PACKS);
    let outsider = server(&other, three_projects(&other));
    let empty = fixture_with_packs(MAINTAINER, PACKS);
    let unconfigured = server(&empty, Arc::new(ProjectServing::default()));
    for call in [
        r#"search(kind="entity", query="x", project="#,
        "projects.describe(project=",
    ] {
        let query = |name: &str| format!("{call}{name:?})");
        let absent = raw_reply(&maintainer, &query("nope")).await;
        assert!(absent.contains(PROJECT_DENIED), "{absent}");
        assert_eq!(raw_reply(&unconfigured, &query("alpha")).await, absent);
        for name in ["nope", "beta", "alpha"] {
            assert_eq!(raw_reply(&outsider, &query(name)).await, absent);
        }
        assert_eq!(raw_reply(&maintainer, &query("gamma")).await, absent);
        let failed = request(&maintainer, &query("beta")).await;
        assert!(
            refused_with(&failed, "install failed at store open"),
            "{failed}"
        );
        let working = request(&maintainer, &query("alpha")).await;
        assert_eq!(working["ok"], true, "{working}");
    }
}

#[tokio::test]
async fn fused_search_checks_each_project_before_returning_results() {
    let other = fixture_with_packs("someone-else", PACKS);
    let caller = server(&other, three_projects(&other));
    let query =
        |name: &str| format!(r#"search(kind="entity", query="x", projects=["gamma", {name:?}])"#);
    let denied = raw_reply(&caller, &query("nope")).await;
    assert!(denied.contains(PROJECT_DENIED), "{denied}");
    for name in ["beta", "alpha"] {
        assert_eq!(raw_reply(&caller, &query(name)).await, denied);
    }
    let own = fixture_with_packs(MAINTAINER, PACKS);
    let maintainer = server(&own, three_projects(&own));
    let mixed = r#"search(kind="entity", query="x", projects=["alpha", "gamma"])"#;
    assert_eq!(raw_reply(&maintainer, mixed).await, denied);
    let failed = request(
        &maintainer,
        r#"search(kind="entity", query="x", projects=["alpha", "beta"])"#,
    )
    .await;
    assert!(
        refused_with(&failed, "install failed at store open"),
        "{failed}"
    );
}

async fn project_entities(runtime: &KhiveRuntime) -> Vec<(String, Value)> {
    let mut found: Vec<(String, Value)> = runtime
        .list_entities(&token(runtime), Some("project"), None, 10, 0)
        .await
        .unwrap()
        .into_iter()
        .map(|entity| {
            let properties = serde_json::to_value(&entity.properties).unwrap();
            (entity.name, properties)
        })
        .collect();
    found.sort_by(|left, right| left.0.cmp(&right.0));
    found
}

#[tokio::test]
async fn boot_records_the_installs_once_and_anchors_each_store() {
    // A concurrent boot can change the process-wide forwarding role before this store opens.
    if crate::test_isolation::rerun_with_private_home() {
        return;
    }
    let fixture = fixture_with_packs(MAINTAINER, PACKS);
    // A main-store project entity that already exists is found, not doubled.
    let main_server = crate::server::KhiveMcpServer::new(fixture.main.clone()).unwrap();
    let existing = request(
        &main_server,
        r#"create(kind="entity", entity_kind="project", name="beta", namespace="test")"#,
    )
    .await;
    assert_eq!(existing["ok"], true, "{existing}");
    let before = project_entities(&fixture.main).await;
    assert_eq!(before.len(), 1, "{existing} {before:?}");

    let config = KhiveConfig {
        project_root: Some(fixture.root.to_str().unwrap().to_string()),
        projects: vec![entry("alpha", &fixture.root), entry("beta", &fixture.root)],
        ..KhiveConfig::default()
    };
    let serving = crate::serve::project_serving_for(&config, &fixture.main)
        .await
        .unwrap()
        .expect("two projects are registered");
    assert!(Arc::ptr_eq(
        &serving,
        fixture.main.project_serving().unwrap()
    ));
    assert_eq!(serving.names().collect::<Vec<_>>(), vec!["alpha", "beta"]);

    // Each project store holds its own anchor, in the curated layer.
    for name in ["alpha", "beta"] {
        let anchors = project_entities(serving.get(name).unwrap().runtime()).await;
        assert_eq!(anchors.len(), 1, "{name}: {anchors:?}");
        assert_eq!(anchors[0].0, name);
        assert_eq!(anchors[0].1["layer"], "curated");
        assert_eq!(anchors[0].1["repo"], format!("owner/{name}"));
    }
    // The main store holds one per registered project: alpha created with
    // its name and repository slug only, beta found as it was.
    let in_main = project_entities(&fixture.main).await;
    let main_names: Vec<&str> = in_main.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(main_names, vec!["alpha", "beta"], "{in_main:?}");
    assert_eq!(in_main[0].1, json!({"repo": "owner/alpha"}));
    assert!(in_main[1].1.get("repo").is_none(), "{in_main:?}");

    // A second record on the same runtime is refused, and the first stays.
    let again = crate::serve::project_serving_for(&config, &fixture.main).await;
    let error = again.err().expect("a second fill is refused");
    assert!(error.to_string().contains("already recorded"), "{error:#}");
    assert!(Arc::ptr_eq(
        &serving,
        fixture.main.project_serving().unwrap()
    ));
}

/// An identity that names no actor, as the gate reads it.
fn no_actor() -> khive_runtime::RequestIdentity {
    khive_runtime::RequestIdentity {
        namespace: "local".into(),
        ..Default::default()
    }
}

#[tokio::test]
async fn list_does_not_take_an_identity_without_an_actor_as_the_server_actor() {
    let fixture = fixture_with_packs(MAINTAINER, PACKS);
    let server = server(&fixture, three_projects(&fixture));
    let listed = server
        .registry
        .dispatch_with_identity("projects.list", json!({}), Some(no_actor()))
        .await
        .unwrap();
    assert_eq!(listed["count"], 0, "{listed}");
    // Control: with no identity the server's own actor stands, and it
    // maintains alpha and beta.
    let own = server
        .registry
        .dispatch_with_identity("projects.list", json!({}), None)
        .await
        .unwrap();
    assert_eq!(own["count"], 2, "{own}");
}

#[tokio::test]
async fn describe_does_not_take_an_identity_without_an_actor_as_the_server_actor() {
    let fixture = fixture_with_packs(MAINTAINER, PACKS);
    let server = server(&fixture, three_projects(&fixture));
    let args = json!({"project": "alpha"});
    let refused = server
        .registry
        .dispatch_with_identity("projects.describe", args.clone(), Some(no_actor()))
        .await;
    match refused {
        Err(failure) => assert!(
            format!("{failure:?}").contains("does not hold the maintainer role"),
            "{failure:?}"
        ),
        Ok(answer) => panic!("an identity with no actor was answered: {answer}"),
    }
    // Control: with no identity the server's own actor stands, and it is a
    // maintainer of alpha.
    let answered = server
        .registry
        .dispatch_with_identity("projects.describe", args, None)
        .await;
    assert!(answered.is_ok(), "{answered:?}");
}

#[tokio::test]
async fn a_deleted_anchor_stays_deleted_and_the_boot_goes_on() {
    let fixture = fixture_with_packs(MAINTAINER, PACKS);
    let serving = three_projects(&fixture);
    let alpha = serving.get("alpha").unwrap().runtime();
    let properties = json!({"layer": "curated", "repo": "owner/alpha"});
    crate::serve::find_or_create_project_entity(alpha, "alpha", properties.clone())
        .await
        .unwrap();
    let token = token(alpha);
    let anchors = alpha
        .list_entities(&token, Some("project"), None, 10, 0)
        .await
        .unwrap();
    assert_eq!(anchors.len(), 1, "{anchors:?}");
    let id = anchors[0].id;
    assert!(alpha.delete_entity(&token, id, false).await.unwrap());

    // The next boot finds the deleted row under the id it derives and
    // leaves it deleted, without failing the install.
    crate::serve::find_or_create_project_entity(alpha, "alpha", properties.clone())
        .await
        .unwrap();
    assert!(project_entities(alpha).await.is_empty());
    let row = alpha
        .get_entity_including_deleted(&token, id)
        .await
        .unwrap()
        .expect("the deleted row is kept");
    assert!(row.deleted_at.is_some(), "{row:?}");

    // Control: an anchor purged outright is created again.
    assert!(alpha.delete_entity(&token, id, true).await.unwrap());
    crate::serve::find_or_create_project_entity(alpha, "alpha", properties)
        .await
        .unwrap();
    assert_eq!(project_entities(alpha).await.len(), 1);
}

#[tokio::test]
async fn two_project_entities_of_one_name_in_a_project_store_leave_it_served() {
    // A concurrent boot can change the process-wide forwarding role before this store opens.
    if crate::test_isolation::rerun_with_private_home() {
        return;
    }
    let fixture = fixture_with_packs(MAINTAINER, PACKS);
    let root = fixture.root.to_str().unwrap().to_string();
    // Before the boot, alpha's store holds two live project entities whose
    // names differ only by case, and one whose name only begins with alpha.
    {
        let staged = ProjectRegistry::load_for_runtime(
            &fixture.main,
            Some(&root),
            &[entry("alpha", &fixture.root)],
        );
        let project = staged.iter().next().expect("alpha registers").clone();
        let install = crate::serve::project_install(project, &fixture.main).unwrap();
        let alpha = install.runtime();
        let first = claim_project(alpha, "alpha").await;
        claim_project(alpha, "alphabet").await;
        // Control: a name that only begins with the project's is not a
        // second entity of that name.
        crate::serve::find_or_create_project_entity(alpha, "alpha", json!({}))
            .await
            .unwrap();
        let second = claim_project(alpha, "Alpha").await;
        let refused = crate::serve::find_or_create_project_entity(alpha, "alpha", json!({}))
            .await
            .expect_err("two project entities of one name are refused");
        let refusal = format!("{refused:#}");
        for id in [first, second] {
            assert!(refusal.contains(&id.to_string()), "{refusal}");
        }
        assert_eq!(project_entities(alpha).await.len(), 3);
    }

    let config = KhiveConfig {
        project_root: Some(root),
        projects: vec![entry("alpha", &fixture.root), entry("beta", &fixture.root)],
        ..KhiveConfig::default()
    };
    let serving = crate::serve::project_serving_for(&config, &fixture.main)
        .await
        .unwrap()
        .expect("two projects are registered");
    assert_eq!(serving.names().collect::<Vec<_>>(), vec!["alpha", "beta"]);
    // The two are left as they were, and no third is written beside them.
    let alpha = serving.get("alpha").unwrap().runtime();
    let anchors: Vec<String> = project_entities(alpha)
        .await
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    assert_eq!(anchors, vec!["Alpha", "alpha", "alphabet"]);
    // Control: beta's store, with no duplicate, is anchored.
    assert_eq!(
        project_entities(serving.get("beta").unwrap().runtime())
            .await
            .len(),
        1
    );

    let server = server(&fixture, Arc::clone(&serving));
    let listed = request(&server, "projects.list()").await;
    assert_eq!(names(&listed), vec!["alpha", "beta"], "{listed}");
    assert_eq!(listed["result"]["projects"][0]["served"], true, "{listed}");
    let described = request(&server, r#"projects.describe(project="alpha")"#).await;
    assert_eq!(described["ok"], true, "{described}");
}

/// A live `project` entity named `name` in `runtime`'s store, written as
/// any client could write one, not as the boot's anchor.
async fn claim_project(runtime: &KhiveRuntime, name: &str) -> uuid::Uuid {
    let id = uuid::Uuid::new_v4();
    runtime
        .claim_entity_if_absent(
            &token(runtime),
            khive_runtime::operations::EntityClaimSpec {
                id,
                kind: "project".into(),
                entity_type: None,
                name: name.into(),
                description: None,
                properties: None,
                tags: vec!["fixture".into()],
                identity_tag: "fixture".into(),
            },
        )
        .await
        .unwrap();
    id
}
