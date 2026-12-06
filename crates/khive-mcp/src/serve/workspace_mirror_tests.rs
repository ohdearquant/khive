use std::collections::HashMap;
use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use clap::Parser;
use khive_runtime::{KhiveRuntime, Namespace, RuntimeConfig, VerbRegistry, VerbRegistryBuilder};
use serde_json::{json, Value};

use super::*;

const MIRROR_NAMESPACE: &str = "workspace-fixture";
const WAIT: Duration = Duration::from_secs(45);

struct Fixture {
    _directory: tempfile::TempDir,
    root: PathBuf,
    source: PathBuf,
    socket: PathBuf,
    pid: PathBuf,
    runtime: KhiveRuntime,
    registry: VerbRegistry,
    server: KhiveMcpServer,
}

impl Fixture {
    fn new(configured: bool) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let source = root.join(".khive/reports/mirror.md");
        std::fs::create_dir_all(source.parent().unwrap()).unwrap();
        std::fs::write(&source, "first workspace version").unwrap();
        for name in [
            "KHIVE_MIRROR_WORKSPACE_ROOT",
            "KHIVE_MIRROR_WORKSPACE_NAMESPACE",
            "KHIVE_MIRROR_WORKSPACE_INCLUDE",
            "KHIVE_MIRROR_WORKSPACE_EXCLUDE",
            "KHIVE_MIRROR_WORKSPACE_MAX_FILE_BYTES",
            "KHIVE_PROCESS_REF",
            "KHIVE_SUPERVISOR_MARKER",
            "KHIVE_NO_DAEMON",
        ] {
            std::env::remove_var(name);
        }
        if configured {
            std::env::set_var("KHIVE_MIRROR_WORKSPACE_ROOT", &root);
            std::env::set_var("KHIVE_MIRROR_WORKSPACE_NAMESPACE", MIRROR_NAMESPACE);
        }
        for name in [
            "KHIVE_MIRROR_ENABLED",
            "KHIVE_MIRROR_CODEX_ENABLED",
            "KHIVE_MIRROR_CHATGPT_ENABLED",
            "KHIVE_MIRROR_CLAUDE_AI_ENABLED",
        ] {
            std::env::set_var(name, "0");
        }
        std::env::set_var("KHIVE_MIRROR_WORKSPACE_POLL_SECS", "1");
        let socket = root.join("khived.sock");
        let pid = root.join("khived.pid");
        std::env::set_var("KHIVE_SOCKET", &socket);
        std::env::set_var("KHIVE_PID", &pid);
        std::env::set_var("KHIVE_LOCK", root.join("daemon.lock"));
        std::env::set_var("KHIVE_RECOVERER_LOCK", root.join("recoverer.lock"));
        let backend = Arc::new(khive_runtime::StorageBackend::memory().unwrap());
        backend.prepare_core_schema().unwrap();
        let runtime = KhiveRuntime::from_backend(
            backend,
            RuntimeConfig {
                db_path: None,
                actor_id: Some("workspace-host".into()),
                events_split: None,
                ..RuntimeConfig::no_embeddings()
            },
        );
        let mut builder = VerbRegistryBuilder::new();
        builder.register(khive_pack_kg::KgPack::new(runtime.clone()));
        builder.register(khive_pack_gtd::GtdPack::new(runtime.clone()));
        builder.register(khive_pack_git::GitPack::new(runtime.clone()));
        builder.register(khive_pack_session::SessionPack::new(runtime.clone()));
        builder.register(khive_pack_workspace::WorkspacePack::new(runtime.clone()));
        builder.with_actor_id(Some("workspace-host".into()));
        builder.with_default_namespace("local");
        let registry = builder.build().unwrap();
        registry
            .apply_schema_plans_with_map(&HashMap::new(), runtime.backend())
            .unwrap();
        runtime.install_edge_rules(registry.all_edge_rules());
        let server = KhiveMcpServer::from_registry(registry.clone()).with_runtime(runtime.clone());
        Self {
            _directory: directory,
            root,
            source,
            socket,
            pid,
            runtime,
            registry,
            server,
        }
    }

    fn retain_historical_source_versions(&self) {
        private_git(&self.root, &["init", "--quiet", "--template="]);
        for (body, message) in [
            ("older workspace version one", "older-one"),
            ("older workspace version two", "older-two"),
        ] {
            std::fs::write(&self.source, body).unwrap();
            private_git(&self.root, &["add", "--", ".khive/reports/mirror.md"]);
            private_git(&self.root, &["commit", "--quiet", "-m", message]);
        }
        assert_eq!(
            private_git(&self.root, &["rev-list", "--count", "HEAD"]),
            "2\n"
        );
        assert_eq!(
            private_git(&self.root, &["show", "HEAD:.khive/reports/mirror.md"]),
            "older workspace version two"
        );
        std::fs::write(&self.source, "first workspace version").unwrap();
    }

    fn host(&self) -> Arc<khive_pack_workspace::WorkspaceMirrorHost> {
        self.registry.pack_host_state("workspace").unwrap()
    }

    async fn documents(&self, namespace: &str) -> Vec<Value> {
        let token = self
            .runtime
            .authorize(Namespace::parse(namespace).unwrap())
            .unwrap();
        self.runtime
            .entities(&token)
            .unwrap()
            .query_entities(
                namespace,
                khive_storage::EntityFilter {
                    kinds: vec!["document".into()],
                    ..Default::default()
                },
                khive_storage::types::PageRequest {
                    offset: 0,
                    limit: 20,
                },
            )
            .await
            .unwrap()
            .items
            .into_iter()
            .map(|entity| serde_json::to_value(entity).unwrap())
            .collect()
    }

    async fn wait_for_documents(&self, expected: usize) -> Vec<Value> {
        tokio::time::timeout(WAIT, async {
            loop {
                let documents = self.documents(MIRROR_NAMESPACE).await;
                assert!(
                    documents.len() <= expected,
                    "unexpected mirror versions: {documents:?}"
                );
                if documents.len() == expected {
                    break documents;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("configured production startup must mirror the source")
    }

    async fn supersedes(&self) -> Vec<Value> {
        let token = self
            .runtime
            .authorize(Namespace::parse(MIRROR_NAMESPACE).unwrap())
            .unwrap();
        self.runtime
            .graph(&token)
            .unwrap()
            .query_edges_in_namespaces(
                &[MIRROR_NAMESPACE.to_owned()],
                khive_storage::types::EdgeFilter {
                    ids: vec![],
                    source_ids: vec![],
                    target_ids: vec![],
                    relations: vec![khive_types::EdgeRelation::Supersedes],
                    min_weight: None,
                    max_weight: None,
                    created_at: None,
                },
                vec![],
                khive_storage::types::PageRequest {
                    offset: 0,
                    limit: 20,
                },
            )
            .await
            .unwrap()
            .items
            .into_iter()
            .map(|edge| serde_json::to_value(edge).unwrap())
            .collect()
    }

    async fn launch(&self, persistent: bool) -> tokio::task::JoinHandle<anyhow::Result<()>> {
        let mode = if persistent { "persistent" } else { "demand" };
        let args = Args::parse_from([
            "khive",
            "--daemon",
            "--lifetime",
            mode,
            "--idle-timeout-secs",
            "600",
        ]);
        let prepared = prepare_host_background_tasks_with_registrations(
            &args,
            &self.server,
            &ServeRegistrations::default(),
        )
        .await
        .unwrap();
        assert_eq!(prepared.persistent, persistent);
        let options = args.daemon_options();
        let server = self.server.clone();
        let socket = self.socket.clone();
        let pid = self.pid.clone();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let boot_guard = Some(khive_runtime::daemon::acquire_daemon_boot_guard().unwrap());
        let task = tokio::spawn(
            khive_runtime::daemon::run_daemon_with_options_and_boot_guard_and_start(
                server,
                boot_guard,
                options,
                move |server| {
                    assert!(std::fs::metadata(&socket).unwrap().file_type().is_socket());
                    assert_eq!(
                        std::fs::read_to_string(&pid).unwrap(),
                        std::process::id().to_string()
                    );
                    let report = start_host_background_tasks(&args, server, None, prepared);
                    started_tx.send(()).unwrap();
                    report
                },
            ),
        );
        tokio::time::timeout(WAIT, started_rx)
            .await
            .unwrap()
            .unwrap();
        assert_socket_serves(&self.socket, self.server.config_id()).await;
        task
    }

    async fn stop(&self, task: tokio::task::JoinHandle<anyhow::Result<()>>) {
        // SAFETY: this exact-test child signals only itself after installing a SIGTERM handler.
        assert_eq!(
            unsafe { libc::kill(std::process::id() as i32, libc::SIGTERM) },
            0
        );
        tokio::time::timeout(WAIT, task)
            .await
            .expect("daemon must drain")
            .unwrap()
            .unwrap();
        assert!(khive_runtime::daemon_shutdown_token().is_cancelled());
        assert!(!khive_runtime::daemon::background_task_names()
            .iter()
            .any(|name| name == "workspace_mirror"));
        assert!(!self.socket.exists());
        assert!(!self.pid.exists());
    }
}

fn private_git(root: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").expect("Git fixture PATH"))
        .env("HOME", root)
        .env("XDG_CONFIG_HOME", root)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .current_dir(root)
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "user.name=Workspace Fixture",
            "-c",
            "user.email=workspace-fixture@example.invalid",
        ])
        .args(args)
        .output()
        .expect("run private Git fixture");
    assert!(output.status.success(), "private git {args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap()
}

async fn assert_socket_serves(socket: &Path, config_id: &str) {
    use khive_runtime::daemon::{
        read_frame, write_frame, DaemonRequestFrame, DaemonResponseFrame, PROTOCOL_VERSION,
    };
    let mut stream = tokio::net::UnixStream::connect(socket).await.unwrap();
    let request = DaemonRequestFrame {
        ops: "stats()".into(),
        namespace: "local".into(),
        config_id: config_id.into(),
        protocol_version: PROTOCOL_VERSION,
        from_wire: false,
        ..Default::default()
    };
    write_frame(&mut stream, &serde_json::to_vec(&request).unwrap())
        .await
        .unwrap();
    let response = tokio::time::timeout(WAIT, read_frame(&mut stream))
        .await
        .unwrap()
        .unwrap();
    let response: DaemonResponseFrame = serde_json::from_slice(&response).unwrap();
    assert!(
        response.ok,
        "real serving registry must answer: {response:?}"
    );
}

#[tokio::test]
async fn persistent_daemon_mirrors_after_bind_and_stops_with_tracked_drain() {
    if crate::test_isolation::rerun_with_private_home() {
        return;
    }
    let _signal =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).unwrap();
    let fixture = Fixture::new(true);
    fixture.retain_historical_source_versions();
    fixture.server.warm_all().await;
    assert!(
        fixture.documents(MIRROR_NAMESPACE).await.is_empty(),
        "warm alone cannot authorize the writer"
    );
    let daemon = fixture.launch(true).await;
    let first = fixture.wait_for_documents(1).await;
    assert_eq!(first[0]["description"], "first workspace version");
    assert_eq!(first[0]["namespace"], MIRROR_NAMESPACE);
    assert!(fixture.documents("local").await.is_empty());
    assert!(khive_runtime::daemon::background_task_names()
        .iter()
        .any(|name| name == "workspace_mirror"));
    assert!(
        fixture.host().prepare().unwrap().is_none(),
        "startup claims the registered host exactly once"
    );
    fixture.server.warm_all().await;
    fixture.server.start_workspace_mirror();
    assert!(fixture.host().prepare().unwrap().is_none());
    fixture
        .registry
        .dispatch(
            "update",
            json!({"id": first[0]["id"], "description":"graph-only edit", "namespace": MIRROR_NAMESPACE}),
        )
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(&fixture.source).unwrap(),
        "first workspace version"
    );
    std::fs::write(&fixture.source, "second workspace version").unwrap();
    let second = fixture.wait_for_documents(2).await;
    assert_eq!(
        second
            .iter()
            .filter(|doc| doc["description"] == "second workspace version")
            .count(),
        1
    );
    assert_eq!(fixture.supersedes().await.len(), 1);
    assert!(fixture.documents("local").await.is_empty());
    assert_eq!(
        std::fs::read_to_string(&fixture.source).unwrap(),
        "second workspace version"
    );
    assert!(fixture.root.is_dir());
    fixture.stop(daemon).await;
    assert_eq!(fixture.documents(MIRROR_NAMESPACE).await.len(), 2);
}

#[tokio::test]
async fn unconfigured_persistent_daemon_keeps_the_mirror_disabled() {
    if crate::test_isolation::rerun_with_private_home() {
        return;
    }
    let _signal =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).unwrap();
    let fixture = Fixture::new(false);
    let daemon = fixture.launch(true).await;
    fixture.server.warm_all().await;
    assert!(fixture.host().prepare().unwrap().is_none());
    assert!(!khive_runtime::daemon::background_task_names()
        .iter()
        .any(|name| name == "workspace_mirror"));
    fixture.stop(daemon).await;
    assert!(fixture.documents(MIRROR_NAMESPACE).await.is_empty());
    assert!(fixture.documents("local").await.is_empty());
    assert_eq!(
        std::fs::read_to_string(&fixture.source).unwrap(),
        "first workspace version"
    );
}

#[tokio::test]
async fn configured_foreground_and_demand_hosts_do_not_claim_the_mirror() {
    if crate::test_isolation::rerun_with_private_home() {
        return;
    }
    let _signal =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).unwrap();
    let fixture = Fixture::new(true);
    let args = Args::parse_from(["khive"]);
    let prepared = prepare_host_background_tasks_with_registrations(
        &args,
        &fixture.server,
        &ServeRegistrations::default(),
    )
    .await
    .unwrap();
    start_host_background_tasks(&args, &fixture.server, None, prepared);
    fixture.server.warm_all().await;
    assert!(fixture.documents(MIRROR_NAMESPACE).await.is_empty());
    let daemon = fixture.launch(false).await;
    fixture.server.warm_all().await;
    assert!(
        fixture.host().prepare().unwrap().is_some(),
        "neither host role may consume the configured service"
    );
    assert!(!khive_runtime::daemon::background_task_names()
        .iter()
        .any(|name| name == "workspace_mirror"));
    fixture.stop(daemon).await;
    assert!(fixture.documents(MIRROR_NAMESPACE).await.is_empty());
    assert!(fixture.documents("local").await.is_empty());
}
