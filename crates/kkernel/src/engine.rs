//! `kkernel engine` — embedding model lifecycle management.
//!
//! Shipped:
//! - `kkernel engine list`   — show all engines and their model history
//! - `kkernel engine status` — per-engine active model and migration state
//! - `kkernel engine retire` — remove engines the configuration no longer lists
//!
//! Deferred (returns `NotImplemented`, tracked in #2873):
//! - `kkernel engine migrate`     — model migration (EmbedMigrationWorker)
//! - `kkernel engine drift-check` — one-shot drift detection (lattice_transport)
//!
//! These commands are operator-only. No MCP verbs are exposed.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use clap::Subcommand;
use serde::Serialize;

use khive_db::engine_retire::{self, RegisteredEngine};
use khive_mcp::serve::{resolve_runtime_config, RuntimeConfigInputs};
use khive_runtime::{KhiveRuntime, Namespace, RuntimeConfig};

// ── Subcommand tree ────────────────────────────────────────────────────────────

/// Subcommands for `kkernel engine` — embedding model lifecycle management.
#[derive(Subcommand, Debug)]
pub enum EngineCommand {
    /// List all engines and their model history.
    List(EngineListArgs),

    /// Show per-engine active model and migration status.
    Status(EngineStatusArgs),

    /// Manage embedding model migrations for an engine.
    Migrate(EngineMigrateArgs),

    /// Run a one-shot drift detection for an engine.
    DriftCheck(EngineDriftCheckArgs),

    /// Retire engines the configuration no longer lists: drop their vectors
    /// and archive their registry rows.
    Retire(EngineRetireArgs),
}

/// CLI arguments for `kkernel engine list`.
#[derive(clap::Parser, Debug)]
pub struct EngineListArgs {
    /// Print human-readable output instead of JSON.
    #[arg(long)]
    pub human: bool,

    /// Database path (defaults to `~/.khive/khive.db`).
    #[arg(long)]
    pub db: Option<PathBuf>,
}

/// CLI arguments for `kkernel engine status`.
#[derive(clap::Parser, Debug)]
pub struct EngineStatusArgs {
    /// Engine name to inspect (e.g. `mE5-small`).
    pub engine: String,

    /// Print human-readable output instead of JSON.
    #[arg(long)]
    pub human: bool,

    /// Database path (defaults to `~/.khive/khive.db`).
    #[arg(long)]
    pub db: Option<PathBuf>,
}

/// CLI arguments for `kkernel engine migrate`.
#[derive(clap::Parser, Debug)]
pub struct EngineMigrateArgs {
    /// Engine name to migrate (e.g. `mE5-small`).
    pub engine: String,

    /// Target model name for a new migration.
    #[arg(long, conflicts_with_all = &["resume", "abort"])]
    pub to: Option<String>,

    /// Resume a previously failed migration.
    #[arg(long, conflicts_with_all = &["to", "abort"])]
    pub resume: bool,

    /// Abort an in-progress migration and clean up pending vectors.
    #[arg(long, conflicts_with_all = &["to", "resume"])]
    pub abort: bool,

    /// Database path (defaults to `~/.khive/khive.db`).
    #[arg(long)]
    pub db: Option<PathBuf>,
}

/// CLI arguments for `kkernel engine drift-check`.
#[derive(clap::Parser, Debug)]
pub struct EngineDriftCheckArgs {
    /// Engine name to inspect (e.g. `mE5-small`).
    pub engine: String,

    /// Number of records to sample for drift detection (default: 1000).
    #[arg(long, default_value = "1000")]
    pub sample: usize,

    /// Print human-readable output instead of JSON.
    #[arg(long)]
    pub human: bool,

    /// Database path (defaults to `~/.khive/khive.db`).
    #[arg(long)]
    pub db: Option<PathBuf>,
}

/// CLI arguments for `kkernel engine retire`.
#[derive(clap::Parser, Debug)]
pub struct EngineRetireArgs {
    /// Engines to retire, by the names `kkernel engine list` prints. Omit them
    /// to list every built-in engine the store registers and the configuration
    /// no longer lists; `--apply` needs them named.
    pub engines: Vec<String>,

    /// Retire the named engines. Without this flag the command only reports
    /// what it would remove and writes nothing. Refused when no engine is
    /// named; the refusal lists the engines the report would select.
    #[arg(long)]
    pub apply: bool,

    /// How long the retirement waits for the store's write lock, in milliseconds.
    #[arg(long, default_value_t = 5_000)]
    pub busy_timeout_ms: u64,

    /// Print human-readable output instead of JSON.
    #[arg(long)]
    pub human: bool,

    /// Database path (defaults to `~/.khive/khive.db`). When the configuration
    /// declares `[[backends]]`, this must name one declared SQLite path.
    #[arg(long, env = "KHIVE_DB")]
    pub db: Option<String>,

    /// Path to a khive TOML config file (env `KHIVE_CONFIG`). The engines it
    /// lists are kept. Absent: the same discovery as `kkernel mcp`.
    #[arg(long = "config", env = "KHIVE_CONFIG")]
    pub config: Option<PathBuf>,
}

// ── Output types ───────────────────────────────────────────────────────────────

/// A single row from the `_embedding_models` table.
#[derive(Clone, Debug, Serialize)]
pub struct EngineModelRecord {
    pub engine_name: String,
    pub model_id: String,
    pub key_version: String,
    pub dimensions: u32,
    pub status: String,
    pub activated_at: Option<i64>,
    pub superseded_at: Option<i64>,
}

/// Active status for a single embedding engine, including any in-progress migration.
#[derive(Debug, Serialize)]
pub struct EngineStatus {
    pub engine_name: String,
    pub active_model: Option<EngineModelRecord>,
    pub migration_in_progress: bool,
    pub pending_model: Option<EngineModelRecord>,
}

// ── Entry point ────────────────────────────────────────────────────────────────

/// Dispatch `kkernel engine` subcommands to their implementations.
pub async fn run_engine(cmd: EngineCommand) -> Result<()> {
    match cmd {
        EngineCommand::List(args) => cmd_engine_list(args).await,
        EngineCommand::Status(args) => cmd_engine_status(args).await,
        EngineCommand::Migrate(args) => cmd_engine_migrate(args),
        EngineCommand::DriftCheck(args) => cmd_engine_drift_check(args),
        EngineCommand::Retire(args) => cmd_engine_retire(args).await,
    }
}

// ── list ──────────────────────────────────────────────────────────────────────

async fn cmd_engine_list(args: EngineListArgs) -> Result<()> {
    let records = fetch_model_records(args.db.as_deref(), None).await?;

    if args.human {
        for r in &records {
            println!(
                "  {:<20} model={:<30} status={} key_version={} dim={}",
                r.engine_name, r.model_id, r.status, r.key_version, r.dimensions
            );
        }
    } else {
        let json = serde_json::to_string(&records).expect("serialize EngineModelRecord[]");
        println!("{json}");
    }
    Ok(())
}

// ── status ────────────────────────────────────────────────────────────────────

async fn cmd_engine_status(args: EngineStatusArgs) -> Result<()> {
    let all = fetch_model_records(args.db.as_deref(), Some(&args.engine)).await?;

    let active = all.iter().find(|r| r.status == "active").cloned();
    let pending = all.iter().find(|r| r.status == "pending").cloned();

    let status = EngineStatus {
        engine_name: args.engine.clone(),
        migration_in_progress: pending.is_some(),
        active_model: active,
        pending_model: pending,
    };

    if args.human {
        if let Some(ref m) = status.active_model {
            println!("engine: {}", status.engine_name);
            println!("  active model:         {}", m.model_id);
            println!("  key_version:          {}", m.key_version);
            println!("  dimensions:           {}", m.dimensions);
            println!("  migration_in_progress:{}", status.migration_in_progress);
        } else {
            println!(
                "engine: {} — no active model registered",
                status.engine_name
            );
        }
    } else {
        let json = serde_json::to_string(&status).expect("serialize EngineStatus");
        println!("{json}");
    }
    Ok(())
}

// ── migrate ───────────────────────────────────────────────────────────────────

fn cmd_engine_migrate(_args: EngineMigrateArgs) -> Result<()> {
    Err(anyhow!(
        "engine migrate is not yet implemented (EmbedMigrationWorker deferred \
         to follow-up #2873). Use 'kkernel engine list' / 'status' to inspect registered models."
    ))
}

// ── drift-check ───────────────────────────────────────────────────────────────

fn cmd_engine_drift_check(_args: EngineDriftCheckArgs) -> Result<()> {
    Err(anyhow!(
        "engine drift-check is not yet implemented (lattice_transport integration \
         deferred). Track follow-up #2873."
    ))
}

// ── retire ────────────────────────────────────────────────────────────────────

async fn cmd_engine_retire(args: EngineRetireArgs) -> Result<()> {
    let (db, configured) = resolve_retire_target(&args)?;
    let human = args.human;
    let output =
        tokio::task::spawn_blocking(move || retire_output(&args, &db, &configured)).await??;
    if human {
        print!("{}", retire_table(&output));
    } else {
        println!("{}", serde_json::to_string(&output)?);
    }
    Ok(())
}

/// The store a retirement opens and the engine names its configuration keeps,
/// resolved as `kkernel reindex` resolves them.
fn resolve_retire_target(args: &EngineRetireArgs) -> Result<(PathBuf, Vec<String>)> {
    let validated = crate::reindex::validate_declared_reindex_target(
        args.db.as_deref(),
        args.config.as_deref(),
    )?;
    let cfg = resolve_runtime_config(RuntimeConfigInputs {
        db: args.db.as_deref(),
        config: args.config.as_deref(),
        namespace: Namespace::parse("local").map_err(|e| anyhow!("{e}"))?,
        namespace_explicit: false,
        actor_explicit: false,
        no_embed: false,
        packs: None,
        brain_profile: None,
    })?;
    let configured = cfg
        .configured_engines()
        .into_iter()
        .map(|engine| engine.name)
        .collect();
    let db = match validated {
        Some(target) => {
            khive_mcp::serve::reverify_reindex_target_identity(&target)?;
            target.path
        }
        None => cfg
            .db_path
            .ok_or_else(|| anyhow!("engine retire needs a database file; pass --db <path>"))?,
    };
    Ok((db, configured))
}

/// Whether `name` is the registry spelling of a built-in model. Only these
/// rows come from `[[engines]]`; a pack registers its own vector identities
/// under other names, and those are never retired here.
fn builtin_engine(name: &str) -> bool {
    let normalized = name.trim().to_ascii_lowercase().replace('_', "-");
    normalized
        .parse::<lattice_embed::EmbeddingModel>()
        .is_ok_and(|model| model.to_string() == name)
}

/// The engines a retirement names: the ones requested, or, when none are,
/// every built-in engine still in service that the configuration does not
/// list. An engine the configuration lists, or one a pack owns, is refused.
fn select_engines(
    registered: &[RegisteredEngine],
    configured: &[String],
    requested: &[String],
) -> Result<Vec<String>> {
    if requested.is_empty() {
        return Ok(registered
            .iter()
            .filter(|engine| {
                !engine.retired()
                    && builtin_engine(&engine.engine_name)
                    && !configured.contains(&engine.engine_name)
            })
            .map(|engine| engine.engine_name.clone())
            .collect());
    }
    for name in requested {
        if configured.contains(name) {
            bail!(
                "engine {name:?} is still configured; remove it from [[engines]] before retiring it"
            );
        }
        let registered_here = registered.iter().any(|engine| &engine.engine_name == name);
        if registered_here && !builtin_engine(name) {
            bail!("engine {name:?} is not an [[engines]] model; its vectors belong to a pack");
        }
    }
    Ok(requested.to_vec())
}

fn retire_output(
    args: &EngineRetireArgs,
    db: &Path,
    configured: &[String],
) -> Result<serde_json::Value> {
    let registered = engine_retire::registered_engines(db)?;
    let engines = select_engines(&registered, configured, &args.engines)?;
    if args.apply && args.engines.is_empty() {
        let selected = if engines.is_empty() {
            "none".to_string()
        } else {
            engines.join(" ")
        };
        bail!(
            "engine retire --apply needs the engines named; nothing was written. \
             Without names it selects: {selected}"
        );
    }
    let mut output = serde_json::json!({
        "db": db,
        "configured": configured,
        "applied": false,
        "engines": [],
    });
    if engines.is_empty() {
        return Ok(output);
    }
    if args.apply {
        let report =
            engine_retire::apply(db, &engines, Duration::from_millis(args.busy_timeout_ms))?;
        output["applied"] = true.into();
        output["engines"] = serde_json::to_value(&report.engines)?;
        output["before"] = serde_json::to_value(report.before)?;
        output["after"] = serde_json::to_value(report.after)?;
        output["freed_pages"] = report.freed_pages.into();
        output["freed_bytes"] = report.freed_bytes.into();
    } else {
        output["engines"] = serde_json::to_value(engine_retire::plan(db, &engines)?)?;
    }
    Ok(output)
}

fn retire_table(output: &serde_json::Value) -> String {
    let engines = output["engines"].as_array().cloned().unwrap_or_default();
    if engines.is_empty() {
        return "no engine to retire\n".to_string();
    }
    let mut out = String::new();
    for engine in &engines {
        out.push_str(&format!(
            "  {:<32} table={} vectors={} registry={} provenance={} write_log={} consumers={}\n",
            engine["engine_name"].as_str().unwrap_or_default(),
            engine["vector_table"].as_str().unwrap_or_default(),
            engine["vectors"],
            engine["registry_rows"],
            engine["provenance_rows"],
            engine["write_log_rows"],
            engine["consumer_rows"],
        ));
    }
    if output["applied"] == true {
        out.push_str(&format!(
            "retired; freed {} pages ({} bytes), which later writes reuse; the file keeps its size until it is vacuumed\n",
            output["freed_pages"], output["freed_bytes"]
        ));
    } else {
        out.push_str("nothing written; pass --apply to retire these engines\n");
    }
    out
}

// ── Internal helpers ──────────────────────────────────────────────────────────

/// Query `_embedding_models` via `KhiveRuntime::list_embedding_models`.
///
/// When `db` is `None` the default path (`~/.khive/khive.db`) is used.
/// If the default file does not yet exist, returns an empty vec without creating
/// it — preserving the pre-existing behaviour of `khive_db::query_embedding_models`.
async fn fetch_model_records(
    db: Option<&std::path::Path>,
    engine_filter: Option<&str>,
) -> Result<Vec<EngineModelRecord>> {
    let db_path: Option<PathBuf> = match db {
        Some(p) if p.exists() => Some(p.to_path_buf()),
        Some(p) => anyhow::bail!("database file does not exist: {}", p.display()),
        None => {
            let default = std::env::var("HOME")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|_| std::path::PathBuf::from("."))
                .join(".khive/khive.db");
            if default.exists() {
                Some(default)
            } else {
                return Ok(Vec::new());
            }
        }
    };

    let cfg = RuntimeConfig {
        db_path,
        ..RuntimeConfig::default()
    };
    let rt = KhiveRuntime::new_readonly(cfg).map_err(|e| anyhow!("{e}"))?;
    let raw = rt
        .list_embedding_models(engine_filter)
        .await
        .map_err(|e| anyhow!("{e}"))?;

    Ok(raw
        .into_iter()
        .map(|r| EngineModelRecord {
            engine_name: r.engine_name,
            model_id: r.model_id,
            key_version: r.key_version,
            dimensions: r.dim,
            status: r.status.as_str().to_owned(),
            activated_at: r.activated_at,
            superseded_at: r.superseded_at,
        })
        .collect())
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
#[path = "engine_tests.rs"]
mod tests;
