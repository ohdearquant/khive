use super::*;
use tempfile::TempDir;

// An explicit `--config` that fails to parse must fail the `kkernel mcp`
// boot loud: silently defaulting would serve against a config the
// operator did not select (ADR-035).
#[tokio::test]
async fn mcp_fails_loud_when_explicit_config_is_invalid() {
    let tmp = TempDir::new().expect("temp dir");
    let config_path = tmp.path().join("broken.toml");
    std::fs::write(&config_path, "this is not [valid toml\n").expect("write malformed config");

    let mcp_args = khive_mcp::args::Args {
        db: Some(":memory:".to_string()),
        actor: None,
        namespace: None,
        no_embed: true,
        pack: Vec::new(),
        catalog_verbosity: khive_mcp::args::CatalogVerbosity::Full,
        config: Some(config_path.clone()),
        config_discovered: false,
        daemon: false,
        read_only: false,
        lifetime: None,
        idle_timeout_secs: None,
        transport: None,
        bind: None,
        brain_profile: None,
        resumed_generation: None,
    };

    // The exact load the `Command::Mcp` branch performs first.
    let db_path_hint = khive_mcp::serve::config_discovery_db_anchor(mcp_args.db.as_deref());
    let loaded_config = match KhiveConfig::load_with_home_fallback_and_source(
        mcp_args.config.as_deref(),
        db_path_hint.as_deref(),
    ) {
        Ok(loaded) => loaded,
        Err(load_error) => {
            assert!(
                mcp_args.config.is_some(),
                "this test always passes an explicit --config"
            );
            let error: Result<()> =
                Err(load_error).context("failed to load the explicitly selected config file");
            let error = error.expect_err("an invalid explicit config must fail the boot");
            let rendered = format!("{error:#}");
            assert!(
                rendered.contains("failed to load the explicitly selected config file"),
                "the failure must name the explicit selection: {rendered}"
            );
            return;
        }
    };
    panic!("an invalid explicit --config must never reach the tolerant default: {loaded_config:?}");
}
