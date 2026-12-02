//! Resolution the `kkernel db` subcommands share: the loaded khive config, the
//! runtime config schema administration opens with, and the backends a command
//! addresses.

use std::path::PathBuf;

use anyhow::{Context, Result};
use khive_runtime::{
    runtime_config_from_khive_config, BackendId, BackendKind, KhiveConfig, RuntimeConfig,
};

pub(super) struct DbCommandContext {
    pub(super) base_config: RuntimeConfig,
    pub(super) khive_config: KhiveConfig,
    pub(super) cli_db_override: Option<String>,
}

pub(super) fn resolve_db_command_context(
    db: Option<&str>,
    config: Option<&std::path::Path>,
) -> Result<DbCommandContext> {
    let discovery_anchor = khive_mcp::serve::config_discovery_db_anchor(db);
    let loaded =
        KhiveConfig::load_with_home_fallback_and_source(config, discovery_anchor.as_deref())
            .context("load database-command khive config")?;
    let config_source = loaded.as_ref().map(|(_, source)| source.as_path());
    let khive_config = loaded
        .as_ref()
        .map(|(config, _)| config.clone())
        .unwrap_or_default();
    khive_mcp::serve::reject_conflicting_db_override_with_source(
        db,
        &khive_config.backends,
        config_source,
    )?;

    let base_config = RuntimeConfig {
        db_path: khive_runtime::resolve_db_anchor(db),
        ..RuntimeConfig::default()
    };
    let mut base_config = runtime_config_from_khive_config(&khive_config, base_config);
    // Schema administration never needs to instantiate an embedding model or
    // register packs. Blob hydration remains configured because verified V20
    // moodboard evidence may be part of the cutover.
    base_config.disable_embedding_models();
    base_config.packs.clear();

    Ok(DbCommandContext {
        base_config,
        khive_config,
        cli_db_override: db.map(str::to_owned),
    })
}

/// The backends a database command addresses, in the shared topology planner's order,
/// each with its file path; `None` is an in-memory backend.
pub(super) fn db_command_targets(
    context: DbCommandContext,
    backend: Option<&str>,
) -> Result<Vec<(String, Option<PathBuf>)>> {
    let force_memory = context.cli_db_override.as_deref() == Some(":memory:");

    let mut targets = Vec::new();
    if context.khive_config.backends.is_empty() {
        khive_mcp::serve::configured_storage_check_targets(
            &context.khive_config,
            context.cli_db_override.as_deref(),
            backend,
        )?;
        targets.push((BackendId::MAIN.to_string(), context.base_config.db_path));
    } else {
        let planned_names = khive_mcp::serve::configured_storage_check_targets(
            &context.khive_config,
            context.cli_db_override.as_deref(),
            backend,
        )?;
        for backend_name in planned_names {
            let backend = context
                .khive_config
                .backends
                .iter()
                .find(|backend| backend.name == backend_name)
                .expect("the shared topology planner returned a configured backend");
            let path = if force_memory || backend.kind == BackendKind::Memory {
                None
            } else {
                Some(khive_runtime::expand_tilde(
                    backend.path.as_deref().ok_or_else(|| {
                        anyhow::anyhow!(
                            "backend {:?}: sqlite backend requires a `path` field",
                            backend.name
                        )
                    })?,
                ))
            };
            targets.push((backend.name.clone(), path));
        }
    }
    Ok(targets)
}
