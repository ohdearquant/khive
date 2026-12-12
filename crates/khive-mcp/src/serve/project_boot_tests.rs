//! Project preparation and attachment through the real single/multi serving constructors.
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use clap::Parser;
use khive_runtime::{Namespace, PackConfig, ProjectConfig, ProjectServing};
use rmcp::{model::ClientConfig, ClientHandler, ServiceExt};
use serde_json::{json, Value};

use super::*;
use crate::tools::request::RequestParams;

struct RoleGuard(bool);
impl RoleGuard {
    fn set(forwarding: bool) -> Self {
        Self(FORWARDING_CLIENT.swap(forwarding, Ordering::AcqRel))
    }
}
impl Drop for RoleGuard {
    fn drop(&mut self) {
        FORWARDING_CLIENT.store(self.0, Ordering::Release);
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    main: PathBuf,
    locks: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        // SAFETY: install the claimed-file observer before opening this fixture's stores,
        // following the existing project-selector and claimed-store tests.
        #[cfg(unix)]
        unsafe {
            khive_db::pool::initialize_claimed_file_observer().unwrap()
        };
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let root = base.join("projects");
        let locks = base.join("locks");
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(&locks).unwrap();
        Self {
            _dir: dir,
            root,
            main: base.join("main.db"),
            locks,
        }
    }

    fn entry(&self, name: &str) -> ProjectConfig {
        ProjectConfig {
            name: Some(name.into()),
            path: Some(self.root.join(format!("{name}.db")).display().to_string()),
            repo: Some(format!("owner/{name}")),
            visibility: Some("private".into()),
            canonical_repo: Some(format!("/srv/mirrors/{name}.git")),
            default_ref: Some("refs/remotes/origin/main".into()),
            maintainers: Some(vec!["maintainer".into()]),
            embed: Some(false),
            ..ProjectConfig::default()
        }
    }

    fn config(&self, multi: bool) -> KhiveConfig {
        let mut config = KhiveConfig {
            project_root: Some(self.root.display().to_string()),
            projects: vec![self.entry("alpha")],
            ..KhiveConfig::default()
        };
        if multi {
            let backend = |name: &str, path: PathBuf| BackendConfig {
                name: name.into(),
                kind: BackendKind::Sqlite,
                path: Some(path),
                cache_mb: None,
                journal_mode: None,
                wal_ceiling_bytes: None,
                disk_reserve_bytes: None,
                disk_guard_deadline_ms: None,
                served_kinds: None,
                read_only: false,
            };
            config.backends = vec![
                backend("main", self.main.clone()),
                backend("graph", self.main.with_file_name("graph.db")),
            ];
            config.packs.insert(
                "kg".into(),
                PackConfig {
                    backend: "graph".into(),
                    no_embed: true,
                    verbs_disabled: vec![],
                },
            );
        }
        config
    }

    fn runtime_config(&self) -> RuntimeConfig {
        RuntimeConfig {
            db_path: Some(self.main.clone()),
            default_namespace: Namespace::local(),
            packs: vec!["kg".into(), "projects".into()],
            actor_id: Some("maintainer".into()),
            volume_lock_dir: Some(self.locks.clone()),
            ..RuntimeConfig::no_embeddings()
        }
    }

    fn args(&self) -> Args {
        Args::parse_from([
            "mcp",
            "--no-embed",
            "--actor",
            "maintainer",
            "--db",
            self.main.to_str().unwrap(),
        ])
    }

    async fn build(&self, config: KhiveConfig) -> KhiveMcpServer {
        let prepared = PreparedServerBoot {
            config: self.runtime_config(),
            db_anchor: Some(self.main.clone()),
            khive_cfg: config,
            config_source: None,
            bridge_read_only: false,
            claim_recipient_ingress: false,
        };
        build_server_from_prepared(&self.args(), prepared, false, None)
            .await
            .unwrap()
            .0
    }
}

async fn request(server: &KhiveMcpServer, ops: &str) -> Value {
    let raw = server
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
        .unwrap();
    serde_json::from_str::<Value>(&raw).unwrap()["results"][0].clone()
}

async fn assert_project_served(server: &KhiveMcpServer) {
    server.ensure_projects_ready().unwrap();
    let listed = request(server, "projects.list()").await;
    assert_eq!(listed["ok"], true, "{listed}");
    let projects = listed["result"]["projects"].as_array().unwrap();
    assert_eq!(projects.len(), 1, "{listed}");
    assert_eq!(projects[0]["name"], "alpha");
    assert_eq!(projects[0]["served"], true);
    let described = request(server, r#"projects.describe(project="alpha")"#).await;
    assert_eq!(described["ok"], true, "{described}");
    assert_eq!(
        described["result"]["entities"]["total"], 1,
        "one project anchor: {described}"
    );

    // projects.list reads the runtime; the graph selector separately needs the server's
    // attached serving. A list-only assertion would miss the forgotten attachment bug.
    let created = request(
        server,
        r#"create(kind="entity", entity_kind="concept", name="Only in alpha", project="alpha")"#,
    )
    .await;
    assert_eq!(created["ok"], true, "{created}");
    let id = created["result"]["id"].as_str().unwrap();
    let project = request(server, &format!(r#"get(id="{id}", project="alpha")"#)).await;
    assert_eq!(project["ok"], true, "{project}");
    let main = request(server, &format!(r#"get(id="{id}")"#)).await;
    assert_eq!(
        main["ok"], false,
        "the project row must not land in the main graph: {main}"
    );
}

#[tokio::test]
#[serial_test::serial]
#[serial_test::serial(config_ledger)]
async fn both_layouts_attach_the_same_project_serving_the_projects_pack_reads() {
    let _role = RoleGuard::set(false);
    for multi in [false, true] {
        let fixture = Fixture::new();
        let server = fixture.build(fixture.config(multi)).await;
        assert_project_served(&server).await;
        assert!(fixture.root.join("alpha.db").is_file());
        if multi {
            assert!(fixture.main.with_file_name("graph.db").is_file());
        }
    }
}

#[tokio::test]
#[serial_test::serial]
#[serial_test::serial(config_ledger)]
async fn configured_registry_only_constructors_refuse_serving_without_opening_projects() {
    let _role = RoleGuard::set(false);
    let fixture = Fixture::new();
    let config = fixture.config(false);
    let runtime = KhiveRuntime::new(fixture.runtime_config()).unwrap();
    let from_packs = KhiveMcpServer::new_with_mounts_and_config(runtime.clone(), Some(&config))
        .await
        .unwrap();
    assert!(
        !fixture.root.join("alpha.db").exists(),
        "registry construction must not install projects"
    );
    let error = super::super::startup::prepare_host_background_tasks_with_registrations(
        &fixture.args(),
        &from_packs,
        &crate::serve::ServeRegistrations::default(),
    )
    .await
    .err()
    .expect("configured but unattached projects refuse before host work");
    assert!(error
        .to_string()
        .contains("projects are configured but project serving was not prepared"));

    let registry = khive_runtime::VerbRegistryBuilder::new().build().unwrap();
    let from_registry = KhiveMcpServer::from_registry_with_meta(registry, "local", "fixture")
        .with_runtime(runtime.clone())
        .with_project_configuration(&config);
    assert!(from_registry.ensure_projects_ready().is_err());
    assert!(!fixture.root.join("alpha.db").exists());
    assert!(runtime.project_serving().is_none());

    // No configured entries: root alone is not a requirement to install a project.
    let root_only = KhiveConfig {
        projects: vec![],
        ..config
    };
    from_registry
        .with_project_configuration(&root_only)
        .ensure_projects_ready()
        .unwrap();
    KhiveMcpServer::new(runtime)
        .unwrap()
        .ensure_projects_ready()
        .unwrap();
}

#[tokio::test]
#[serial_test::serial]
#[serial_test::serial(config_ledger)]
async fn shared_preparation_refuses_a_second_fill_before_any_new_project_is_created() {
    let _role = RoleGuard::set(false);
    let fixture = Fixture::new();
    let mut config = fixture.config(false);
    let runtime = KhiveRuntime::new(fixture.runtime_config()).unwrap();
    super::super::prepare_projects_for_server(&config, &runtime)
        .await
        .unwrap();
    let first = runtime.project_serving().unwrap().clone();
    config.projects.push(fixture.entry("beta"));
    let error = super::super::prepare_projects_for_server(&config, &runtime)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("already recorded"));
    assert!(Arc::ptr_eq(runtime.project_serving().unwrap(), &first));
    assert!(
        !fixture.root.join("beta.db").exists(),
        "the duplicate fill must refuse before registry load or anchors"
    );
    let server = KhiveMcpServer::new(runtime).unwrap();
    let anchors = request(&server, r#"list(kind="project", limit=10)"#).await;
    assert_eq!(anchors["ok"], true, "{anchors}");
    assert!(!anchors.to_string().contains("beta"), "{anchors}");
    assert_project_served(&server).await;
}

#[cfg(unix)]
#[tokio::test]
#[serial_test::serial]
#[serial_test::serial(config_ledger)]
async fn forwarding_both_layouts_skips_project_files_and_the_missing_attachment_guard() {
    let _role = RoleGuard::set(true);
    for multi in [false, true] {
        let fixture = Fixture::new();
        let server = fixture.build(fixture.config(multi)).await;
        server.ensure_projects_ready().unwrap();
        assert!(!fixture.root.join("alpha.db").exists());
        assert_eq!(std::fs::read_dir(&fixture.root).unwrap().count(), 0);
    }
}

#[tokio::test]
#[serial_test::serial]
#[serial_test::serial(config_ledger)]
async fn rejected_entries_and_failed_installs_are_prepared_not_missing_boot_steps() {
    let _role = RoleGuard::set(false);
    for unserved in [false, true] {
        let fixture = Fixture::new();
        let mut config = fixture.config(false);
        if unserved {
            std::fs::write(fixture.root.join("alpha.db"), b"not a SQLite database").unwrap();
        } else {
            config.projects[0].path = Some("relative.db".into());
        }
        let server = fixture.build(config).await;
        server.ensure_projects_ready().unwrap();
        let listed = request(&server, "projects.list()").await;
        assert_eq!(listed["ok"], true, "{listed}");
        let projects = listed["result"]["projects"].as_array().unwrap();
        if unserved {
            assert_eq!(projects.len(), 1, "{listed}");
            assert_eq!(projects[0]["name"], "alpha");
            assert_eq!(projects[0]["served"], false);
        } else {
            assert!(projects.is_empty(), "{listed}");
            assert_eq!(std::fs::read_dir(&fixture.root).unwrap().count(), 0);
        }
    }
}

#[tokio::test]
#[serial_test::serial]
#[serial_test::serial(config_ledger)]
async fn attaching_runtime_preserves_an_explicit_programmatic_project_selector() {
    let _role = RoleGuard::set(false);
    let fixture = Fixture::new();
    let runtime = KhiveRuntime::new(fixture.runtime_config()).unwrap();
    super::super::prepare_projects_for_server(&fixture.config(false), &runtime)
        .await
        .unwrap();
    let explicit = Arc::new(ProjectServing::default());
    let server = KhiveMcpServer::new(runtime.clone())
        .unwrap()
        .with_projects(explicit)
        .with_runtime(runtime);
    let answer = request(&server, r#"list(kind="project", project="alpha")"#).await;
    assert_eq!(answer["ok"], false, "{answer}");
    assert!(
        answer
            .to_string()
            .contains("caller does not hold the maintainer role"),
        "{answer}"
    );
}

struct ProjectClient;
impl ClientHandler for ProjectClient {
    fn get_info(&self) -> ClientConfig {
        ClientConfig::default()
    }
}

#[tokio::test]
#[serial_test::serial]
#[serial_test::serial(config_ledger)]
async fn direct_rmcp_transport_refuses_unprepared_projects_and_serves_prepared_projects() {
    if crate::test_isolation::rerun_with_private_home() {
        return;
    }
    // Keep the real MCP request path, but route it to this fixture's stores.
    // The private child also prevents configuration or daemon state under the real HOME.
    std::env::set_var("KHIVE_NO_DAEMON", "1");
    let _role = RoleGuard::set(false);
    for prepared in [false, true] {
        let fixture = Fixture::new();
        let config = fixture.config(false);
        let server = if prepared {
            fixture.build(config).await
        } else {
            let runtime = KhiveRuntime::new(fixture.runtime_config()).unwrap();
            KhiveMcpServer::new_with_mounts_and_config(runtime, Some(&config))
                .await
                .unwrap()
        };
        let (server_io, client_io) = tokio::io::duplex(65536);
        let server_side = async {
            let service = server
                .serve(server_io)
                .await
                .map_err(|error| error.to_string())?;
            service.waiting().await.map_err(|error| error.to_string())?;
            Ok::<(), String>(())
        };
        let client_side = async {
            let client = ProjectClient.serve(client_io).await.map_err(|error| {
                if !prepared {
                    let rmcp::service::ClientInitializeError::JsonRpcError(rpc_error) = &error
                    else {
                        panic!("unprepared server must return a structured refusal: {error}");
                    };
                    let data = rpc_error
                        .data
                        .as_ref()
                        .expect("project admission error data");
                    assert_eq!(data["kind"], "unavailable");
                    assert_eq!(data["message"], rpc_error.message.as_ref());
                    assert_eq!(data["details"]["class"], "tool_error");
                    assert_eq!(data["details"]["reason"], "projects_not_prepared");
                    assert_eq!(data["domain_disposition"], "not_committed");
                }
                error.to_string()
            })?;
            let result = client.call_tool(
                rmcp::model::CallToolRequestParams::new("request").with_arguments(
                    json!({"ops": "projects.list()", "presentation": "verbose", "format": "json"})
                        .as_object().unwrap().clone(),
                ),
            ).await.map_err(|error| error.to_string());
            client.cancel().await.map_err(|error| error.to_string())?;
            result
        };
        let (served, reply) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            tokio::join!(server_side, client_side)
        })
        .await
        .expect("in-memory MCP handshake and request must finish");
        if prepared {
            served.unwrap();
            let reply = serde_json::to_value(reply.unwrap()).unwrap();
            let text = reply["content"][0]["text"].as_str().unwrap();
            let envelope: Value = serde_json::from_str(text).unwrap();
            assert_eq!(envelope["results"][0]["ok"], true, "{envelope}");
            assert_eq!(
                envelope["results"][0]["result"]["projects"][0]["name"],
                "alpha"
            );
            assert_eq!(
                envelope["results"][0]["result"]["projects"][0]["served"],
                true
            );
        } else {
            let error = reply.expect_err("configured but unprepared MCP handshake must refuse");
            assert!(
                error.contains("projects are configured but project serving was not prepared"),
                "{error}"
            );
            assert!(
                served.is_err(),
                "the server must not enter ordinary serving"
            );
            assert!(!fixture.root.join("alpha.db").exists());
        }
    }
}
