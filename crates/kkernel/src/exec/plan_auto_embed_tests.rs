use super::*;
use clap::Parser;
use khive_mcp::serve::{resolve_serving_runtime_config, RuntimeConfigInputs};
use khive_mcp::server::compute_config_id;
use khive_runtime::daemon::{read_frame, socket_path, write_frame, PROTOCOL_VERSION};
use khive_runtime::{KhiveConfig, Namespace};
use serde_json::json;
use tokio::net::UnixListener;

#[tokio::test(flavor = "current_thread")]
async fn actual_plan_matches_the_serving_daemon_with_automatic_embedding_disabled() {
    if crate::test_process::run_in_child() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("selected.toml");
    std::fs::write(&path, "[runtime]\npacks=['kg']\n[embed]\nauto_embed=false\n[[engines]]\nname='unregistered-peer'\n").unwrap();
    let args = ExecArgs::parse_from([
        "exec",
        "--plan",
        "create(",
        "--db",
        ":memory:",
        "--config",
        path.to_str().unwrap(),
    ]);
    let config = resolve_serving_runtime_config(RuntimeConfigInputs {
        db: Some(":memory:"),
        config: Some(&path),
        namespace: Namespace::local(),
        namespace_explicit: false,
        actor_explicit: false,
        no_embed: false,
        packs: None,
        brain_profile: None,
    })
    .unwrap();
    let declared = KhiveConfig::load(Some(&path)).unwrap().unwrap();
    let expected_id = compute_config_id(&config, Some(&declared));
    let listener = UnixListener::bind(socket_path()).unwrap();
    let expected_reply = json!({"parsed":false,"errors":["unfinished call"]});
    let returned = expected_reply.clone();
    let expected_frame_id = expected_id.clone();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let frame: Value = serde_json::from_slice(&read_frame(&mut stream).await.unwrap()).unwrap();
        let reply = json!({
            "ok":true, "result":returned.to_string(), "error":null,
            "namespace_mismatch":false, "config_mismatch":false,
            "served_config_id":expected_id, "version_mismatch":false,
            "daemon_protocol_version":PROTOCOL_VERSION,
        });
        write_frame(&mut stream, &serde_json::to_vec(&reply).unwrap())
            .await
            .unwrap();
        frame
    });
    let actual = tokio::time::timeout(std::time::Duration::from_secs(5), run(&args))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(actual, expected_reply);
    let frame = server.await.unwrap();
    assert_eq!(frame["config_id"], expected_frame_id);
    assert_eq!(frame["plan"], true);
    assert_eq!(frame["ops"], "create(");
    assert_eq!(frame["namespace"], "");
}
