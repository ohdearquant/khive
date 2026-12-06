use super::*;
use clap::Parser;
use khive_mcp::serve::{
    resolve_runtime_config, resolve_serving_runtime_config, RuntimeConfigInputs,
};
use khive_mcp::server::compute_config_id;
use khive_runtime::daemon::{read_frame, socket_path, write_frame, PROTOCOL_VERSION};
use khive_runtime::{KhiveConfig, Namespace};
use serde_json::{json, Value};
use tokio::net::UnixListener;

#[tokio::test(flavor = "current_thread")]
async fn actual_apply_frame_matches_serving_with_automatic_embedding_disabled() {
    if crate::test_process::run_in_child() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("selected.toml");
    std::fs::write(
        &path,
        "[runtime]\npacks=['kg']\n[embed]\nauto_embed=false\n[[engines]]\nname='unregistered-peer'\n",
    )
    .unwrap();
    let args = ApplyArgs::parse_from([
        "apply",
        "delta.ndjson",
        "--rules",
        "rules.toml",
        "--db",
        ":memory:",
        "--config",
        path.to_str().unwrap(),
    ]);
    let inputs = || RuntimeConfigInputs {
        db: Some(":memory:"),
        config: Some(&path),
        namespace: Namespace::local(),
        namespace_explicit: true,
        actor_explicit: false,
        no_embed: false,
        packs: None,
        brain_profile: None,
    };
    let serving = resolve_serving_runtime_config(inputs()).unwrap();
    let configured = resolve_runtime_config(inputs()).unwrap();
    let declared = KhiveConfig::load(Some(&path)).unwrap().unwrap();
    let expected_id = compute_config_id(&serving, Some(&declared));
    assert_ne!(
        expected_id,
        compute_config_id(&configured, Some(&declared)),
        "reverting apply to the non-serving resolver must change its wire identity"
    );
    let listener = UnixListener::bind(socket_path()).unwrap();
    let served_id = expected_id.clone();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let frame: Value = serde_json::from_slice(&read_frame(&mut stream).await.unwrap()).unwrap();
        let reply = json!({
            "ok":true, "result":"apply fixture response", "error":null,
            "namespace_mismatch":false, "config_mismatch":false,
            "served_config_id":served_id, "version_mismatch":false,
            "daemon_protocol_version":PROTOCOL_VERSION,
        });
        write_frame(&mut stream, &serde_json::to_vec(&reply).unwrap())
            .await
            .unwrap();
        frame
    });
    let delta = "exact synthetic delta\n";
    let response = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        submit_delta(&args, delta),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(response, "apply fixture response");
    let frame = server.await.unwrap();
    assert_eq!(frame["config_id"], expected_id);
    assert_eq!(frame["namespace"], serving.default_namespace.as_str());
    assert_eq!(frame["presentation"], "verbose");
    assert_eq!(frame["format"], "json");
    let ops: Value = serde_json::from_str(frame["ops"].as_str().unwrap()).unwrap();
    assert_eq!(
        ops,
        json!([{"tool":"apply_changeset","args":{"delta":delta}}])
    );
}
