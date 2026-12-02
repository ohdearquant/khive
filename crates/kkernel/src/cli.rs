//! `kkernel` CLI — khive admin/management command surface (the kernel/MCP
//! split keeps admin and infrastructure operations out of the MCP surface).
//!
//! Lives in the library (rather than `main.rs`) so downstream distributions
//! can embed the full CLI in their own binary with additional packs linked
//! in: `fn main() { kkernel::cli::cli_main() }` plus a force-link `use` per
//! extra pack crate (ADR-027 self-registration). On verified 64-bit Linux/macOS,
//! an embedding binary must first call the unsafe
//! `khive_db::pool::initialize_claimed_file_observer` at process startup before
//! any SQLite I/O or worker threads. Daemon claimed-file boot refuses without
//! that initialization; the stock binary performs it before calling this CLI.
//!
//! See `crates/kkernel/docs/usage.md` for the full subcommand reference.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};

#[cfg(feature = "repo-showcase")]
use crate::repo;
use crate::{
    blob, code_audit, code_ingest,
    coordinator::{BackendRegistry, SubstrateCoordinator, SubstrateCoordinatorService},
    engine, exec, git_annotation_repair, git_dedup, git_ingest, kg, pack_introspect, reindex, sync,
    vector,
};
use khive_runtime::{
    runtime_config_from_khive_config, BackendId, BackendKind, KhiveConfig, KhiveRuntime,
    RuntimeConfig,
};

#[derive(Parser, Debug)]
#[command(
    name = "kkernel",
    version,
    long_version = khive_runtime::BUILD_VERSION,
    about = "khive kernel — admin/management Rust binary"
)]
struct Args {
    /// Log level for stderr output. JSON results go to stdout regardless.
    #[arg(long, env = "KHIVE_LOG", default_value = "warn", global = true)]
    log: String,

    /// Quick-shot: run a verb DSL expression, shorthand for `kkernel exec <OPS>`.
    ///
    /// `kkernel -e '<ops>'` is equivalent to `kkernel exec '<ops>'` with every
    /// other `exec` flag at its default (db/namespace resolution, presentation,
    /// output format, ...). For `exec`'s other flags (`--ops-file`, `--db`,
    /// `--namespace`, `--presentation`, ...), use the full `kkernel exec`
    /// subcommand instead. Mutually exclusive with a subcommand (clap subcommand
    /// fields are not directly addressable via `conflicts_with`, so this is
    /// enforced explicitly in `main()`, right after `Args::parse()`, with the
    /// same `clap::Command::error(...).exit()` mechanism clap itself uses).
    #[arg(short = 'e', long = "exec", value_name = "OPS")]
    exec: Option<String>,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Manage operator-configured tool sources.
    #[command(subcommand)]
    Mount(crate::mount::MountCommand),

    /// Build a working SQLite DB from .khive/kg/*.ndjson sources (issue #174).
    Sync(SyncArgs),

    /// Introspect registered packs.
    #[command(subcommand)]
    Pack(PackCommand),

    /// KG validation, init, and hook management.
    #[command(subcommand)]
    Kg(kg::KgCommand),

    /// Build and export offline repository showcase bundles (ADR-147).
    #[cfg(feature = "repo-showcase")]
    #[command(subcommand)]
    Repo(repo::RepoCommand),

    /// Schema migration lifecycle and store maintenance: migrate, check, events-prune,
    /// import-notes, move-namespace.
    #[command(subcommand)]
    Db(DbCommand),

    /// Embedding model lifecycle: list, status, migrate, drift-check.
    #[command(subcommand)]
    Engine(engine::EngineCommand),

    /// Vector store capabilities and orphan sweep.
    #[command(subcommand)]
    Vector(vector::VectorCommand),

    /// Inspect blob attachment rows on the canonical main backend.
    #[command(subcommand)]
    Blob(blob::BlobCommand),

    /// Re-embed entities, notes, and the knowledge corpus, fanning out across
    /// every configured embedding engine (resolved like `kkernel mcp`).
    Reindex(reindex::ReindexArgs),

    /// Promote registered legacy entity subtypes and remove redundant kind echoes.
    EntityTypeBackfill(crate::entity_type_backfill::EntityTypeBackfillArgs),

    /// Preview or apply source-namespace repair for live memory-to-memory edges.
    MemoryEdgeNamespaceMove(crate::memory_edge_namespace_move::MemoryEdgeNamespaceMoveArgs),

    /// Execute a verb DSL expression (same syntax as MCP `request` tool).
    Exec(exec::ExecArgs),

    /// Serve the MCP `request` surface (stdio by default; `--daemon` for the
    /// warm Unix-socket server; `--transport` selects a registered transport).
    Mcp(khive_mcp::args::Args),

    /// Publish or release a supervisor's daemon ownership declaration.
    #[command(subcommand)]
    Supervisor(crate::supervisor::SupervisorCommand),

    /// Serve the dedicated events daemon (ADR-170): the resident writer of
    /// the events database, receiving observational events over its own Unix
    /// socket so telemetry never queues on the domain store's writer lane.
    /// Normally spawned and supervised by `kkernel mcp --daemon`, not run by
    /// hand.
    EventsDaemon(EventsDaemonArgs),

    /// Inspect registered backends.
    #[command(subcommand)]
    Backend(BackendCommand),

    /// Read-only derived-report pass over a dedicated code-map database
    /// (ADR-Q1/Q2 phase 1). Never writes to any graph.
    CodeAudit(code_audit::CodeAuditArgs),

    /// One-shot batch ingest of commit/issue/pull_request provenance notes
    /// from a local git repository (ADR-088).
    GitIngest(git_ingest::GitIngestArgs),

    /// Preview or apply one project's historical commit annotations (ADR-088).
    GitAnnotationRepair(git_annotation_repair::GitAnnotationRepairArgs),

    /// Preview or apply duplicate issue/PR note merges for one canonical project.
    GitDedup(git_dedup::GitDedupArgs),

    /// Validate and ingest a `findings.json` audit sweep into the graph as
    /// `finding` notes (ADR-085 Amendment 3).
    CodeIngest(code_ingest::CodeIngestArgs),
}

/// Arguments for the dedicated events daemon (ADR-170).
#[derive(clap::Parser, Debug)]
struct EventsDaemonArgs {
    /// Events database file. Defaults to `<main-file-name>.events.db` beside the
    /// resolved main database (`--db`/`KHIVE_DB` resolution applies to the
    /// MAIN database; this flag names the events file itself).
    #[arg(long)]
    db: Option<PathBuf>,

    /// Unix socket path to bind. Defaults to the events database path with a
    /// `.sock` extension, beside that database.
    #[arg(long)]
    socket: Option<PathBuf>,

    /// Resolved main-backend WAL ceiling bytes, including an explicit zero.
    #[arg(long, requires = "wal_ceiling_source")]
    wal_ceiling_bytes: Option<u64>,

    /// Configuration source of the resolved main-backend WAL ceiling.
    #[arg(long, value_enum, requires = "wal_ceiling_bytes")]
    wal_ceiling_source: Option<EventsWalCeilingSource>,

    /// Exact disk admission policy captured by the supervising main backend.
    #[arg(
        long,
        requires_all = [
            "disk_guard_deadline_ms",
            "disk_reserve_source",
            "disk_deadline_source",
            "disk_legacy_environment_present",
            "volume_lock_dir",
        ]
    )]
    disk_reserve_bytes: Option<u64>,
    #[arg(long, requires = "disk_reserve_bytes")]
    disk_guard_deadline_ms: Option<u64>,
    #[arg(long, value_enum, requires = "disk_reserve_bytes")]
    disk_reserve_source: Option<EventsDiskGuardSource>,
    #[arg(long, value_enum, requires = "disk_reserve_bytes")]
    disk_deadline_source: Option<EventsDiskGuardSource>,
    #[arg(long, requires = "disk_reserve_bytes")]
    disk_legacy_environment_present: Option<bool>,
    #[arg(long, requires = "disk_reserve_bytes")]
    volume_lock_dir: Option<PathBuf>,
}

#[derive(clap::ValueEnum, Clone, Copy, Debug)]
enum EventsDiskGuardSource {
    Backend,
    Environment,
    #[value(name = "legacy_environment")]
    LegacyEnvironment,
    Default,
}

impl From<EventsDiskGuardSource> for khive_db::DiskGuardConfigSource {
    fn from(source: EventsDiskGuardSource) -> Self {
        match source {
            EventsDiskGuardSource::Backend => Self::Backend,
            EventsDiskGuardSource::Environment => Self::Environment,
            EventsDiskGuardSource::LegacyEnvironment => Self::LegacyEnvironment,
            EventsDiskGuardSource::Default => Self::Default,
        }
    }
}

#[derive(clap::ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
enum EventsWalCeilingSource {
    #[value(name = "backend_field")]
    BackendField,
    #[value(name = "environment")]
    Environment,
    #[value(name = "default")]
    Default,
}

#[cfg(any(unix, test))]
impl EventsDaemonArgs {
    fn disk_guard_policy(&self) -> Result<Option<(khive_db::EffectiveDiskGuardConfig, PathBuf)>> {
        match (
            self.disk_reserve_bytes,
            self.disk_guard_deadline_ms,
            self.disk_reserve_source,
            self.disk_deadline_source,
            self.disk_legacy_environment_present,
            self.volume_lock_dir.as_ref(),
        ) {
            (None, None, None, None, None, None) => Ok(None),
            (
                Some(reserve_bytes),
                Some(guard_deadline_ms),
                Some(reserve_source),
                Some(deadline_source),
                Some(legacy_environment_present),
                Some(directory),
            ) => {
                let policy = khive_db::EffectiveDiskGuardConfig {
                    reserve_bytes,
                    guard_deadline_ms,
                    reserve_source: reserve_source.into(),
                    deadline_source: deadline_source.into(),
                    legacy_environment_present,
                };
                policy.validate()?;
                anyhow::ensure!(
                    directory.is_absolute(),
                    "events-daemon: volume lock directory must be absolute"
                );
                Ok(Some((policy, directory.clone())))
            }
            _ => anyhow::bail!(
                "events-daemon: supply the complete captured disk policy and volume lock \
                 directory"
            ),
        }
    }

    fn wal_ceiling_policy(&self) -> Result<Option<khive_db::WalCeilingPolicy>> {
        match (self.wal_ceiling_bytes, self.wal_ceiling_source) {
            (None, None) => Ok(None),
            (Some(bytes), Some(source)) => {
                let source = match source {
                    EventsWalCeilingSource::BackendField => khive_db::WalCeilingSource::BackendField,
                    EventsWalCeilingSource::Environment => khive_db::WalCeilingSource::Environment,
                    EventsWalCeilingSource::Default => khive_db::WalCeilingSource::Default,
                };
                let policy = khive_db::WalCeilingPolicy { bytes, source };
                policy
                    .validate_static(true, true, false)
                    .context("events-daemon: invalid explicit WAL ceiling policy")?;
                Ok(Some(policy))
            }
            _ => anyhow::bail!(
                "events-daemon: --wal-ceiling-bytes and --wal-ceiling-source must be supplied together"
            ),
        }
    }
}

/// Database schema lifecycle subcommands.
#[derive(Subcommand, Debug)]
enum DbCommand {
    /// Apply any pending schema migrations to the configured database.
    Migrate(DbMigrateArgs),

    /// Report per-backend schema state without applying changes.
    Check(DbCheckArgs),

    /// Prune expendable polling-dispatch audit rows from an events store (ADR-212 §4). Dry run unless --apply.
    EventsPrune(crate::events_prune::EventsPruneArgs),

    /// Restore exported note rows (JSONL) into a database file with their original ids and timestamps.
    ImportNotes(crate::import_notes::ImportNotesArgs),

    /// Move records out of one namespace by a route map, applied to each backend in turn (ADR-189).
    MoveNamespace(crate::db_move_namespace::DbMoveNamespaceArgs),
}

#[derive(clap::Parser, Debug)]
struct DbMigrateArgs {
    /// Database path (defaults to `~/.khive/khive.db`).
    #[arg(long, env = "KHIVE_DB")]
    db: Option<String>,

    /// Explicit khive config path (otherwise use normal discovery).
    #[arg(long, env = "KHIVE_CONFIG")]
    config: Option<PathBuf>,

    /// Target a specific backend by name.
    #[arg(long)]
    backend: Option<String>,

    /// Show what would be applied without executing migrations.
    #[arg(long)]
    dry_run: bool,

    /// Exit 0 if current, nonzero if any migration is pending (implies --dry-run).
    #[arg(long)]
    check: bool,

    /// Print human-readable output instead of JSON.
    #[arg(long)]
    human: bool,
}

#[derive(clap::Parser, Debug)]
struct DbCheckArgs {
    /// Database path (defaults to `~/.khive/khive.db`).
    #[arg(long, env = "KHIVE_DB")]
    db: Option<String>,

    /// Explicit khive config path (otherwise use normal discovery).
    #[arg(long, env = "KHIVE_CONFIG")]
    config: Option<PathBuf>,

    /// Target a specific backend by name.
    #[arg(long)]
    backend: Option<String>,

    /// Exit nonzero if any backend is behind the current schema version, or, with
    /// `--integrity`, if any integrity check reports a problem.
    #[arg(long)]
    strict: bool,

    /// Print human-readable output instead of JSON.
    #[arg(long)]
    human: bool,

    /// Also run `PRAGMA integrity_check` on every existing database file. It
    /// reads every page, so it takes time proportional to the file size.
    #[arg(long)]
    integrity: bool,
}

#[derive(Parser, Debug)]
struct SyncArgs {
    /// Repository root containing .khive/kg/{entities,edges}.ndjson.
    #[arg(long, default_value = ".")]
    repo: PathBuf,

    /// Output SQLite path. Close all clients and resolve any -wal/-shm before sync.
    #[arg(long)]
    db: PathBuf,

    /// Namespace for imported records.
    #[arg(long, default_value = "local")]
    namespace: String,
}

#[derive(Subcommand, Debug)]
enum PackCommand {
    /// List all registered packs with their verb / note kind / entity kind surface.
    List {
        /// Print a human-readable table instead of JSON.
        #[arg(long)]
        human: bool,
    },

    /// Print the full handler surface for one pack.
    Handler {
        /// Pack name (e.g. `kg`, `gtd`, `memory`).
        name: String,

        /// Print a human-readable layout instead of JSON.
        #[arg(long)]
        human: bool,
    },
}

/// Backend admin commands.
///
/// In the full multi-backend deployment, `kkernel backend list` reads `khive.toml`
/// and enumerates all configured `[[backends]]` entries. In the current v1 implementation,
/// it lists the single default backend constructed from `RuntimeConfig::default()`.
#[derive(Subcommand, Debug)]
enum BackendCommand {
    /// List all registered backends.
    List {
        /// Print a human-readable table instead of JSON.
        #[arg(long)]
        human: bool,
    },

    /// Print information about a specific backend.
    Info {
        /// Backend name (e.g. `main`, `lore`, `archive`).
        name: String,

        /// Print human-readable output instead of JSON.
        #[arg(long)]
        human: bool,
    },
}

/// Load `~/.khive/.env` into the process environment if present.
///
/// khive reads all configuration from process env (`std::env::var`), so this
/// makes `~/.khive/.env` the canonical config home — credentials set there
/// reach the daemon however it is spawned. Real environment variables win over
/// the file (dotenvy does not override what is already set), and a missing file
/// is not an error.
///
/// The file is skipped entirely for an agent process (`KHIVE_ACTOR` or
/// `KHIVE_NAMESPACE` in the process environment, or any `--actor` or
/// `--namespace` argument, including one after `--` such as a supervisor's
/// daemon arguments, names an `agent:` actor) and when
/// `KHIVE_LOAD_DOTENV` is off or unrecognized. This runs before argument
/// parsing and config discovery, so an agent identity that arrives only
/// through a config file cannot decide it; such launches set
/// `KHIVE_LOAD_DOTENV=0`.
fn load_khive_dotenv() {
    let Some(home) = std::env::var_os("HOME") else {
        return;
    };
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    let env_actor = std::env::var_os("KHIVE_ACTOR");
    let env_namespace = std::env::var_os("KHIVE_NAMESPACE");
    let argv_actors = argv_flag_values(&args, "--actor");
    let argv_namespaces = argv_flag_values(&args, "--namespace");
    let mut identities = vec![
        ("KHIVE_ACTOR", env_actor.as_deref()),
        ("KHIVE_NAMESPACE", env_namespace.as_deref()),
    ];
    identities.extend(argv_actors.iter().map(|v| ("--actor", Some(v.as_os_str()))));
    identities.extend(
        argv_namespaces
            .iter()
            .map(|v| ("--namespace", Some(v.as_os_str()))),
    );
    load_khive_dotenv_from(
        std::path::Path::new(&home),
        &identities,
        std::env::var_os("KHIVE_LOAD_DOTENV").as_deref(),
    );
}

/// Every `FLAG VALUE` or `FLAG=VALUE` value in `args`, including those after
/// `--`, where a supervisor receives the daemon's own arguments. A `FLAG=`
/// argument that is not valid UTF-8 is returned whole so it is refused as
/// unreadable rather than ignored.
fn argv_flag_values(args: &[std::ffi::OsString], flag: &str) -> Vec<std::ffi::OsString> {
    let prefix = format!("{flag}=");
    let mut values = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg == flag {
            values.extend(args.next().cloned());
        } else if let Some(text) = arg.to_str() {
            if let Some(value) = text.strip_prefix(&prefix) {
                values.push(value.into());
            }
        } else if arg.to_string_lossy().starts_with(&prefix) {
            values.push(arg.clone());
        }
    }
    values
}

const AGENT_ACTOR_PREFIX: &str = "agent:";

/// `identities` pairs each place an actor can be named with its value, if any.
fn load_khive_dotenv_from(
    home: &std::path::Path,
    identities: &[(&str, Option<&std::ffi::OsStr>)],
    switch: Option<&std::ffi::OsStr>,
) {
    let path = home.join(".khive/.env");
    let reason = identities
        .iter()
        .find_map(|(source, actor)| khive_dotenv_actor_skip(source, (*actor)?))
        .or_else(|| khive_dotenv_switch_skip(switch?));
    if let Some(reason) = reason {
        if path.exists() {
            eprintln!("kkernel: not loading {}: {reason}", path.display());
        }
        return;
    }
    match dotenvy::from_path(&path) {
        Ok(()) => {}
        Err(e) if e.not_found() => {}
        Err(e) => eprintln!("warning: failed to load {}: {e}", path.display()),
    }
}

/// Why an actor keeps the per-user dotenv file from loading. A value that is
/// not valid UTF-8 cannot be ruled out as an agent, so it skips the file.
fn khive_dotenv_actor_skip(source: &str, actor: &std::ffi::OsStr) -> Option<String> {
    match actor.to_str() {
        None => Some(format!("{source} is not valid UTF-8")),
        Some(actor)
            if actor
                .trim_start()
                .get(..AGENT_ACTOR_PREFIX.len())
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(AGENT_ACTOR_PREFIX)) =>
        {
            Some(format!("{source} {} is an agent actor", actor.trim()))
        }
        Some(_) => None,
    }
}

/// Why `KHIVE_LOAD_DOTENV` keeps the file from loading. An empty value counts
/// as unset; an unrecognized value skips the file.
fn khive_dotenv_switch_skip(switch: &std::ffi::OsStr) -> Option<String> {
    match switch.to_str().map(|s| s.trim().to_ascii_lowercase()) {
        Some(value) if matches!(value.as_str(), "" | "1" | "true" | "yes" | "on") => None,
        Some(value) if matches!(value.as_str(), "0" | "false" | "no" | "off") => {
            Some("KHIVE_LOAD_DOTENV is off".to_string())
        }
        _ => Some(format!(
            "KHIVE_LOAD_DOTENV has unrecognized value {:?}; expected 1, true, yes, on, 0, false, no or off",
            switch.to_string_lossy()
        )),
    }
}

/// Entry point for the `kkernel` CLI. Public so downstream binaries can
/// embed the full command surface with additional pack crates force-linked.
#[tokio::main]
pub async fn cli_main() -> Result<()> {
    load_khive_dotenv();
    let args = Args::parse();
    init_tracing(&args.log);
    // This process can forward `exec` to a daemon whose logging was fixed at
    // startup. Give operators a client-owned event that proves --log/KHIVE_LOG
    // took effect without recording an operation or its arguments.
    tracing::debug!(log_filter = %args.log, "kkernel logging initialized");

    // `-e/--exec` is the quick-shot equivalent of `exec <OPS>` — route it
    // through the exact same clap parsing `exec` itself uses (`ExecArgs::parse_from`)
    // so behavior (env bindings, defaults) is byte-identical to typing out the
    // subcommand. `-e` and a subcommand are mutually exclusive; a `#[command(subcommand)]`
    // field cannot be named in a plain `#[arg(conflicts_with = ...)]` (clap rejects that
    // at startup with a debug_assert — verified empirically), so the conflict is enforced
    // here instead, using the same `clap::Command::error(...).exit()` mechanism clap's own
    // built-in conflict detection uses (matching exit code + message style).
    let command = resolve_command(args.exec, args.command);

    match command {
        Command::Mount(command) => crate::mount::run(command).await,
        Command::Sync(s) => cmd_sync(s).await,
        Command::Pack(p) => cmd_pack(p),
        Command::Kg(k) => kg::run_kg(k).await,
        #[cfg(feature = "repo-showcase")]
        Command::Repo(r) => repo::run_repo(r).await,
        Command::Db(d) => cmd_db(d).await,
        Command::Supervisor(command) => crate::supervisor::run(command, &args.log).await,
        Command::Engine(e) => engine::run_engine(e).await,
        Command::Vector(v) => vector::run_vector(v),
        Command::Blob(b) => blob::run_blob(b).await,
        Command::Reindex(r) => reindex::run_reindex(r).await,
        Command::EntityTypeBackfill(args) => {
            crate::entity_type_backfill::run_entity_type_backfill(args).await
        }
        Command::MemoryEdgeNamespaceMove(args) => {
            crate::memory_edge_namespace_move::run_memory_edge_namespace_move(args).await
        }
        Command::Exec(e) => {
            let result = exec::run_exec(e).await;
            if let Err(error) = &result {
                if let Some(envelope) = khive_mcp::serve::db_override_refusal_envelope(error) {
                    println!(
                        "{}",
                        serde_json::to_string(&envelope)
                            .expect("database override refusal envelope must serialize")
                    );
                }
            }
            result
        }
        #[cfg(unix)]
        Command::EventsDaemon(a) => {
            let wal_ceiling = a.wal_ceiling_policy()?;
            let disk_guard = a.disk_guard_policy()?;
            let db = match a.db {
                Some(db) => db,
                None => {
                    let main_db = khive_runtime::resolve_db_anchor(None).ok_or_else(|| {
                        anyhow::anyhow!(
                            "events-daemon: no main database resolvable to anchor the events \
                             database; pass --db explicitly"
                        )
                    })?;
                    khive_runtime::events_split::events_db_path_beside(&main_db)
                }
            };
            let socket = a
                .socket
                .unwrap_or_else(|| khive_runtime::events_split::events_socket_path_beside(&db));
            if let Some((disk_guard, volume_lock_dir)) = disk_guard {
                let wal_ceiling = match wal_ceiling {
                    Some(policy) => policy,
                    None => {
                        let mut config = RuntimeConfig {
                            db_path: Some(db.clone()),
                            ..RuntimeConfig::no_embeddings()
                        };
                        config.resolve_wal_ceiling_policy(false)?
                    }
                };
                return khive_runtime::events_split::run_events_daemon_with_policies(
                    &db,
                    &socket,
                    wal_ceiling,
                    disk_guard,
                    volume_lock_dir,
                )
                .await;
            }
            match wal_ceiling {
                Some(policy) => {
                    khive_runtime::events_split::run_events_daemon_with_wal_ceiling(
                        &db, &socket, policy,
                    )
                    .await
                }
                None => khive_runtime::events_split::run_events_daemon(&db, &socket).await,
            }
        }
        #[cfg(not(unix))]
        Command::EventsDaemon(_) => {
            anyhow::bail!("the events daemon requires a Unix platform (Unix-socket transport)")
        }
        Command::Mcp(a) => {
            #[cfg(unix)]
            if !a.daemon && a.transport.as_deref().unwrap_or("stdio") == "stdio" {
                khive_mcp::daemon::capture_bridge_executable();
            }
            let transport_registry = khive_mcp::transport::TransportRegistry::with_builtins();

            match prepare_multi_backend_mcp_command(&a).await? {
                Some(host) => host.serve(&a, &transport_registry).await,
                None => khive_mcp::serve::run(a, &transport_registry).await,
            }
        }
        Command::Backend(b) => cmd_backend(b),
        Command::CodeAudit(a) => code_audit::run_code_audit(a).await,
        Command::GitIngest(a) => git_ingest::run_git_ingest(a).await,
        Command::GitAnnotationRepair(a) => git_annotation_repair::run(a).await,
        Command::GitDedup(a) => git_dedup::run(a).await,
        Command::CodeIngest(a) => code_ingest::run_code_ingest(a).await,
    }
}

/// Why `-e`/subcommand resolution failed — see [`resolve_command_result`].
#[derive(Debug, PartialEq, Eq)]
enum ResolveCommandError {
    /// Neither `-e <OPS>` nor a subcommand was given.
    Missing,
    /// Both `-e <OPS>` and a subcommand were given.
    Conflict,
}

/// Pure resolution of the effective `Command` from the two mutually exclusive
/// top-level entry points (`-e/--exec` vs. a subcommand); split out from
/// [`resolve_command`] so all four cases are unit-testable without triggering
/// clap's process-exiting `.error(...).exit()` path. `-e <OPS>` reparses through
/// `ExecArgs::parse_from(["exec", "--", &ops])` (byte-identical to `exec -- <OPS>`).
/// See `crates/kkernel/docs/coordinator.md` for why the exec/subcommand conflict
/// can't be declared on the field itself via clap's `conflicts_with`.
fn resolve_command_result(
    exec: Option<String>,
    command: Option<Command>,
) -> Result<Command, ResolveCommandError> {
    match (exec, command) {
        (Some(ops), None) => Ok(Command::Exec(exec::ExecArgs::parse_from([
            "exec", "--", &ops,
        ]))),
        (None, Some(cmd)) => Ok(cmd),
        (None, None) => Err(ResolveCommandError::Missing),
        (Some(_), Some(_)) => Err(ResolveCommandError::Conflict),
    }
}

/// `main()`'s entry point into [`resolve_command_result`]: same resolution,
/// but turns a `Missing`/`Conflict` error into a clap-style CLI error (matching
/// exit code 2 and clap's own error-printing style) instead of returning it.
fn resolve_command(exec: Option<String>, command: Option<Command>) -> Command {
    use clap::{error::ErrorKind, CommandFactory};
    match resolve_command_result(exec, command) {
        Ok(cmd) => cmd,
        Err(ResolveCommandError::Missing) => Args::command()
            .error(
                ErrorKind::MissingRequiredArgument,
                "either provide -e/--exec <OPS> or a subcommand",
            )
            .exit(),
        Err(ResolveCommandError::Conflict) => Args::command()
            .error(
                ErrorKind::ArgumentConflict,
                "the argument '-e/--exec <OPS>' cannot be used with a subcommand",
            )
            .exit(),
    }
}

// Fields drop in this order before serving: runtimes, store claims, then boot lock.
struct PreparedMultiBackendMcpHost {
    schedule_rt: Option<KhiveRuntime>,
    server: khive_mcp::server::KhiveMcpServer,
    #[cfg(unix)]
    store_guards: Option<Vec<khive_runtime::daemon::DaemonStoreGuard>>,
    boot_guard: Option<std::fs::File>,
}

impl PreparedMultiBackendMcpHost {
    async fn serve(
        self,
        args: &khive_mcp::args::Args,
        registry: &khive_mcp::transport::TransportRegistry,
    ) -> Result<()> {
        let result = {
            let serving = khive_mcp::serve::serve_server(
                self.server,
                args,
                registry,
                self.boot_guard,
                self.schedule_rt,
            );
            serving.await
        };
        #[cfg(unix)]
        drop(self.store_guards);
        result
    }
}

async fn prepare_multi_backend_mcp_command(
    a: &khive_mcp::args::Args,
) -> Result<Option<PreparedMultiBackendMcpHost>> {
    a.resolve_bridge_read_only(false)?;
    // Discover the topology with the same database anchor as resolve_runtime_config
    // (ADR-028, ADR-029). An explicit --db or KHIVE_DB supplies that anchor.
    // With neither override, pass None so discovery starts at the working directory.
    // Using resolve_db_anchor's default home database here would skip a project-local
    // .khive/config.toml and misclassify a multi-backend project (#689).
    let db_path_hint = khive_mcp::serve::config_discovery_db_anchor(a.db.as_deref());
    // An explicit `--config`/`KHIVE_CONFIG` that fails to load — a
    // malformed file OR a missing one — must fail loud: silently
    // defaulting would boot against a config the operator did not
    // select (ADR-035). The loader itself enforces the explicit tier
    // (`load_with_home_fallback_and_source` returns
    // `ConfigError::ExplicitConfigMissing` for a missing explicit
    // path), so every entry point inherits the refusal; the
    // automatic-discovery tiers keep the historical tolerant
    // default: the CLI-level topology check is advisory, and a
    // malformed discovered file is still reported by the builder's
    // own load further down.
    let loaded_config = match KhiveConfig::load_with_home_fallback_and_source(
        a.config.as_deref(),
        db_path_hint.as_deref(),
    ) {
        Ok(loaded) => loaded,
        Err(load_error) => {
            if a.config.is_some() {
                return Err(load_error)
                    .context("failed to load the explicitly selected config file");
            }
            None
        }
    };
    let config_source = loaded_config.as_ref().map(|(_, source)| source.as_path());
    let mut khive_cfg = loaded_config
        .as_ref()
        .map(|(config, _)| config.clone())
        .unwrap_or_default();
    let bridge_read_only = a.resolve_bridge_read_only(khive_cfg.mcp.read_only)?;

    if !khive_cfg.backends.is_empty() {
        khive_mcp::serve::reject_conflicting_db_override_with_source(
            a.db.as_deref(),
            &khive_cfg.backends,
            config_source,
        )?;
    }

    if khive_cfg.backends.len() <= 1 {
        return Ok(None);
    }
    // Multi-backend: build registry, attach the SubstrateCoordinator,
    // and finish server assembly through the shared #603 constructor
    // (`build_multi_backend_server_with_coordinator`) — this branch
    // contains no server-assembly logic of its own beyond building
    // the coordinator's BackendRegistry and attaching it.
    let (cli_ns_explicit, cli_ns) =
        khive_mcp::args::resolve_cli_namespace(a).map_err(|e| anyhow::anyhow!("{e}"))?;

    let (base_cfg, mut db_anchor) = khive_mcp::serve::resolve_runtime_config_with_db_anchor(
        khive_mcp::serve::RuntimeConfigInputs {
            db: a.db.as_deref(),
            config: a.config.as_deref(),
            namespace: cli_ns,
            namespace_explicit: cli_ns_explicit,
            actor_explicit: cli_ns_explicit,
            no_embed: a.no_embed,
            packs: if a.pack.is_empty() {
                None
            } else {
                Some(a.pack.clone())
            },
            brain_profile: a.brain_profile.clone(),
        },
    )?;
    // ADR-170: this arm is a resident daemon host when `--daemon`
    // is set — it supervises an events daemon at the derived
    // socket (`start_daemon_components_if_daemon`), so upgrade
    // the resolved event plane from direct mode to forwarding.
    let mut base_cfg = {
        let mut base_cfg = base_cfg;
        if a.daemon {
            khive_mcp::serve::enable_events_forwarding_for_daemon(&mut base_cfg);
        }
        base_cfg
    };

    let max_readers = khive_mcp::serve::mcp_max_readers(a, &base_cfg, &khive_cfg.backends, None);

    #[cfg(unix)]
    let store_plan = if a.daemon {
        Some(khive_mcp::serve::prepare_preflighted_daemon_store_plan(
            &mut base_cfg,
            &mut db_anchor,
            &mut khive_cfg.backends,
            a.db.as_deref() == Some(":memory:"),
        )?)
    } else {
        None
    };

    // #667: acquire the boot/recovery lock before building the
    // coordinator server — that construction runs migrations and
    // applies pack schema plans (FTS DDL included) — and hold it
    // through `serve_server`'s daemon bind+pid-write, so a second
    // concurrently-booting process cannot run schema DDL against
    // the same database file at the same time. In daemon mode,
    // failing to acquire the lock here must abort before that
    // unguarded construction runs, rather than silently
    // proceeding with `boot_guard = None`.
    khive_mcp::serve::mark_mcp_host_role(a);
    #[cfg(unix)]
    let boot_guard = if a.daemon {
        Some(khive_runtime::daemon::acquire_daemon_boot_guard()?)
    } else {
        khive_runtime::daemon::acquire_recovery_lock()
    };
    // Claim every physical SQLite backend before the coordinator
    // opens stores. The binding remains live through serve_server
    // so a daemon under another HOME cannot serve an overlapping
    // backend set while this daemon owns it (#3069).
    #[cfg(unix)]
    if a.daemon {
        khive_mcp::daemon::refuse_serving_socket_before_store_claim().await?;
    }
    #[cfg(unix)]
    let store_guards = if let Some(plan) = store_plan {
        let mut guards = khive_runtime::daemon::claim_stores(&plan.paths, &plan.read_only_paths)?;
        plan.assert_aliases_unchanged()?;
        khive_runtime::daemon::bind_daemon_store_files(&mut guards, &plan.read_only_paths)?;
        // Check the binding now; each pool also verifies the held
        // file identity before identity initialization and WAL setup.
        khive_runtime::daemon::assert_daemon_store_identities(&guards)?;
        Some(guards)
    } else {
        None
    };
    #[cfg(not(unix))]
    let boot_guard: Option<std::fs::File> = None;

    #[cfg(unix)]
    let daemon_claims = store_guards.as_deref();
    #[cfg(not(unix))]
    let daemon_claims = None;
    let (server, schedule_rt) = build_multi_backend_server_with_coordinator_and_pool_size(
        base_cfg,
        &khive_cfg,
        a.db.as_deref(),
        db_anchor.as_deref(),
        max_readers,
        daemon_claims,
        a.catalog_verbosity,
    )
    .await?;
    #[cfg(unix)]
    if let Some(guards) = store_guards.as_deref() {
        khive_runtime::daemon::assert_daemon_store_identities(guards)?;
    }

    Ok(Some(PreparedMultiBackendMcpHost {
        schedule_rt,
        server: server.with_bridge_read_only(bridge_read_only),
        #[cfg(unix)]
        store_guards,
        boot_guard,
    }))
}

/// Build the coordinator-attached multi-backend server for `kkernel mcp` (the
/// `Command::Mcp` branch, when `[[backends]]` declares more than one backend).
/// See `crates/kkernel/docs/coordinator.md#kkernel-mainrs--coordinator-attached-boot-path`
/// for why this is the one place that assembles the coordinator inputs.
#[cfg(test)]
async fn build_multi_backend_server_with_coordinator(
    base_cfg: RuntimeConfig,
    khive_cfg: &KhiveConfig,
    cli_db_override: Option<&str>,
) -> Result<(khive_mcp::server::KhiveMcpServer, Option<KhiveRuntime>)> {
    let db_anchor = if cli_db_override == Some(":memory:") {
        None
    } else {
        base_cfg.db_path.clone()
    };
    build_multi_backend_server_with_coordinator_and_db_anchor(
        base_cfg,
        khive_cfg,
        cli_db_override,
        db_anchor.as_deref(),
    )
    .await
}

#[cfg(test)]
async fn build_multi_backend_server_with_coordinator_and_db_anchor(
    base_cfg: RuntimeConfig,
    khive_cfg: &KhiveConfig,
    cli_db_override: Option<&str>,
    db_anchor: Option<&std::path::Path>,
) -> Result<(khive_mcp::server::KhiveMcpServer, Option<KhiveRuntime>)> {
    build_multi_backend_server_with_coordinator_and_pool_size(
        base_cfg,
        khive_cfg,
        cli_db_override,
        db_anchor,
        None,
        None,
        khive_mcp::args::CatalogVerbosity::Full,
    )
    .await
}

async fn build_multi_backend_server_with_coordinator_and_pool_size(
    base_cfg: RuntimeConfig,
    khive_cfg: &KhiveConfig,
    cli_db_override: Option<&str>,
    db_anchor: Option<&std::path::Path>,
    max_readers: Option<usize>,
    daemon_claims: Option<&[khive_runtime::daemon::DaemonStoreGuard]>,
    catalog_verbosity: khive_mcp::args::CatalogVerbosity,
) -> Result<(khive_mcp::server::KhiveMcpServer, Option<KhiveRuntime>)> {
    let multi = khive_mcp::serve::build_registry_for_multi_backend_with_db_anchor_and_max_readers_and_claims(
        base_cfg,
        khive_cfg,
        cli_db_override,
        db_anchor,
        max_readers,
        daemon_claims,
    )
    .await?;

    let schedule_rt = multi
        .per_pack_runtimes
        .get("schedule")
        .map(|rt| (**rt).clone());

    let backend_reg = coordinator_backend_registry(&multi.per_pack_runtimes, khive_cfg)?;

    let coord = SubstrateCoordinatorService::new(SubstrateCoordinator::new(backend_reg));

    let server = khive_mcp::serve::build_server_from_multi_backend_registry_with_catalog_verbosity(
        multi,
        khive_cfg,
        Some(Arc::new(coord) as Arc<dyn khive_mcp::coordinator::CoordinatorService>),
        catalog_verbosity,
    );
    Ok((server, schedule_rt))
}

/// Build one coordinator registration per unique configured backend.
fn coordinator_backend_registry(
    per_pack_runtimes: &std::collections::HashMap<String, Arc<KhiveRuntime>>,
    khive_cfg: &KhiveConfig,
) -> Result<BackendRegistry> {
    let mut registrations: Vec<_> = per_pack_runtimes
        .iter()
        .map(|(pack_name, rt)| {
            let backend_name = khive_cfg
                .packs
                .get(pack_name.as_str())
                .map(|pc| pc.backend.as_str())
                .unwrap_or(BackendId::MAIN);
            (backend_name, pack_name.as_str(), rt)
        })
        .collect();
    // Packs share the base embedding configuration except for `no_embed`.
    // Keep its write opt-out local to the pack; backend search needs the
    // embedding-capable handle whenever another pack on that backend has one.
    registrations.sort_by_key(|(backend_name, pack_name, rt)| {
        let config = rt.config();
        let has_embeddings =
            config.embedding_model.is_some() || !config.additional_embedding_models.is_empty();
        (
            *backend_name != BackendId::MAIN,
            *backend_name,
            !has_embeddings,
            *pack_name,
        )
    });
    registrations.dedup_by_key(|(backend_name, _, _)| *backend_name);

    let mut backend_reg = BackendRegistry::new();
    for (backend_name, _, rt) in registrations {
        let backend_id = BackendId::parse(backend_name)?;
        let served_kinds = khive_cfg
            .backends
            .iter()
            .find(|backend| backend.name == backend_name)
            .and_then(|backend| backend.served_kinds.clone());
        backend_reg.register_with_served_kinds(backend_id, Arc::clone(rt), served_kinds)?;
    }
    backend_reg.validate_search_coverage()?;
    Ok(backend_reg)
}

async fn cmd_db(cmd: DbCommand) -> Result<()> {
    match cmd {
        DbCommand::Migrate(args) => cmd_db_migrate(args).await,
        DbCommand::Check(args) => cmd_db_check(args).await,
        DbCommand::EventsPrune(args) => crate::events_prune::run(args).await,
        DbCommand::ImportNotes(args) => crate::import_notes::run(args).await,
        DbCommand::MoveNamespace(args) => {
            let context = resolve_db_command_context(args.db.as_deref(), args.config.as_deref())?;
            let targets = db_command_targets(context, args.backend.as_deref())?;
            crate::db_move_namespace::run(args, targets).await
        }
    }
}

struct DbCommandContext {
    base_config: RuntimeConfig,
    khive_config: KhiveConfig,
    cli_db_override: Option<String>,
}

fn resolve_db_command_context(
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
fn db_command_targets(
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

async fn cmd_db_migrate(args: DbMigrateArgs) -> Result<()> {
    if args.dry_run || args.check {
        // For dry-run / --check, query the current schema version without writing.
        return cmd_db_check(DbCheckArgs {
            db: args.db,
            config: args.config,
            backend: args.backend,
            strict: args.check,
            human: args.human,
            integrity: false,
        })
        .await;
    }

    let context = resolve_db_command_context(args.db.as_deref(), args.config.as_deref())?;

    // V21 is application-assisted: after the ordinary V1-V20 schema prefix,
    // the host must install bounded blob hydration, authenticate any legacy
    // moodboard bundle/network evidence, and only then finalize attachment-only
    // liveness. Reuse the same async choke point as MCP/exec boot so the admin
    // command cannot strand an incomplete database or bypass the GC fence.
    let statuses = khive_mcp::serve::migrate_configured_storage_topology(
        context.base_config,
        &context.khive_config,
        context.cli_db_override.as_deref(),
        args.backend.as_deref(),
    )
    .await
    .context("migrate configured storage topology through the attachment cutover")?;
    let latest = khive_db::MIGRATIONS
        .last()
        .map(|migration| migration.version)
        .unwrap_or(0);
    let current = statuses
        .iter()
        .all(|status| status.applied_version == latest);

    if args.human {
        for status in &statuses {
            let role = if status.prerequisite {
                " prerequisite"
            } else {
                ""
            };
            println!(
                "{}: V{} of V{} (current{role})",
                status.backend, status.applied_version, latest
            );
        }
    } else {
        let backends = statuses
            .iter()
            .map(|status| {
                serde_json::json!({
                    "backend": status.backend,
                    "applied_version": status.applied_version,
                    "latest_version": latest,
                    "current": status.applied_version == latest,
                    "prerequisite": status.prerequisite,
                })
            })
            .collect::<Vec<_>>();
        let json = serde_json::json!({
            "latest_version": latest,
            "current": current,
            "backends": backends,
        });
        println!("{}", serde_json::to_string(&json).expect("serialize"));
    }
    Ok(())
}

async fn cmd_db_check(args: DbCheckArgs) -> Result<()> {
    let context = resolve_db_command_context(args.db.as_deref(), args.config.as_deref())?;
    let latest = khive_db::MIGRATIONS
        .last()
        .map(|migration| migration.version)
        .unwrap_or(0);
    let targets = db_command_targets(context, args.backend.as_deref())?;

    struct BackendReport {
        backend: String,
        current_version: u32,
        is_current: bool,
        ahead: bool,
        validation_error: Option<String>,
        pages: Option<khive_db::PageAccounting>,
        integrity: Option<Vec<String>>,
    }

    impl BackendReport {
        fn integrity_failed(&self) -> bool {
            self.integrity
                .as_ref()
                .is_some_and(|rows| rows.len() != 1 || rows[0] != "ok")
        }
    }

    let mut reports = Vec::with_capacity(targets.len());
    for (backend, path) in targets {
        let (current_version, validation_error, pages, integrity) = match path.as_deref() {
            Some(path) if path.exists() => {
                let version = khive_db::inspect_schema_version(path)
                    .map_err(|error| anyhow::anyhow!("backend {backend}: {error}"))?;
                let validation_error = if version == latest {
                    khive_db::inspect_schema_is_current(path)
                        .err()
                        .map(|error| error.to_string())
                } else {
                    None
                };
                let pages = khive_db::inspect_page_accounting(path)
                    .map_err(|error| anyhow::anyhow!("backend {backend}: {error}"))?;
                let integrity = if args.integrity {
                    Some(
                        khive_db::inspect_integrity(path)
                            .map_err(|error| anyhow::anyhow!("backend {backend}: {error}"))?,
                    )
                } else {
                    None
                };
                (version, validation_error, Some(pages), integrity)
            }
            _ => (0, None, None, None),
        };
        let ahead = current_version > latest;
        let is_current = current_version == latest && validation_error.is_none();
        reports.push(BackendReport {
            backend,
            current_version,
            is_current,
            ahead,
            validation_error,
            pages,
            integrity,
        });
    }

    if args.human {
        for report in &reports {
            let state = if let Some(error) = &report.validation_error {
                format!("invalid current-schema state — {error}")
            } else if report.ahead {
                "ahead — incompatible with this build".to_string()
            } else if report.is_current {
                "current".to_string()
            } else {
                "behind — run: kkernel db migrate".to_string()
            };
            let mut line = format!("{}: V{} ({state})", report.backend, report.current_version);
            if let Some(pages) = report.pages {
                let free_percent = if pages.page_count == 0 {
                    0.0
                } else {
                    pages.freelist_count as f64 * 100.0 / pages.page_count as f64
                };
                line.push_str(&format!(
                    ", {} pages of {} bytes, {} free ({free_percent:.1}%)",
                    pages.page_count, pages.page_size, pages.freelist_count
                ));
            }
            if let Some(rows) = &report.integrity {
                if report.integrity_failed() {
                    line.push_str(&format!(", integrity: {} problem(s)", rows.len()));
                } else {
                    line.push_str(", integrity: ok");
                }
            }
            println!("{line}");
            if report.integrity_failed() {
                for row in report.integrity.iter().flatten() {
                    println!("  {row}");
                }
            }
        }
    } else {
        let backends = reports
            .iter()
            .map(|report| {
                serde_json::json!({
                    "backend": report.backend,
                    "current_version": report.current_version,
                    "latest_version": latest,
                    "current": report.is_current,
                    "ahead": report.ahead,
                    "pending": latest.saturating_sub(report.current_version),
                    "validation_error": report.validation_error,
                    "page_size": report.pages.map(|pages| pages.page_size),
                    "page_count": report.pages.map(|pages| pages.page_count),
                    "freelist_count": report.pages.map(|pages| pages.freelist_count),
                    "integrity": report.integrity,
                })
            })
            .collect::<Vec<_>>();
        println!(
            "{}",
            serde_json::to_string(&serde_json::json!({
                "current": reports.iter().all(|report| report.is_current),
                "latest_version": latest,
                "backends": backends,
            }))
            .expect("serialize")
        );
    }

    if args.strict && reports.iter().any(|report| !report.is_current) {
        let summary = reports
            .iter()
            .filter(|report| !report.is_current)
            .map(|report| {
                report
                    .validation_error
                    .as_ref()
                    .map(|error| {
                        format!("{}: V{}, {error}", report.backend, report.current_version)
                    })
                    .unwrap_or_else(|| format!("{}: V{}", report.backend, report.current_version))
            })
            .collect::<Vec<_>>()
            .join("; ");
        anyhow::bail!(
            "schema topology is not current ({summary}); V{latest} with a complete canonical \
             attachment cutover is required"
        );
    }
    if args.strict && reports.iter().any(BackendReport::integrity_failed) {
        let summary = reports
            .iter()
            .filter(|report| report.integrity_failed())
            .map(|report| {
                format!(
                    "{}: {} problem(s)",
                    report.backend,
                    report.integrity.as_ref().map_or(0, Vec::len)
                )
            })
            .collect::<Vec<_>>()
            .join("; ");
        anyhow::bail!("integrity check failed ({summary})");
    }
    Ok(())
}

/// Writer adapter for process-lifetime diagnostics.
///
/// `tracing-subscriber` reports a failed event write with `eprintln!`. If the
/// subscriber itself writes to a closed stderr pipe, that fallback panics and
/// takes the stdio MCP transport down with it. Logging is auxiliary to the
/// stdin/stdout protocol, so make every stderr write best-effort before it
/// reaches the subscriber's error-reporting path.
struct BestEffortWriter<W>(W);

impl<W: std::io::Write> std::io::Write for BestEffortWriter<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self.0.write(buf) {
            Ok(written) => Ok(written),
            Err(_) => Ok(buf.len()),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        let _ = self.0.flush();
        Ok(())
    }
}

fn init_tracing(level: &str) {
    // Tracing goes to stderr — stdout is reserved for JSON / MCP results.
    //
    // Silence the benign BERT tokenizer warning ("tokenizer and model vocab
    // sizes differ" — the multilingual paraphrase model carries a handful of
    // extra reserved tokens), logged by `lattice_model_bert` (by
    // `lattice_inference` before lattice 0.15), and the `lattice_tokenizer`
    // truncation warnings (WordPiece, SentencePiece and BPE: an input longer
    // than the model's max_seq_len is cut to fit; khive reports that itself per
    // write through `EmbeddingTruncationReport`) while honoring the caller's
    // level for everything else.
    //
    // Force-enable `khive.boot` at INFO: the resolved-database disclosure
    // (issue #1586) is emitted on that target at startup, and the global
    // default level is `warn` — without this pin the disclosure would be
    // silently filtered for every operator who never sets KHIVE_LOG.
    let filter = format!("{level},khive.boot=info,khive.import.schema=warn,khive.config.schema=warn,lattice_inference=error,lattice_model_bert=error,lattice_tokenizer=error");
    tracing_subscriber::fmt()
        .with_writer(|| BestEffortWriter(std::io::stderr()))
        .with_env_filter(filter)
        .with_ansi(false)
        .init();
}

async fn cmd_sync(args: SyncArgs) -> Result<()> {
    let report = sync::run_sync(&args.repo, &args.db, &args.namespace)
        .await
        .with_context(|| {
            format!(
                "sync failed for repo={} db={}",
                args.repo.display(),
                args.db.display()
            )
        })?;
    let json = serde_json::to_string(&report).expect("serialize SyncReport");
    println!("{json}");
    Ok(())
}

fn cmd_pack(cmd: PackCommand) -> Result<()> {
    match cmd {
        PackCommand::List { human } => {
            let packs = pack_introspect::list_packs()?;
            pack_introspect::render_pack_list(&packs, human, |line| println!("{line}"));
            Ok(())
        }
        PackCommand::Handler { name, human } => {
            let info = pack_introspect::pack_handler(&name)?;
            let info = info.with_context(|| format!("pack {name:?} is not registered"))?;
            if human {
                println!("# {} ({} verbs)", info.name, info.verbs.len());
                if !info.requires.is_empty() {
                    println!("requires: {}", info.requires.join(", "));
                }
                if !info.note_kinds.is_empty() {
                    println!("note_kinds:   {}", info.note_kinds.join(", "));
                }
                if !info.entity_kinds.is_empty() {
                    println!("entity_kinds: {}", info.entity_kinds.join(", "));
                }
                for v in &info.verbs {
                    println!("  {:<20} {}", v.name, v.description);
                }
            } else {
                let json = serde_json::to_string(&info).expect("serialize PackInfo");
                println!("{json}");
            }
            Ok(())
        }
    }
}

fn cmd_backend(cmd: BackendCommand) -> Result<()> {
    // v1: enumerate backends from RuntimeConfig defaults.
    // Full multi-backend implementation reads khive.toml; this ships
    // the CLI surface so tooling can already call `kkernel backend list`.
    let default_config = RuntimeConfig::default();
    let default_id = default_config.backend_id.clone();
    let default_path = default_config
        .db_path
        .as_ref()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| ":memory:".to_string());

    // Build a synthetic registry from the single default backend.
    let mut registry = BackendRegistry::new();
    let rt = KhiveRuntime::new(default_config).map_err(|e| anyhow::anyhow!("{e}"))?;
    registry.register(default_id.clone(), std::sync::Arc::new(rt));

    match cmd {
        BackendCommand::List { human } => {
            let ids: Vec<_> = registry.ids();
            if human {
                println!("Registered backends ({}):", ids.len());
                for id in &ids {
                    let entry = registry.get(id).unwrap();
                    let primary_marker = if registry.primary().map(|p| p.id == *id).unwrap_or(false)
                    {
                        " [primary]"
                    } else {
                        ""
                    };
                    println!("  {}{}", id.as_str(), primary_marker);
                    let _ = entry; // future: print path, file_backed
                }
            } else {
                let names: Vec<&str> = ids.iter().map(|id| id.as_str()).collect();
                let json = serde_json::json!({
                    "backends": names,
                    "primary": registry.primary().map(|e| e.id.as_str()),
                    "count": ids.len(),
                });
                println!("{}", serde_json::to_string(&json).expect("serialize"));
            }
            Ok(())
        }
        BackendCommand::Info { name, human } => {
            let id = BackendId::parse(&name)?;
            let entry = registry
                .get(&id)
                .with_context(|| format!("backend {name:?} is not registered"))?;
            if human {
                let is_primary = registry
                    .primary()
                    .map(|p| p.id == entry.id)
                    .unwrap_or(false);
                println!("backend: {}", entry.id.as_str());
                println!("  primary: {is_primary}");
                println!("  path:    {default_path}");
            } else {
                let json = serde_json::json!({
                    "name": entry.id.as_str(),
                    "path": default_path,
                    "primary": registry.primary().map(|p| p.id == entry.id).unwrap_or(false),
                });
                println!("{}", serde_json::to_string(&json).expect("serialize"));
            }
            Ok(())
        }
    }
}

#[cfg(test)]
#[path = "cli_events_wal_policy_tests.rs"]
mod events_wal_policy_tests;

#[cfg(test)]
#[path = "cli_catalog_verbosity_tests.rs"]
mod catalog_verbosity_tests;

#[cfg(test)]
mod tests {
    #[test]
    fn events_daemon_disk_policy_round_trips_and_rejects_partial_or_invalid_input() {
        let argv = [
            "events-daemon",
            "--disk-reserve-bytes",
            "0",
            "--disk-guard-deadline-ms",
            "321",
            "--disk-reserve-source",
            "backend",
            "--disk-deadline-source",
            "environment",
            "--disk-legacy-environment-present",
            "true",
            "--volume-lock-dir",
            "/fixture/with spaces/locks",
        ];
        let args = <super::EventsDaemonArgs as clap::Parser>::try_parse_from(argv).unwrap();
        let (policy, directory) = args.disk_guard_policy().unwrap().unwrap();
        assert_eq!((policy.reserve_bytes, policy.guard_deadline_ms), (0, 321));
        assert_eq!(
            policy.reserve_source,
            khive_db::DiskGuardConfigSource::Backend
        );
        assert_eq!(
            policy.deadline_source,
            khive_db::DiskGuardConfigSource::Environment
        );
        assert!(policy.legacy_environment_present);
        assert_eq!(
            directory,
            std::path::Path::new("/fixture/with spaces/locks")
        );
        for start in [1, 3, 5, 7, 9, 11] {
            let mut partial = argv.to_vec();
            partial.drain(start..start + 2);
            assert!(<super::EventsDaemonArgs as clap::Parser>::try_parse_from(partial).is_err());
        }
        for invalid in ["0", "99", "10001"] {
            let mut args = argv;
            args[4] = invalid;
            assert!(
                <super::EventsDaemonArgs as clap::Parser>::try_parse_from(args)
                    .unwrap()
                    .disk_guard_policy()
                    .is_err()
            );
        }
    }

    use super::*;
    use clap::CommandFactory;
    use serial_test::serial;
    use tempfile::TempDir;

    fn dotenv_home_with(var: &str) -> TempDir {
        let home = TempDir::new().unwrap();
        std::fs::create_dir_all(home.path().join(".khive")).unwrap();
        std::fs::write(
            home.path().join(".khive/.env"),
            format!("{var}=from-file\n"),
        )
        .unwrap();
        std::env::remove_var(var);
        home
    }

    #[test]
    #[serial(khive_dotenv)]
    fn an_agent_actor_process_does_not_load_the_dotenv_file() {
        if crate::test_process::run_in_child() {
            return;
        }
        let var = "KHIVE_DOTENV_PROBE_AGENT_SKIP";
        let home = dotenv_home_with(var);
        for actor in ["agent:example", " Agent:Example "] {
            for source in ["KHIVE_ACTOR", "KHIVE_NAMESPACE", "--actor", "--namespace"] {
                load_khive_dotenv_from(
                    home.path(),
                    &[(source, Some(std::ffi::OsStr::new(actor)))],
                    None,
                );
                assert_eq!(
                    std::env::var_os(var),
                    None,
                    "{source} {actor:?} loaded the file"
                );
            }
        }
        load_khive_dotenv_from(
            home.path(),
            &[("KHIVE_ACTOR", Some(std::ffi::OsStr::new("agent:example")))],
            Some(std::ffi::OsStr::new("1")),
        );
        assert_eq!(
            std::env::var_os(var),
            None,
            "the switch overrode an agent actor"
        );
        for (env_actor, argv_namespace) in [
            (None, "agent:example"),
            (Some("lambda:example"), "agent:example"),
        ] {
            load_khive_dotenv_from(
                home.path(),
                &[
                    ("KHIVE_ACTOR", env_actor.map(std::ffi::OsStr::new)),
                    ("--namespace", Some(std::ffi::OsStr::new(argv_namespace))),
                ],
                None,
            );
            assert_eq!(
                std::env::var_os(var),
                None,
                "--namespace {argv_namespace:?} with KHIVE_ACTOR {env_actor:?} loaded the file"
            );
        }
    }

    #[test]
    #[serial(khive_dotenv)]
    fn the_startup_loader_reads_the_namespace_alias_from_the_environment() {
        if crate::test_process::run_in_child() {
            return;
        }
        let var = "KHIVE_DOTENV_PROBE_STARTUP_NAMESPACE";
        let home = std::path::PathBuf::from(std::env::var_os("HOME").expect("child HOME"));
        std::fs::create_dir_all(home.join(".khive")).unwrap();
        std::fs::write(home.join(".khive/.env"), format!("{var}=from-file\n")).unwrap();
        std::env::remove_var(var);
        std::env::set_var("KHIVE_NAMESPACE", "agent:example");
        load_khive_dotenv();
        let agent = std::env::var_os(var);
        std::env::set_var("KHIVE_NAMESPACE", "lambda:example");
        load_khive_dotenv();
        let non_agent = std::env::var(var);
        // The isolated child must leave its HOME empty.
        std::fs::remove_dir_all(home.join(".khive")).unwrap();
        assert_eq!(agent, None, "KHIVE_NAMESPACE agent:example loaded the file");
        assert_eq!(
            non_agent.as_deref(),
            Ok("from-file"),
            "a non-agent namespace did not load the file"
        );
    }

    #[test]
    fn every_actor_argument_is_read_in_both_spellings_including_after_a_separator() {
        let parse_flag = |args: &[&str], flag: &str| {
            let args: Vec<std::ffi::OsString> = args.iter().map(std::ffi::OsString::from).collect();
            argv_flag_values(&args, flag)
                .into_iter()
                .map(|value| value.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        };
        let parse = |args: &[&str]| parse_flag(args, "--actor");
        assert_eq!(
            parse_flag(&["mcp", "--namespace", "agent:n"], "--namespace"),
            ["agent:n"]
        );
        assert_eq!(
            parse_flag(&["mcp", "--namespace=agent:m"], "--namespace"),
            ["agent:m"]
        );
        assert_eq!(parse(&["mcp", "--actor", "agent:a"]), ["agent:a"]);
        assert_eq!(parse(&["exec", "--actor=agent:b", "stats()"]), ["agent:b"]);
        assert_eq!(
            parse(&[
                "supervisor",
                "launch",
                "--label",
                "d",
                "--",
                "--actor",
                "agent:c"
            ]),
            ["agent:c"]
        );
        assert_eq!(
            parse(&["mcp", "--actor", "lambda:x", "--", "--actor=agent:y"]),
            ["lambda:x", "agent:y"]
        );
        assert!(parse(&["exec", "--actor-x", "agent:d"]).is_empty());
        assert!(parse(&["exec", "--actor"]).is_empty());
        assert!(parse(&["mcp"]).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_equals_spelling_is_kept_whole() {
        use std::os::unix::ffi::OsStringExt;
        let arg = std::ffi::OsString::from_vec(b"--actor=agent:\xff".to_vec());
        let values = argv_flag_values(&["mcp".into(), arg.clone()], "--actor");
        assert_eq!(values, [arg]);
        assert!(khive_dotenv_actor_skip("--actor", &values[0]).is_some());
    }

    #[test]
    #[serial(khive_dotenv)]
    fn a_supervised_agent_daemon_argument_keeps_the_file_out_of_the_supervisor() {
        if crate::test_process::run_in_child() {
            return;
        }
        let var = "KHIVE_DOTENV_PROBE_SUPERVISOR";
        let home = dotenv_home_with(var);
        let args: Vec<std::ffi::OsString> = [
            "supervisor",
            "launch",
            "--label",
            "agent-daemon",
            "--restart-interval-secs",
            "5",
            "--",
            "--actor",
            "agent:example",
        ]
        .iter()
        .map(std::ffi::OsString::from)
        .collect();
        let actors = argv_flag_values(&args, "--actor");
        let identities: Vec<_> = actors
            .iter()
            .map(|v| ("--actor", Some(v.as_os_str())))
            .collect();
        load_khive_dotenv_from(home.path(), &identities, None);
        assert_eq!(
            std::env::var_os(var),
            None,
            "the supervisor loaded the file its agent daemon would inherit"
        );
    }

    #[test]
    #[serial(khive_dotenv)]
    fn a_process_without_an_agent_actor_loads_the_dotenv_file() {
        if crate::test_process::run_in_child() {
            return;
        }
        for (index, actor) in [None, Some("lambda:example"), Some("agentx:example")]
            .into_iter()
            .enumerate()
        {
            let var = format!("KHIVE_DOTENV_PROBE_LOADS_{index}");
            let home = dotenv_home_with(&var);
            load_khive_dotenv_from(
                home.path(),
                &[
                    ("KHIVE_ACTOR", actor.map(std::ffi::OsStr::new)),
                    ("KHIVE_NAMESPACE", actor.map(std::ffi::OsStr::new)),
                ],
                None,
            );
            assert_eq!(
                std::env::var(&var).as_deref(),
                Ok("from-file"),
                "actor {actor:?} did not load the file"
            );
            std::env::remove_var(&var);
        }
    }

    #[test]
    #[serial(khive_dotenv)]
    fn the_load_switch_off_or_unrecognized_skips_the_dotenv_file() {
        if crate::test_process::run_in_child() {
            return;
        }
        for (index, value) in ["0", "false", "OFF", "maybe"].into_iter().enumerate() {
            let var = format!("KHIVE_DOTENV_PROBE_SWITCH_{index}");
            let home = dotenv_home_with(&var);
            load_khive_dotenv_from(
                home.path(),
                &[("KHIVE_ACTOR", Some(std::ffi::OsStr::new("lambda:example")))],
                Some(std::ffi::OsStr::new(value)),
            );
            assert_eq!(
                std::env::var_os(&var),
                None,
                "switch {value:?} loaded the file"
            );
        }
        for (index, value) in ["1", ""].into_iter().enumerate() {
            let var = format!("KHIVE_DOTENV_PROBE_SWITCH_ON_{index}");
            let home = dotenv_home_with(&var);
            load_khive_dotenv_from(home.path(), &[], Some(std::ffi::OsStr::new(value)));
            assert_eq!(
                std::env::var(&var).as_deref(),
                Ok("from-file"),
                "switch {value:?} did not load the file"
            );
            std::env::remove_var(&var);
        }
    }

    fn write_empty_config(dir: &std::path::Path) -> PathBuf {
        let path = dir.join("empty-khive.toml");
        std::fs::write(&path, "").expect("write empty config");
        path
    }

    fn create_v20_fixture(
        path: &std::path::Path,
        legacy: Option<(&str, Option<i64>)>,
    ) -> Option<khive_storage::ContentRef> {
        use khive_db::migrations::{ATTACHMENT_CUTOVER_VERSION, MIGRATIONS};

        let backend =
            khive_db::StorageBackend::sqlite_for_test(path).expect("open V20 fixture backend");
        backend
            .pool()
            .try_writer()
            .expect("open V20 fixture writer")
            .autocommit_sqlite(|conn| {
                conn.execute_batch(
                    "CREATE TABLE _schema_migrations (\
                 version INTEGER PRIMARY KEY, \
                 name TEXT NOT NULL, \
                 applied_at INTEGER NOT NULL\
             ) STRICT;",
                )
            })
            .expect("create V20 ledger");
        for migration in MIGRATIONS
            .iter()
            .filter(|migration| migration.version < ATTACHMENT_CUTOVER_VERSION)
        {
            backend
                .pool()
                .try_writer()
                .expect("open V20 fixture writer")
                .transaction(|conn| {
                    conn.execute_batch(migration.up)
                        .unwrap_or_else(|error| panic!("apply V{}: {error}", migration.version));
                    conn.execute(
                        "INSERT INTO _schema_migrations (version, name, applied_at) \
                 VALUES (?1, ?2, ?3)",
                        (
                            migration.version,
                            migration.name,
                            i64::from(migration.version),
                        ),
                    )
                    .unwrap_or_else(|error| panic!("record V{}: {error}", migration.version));
                    Ok(())
                })
                .expect("commit V20 migration");
        }
        backend
            .pool()
            .try_writer()
            .expect("open V20 fixture writer")
            .autocommit(|conn| {
                Ok(legacy.map(|(entity_type, deleted_at)| {
                    let content_ref = khive_storage::ContentRef::from_hex("a".repeat(64))
                        .expect("canonical legacy ref");
                    conn.execute(
                        "INSERT INTO entities (\
                     id, namespace, kind, entity_type, name, tags, created_at, updated_at, \
                     deleted_at, content_ref\
                 ) VALUES (?1, 'local', 'artifact', ?2, 'legacy fixture', '[]', 1, 1, ?3, ?4)",
                        (
                            uuid::Uuid::new_v4().to_string(),
                            entity_type,
                            deleted_at,
                            content_ref.as_str(),
                        ),
                    )
                    .expect("insert legacy entity");
                    content_ref
                }))
            })
            .expect("seed V20 fixture")
    }

    fn write_topology_config(
        dir: &std::path::Path,
        main: &std::path::Path,
        secondary: Option<(&str, &std::path::Path)>,
    ) -> PathBuf {
        let path = dir.join("topology.toml");
        let mut config = format!(
            "[[backends]]\nname = \"main\"\nkind = \"sqlite\"\npath = {:?}\n",
            main.display().to_string()
        );
        if let Some((name, secondary)) = secondary {
            config.push_str(&format!(
                "\n[[backends]]\nname = {name:?}\nkind = \"sqlite\"\npath = {:?}\n",
                secondary.display().to_string()
            ));
        }
        config.push_str(&format!(
            "\n[storage.blob]\nbackend = \"fs\"\nroot = {:?}\nfloor_bytes = 0\n",
            dir.join("blobs").display().to_string()
        ));
        std::fs::write(&path, config).expect("write topology config");
        path
    }

    #[tokio::test]
    async fn db_move_namespace_applies_the_route_map_to_every_configured_backend() {
        use khive_storage::note::Note;

        let tmp = TempDir::new().expect("temp dir");
        let main = tmp.path().join("main.db");
        let secondary = tmp.path().join("secondary.db");
        let mut seeded = Vec::new();
        for path in [&main, &secondary] {
            let backend =
                khive_db::StorageBackend::sqlite_for_test(path).expect("open fixture backend");
            backend.prepare_core_schema().expect("current schema");
            let note = Note::new("source", "observation", "fixture");
            seeded.push((path.clone(), note.id));
            backend
                .notes()
                .expect("note store")
                .upsert_note(note)
                .await
                .expect("seed note");
        }
        let config =
            write_topology_config(tmp.path(), &main, Some(("secondary", secondary.as_path())));

        cmd_db(DbCommand::MoveNamespace(
            crate::db_move_namespace::DbMoveNamespaceArgs {
                db: None,
                config: Some(config),
                backend: None,
                source: "source".to_string(),
                routes: vec!["note:observation=target".to_string()],
                human: false,
            },
        ))
        .await
        .expect("both configured backends move");

        for (path, id) in seeded {
            let backend =
                khive_db::StorageBackend::sqlite_for_test(&path).expect("reopen fixture backend");
            let note = backend
                .notes()
                .expect("note store")
                .get_note_including_deleted(id)
                .await
                .expect("read note")
                .expect("note is stored");
            assert_eq!(note.namespace, "target", "{}", path.display());
        }
    }

    #[test]
    fn version_surfaces_share_the_compiled_provenance() {
        let command = Args::command();

        assert_eq!(command.get_version(), Some(env!("CARGO_PKG_VERSION")));
        assert_eq!(
            command.get_long_version(),
            Some(khive_runtime::BUILD_VERSION)
        );
        assert!(command
            .render_long_version()
            .contains(khive_runtime::BUILD_INFO.source_revision));
        assert!(command
            .render_long_version()
            .contains(khive_runtime::BUILD_INFO.build_time));
    }

    // A schema check must be read-only: it must not create a missing database,
    // and it must not migrate (mutate) an existing one. Regression for the
    // finding that `db check` ran migrations via the read-only runtime path.
    #[tokio::test]
    async fn db_check_does_not_create_missing_file() {
        let tmp = TempDir::new().expect("temp dir");
        let path = tmp.path().join("missing.db");
        let config = write_empty_config(tmp.path());
        assert!(!path.exists());
        cmd_db_check(DbCheckArgs {
            db: Some(path.display().to_string()),
            config: Some(config),
            backend: None,
            strict: false,
            human: false,
            integrity: false,
        })
        .await
        .expect("db check succeeds on a missing file");
        assert!(!path.exists(), "db check must not create the database file");
    }

    // An explicit `--config` that fails to parse must fail the `kkernel mcp`
    // boot loud — silently defaulting would serve against a config the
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
        panic!(
            "an invalid explicit --config must never reach the tolerant default: {loaded_config:?}"
        );
    }

    // An explicit `--config` naming a nonexistent file must fail loud at the
    // loader — never silently fall through to the discovery tiers (ADR-035).
    // The `Command::Mcp` branch's `Err` arm ("failed to load the explicitly
    // selected config file") carries this case now that the explicit tier is
    // enforced inside `load_with_home_fallback_and_source` itself.
    #[tokio::test]
    async fn mcp_explicit_missing_config_does_not_fall_through_to_discovery() {
        let tmp = TempDir::new().expect("temp dir");
        // Plant a discoverable config in the db-anchored tier
        // (`<db_dir>/.khive/config.toml`). It is the CONTROL proving discovery
        // was NOT consulted: if the explicit tier fell through, discovery
        // would pick this file up and `Ok(Some(...))` would come back instead
        // of the loud missing-file error.
        let anchor_dir = tmp.path().join(".khive");
        std::fs::create_dir_all(&anchor_dir).expect("create discovery anchor dir");
        std::fs::write(anchor_dir.join("config.toml"), "").expect("write discoverable config");
        let missing = tmp.path().join("does-not-exist.toml");
        let db_hint = tmp.path().join("khive.db");

        let error = KhiveConfig::load_with_home_fallback_and_source(Some(&missing), Some(&db_hint))
            .expect_err("an explicit selection naming a missing file must fail loud");
        assert!(
            matches!(
                error,
                khive_runtime::engine_config::ConfigError::ExplicitConfigMissing { .. }
            ),
            "the explicit tier must fail with ExplicitConfigMissing, never fall \
             through to the planted discoverable config: {error:?}"
        );
        let rendered = error.to_string();
        assert!(
            rendered.contains("does-not-exist.toml"),
            "the error must name the missing file the operator selected: {rendered}"
        );
    }

    #[tokio::test]
    async fn db_check_does_not_mutate_existing_db() {
        let tmp = TempDir::new().expect("temp dir");
        let path = tmp.path().join("real.db");
        let config = write_empty_config(tmp.path());
        cmd_db_migrate(DbMigrateArgs {
            db: Some(path.display().to_string()),
            config: Some(config.clone()),
            backend: None,
            dry_run: false,
            check: false,
            human: false,
        })
        .await
        .expect("migrate creates the database");
        // SQLite connection close is deferred, so the migrate above can leave
        // writable `-wal`/`-shm` sidecars behind at this point; the read-only
        // inspection below accepts only the frozen snapshot form.
        #[cfg(unix)]
        {
            khive_storage::test_support::freeze_snapshot_sidecars(&path);
        }
        let before = std::fs::read(&path).expect("read db before check");
        // strict passes only when the db is already current — proves the read sees V1.
        cmd_db_check(DbCheckArgs {
            db: Some(path.display().to_string()),
            config: Some(config),
            backend: None,
            strict: true,
            human: false,
            integrity: false,
        })
        .await
        .expect("db check passes on a current db");
        let after = std::fs::read(&path).expect("read db after check");
        assert_eq!(before, after, "db check must not mutate the database");
    }

    #[tokio::test]
    async fn db_check_strict_rejects_noncanonical_v21_without_mutating_it() {
        let tmp = TempDir::new().expect("temp dir");
        let path = tmp.path().join("corrupt-v21.db");
        let config = write_empty_config(tmp.path());
        let backend =
            khive_db::StorageBackend::sqlite_for_test(&path).expect("open fixture backend");
        backend
            .prepare_core_schema()
            .expect("prepare canonical V21");
        {
            let writer = backend.pool().try_writer().expect("tamper V21 fixture");
            writer
                .autocommit_sqlite(|conn| conn.execute("DELETE FROM attachment_cutover_state", []))
                .expect("remove completion marker");
            backend
                .pool()
                .try_checkpoint_nowait()
                .expect("checkpoint guard")
                .truncate()
                .expect("checkpoint tampered fixture");
        }
        drop(backend);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for suffix in ["-wal", "-shm"] {
                let mut name = path.file_name().unwrap().to_os_string();
                name.push(suffix);
                let sidecar = path.parent().unwrap().join(name);
                if sidecar.exists() {
                    let mut permissions = std::fs::metadata(&sidecar).unwrap().permissions();
                    permissions.set_mode(0o444);
                    std::fs::set_permissions(&sidecar, permissions).unwrap();
                }
            }
        }
        let before = std::fs::read(&path).expect("read corrupt fixture");

        let error = cmd_db_check(DbCheckArgs {
            db: Some(path.display().to_string()),
            config: Some(config),
            backend: None,
            strict: true,
            human: false,
            integrity: false,
        })
        .await
        .expect_err("MAX(version)=21 cannot hide missing physical cutover state");
        assert!(
            error.to_string().contains("attachment cutover"),
            "unexpected strict-check error: {error:#}"
        );
        assert_eq!(
            before,
            std::fs::read(&path).expect("read fixture after check"),
            "strict validation must remain read-only"
        );
    }

    #[tokio::test]
    async fn db_check_strict_integrity_rejects_a_corrupt_index_without_mutating_it() {
        let tmp = TempDir::new().expect("temp dir");
        let path = tmp.path().join("corrupt-index.db");
        let config = write_empty_config(tmp.path());
        let backend =
            khive_db::StorageBackend::sqlite_for_test(&path).expect("open fixture backend");
        backend
            .prepare_core_schema()
            .expect("prepare current schema");
        drop(backend);
        {
            // Point index `i` at the empty index tree of `e`, so every row of `t`
            // is missing from its index while the schema itself stays current.
            let conn = rusqlite::Connection::open(&path).expect("reopen fixture");
            conn.execute_batch(
                "CREATE TABLE t (a INTEGER); CREATE INDEX i ON t (a); \
                 CREATE TABLE e (a INTEGER); CREATE INDEX ie ON e (a); \
                 INSERT INTO t (a) VALUES (1), (2), (3);",
            )
            .expect("fixture tables");
            let empty_root: i64 = conn
                .query_row(
                    "SELECT rootpage FROM sqlite_schema WHERE name = 'ie'",
                    [],
                    |row| row.get(0),
                )
                .expect("root page of ie");
            conn.execute_batch("PRAGMA writable_schema = ON;")
                .expect("writable schema");
            conn.execute("DELETE FROM sqlite_schema WHERE name = 'ie'", [])
                .expect("drop ie from the schema");
            conn.execute(
                "UPDATE sqlite_schema SET rootpage = ?1 WHERE name = 'i'",
                [empty_root],
            )
            .expect("repoint i");
            conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
                .expect("checkpoint fixture");
        }
        let before = std::fs::read(&path).expect("read corrupt fixture");
        let check = |integrity| DbCheckArgs {
            db: Some(path.display().to_string()),
            config: Some(config.clone()),
            backend: None,
            strict: true,
            human: false,
            integrity,
        };

        // Control: the schema check alone passes, so the refusal below is the
        // integrity check's and not the schema's.
        cmd_db_check(check(false))
            .await
            .expect("the schema is current; only an index is corrupt");
        let error = cmd_db_check(check(true))
            .await
            .expect_err("--strict --integrity must refuse a corrupt index");
        assert!(
            error.to_string().contains("integrity check failed"),
            "unexpected strict-check error: {error:#}"
        );
        assert_eq!(
            before,
            std::fs::read(&path).expect("read fixture after check"),
            "an integrity check must remain read-only"
        );
    }

    #[tokio::test]
    async fn db_check_main_includes_every_secondary_prerequisite() {
        let tmp = TempDir::new().expect("temp dir");
        let main = tmp.path().join("main.db");
        let secondary = tmp.path().join("secondary.db");
        let main_backend =
            khive_db::StorageBackend::sqlite_for_test(&main).expect("open main fixture");
        main_backend
            .prepare_core_schema()
            .expect("prepare current main fixture");
        drop(main_backend);
        create_v20_fixture(&secondary, None);
        let config =
            write_topology_config(tmp.path(), &main, Some(("secondary", secondary.as_path())));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for path in [&main, &secondary] {
                for suffix in ["-wal", "-shm"] {
                    let mut name = path.file_name().unwrap().to_os_string();
                    name.push(suffix);
                    let sidecar = path.parent().unwrap().join(name);
                    if sidecar.exists() {
                        let mut permissions = std::fs::metadata(&sidecar).unwrap().permissions();
                        permissions.set_mode(0o444);
                        std::fs::set_permissions(&sidecar, permissions).unwrap();
                    }
                }
            }
        }

        let error = cmd_db_check(DbCheckArgs {
            db: None,
            config: Some(config),
            backend: Some(BackendId::MAIN.to_string()),
            strict: true,
            human: false,
            integrity: false,
        })
        .await
        .expect_err("a current main cannot hide a behind secondary prerequisite");
        let rendered = format!("{error:#}");
        assert!(rendered.contains("secondary"), "{rendered}");
        assert!(rendered.contains("V20"), "{rendered}");
    }

    #[tokio::test]
    async fn db_migrate_runs_the_application_assisted_v21_cutover() {
        use khive_db::migrations::{ATTACHMENT_CUTOVER_VERSION, MIGRATIONS};
        use khive_db::StorageBackend;
        use khive_storage::ContentRef;

        let tmp = TempDir::new().expect("temp dir");
        let path = tmp.path().join("legacy-v20.db");
        let config = write_empty_config(tmp.path());
        let entity_id = uuid::Uuid::new_v4();
        let content_ref = ContentRef::from_hex("a".repeat(64)).expect("canonical fixture ref");

        let backend = StorageBackend::sqlite_for_test(&path).expect("open V20 fixture backend");
        {
            backend
                .pool()
                .try_writer()
                .expect("V20 fixture writer")
                .autocommit_sqlite(|conn| {
                    conn.execute_batch(
                        "CREATE TABLE _schema_migrations (\
                     version INTEGER PRIMARY KEY, \
                     name TEXT NOT NULL, \
                     applied_at INTEGER NOT NULL\
                 ) STRICT;",
                    )
                })
                .expect("create V20 migration ledger");
            for migration in MIGRATIONS
                .iter()
                .filter(|migration| migration.version < ATTACHMENT_CUTOVER_VERSION)
            {
                backend
                    .pool()
                    .try_writer()
                    .expect("V20 fixture writer")
                    .transaction(|conn| {
                        conn.execute_batch(migration.up).unwrap_or_else(|error| {
                            panic!("apply V{}: {error}", migration.version)
                        });
                        conn.execute(
                            "INSERT INTO _schema_migrations (version, name, applied_at) \
                     VALUES (?1, ?2, ?3)",
                            (
                                migration.version,
                                migration.name,
                                i64::from(migration.version),
                            ),
                        )
                        .unwrap_or_else(|error| panic!("record V{}: {error}", migration.version));
                        Ok(())
                    })
                    .expect("commit V20 fixture migration");
            }
            backend
                .pool()
                .try_writer()
                .expect("V20 fixture writer")
                .autocommit_sqlite(|conn| {
                    conn.execute(
                        "INSERT INTO entities (\
                     id, namespace, kind, entity_type, name, tags, created_at, updated_at, \
                     content_ref\
                 ) VALUES (?1, 'local', 'artifact', 'visual_asset', 'legacy visual', '[]', \
                     1, 1, ?2)",
                        (entity_id.to_string(), content_ref.as_str()),
                    )
                })
                .expect("insert legacy attachment-bearing entity");
        }
        drop(backend);

        cmd_db_migrate(DbMigrateArgs {
            db: Some(path.display().to_string()),
            config: Some(config),
            backend: None,
            dry_run: false,
            check: false,
            human: false,
        })
        .await
        .expect("admin migrate must coordinate V21 rather than stop at V20");

        let migrated = StorageBackend::sqlite_for_test(&path).expect("reopen migrated database");
        assert_eq!(
            migrated.prepare_core_schema().unwrap(),
            khive_db::migrations::latest_schema_version()
        );
        let attachment = migrated
            .attachments()
            .expect("V21 attachment store")
            .get_attachment(entity_id, "content")
            .await
            .unwrap()
            .expect("legacy content role must be backfilled");
        assert_eq!(attachment.content_ref, content_ref);
    }

    #[tokio::test]
    async fn db_migrate_preflights_soft_deleted_secondary_before_advancing_main() {
        use khive_db::migrations::{AttachmentCutoverStatus, ATTACHMENT_CUTOVER_VERSION};

        let tmp = TempDir::new().expect("temp dir");
        let main = tmp.path().join("main.db");
        let secondary = tmp.path().join("secondary.db");
        create_v20_fixture(&main, None);
        create_v20_fixture(&secondary, Some(("visual_asset", Some(9))));
        let config =
            write_topology_config(tmp.path(), &main, Some(("secondary", secondary.as_path())));

        let error = cmd_db_migrate(DbMigrateArgs {
            db: None,
            config: Some(config.clone()),
            backend: None,
            dry_run: false,
            check: false,
            human: false,
        })
        .await
        .expect_err("secondary liveness must block main cutover");
        let rendered = format!("{error:#}");
        assert!(rendered.contains("secondary"), "{rendered}");

        let main_backend =
            khive_db::StorageBackend::sqlite_for_test(&main).expect("inspect blocked main backend");
        assert_eq!(
            main_backend.schema_version().unwrap(),
            ATTACHMENT_CUTOVER_VERSION - 1,
            "main must remain V20 when secondary inventory fails"
        );
        assert_eq!(
            main_backend.attachment_cutover_status().unwrap(),
            AttachmentCutoverStatus::Pending
        );
        drop(main_backend);

        let secondary_backend = khive_db::StorageBackend::sqlite_for_test(&secondary)
            .expect("curate blocked secondary");
        secondary_backend
            .pool()
            .try_writer()
            .expect("secondary writer")
            .autocommit_sqlite(|conn| conn.execute("UPDATE entities SET content_ref = NULL", []))
            .expect("relocate legacy secondary attachment authority");
        drop(secondary_backend);

        cmd_db_migrate(DbMigrateArgs {
            db: None,
            config: Some(config),
            backend: None,
            dry_run: false,
            check: false,
            human: false,
        })
        .await
        .expect("curated topology must complete secondary then main");
        for path in [&secondary, &main] {
            let backend = khive_db::StorageBackend::sqlite_for_test(path)
                .expect("inspect completed topology backend");
            assert_eq!(
                backend.schema_version().unwrap(),
                khive_db::migrations::latest_schema_version()
            );
            assert_eq!(
                backend.attachment_cutover_status().unwrap(),
                AttachmentCutoverStatus::Complete
            );
        }
    }

    #[tokio::test]
    async fn db_migrate_named_secondary_does_not_advance_main() {
        use khive_db::migrations::ATTACHMENT_CUTOVER_VERSION;

        let tmp = TempDir::new().expect("temp dir");
        let main = tmp.path().join("main.db");
        let secondary = tmp.path().join("secondary.db");
        create_v20_fixture(&main, None);
        create_v20_fixture(&secondary, None);
        let config =
            write_topology_config(tmp.path(), &main, Some(("secondary", secondary.as_path())));

        cmd_db_migrate(DbMigrateArgs {
            db: None,
            config: Some(config),
            backend: Some("secondary".to_string()),
            dry_run: false,
            check: false,
            human: false,
        })
        .await
        .expect("named empty secondary migration");

        let main_backend = khive_db::StorageBackend::sqlite_for_test(&main).unwrap();
        let secondary_backend = khive_db::StorageBackend::sqlite_for_test(&secondary).unwrap();
        assert_eq!(
            main_backend.schema_version().unwrap(),
            ATTACHMENT_CUTOVER_VERSION - 1
        );
        assert_eq!(
            secondary_backend.schema_version().unwrap(),
            khive_db::migrations::latest_schema_version()
        );
    }

    #[tokio::test]
    async fn db_migrate_unknown_backend_creates_no_database() {
        let tmp = TempDir::new().expect("temp dir");
        let main = tmp.path().join("missing-main.db");
        let secondary = tmp.path().join("missing-secondary.db");
        let config =
            write_topology_config(tmp.path(), &main, Some(("secondary", secondary.as_path())));

        let error = cmd_db_migrate(DbMigrateArgs {
            db: None,
            config: Some(config),
            backend: Some("missing".to_string()),
            dry_run: false,
            check: false,
            human: false,
        })
        .await
        .expect_err("unknown selector must fail before opening topology");
        let rendered = format!("{error:#}");
        assert!(rendered.contains("unknown backend"), "{rendered}");
        assert!(!main.exists());
        assert!(!secondary.exists());
    }

    #[tokio::test]
    async fn db_migrate_one_declared_main_uses_its_configured_path() {
        let tmp = TempDir::new().expect("temp dir");
        let main = tmp.path().join("declared-main.db");
        create_v20_fixture(&main, None);
        let config = write_topology_config(tmp.path(), &main, None);

        cmd_db_migrate(DbMigrateArgs {
            db: None,
            config: Some(config),
            backend: None,
            dry_run: false,
            check: false,
            human: false,
        })
        .await
        .expect("one declared main must use topology path");
        let backend = khive_db::StorageBackend::sqlite_for_test(&main).unwrap();
        assert_eq!(
            backend.schema_version().unwrap(),
            khive_db::migrations::latest_schema_version()
        );
    }

    // --- `-e` quick-shot shortcut for `exec` ---

    #[test]
    fn exec_shortcut_short_flag_parses_ops() {
        let args = Args::parse_from(["kkernel", "-e", "stats()"]);
        assert_eq!(args.exec.as_deref(), Some("stats()"));
        assert!(args.command.is_none());
    }

    #[test]
    fn exec_shortcut_long_flag_parses_ops() {
        let args = Args::parse_from(["kkernel", "--exec", "stats()"]);
        assert_eq!(args.exec.as_deref(), Some("stats()"));
        assert!(args.command.is_none());
    }

    // `-e` and a subcommand both parse fine individually at the clap level
    // (clap has no way to declare a `#[command(subcommand)]` field as a
    // `conflicts_with` target — see `resolve_command_result`'s doc comment),
    // so `kkernel -e 'x()' exec 'y()'` parses into `Args { exec: Some(..),
    // command: Some(..) }` without a clap-level error. The conflict is instead
    // enforced by `resolve_command_result`, exercised directly below (its
    // process-exiting `main()` wrapper, `resolve_command`, is not unit-testable).
    #[test]
    fn exec_shortcut_conflicts_with_subcommand() {
        let args = Args::parse_from(["kkernel", "-e", "stats()", "exec", "other()"]);
        assert!(args.exec.is_some());
        assert!(args.command.is_some());

        let result = resolve_command_result(args.exec, args.command);
        assert!(matches!(result, Err(ResolveCommandError::Conflict)));
    }

    #[test]
    fn exec_shortcut_conflicts_with_subcommand_reverse_order() {
        // Subcommand first, -e after — still rejected, though for a different
        // reason than the `-e ... exec ...` order above: once `exec` starts
        // consuming tokens, `-e` is not one of `ExecArgs`'s own flags, so this
        // is a genuine clap-level "unexpected argument" parse error rather than
        // reaching `resolve_command_result`'s conflict branch. Either order is
        // still rejected, which is the acceptance-relevant behavior.
        let bare = Args::try_parse_from(["kkernel", "pack", "list"]);
        assert!(bare.is_ok(), "a bare subcommand alone must still parse");

        let result = Args::try_parse_from(["kkernel", "exec", "other()", "-e", "stats()"]);
        assert!(
            result.is_err(),
            "-e after a subcommand's own args must be rejected"
        );
    }

    #[test]
    fn resolve_command_result_missing_when_neither_given() {
        let args = Args::parse_from(["kkernel"]);
        let result = resolve_command_result(args.exec, args.command);
        assert!(matches!(result, Err(ResolveCommandError::Missing)));
    }

    #[test]
    fn supervisor_subcommands_parse_through_the_full_cli() {
        for tail in [
            vec![
                "launch",
                "--label",
                "job",
                "--restart-interval-secs",
                "10",
                "--",
                "--no-embed",
            ],
            vec!["release", "--label", "job"],
        ] {
            let parsed = Args::try_parse_from(
                ["kkernel", "--log", "error", "supervisor"]
                    .into_iter()
                    .chain(tail),
            )
            .unwrap();
            assert_eq!(parsed.log, "error");
            assert!(matches!(parsed.command, Some(Command::Supervisor(_))));
        }
    }

    #[test]
    fn resolve_command_result_exec_only_maps_to_exec_command() {
        let args = Args::parse_from(["kkernel", "-e", "stats()"]);
        let result = resolve_command_result(args.exec, args.command);
        match result {
            Ok(Command::Exec(e)) => assert_eq!(e.ops.as_deref(), Some("stats()")),
            other => panic!("expected Ok(Command::Exec), got {other:?}"),
        }
    }

    #[test]
    fn exec_shortcut_maps_to_same_ops_as_exec_subcommand() {
        // `-e '<ops>'` must produce the identical ExecArgs the `exec` subcommand
        // itself would parse from `exec '<ops>'` — the resolution logic in
        // `main()` builds this via `exec::ExecArgs::parse_from(["exec", "--", &ops])`.
        let via_shortcut = match resolve_command_result(Some("stats()".into()), None) {
            Ok(Command::Exec(e)) => e,
            other => panic!("expected Ok(Command::Exec), got {other:?}"),
        };
        let via_subcommand = match Args::parse_from(["kkernel", "exec", "stats()"]).command {
            Some(Command::Exec(e)) => e,
            other => panic!("expected Command::Exec, got {other:?}"),
        };
        assert_eq!(via_shortcut.ops, via_subcommand.ops);
        assert_eq!(via_shortcut.db, via_subcommand.db);
        assert_eq!(via_shortcut.namespace, via_subcommand.namespace);
        assert_eq!(via_shortcut.presentation, via_subcommand.presentation);
    }

    #[test]
    fn exec_shortcut_flag_like_ops_binds_as_ops_not_as_exec_flag() {
        // Regression: without the `--` separator
        // in the synthetic argv, `-e '--pending-events'` reparsed as exec's
        // `--pending-events` FLAG (running the pending-event drain with no ops)
        // instead of binding as the OPS value.
        let resolved = match resolve_command_result(Some("--pending-events".into()), None) {
            Ok(Command::Exec(e)) => e,
            other => panic!("expected Ok(Command::Exec), got {other:?}"),
        };
        assert_eq!(resolved.ops.as_deref(), Some("--pending-events"));
        assert!(!resolved.pending_events);
    }

    #[test]
    fn bare_invocation_without_exec_or_subcommand_is_not_a_valid_parse_state() {
        // clap itself allows `kkernel` with neither -e nor a subcommand to parse
        // (both are optional at the clap level); main() is what turns that into
        // an error via `Args::command().error(...).exit()`. This test pins the
        // parse-level shape that main() branches on.
        let args = Args::parse_from(["kkernel"]);
        assert!(args.exec.is_none());
        assert!(args.command.is_none());
    }

    // --- #603: multi-backend boot path consolidation ---
    //
    // Both multi-backend boot paths — `khive_mcp::serve::build_server_multi_backend`
    // (the plain `kkernel mcp` path, no coordinator) and this crate's
    // `build_multi_backend_server_with_coordinator` (the `Command::Mcp` coordinator
    // branch) — now finish through the SAME shared constructor
    // (`khive_mcp::serve::build_server_from_multi_backend_registry`). Before #603,
    // the coordinator branch hand-copied registry assembly, the output-format
    // resolution, and the checkpoint-pool wiring inline in `main()`, and missed
    // wiring three times as each was patched independently (#503, ADR-078, #601).
    // This test drives BOTH real production entry points (not a hand-reimplementation
    // of either) against the same config and asserts their `WiringSurface`s match —
    // the regression this consolidation exists to prevent is exactly two boot paths
    // silently drifting apart again.

    fn base_multi_backend_runtime_config() -> RuntimeConfig {
        use khive_runtime::Namespace;
        // Callers that construct a server with no explicit DB override must be
        // `#[serial]`: both this resolver and the construction guard read the
        // process-wide HOME, which another CLI test deliberately mutates.
        RuntimeConfig {
            // Matches what `resolve_runtime_config` would set for a `--db`-unset
            // invocation (the `cli_db_override: None` every call site below
            // passes) — `build_server_multi_backend`'s db-anchor consistency
            // guard requires `db_path` to agree with `resolve_db_anchor` for
            // the same input.
            db_path: khive_runtime::resolve_db_anchor(None),
            default_namespace: Namespace::parse("local").expect("valid namespace"),
            embedding_model: None,
            additional_embedding_models: vec![],
            packs: vec!["kg".to_string()],
            backend_id: BackendId::main(),
            ..RuntimeConfig::default()
        }
    }

    fn single_main_backend_config(
        kind: khive_runtime::BackendKind,
        path: Option<PathBuf>,
    ) -> KhiveConfig {
        KhiveConfig {
            backends: vec![khive_runtime::BackendConfig {
                name: "main".to_string(),
                kind,
                path,
                cache_mb: None,
                journal_mode: None,
                wal_ceiling_bytes: None,
                disk_reserve_bytes: None,
                disk_guard_deadline_ms: None,
                served_kinds: None,
                read_only: false,
            }],
            ..KhiveConfig::default()
        }
    }

    #[test]
    fn coordinator_registry_copies_backend_served_kind_declarations() {
        let mut khive_cfg = single_main_backend_config(khive_runtime::BackendKind::Memory, None);
        khive_cfg.backends[0].served_kinds = Some(std::collections::BTreeSet::from([
            khive_types::SubstrateKind::Note,
            khive_types::SubstrateKind::Entity,
        ]));
        let runtimes = std::collections::HashMap::from([(
            "kg".to_string(),
            Arc::new(KhiveRuntime::memory().expect("memory runtime")),
        )]);

        let registry = coordinator_backend_registry(&runtimes, &khive_cfg)
            .expect("valid coordinator registry");
        let main = registry
            .get(&BackendId::main())
            .expect("main backend registered");
        assert!(main.serves(khive_types::SubstrateKind::Note));
        assert!(main.serves(khive_types::SubstrateKind::Entity));
        assert!(!main.serves(khive_types::SubstrateKind::Event));
    }

    #[test]
    fn coordinator_registry_rejects_coverage_from_an_unused_backend() {
        let khive_cfg: KhiveConfig = toml::from_str(
            r#"
[[backends]]
name = "main"
kind = "memory"
served_kinds = ["event"]

[[backends]]
name = "unused"
kind = "memory"
served_kinds = ["note", "entity"]
"#,
        )
        .expect("parse config");
        khive_cfg.validate().expect("declared coverage is complete");
        let runtimes = std::collections::HashMap::from([(
            "comm".to_string(),
            Arc::new(KhiveRuntime::memory().expect("memory runtime")),
        )]);
        let error = coordinator_backend_registry(&runtimes, &khive_cfg)
            .err()
            .expect("an unused declaration cannot supply runtime search coverage");
        assert!(matches!(
            error.downcast_ref::<crate::coordinator::BackendRegistrationError>(),
            Some(crate::coordinator::BackendRegistrationError::MissingSearchKinds { kinds, backend_ids })
                if kinds == &vec![khive_types::SubstrateKind::Note, khive_types::SubstrateKind::Entity]
                    && backend_ids == &vec![BackendId::main()]
        ));
    }

    #[test]
    fn coordinator_registry_uses_stable_pack_order_and_main_primary() {
        let khive_cfg: KhiveConfig = toml::from_str(
            r#"
[[backends]]
name = "archive"
kind = "memory"
served_kinds = ["event"]

[[backends]]
name = "main"
kind = "memory"

[packs.comm]
backend = "archive"
no_embed = true
"#,
        )
        .expect("parse config");
        khive_cfg.validate().expect("valid event-only secondary");
        let first = Arc::new(KhiveRuntime::memory().expect("first runtime"));
        let second = Arc::new(KhiveRuntime::memory().expect("second runtime"));
        let entries = [
            ("memory".to_string(), Arc::clone(&second)),
            ("kg".to_string(), Arc::clone(&first)),
            ("comm".to_string(), Arc::clone(&second)),
        ];
        for attempt in 0..32 {
            let mut entries = entries.to_vec();
            if attempt % 2 == 1 {
                entries.reverse();
            }
            let runtimes = entries.into_iter().collect();
            let registry = coordinator_backend_registry(&runtimes, &khive_cfg).unwrap();
            assert_eq!(registry.len(), 2);
            let main = registry.primary().expect("primary backend");
            assert_eq!(main.id, BackendId::main());
            assert!(
                Arc::ptr_eq(&main.runtime, &first),
                "stable pack-name tie-break"
            );
            assert!(!registry
                .get(&BackendId::parse("archive").unwrap())
                .unwrap()
                .serves(khive_types::SubstrateKind::Note));
        }
    }

    struct RegistryTestEmbedder;

    #[async_trait::async_trait]
    impl lattice_embed::EmbeddingService for RegistryTestEmbedder {
        async fn embed(
            &self,
            texts: &[String],
            model: lattice_embed::EmbeddingModel,
        ) -> Result<Vec<Vec<f32>>, lattice_embed::EmbedError> {
            Ok(texts
                .iter()
                .map(|_| vec![1.0; model.dimensions()])
                .collect())
        }

        fn supports_model(&self, model: lattice_embed::EmbeddingModel) -> bool {
            model == lattice_embed::EmbeddingModel::AllMiniLmL6V2
        }

        fn name(&self) -> &'static str {
            "coordinator-registry-test-embedder"
        }
    }

    #[async_trait::async_trait]
    impl khive_runtime::EmbedderProvider for RegistryTestEmbedder {
        fn name(&self) -> &str {
            "all-minilm-l6-v2"
        }

        fn dimensions(&self) -> usize {
            lattice_embed::EmbeddingModel::AllMiniLmL6V2.dimensions()
        }

        async fn build(
            &self,
        ) -> khive_runtime::RuntimeResult<Arc<dyn lattice_embed::EmbeddingService>> {
            Ok(Arc::new(Self))
        }
    }

    #[tokio::test]
    #[serial(config_ledger)]
    async fn coordinator_registry_preserves_vector_search_on_a_shared_no_embed_backend() {
        let mut khive_cfg = single_main_backend_config(khive_runtime::BackendKind::Memory, None);
        khive_cfg.packs.insert(
            "comm".to_string(),
            khive_runtime::PackConfig {
                backend: "main".to_string(),
                verbs_disabled: Vec::new(),
                no_embed: true,
            },
        );
        let multi = khive_mcp::serve::build_registry_for_multi_backend(
            RuntimeConfig {
                db_path: None,
                embedding_model: Some(lattice_embed::EmbeddingModel::AllMiniLmL6V2),
                packs: vec!["comm".to_string(), "kg".to_string()],
                actor_id: Some("backend-config-test".to_string()),
                ..RuntimeConfig::no_embeddings()
            },
            &khive_cfg,
            Some(":memory:"),
        )
        .await
        .expect("build shared backend with mixed embedding settings");
        let embedded = &multi.per_pack_runtimes["kg"];
        let no_embed = &multi.per_pack_runtimes["comm"];
        embedded
            .replace_bound_embedder_for_test(RegistryTestEmbedder)
            .expect("the configured model is bound at startup, so the test backend replaces it");
        let namespace = khive_runtime::Namespace::local();
        let token = embedded.authorize(namespace.clone()).unwrap();
        let note = embedded
            .create_note(
                &token,
                "observation",
                Some("vector candidate"),
                "stored content",
                None,
                None,
                vec![],
            )
            .await
            .expect("write embedded note");
        let token = no_embed.authorize(namespace.clone()).unwrap();
        no_embed
            .create_note(
                &token,
                "observation",
                Some("text candidate"),
                "other content",
                None,
                None,
                vec![],
            )
            .await
            .expect("write without embedding");
        let request = khive_pack_kg::handlers::ValidatedSearchRequest::from_value(
            serde_json::json!({ "kind": "note", "query": "unmatchedneedle", "limit": 10 }),
            &multi.registry,
        )
        .expect("valid search");

        let (_, control_hits, _) = SubstrateCoordinator::single(Arc::clone(no_embed))
            .fan_out_search(&request, &namespace)
            .await
            .expect("active search succeeds");
        assert!(
            control_hits.is_empty(),
            "text-only handle cannot find a vector-only match"
        );

        for _ in 0..32 {
            let runtimes = multi
                .per_pack_runtimes
                .iter()
                .map(|(name, runtime)| (name.clone(), Arc::clone(runtime)))
                .collect();
            let registry = coordinator_backend_registry(&runtimes, &khive_cfg).unwrap();
            assert_eq!(registry.len(), 1);
            assert!(Arc::ptr_eq(&registry.primary().unwrap().runtime, embedded));
        }
        let registry = coordinator_backend_registry(&multi.per_pack_runtimes, &khive_cfg).unwrap();
        let (_, hits, outcomes) = SubstrateCoordinator::new(registry)
            .fan_out_search(&request, &namespace)
            .await
            .expect("active search succeeds");
        assert!(outcomes
            .iter()
            .all(|outcome| outcome.error.is_none() && outcome.vector_error.is_none()));
        assert_eq!(hits.len(), 1, "the no_embed write must have no vector row");
        assert_eq!(hits[0].note_id, note.id);
        assert_eq!(hits[0].source, khive_runtime::SearchSource::Vector);
        assert!(
            !no_embed.vector_arm_selected(),
            "registration preserves pack write settings"
        );
    }

    /// File-backed main: both boot paths must agree on every `WiringSurface`
    /// field — in particular, both must wire a checkpoint pool (#601/#604).
    #[tokio::test]
    #[serial]
    async fn multi_backend_boot_paths_share_identical_wiring_surface_file_backed() {
        if crate::test_process::run_in_child() {
            return;
        }

        let dir = TempDir::new().expect("temp dir");
        let main_path = dir.path().join("main.db");
        let khive_cfg =
            single_main_backend_config(khive_runtime::BackendKind::Sqlite, Some(main_path));

        let plain_server = khive_mcp::serve::build_server_multi_backend(
            base_multi_backend_runtime_config(),
            &khive_cfg,
            None,
        )
        .await
        .expect("plain multi-backend boot must succeed");

        let (coordinator_server, _schedule_rt) = build_multi_backend_server_with_coordinator(
            base_multi_backend_runtime_config(),
            &khive_cfg,
            None,
        )
        .await
        .expect("kkernel coordinator-attached multi-backend boot must succeed");

        let plain_surface = khive_mcp::serve::WiringSurface::capture(&plain_server);
        let coordinator_surface = khive_mcp::serve::WiringSurface::capture(&coordinator_server);

        assert_eq!(
            plain_surface, coordinator_surface,
            "the plain multi-backend boot path and kkernel's coordinator-attached \
             boot path must produce an identical wiring surface for the same config"
        );
        assert!(
            plain_surface.has_checkpoint_pool,
            "file-backed main must wire a checkpoint pool on both paths"
        );
    }

    /// In-memory main: both paths must agree that no checkpoint pool is wired
    /// (checkpoint_once must never run on a non-WAL connection).
    #[tokio::test]
    #[serial]
    async fn multi_backend_boot_paths_share_identical_wiring_surface_in_memory() {
        let khive_cfg = single_main_backend_config(khive_runtime::BackendKind::Memory, None);

        let plain_server = khive_mcp::serve::build_server_multi_backend(
            base_multi_backend_runtime_config(),
            &khive_cfg,
            None,
        )
        .await
        .expect("plain multi-backend boot must succeed");

        let (coordinator_server, _schedule_rt) = build_multi_backend_server_with_coordinator(
            base_multi_backend_runtime_config(),
            &khive_cfg,
            None,
        )
        .await
        .expect("kkernel coordinator-attached multi-backend boot must succeed");

        let plain_surface = khive_mcp::serve::WiringSurface::capture(&plain_server);
        let coordinator_surface = khive_mcp::serve::WiringSurface::capture(&coordinator_server);

        assert_eq!(
            plain_surface, coordinator_surface,
            "the plain multi-backend boot path and kkernel's coordinator-attached \
             boot path must produce an identical wiring surface for the same config"
        );
        assert!(
            !plain_surface.has_checkpoint_pool,
            "in-memory main must never carry a checkpoint pool on either path"
        );
    }

    /// #613 non-vacuous output-format parity check — see
    /// `crates/kkernel/docs/coordinator.md#kkernel-mainrs--coordinator-attached-boot-path`.
    #[tokio::test]
    #[serial]
    async fn multi_backend_boot_paths_share_identical_non_default_output_format() {
        if crate::test_process::run_in_child() {
            return;
        }

        // RAII guard: snapshots KHIVE_OUTPUT_FORMAT, clears it, and restores the
        // original value (or leaves it removed) on drop — including on panic, so
        // a failing assertion or an unexpected constructor error never leaks the
        // cleared env var to later #[serial] tests. Mirrors `EmailEnvGuard` in
        // `khive-mcp/src/serve.rs` (#603, PR #613:
        // the prior manual save/clear/restore only ran on the success path).
        struct OutputFormatEnvGuard {
            prev: Option<String>,
        }

        impl OutputFormatEnvGuard {
            fn clear() -> Self {
                let prev = std::env::var("KHIVE_OUTPUT_FORMAT").ok();
                std::env::remove_var("KHIVE_OUTPUT_FORMAT");
                Self { prev }
            }
        }

        impl Drop for OutputFormatEnvGuard {
            fn drop(&mut self) {
                match &self.prev {
                    Some(v) => std::env::set_var("KHIVE_OUTPUT_FORMAT", v),
                    None => std::env::remove_var("KHIVE_OUTPUT_FORMAT"),
                }
            }
        }

        let _env_guard = OutputFormatEnvGuard::clear();

        let mut khive_cfg = single_main_backend_config(khive_runtime::BackendKind::Memory, None);
        khive_cfg.runtime.default_output_format = Some(khive_runtime::OutputFormat::Table);

        let plain_server = khive_mcp::serve::build_server_multi_backend(
            base_multi_backend_runtime_config(),
            &khive_cfg,
            None,
        )
        .await
        .expect("plain multi-backend boot must succeed");

        let (coordinator_server, _schedule_rt) = build_multi_backend_server_with_coordinator(
            base_multi_backend_runtime_config(),
            &khive_cfg,
            None,
        )
        .await
        .expect("kkernel coordinator-attached multi-backend boot must succeed");

        let plain_surface = khive_mcp::serve::WiringSurface::capture(&plain_server);
        let coordinator_surface = khive_mcp::serve::WiringSurface::capture(&coordinator_server);

        assert_eq!(
            plain_surface, coordinator_surface,
            "the plain multi-backend boot path and kkernel's coordinator-attached \
             boot path must produce an identical wiring surface for the same config"
        );
        assert_eq!(
            plain_surface.output_format,
            khive_runtime::OutputFormat::Table,
            "both paths must resolve the configured non-default [runtime].default_output_format \
             (Table), not silently fall back to the builtin Json default — this is the exact \
             ADR-078 regression class the parity test exists to catch"
        );

        // `_env_guard` is dropped here (or on unwind, whichever comes first),
        // restoring KHIVE_OUTPUT_FORMAT regardless of assertion outcome.
    }

    /// db-anchor consistency guard applies at the coordinator choke point too —
    /// see `crates/kkernel/docs/coordinator.md#kkernel-mainrs--coordinator-attached-boot-path`.
    #[tokio::test]
    async fn coordinator_boundary_rejects_diverging_db_path() {
        let args_db = "/tmp/khive-coordinator-guard-real.db";
        let wrong_path = std::path::PathBuf::from("/tmp/khive-coordinator-guard-wrong.db");

        let base_cfg = RuntimeConfig {
            db_path: Some(wrong_path.clone()),
            ..base_multi_backend_runtime_config()
        };
        let khive_cfg = KhiveConfig::default();

        let db_anchor = khive_runtime::resolve_db_anchor(Some(args_db));
        let result = build_multi_backend_server_with_coordinator_and_db_anchor(
            base_cfg,
            &khive_cfg,
            Some(args_db),
            db_anchor.as_deref(),
        )
        .await;

        let err = match result {
            Ok(_) => panic!(
                "a resolved db_path diverging from the canonical anchor must be rejected \
                 at the coordinator-attached construction boundary"
            ),
            Err(e) => e,
        };
        let msg = err.to_string();
        let anchor =
            khive_runtime::resolve_db_anchor(Some(args_db)).expect("explicit path always anchors");
        assert!(
            msg.contains(&wrong_path.display().to_string()),
            "error must name the resolved (wrong) path: {msg}"
        );
        assert!(
            msg.contains(&anchor.display().to_string()),
            "error must name the canonical anchor path: {msg}"
        );
    }

    /// Regression for #720 — see
    /// `crates/kkernel/docs/coordinator.md#kkernel-mainrs--coordinator-attached-boot-path`.
    #[tokio::test]
    #[serial]
    async fn coordinator_boot_uses_anchor_captured_by_runtime_config() {
        if crate::test_process::run_in_child() {
            return;
        }

        struct HomeGuard(Option<std::ffi::OsString>);

        impl Drop for HomeGuard {
            fn drop(&mut self) {
                match &self.0 {
                    Some(home) => std::env::set_var("HOME", home),
                    None => std::env::remove_var("HOME"),
                }
            }
        }

        let original_home = std::env::var_os("HOME");
        let _home_guard = HomeGuard(original_home);
        let first_home = TempDir::new().expect("first HOME");
        std::env::set_var("HOME", first_home.path());
        let config_path = first_home.path().join("config.toml");
        std::fs::write(&config_path, "").expect("write empty config");

        let (base_cfg, db_anchor) = khive_mcp::serve::resolve_runtime_config_with_db_anchor(
            khive_mcp::serve::RuntimeConfigInputs {
                db: None,
                config: Some(&config_path),
                namespace: khive_runtime::Namespace::parse("local").expect("namespace"),
                namespace_explicit: false,
                actor_explicit: false,
                no_embed: true,
                packs: Some(vec!["kg".to_string()]),
                brain_profile: None,
            },
        )
        .expect("resolve runtime config before HOME changes");

        let mut khive_cfg = single_main_backend_config(khive_runtime::BackendKind::Memory, None);
        khive_cfg.backends.push(khive_runtime::BackendConfig {
            name: "secondary".to_string(),
            kind: khive_runtime::BackendKind::Memory,
            path: None,
            cache_mb: None,
            journal_mode: None,
            wal_ceiling_bytes: None,
            disk_reserve_bytes: None,
            disk_guard_deadline_ms: None,
            served_kinds: None,
            read_only: false,
        });

        let second_home = TempDir::new().expect("second HOME");
        std::env::set_var("HOME", second_home.path());
        let result = build_multi_backend_server_with_coordinator_and_db_anchor(
            base_cfg,
            &khive_cfg,
            None,
            db_anchor.as_deref(),
        )
        .await;
        if let Err(error) = result {
            panic!(
                "coordinator-attached construction must retain the anchor captured by \
                 resolve_runtime_config instead of re-reading HOME: {error}"
            );
        }
    }

    // --- #674: coordinator link-target resolution parity with `get` ---

    /// Regression for #674 — see
    /// `crates/kkernel/docs/coordinator.md#kkernel-mainrs--coordinator-attached-boot-path`.
    #[tokio::test]
    #[serial]
    async fn coordinator_link_annotates_resolves_edge_target_like_get() {
        use khive_mcp::tools::request::RequestParams;
        use khive_runtime::PackConfig;

        let khive_cfg = KhiveConfig {
            backends: vec![
                khive_runtime::BackendConfig {
                    name: "main".to_string(),
                    kind: khive_runtime::BackendKind::Memory,
                    path: None,
                    cache_mb: None,
                    journal_mode: None,
                    wal_ceiling_bytes: None,
                    disk_reserve_bytes: None,
                    disk_guard_deadline_ms: None,
                    served_kinds: None,
                    read_only: false,
                },
                khive_runtime::BackendConfig {
                    name: "sessions".to_string(),
                    kind: khive_runtime::BackendKind::Memory,
                    path: None,
                    cache_mb: None,
                    journal_mode: None,
                    wal_ceiling_bytes: None,
                    disk_reserve_bytes: None,
                    disk_guard_deadline_ms: None,
                    served_kinds: None,
                    read_only: false,
                },
            ],
            packs: {
                let mut m = std::collections::HashMap::new();
                m.insert(
                    "session".to_string(),
                    PackConfig {
                        backend: "sessions".to_string(),
                        verbs_disabled: Vec::new(),
                        no_embed: false,
                    },
                );
                m
            },
            ..KhiveConfig::default()
        };

        let base_cfg = RuntimeConfig {
            packs: vec!["kg".to_string(), "session".to_string()],
            ..base_multi_backend_runtime_config()
        };

        let (server, _schedule_rt) =
            build_multi_backend_server_with_coordinator(base_cfg, &khive_cfg, None)
                .await
                .expect("coordinator-attached multi-backend boot must succeed");

        let dispatch = |ops: String| {
            let server = &server;
            async move {
                // "verbose" presentation: the bug is specifically about
                // full-UUID `link` endpoints (issue #674) — the default
                // "agent" presentation truncates ids, which would silently
                // route around the coordinator's full-UUID-only interception.
                let resp = server
                    .dispatch_request_local(RequestParams {
                        plan: None,
                        ops,
                        presentation: Some("verbose".to_string()),
                        presentation_per_op: None,
                        save_to: None,
                        format: None,
                        format_per_op: None,
                        request_id: None,
                    })
                    .await
                    .expect("dispatch must not error");
                serde_json::from_str::<serde_json::Value>(&resp).expect("valid JSON")
            }
        };

        // Two concepts + a link between them to create an edge.
        let a = dispatch(r#"create(kind="concept", name="edge-endpoint-a")"#.to_string()).await;
        let a_id = a["results"][0]["result"]["id"]
            .as_str()
            .expect("create must return an id")
            .to_string();
        let b = dispatch(r#"create(kind="concept", name="edge-endpoint-b")"#.to_string()).await;
        let b_id = b["results"][0]["result"]["id"]
            .as_str()
            .expect("create must return an id")
            .to_string();
        let edge_resp = dispatch(format!(
            r#"link(source_id="{a_id}", target_id="{b_id}", relation="extends")"#
        ))
        .await;
        assert_eq!(
            edge_resp["results"][0]["ok"].as_bool(),
            Some(true),
            "seed edge creation must succeed: {edge_resp}"
        );
        let edge_id = edge_resp["results"][0]["result"]["id"]
            .as_str()
            .expect("link must return an edge id")
            .to_string();

        // A note to use as the annotates source.
        let note_resp =
            dispatch(r#"create(kind="observation", content="annotates source")"#.to_string()).await;
        let note_id = note_resp["results"][0]["result"]["id"]
            .as_str()
            .expect("create must return an id")
            .to_string();

        // Parity check #1: `get` resolves the edge-substrate UUID.
        let got_edge = dispatch(format!(r#"get(id="{edge_id}")"#)).await;
        assert_eq!(
            got_edge["results"][0]["ok"].as_bool(),
            Some(true),
            "get(<edge_uuid>) must succeed: {got_edge}"
        );
        assert_eq!(
            got_edge["results"][0]["result"]["kind"].as_str(),
            Some("edge"),
            "get must resolve the UUID as an edge: {got_edge}"
        );

        // Parity check #2 (the regression): note -> edge `annotates` link
        // through the coordinator-attached multi-backend path must succeed
        // too, resolving the exact same UUID `get` just resolved above.
        let annotate_resp = dispatch(format!(
            r#"link(source_id="{note_id}", target_id="{edge_id}", relation="annotates")"#
        ))
        .await;
        assert_eq!(
            annotate_resp["results"][0]["ok"].as_bool(),
            Some(true),
            "note->edge annotates link must succeed, proving get/link resolution parity \
             for an edge-substrate UUID under multi-backend pack bindings: {annotate_resp}"
        );

        // Parity assertion: the `annotates` link's written target_id is
        // exactly the same UUID `get` resolved as kind=edge above — `get`
        // and `link` endpoint resolution agree for an edge-substrate UUID.
        assert_eq!(
            annotate_resp["results"][0]["result"]["target_id"].as_str(),
            got_edge["results"][0]["result"]["id"].as_str(),
            "link's resolved annotates target must be the exact same edge UUID get() resolved: \
             annotate_resp={annotate_resp} got_edge={got_edge}"
        );
    }
    include!("cli_backend_batch_tests.rs");
    include!("cli_file_identity_tests.rs");
}
