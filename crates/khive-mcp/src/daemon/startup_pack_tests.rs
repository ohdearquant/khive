//! Startup admission through the real daemon receiver and bounded Unix framing.

use std::ffi::OsString;
use std::future::Future;
use std::sync::atomic::Ordering;
use std::time::Duration;

use khive_pack_kg::KgPack;
use khive_runtime::daemon::{
    first_config_mismatch_field, read_frame, write_frame, DaemonRequestFrame, PROTOCOL_VERSION,
};
use khive_runtime::{KhiveRuntime, RuntimeConfig, VerbRegistryBuilder};
use serde_json::json;
use serial_test::serial;
use tokio::net::UnixListener;

use super::test_harness::{
    clear_daemon_env, connect_when_ready, reset_counters, HarnessDispatch, InProcessDaemonHandle,
    InProcessDaemonLauncher, KILL_COUNT, SIGTERM_COUNT, SPAWN_COUNT,
};
use super::{config_mismatch_remedy, ensure_stdio_pack_compatibility, DaemonLauncher};
use crate::server::{compute_config_id, KhiveMcpServer};

async fn bounded<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(15), future)
        .await
        .expect("startup fixture must finish within its watchdog")
}

struct Rendezvous {
    dir: tempfile::TempDir,
    previous_strict: Option<OsString>,
}

impl Rendezvous {
    fn new() -> Self {
        clear_daemon_env();
        reset_counters();
        let previous_strict = std::env::var_os("KHIVE_DAEMON_STRICT");
        std::env::set_var("KHIVE_DAEMON_STRICT", "1");
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("KHIVE_SOCKET", dir.path().join("s"));
        std::env::set_var("KHIVE_PID", dir.path().join("p"));
        std::env::set_var("KHIVE_LOCK", dir.path().join("l"));
        std::env::set_var("KHIVE_RECOVERER_LOCK", dir.path().join("r"));
        Self {
            dir,
            previous_strict,
        }
    }

    fn config(&self) -> RuntimeConfig {
        RuntimeConfig {
            db_path: Some(self.dir.path().join("client.db")),
            packs: vec!["kg".into()],
            ..RuntimeConfig::no_embeddings()
        }
    }

    async fn daemon(&self, config_id: &str) -> (HarnessDispatch, InProcessDaemonHandle) {
        let dispatch = HarnessDispatch::new("local", config_id);
        let launcher = InProcessDaemonLauncher::new(dispatch.clone());
        let handle = launcher.launch().expect("real in-process daemon");
        drop(bounded(connect_when_ready(&self.dir.path().join("s"))).await);
        assert_eq!(launcher.launched_count(), 1);
        assert!(!handle.is_finished());
        (dispatch, handle)
    }
}

impl Drop for Rendezvous {
    fn drop(&mut self) {
        clear_daemon_env();
        match self.previous_strict.take() {
            Some(value) => std::env::set_var("KHIVE_DAEMON_STRICT", value),
            None => std::env::remove_var("KHIVE_DAEMON_STRICT"),
        }
        reset_counters();
    }
}

fn assert_no_process_actions() {
    assert_eq!(SPAWN_COUNT.load(Ordering::SeqCst), 0);
    assert_eq!(KILL_COUNT.load(Ordering::SeqCst), 0);
    assert_eq!(SIGTERM_COUNT.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial]
#[serial_test::serial(config_ledger)]
async fn strict_pack_mismatch_refuses_before_stdio_serving() {
    if crate::test_isolation::rerun_with_private_home() {
        return;
    }
    let rendezvous = Rendezvous::new();
    let config = rendezvous.config();
    let client_id = compute_config_id(&config, None);
    let mut daemon_config = config.clone();
    daemon_config.packs.push("gtd".into());
    let daemon_id = compute_config_id(&daemon_config, None);
    assert_eq!(
        first_config_mismatch_field(&client_id, Some(&daemon_id)),
        "packs"
    );
    let runtime = KhiveRuntime::new(config.clone()).expect("isolated client database");
    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(runtime.clone()));
    let registry = builder.build().unwrap();
    runtime.install_edge_rules(registry.all_edge_rules());
    let server = KhiveMcpServer::from_registry_with_meta(registry, "local", &client_id);
    let (dispatch, handle) = rendezvous.daemon(&daemon_id).await;
    let pid_before = std::fs::read(rendezvous.dir.path().join("p")).unwrap();

    // This public entrypoint must return before constructing the stdio transport:
    // the fixture supplies no MCP initialize or tool request on stdin.
    let error = bounded(server.serve_stdio()).await.unwrap_err();
    let refusal = error
        .downcast_ref::<rmcp::ErrorData>()
        .expect("typed startup refusal");
    let message = refusal.message.as_ref();
    assert!(message.contains("reason=config_mismatch"), "{message}");
    assert!(message.contains("pack mismatch"), "{message}");
    assert!(message.contains("Use the daemon's pack set"), "{message}");
    assert!(
        message.contains("its own configuration and store"),
        "{message}"
    );
    assert!(message.ends_with(&config_mismatch_remedy(Some(std::process::id()))));
    assert!(!message.contains(&client_id));
    assert!(!message.contains(&daemon_id));
    assert_eq!(client_id, compute_config_id(&config, None));
    assert_eq!(daemon_id, compute_config_id(&daemon_config, None));
    assert_eq!(dispatch.dispatch_count(), 0);
    assert!(!handle.is_finished());
    assert!(rendezvous.dir.path().join("s").exists());
    assert_eq!(
        std::fs::read(rendezvous.dir.path().join("p")).unwrap(),
        pid_before
    );
    assert_no_process_actions();

    // A client with the daemon's exact fingerprint passes the same real probe.
    bounded(ensure_stdio_pack_compatibility(&daemon_id, "local"))
        .await
        .unwrap();
    assert_eq!(dispatch.dispatch_count(), 0);
    assert_no_process_actions();
    bounded(handle.stop()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial]
#[serial_test::serial(config_ledger)]
async fn rendezvous_default_is_strict_but_explicit_local_modes_remain_available() {
    if crate::test_isolation::rerun_with_private_home() {
        return;
    }
    let rendezvous = Rendezvous::new();
    let config = rendezvous.config();
    let client_id = compute_config_id(&config, None);
    let mut broader = config;
    broader.packs.push("gtd".into());
    let daemon_id = compute_config_id(&broader, None);
    let (dispatch, handle) = rendezvous.daemon(&daemon_id).await;
    std::env::remove_var("KHIVE_DAEMON_STRICT");
    let error = bounded(ensure_stdio_pack_compatibility(&client_id, "local"))
        .await
        .expect_err("an existing rendezvous defaults to strict");
    let data = error.data.unwrap();
    assert_eq!(data["reason"], "config_mismatch");
    assert_eq!(data["config_mismatch_field"], "packs");
    assert_eq!(data["domain_disposition"], "not_committed");
    assert_eq!(data["daemon_pid"], std::process::id());
    assert_eq!(data["message"], error.message.as_ref());

    std::env::set_var("KHIVE_DAEMON_STRICT", "0");
    bounded(ensure_stdio_pack_compatibility(&client_id, "local"))
        .await
        .unwrap();
    std::env::set_var("KHIVE_DAEMON_STRICT", "1");
    std::env::set_var("KHIVE_NO_DAEMON", "1");
    bounded(ensure_stdio_pack_compatibility(&client_id, "local"))
        .await
        .unwrap();
    assert_eq!(dispatch.dispatch_count(), 0);
    assert!(!handle.is_finished());
    assert_no_process_actions();
    bounded(handle.stop()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial]
#[serial_test::serial(config_ledger)]
async fn missing_daemon_and_other_config_mismatches_keep_request_time_policy() {
    if crate::test_isolation::rerun_with_private_home() {
        return;
    }
    let rendezvous = Rendezvous::new();
    let config = rendezvous.config();
    let client_id = compute_config_id(&config, None);
    bounded(ensure_stdio_pack_compatibility(&client_id, "local"))
        .await
        .unwrap();
    let mut other_store = config;
    other_store.db_path = Some(rendezvous.dir.path().join("other.db"));
    let daemon_id = compute_config_id(&other_store, None);
    assert_eq!(
        first_config_mismatch_field(&client_id, Some(&daemon_id)),
        "db"
    );
    let (dispatch, handle) = rendezvous.daemon(&daemon_id).await;
    bounded(ensure_stdio_pack_compatibility(&client_id, "local"))
        .await
        .unwrap();
    assert_eq!(dispatch.dispatch_count(), 0);
    assert!(!handle.is_finished());
    assert_no_process_actions();
    bounded(handle.stop()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial]
#[serial_test::serial(config_ledger)]
async fn probe_requires_explicit_valid_pack_evidence_and_bounds_an_unresponsive_peer() {
    if crate::test_isolation::rerun_with_private_home() {
        return;
    }
    let rendezvous = Rendezvous::new();
    let config = rendezvous.config();
    let client_id = compute_config_id(&config, None);
    let mut broader = config;
    broader.packs.push("gtd".into());
    let daemon_id = compute_config_id(&broader, None);
    for sequence in 0..6 {
        let path = rendezvous.dir.path().join(format!("peer{sequence}"));
        let listener = UnixListener::bind(&path).unwrap();
        std::env::set_var("KHIVE_SOCKET", path);
        let mut response = json!({
            "ok": false, "result": null, "error": null,
            "config_mismatch": true, "namespace_mismatch": false,
            "version_mismatch": false, "daemon_protocol_version": PROTOCOL_VERSION,
            "served_config_id": daemon_id,
            "error_detail": {"message": "peer-private-do-not-echo"}
        });
        match sequence {
            0 => response["config_mismatch"] = json!(false),
            1 => response["served_config_id"] = json!("unparseable-private-config"),
            2 => response["served_config_id"] = json!(client_id),
            3 => response["daemon_protocol_version"] = json!(PROTOCOL_VERSION + 1),
            4 => response["ok"] = json!(true),
            _ => {}
        }
        let exchange = async {
            let (mut stream, _) = listener.accept().await.unwrap();
            let bytes = read_frame(&mut stream).await.unwrap();
            let frame: DaemonRequestFrame = serde_json::from_slice(&bytes).unwrap();
            assert!(frame.probe_only);
            assert!(!frame.metrics_only && !frame.plan && !frame.from_wire);
            assert!(frame.ops.is_empty());
            assert!(frame.actor_id.is_none() && frame.request_id.is_none());
            assert_eq!(frame.config_id, client_id);
            assert_eq!(frame.protocol_version, PROTOCOL_VERSION);
            if sequence == 5 {
                // Keep a connected peer silent beyond the 500ms probe ceiling.
                tokio::time::sleep(Duration::from_secs(1)).await;
            } else {
                write_frame(&mut stream, &serde_json::to_vec(&response).unwrap())
                    .await
                    .unwrap();
            }
        };
        let admission = async {
            tokio::time::timeout(
                Duration::from_millis(900),
                ensure_stdio_pack_compatibility(&client_id, "local"),
            )
            .await
            .expect("startup probe must not wait for an unresponsive peer")
            .unwrap();
        };
        bounded(async { tokio::join!(exchange, admission) }).await;
        assert_no_process_actions();
    }
}
