use clap::Parser;
use khive_runtime::Namespace;

use super::{build_server, build_server_with_explicit_namespace, prepare_server_boot, Args};

fn parse_bridge_args(config: &std::path::Path, db: &str, extra: &[&str]) -> Args {
    let mut argv = vec![
        "mcp",
        "--db",
        db,
        "--config",
        config.to_str().unwrap(),
        "--actor",
        "bridge-startup-test",
        "--no-embed",
        "--pack",
        "kg",
    ];
    argv.extend_from_slice(extra);
    Args::try_parse_from(argv).unwrap()
}

#[tokio::test]
async fn bridge_read_only_reaches_server_without_changing_daemon_identity() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("khive.toml");
    std::fs::write(&config, "[mcp]\nread_only = false\n").unwrap();
    let ordinary = parse_bridge_args(&config, ":memory:", &[]);
    let flagged = parse_bridge_args(&config, ":memory:", &["--read-only"]);
    let (ordinary, _) = build_server(&ordinary).await.unwrap();
    let (flagged, _) = build_server(&flagged).await.unwrap();
    assert!(!ordinary.bridge_read_only);
    assert!(flagged.bridge_read_only);

    std::fs::write(&config, "[mcp]\nread_only = true\n").unwrap();
    let args = parse_bridge_args(&config, ":memory:", &["--transport", "stdio"]);
    let (configured, _) = build_server(&args).await.unwrap();
    assert!(configured.bridge_read_only);
    for restricted in [&flagged, &configured] {
        assert_eq!(restricted.config_id(), ordinary.config_id());
        assert_eq!(restricted.actor_id(), ordinary.actor_id());
        assert!(!restricted.default_runtime_is_read_only());
        #[cfg(unix)]
        assert_eq!(
            restricted.daemon_spawn_overrides(),
            ordinary.daemon_spawn_overrides()
        );
    }

    let (one_shot, _) =
        build_server_with_explicit_namespace(&args, Namespace::local(), false, false)
            .await
            .unwrap();
    assert!(!one_shot.bridge_read_only);

    let daemon = parse_bridge_args(&config, ":memory:", &["--daemon"]);
    let prepared = prepare_server_boot(&daemon, Namespace::local(), false, false).unwrap();
    assert!(prepared.khive_cfg.mcp.read_only);
    assert!(!prepared.bridge_read_only);
}

#[tokio::test]
async fn non_stdio_read_only_refuses_before_opening_stores() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("khive.toml");
    let root = dir.path().join("unopened");
    let db = root.join("khive.db");
    for (setting, extra, expected) in [
        (
            false,
            &["--transport", "http", "--read-only"][..],
            "--read-only requires the stdio transport",
        ),
        (
            true,
            &["--transport", "http"][..],
            "[mcp].read_only requires the stdio transport",
        ),
    ] {
        std::fs::write(&config, format!("[mcp]\nread_only = {setting}\n")).unwrap();
        let args = parse_bridge_args(&config, db.to_str().unwrap(), extra);
        let error = build_server(&args)
            .await
            .err()
            .expect("non-stdio mode refused");
        assert_eq!(error.to_string(), expected);
        assert!(!root.exists());
    }

    let stdio = parse_bridge_args(&config, ":memory:", &[]);
    let (server, _) = build_server(&stdio).await.unwrap();
    assert!(server.bridge_read_only);
    let non_stdio = parse_bridge_args(&config, ":memory:", &["--transport", "http"]);
    let error = crate::serve::serve_server(
        server,
        &non_stdio,
        &crate::transport::TransportRegistry::with_builtins(),
        None,
        None,
    )
    .await
    .expect_err("prebuilt read-only server must refuse a non-stdio transport");
    assert_eq!(
        error.to_string(),
        "[mcp].read_only requires the stdio transport"
    );
}
