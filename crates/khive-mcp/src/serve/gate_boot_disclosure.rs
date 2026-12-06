use std::collections::BTreeSet;
use std::path::Path;

use khive_runtime::KhiveConfig;

#[cfg(test)]
#[path = "gate_boot_disclosure_tests.rs"]
mod tests;

/// Load the selected configuration and disclose aggregate startup policy facts.
pub(super) fn load(
    config_path: Option<&Path>,
    db_path: Option<&Path>,
    config_discovered: bool,
) -> anyhow::Result<Option<KhiveConfig>> {
    match load_selected(config_path, db_path, config_discovered)? {
        Some((config, source)) => {
            emit(Some(&config), Some(&source));
            Ok(Some(config))
        }
        None => {
            emit(None, None);
            Ok(None)
        }
    }
}

/// Load a fixed forwarded path without upgrading its discovery origin.
pub(super) fn load_selected(
    config_path: Option<&Path>,
    db_path: Option<&Path>,
    config_discovered: bool,
) -> anyhow::Result<Option<(KhiveConfig, std::path::PathBuf)>> {
    let loaded = if config_discovered {
        let path = config_path.ok_or_else(|| anyhow::anyhow!("missing discovered config path"))?;
        KhiveConfig::load_discovered_with_source(path)
    } else {
        KhiveConfig::load_with_home_fallback_and_source(config_path, db_path)
    };
    loaded.map_err(|e| anyhow::anyhow!("config error: {e}"))
}

fn emit(config: Option<&KhiveConfig>, source: Option<&Path>) {
    let gate = config.and_then(|config| config.gate.as_ref());
    let public_write_rule_count =
        config.map_or(0, |config| config.git_write.public_write_rules.len());
    let attributed_count = gate.map_or(0, |gate| {
        gate.granted_actors.iter().collect::<BTreeSet<_>>().len()
    });
    let grant_unattributed = gate.is_some_and(|gate| gate.grant_unattributed);
    let principal_count = attributed_count + usize::from(grant_unattributed);
    tracing::info!(
        target: "khive.boot",
        config_source = ?source,
        roster_configured = gate.is_some(),
        configured_attributed_principal_count = attributed_count,
        grant_unattributed,
        configured_principal_count = principal_count,
        public_write_rule_count,
        "gate configuration selection resolved"
    );
}
