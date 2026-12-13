//! Serve-time argument definition and namespace resolution for `kkernel mcp`.
//!
//! These are the args the `kkernel mcp` subcommand flattens. Logging is owned by
//! the binary's global `--log`, so it is intentionally absent here.

use std::path::{Path, PathBuf};

use clap::Parser;
use khive_runtime::Namespace;

/// Detail included in the request tool's advertised verb catalog.
#[derive(clap::ValueEnum, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CatalogVerbosity {
    /// Include every verb's complete description.
    Full,
    /// Include a bounded first-line summary and full-help pointer per verb.
    Compact,
    /// Include one row per pack with its verb count and the call that lists
    /// its verbs. The default of `kkernel mcp`.
    #[default]
    Index,
}

/// The immutable process lifetime selected by the daemon's launcher.
#[derive(clap::ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum LifetimeMode {
    Demand,
    Persistent,
}

impl From<LifetimeMode> for khive_runtime::daemon::DaemonLifetime {
    fn from(mode: LifetimeMode) -> Self {
        match mode {
            LifetimeMode::Demand => Self::Demand,
            LifetimeMode::Persistent => Self::Persistent,
        }
    }
}

/// Configuration file selection carried from a daemon parent into its child.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DaemonConfigSelection {
    /// A file explicitly selected by the host.
    Explicit(PathBuf),
    /// A file selected by ordinary discovery and forwarded to preserve its anchor.
    Discovered(PathBuf),
}

impl DaemonConfigSelection {
    pub fn path(&self) -> &Path {
        match self {
            Self::Explicit(path) | Self::Discovered(path) => path,
        }
    }

    #[cfg(unix)]
    pub(crate) fn into_path(self) -> PathBuf {
        match self {
            Self::Explicit(path) | Self::Discovered(path) => path,
        }
    }
}

/// Parsed serve-time arguments for the `kkernel mcp` subcommand.
#[derive(Parser, Debug)]
pub struct Args {
    /// Path to the khive database. Use \":memory:\" for an ephemeral in-memory database.
    #[arg(long, env = "KHIVE_DB")]
    pub db: Option<String>,

    /// Default actor (namespace) for all operations that do not specify one.
    ///
    /// Overrides any `[actor] id = ...` value in the config file. In OSS mode
    /// this is advisory — no token enforcement is applied. Cloud deployments
    /// derive namespace from the authenticated session token instead.
    ///
    /// Precedence (highest to lowest — ADR-096 Fork 2, ratified 2026-07-05):
    ///   1. --actor (this flag) / --namespace / KHIVE_NAMESPACE (legacy alias)
    ///   2. \[actor\] id in the cwd/project-anchored config
    ///      (`.khive/config.toml`, resolved independently of `--db`)
    ///   3. KHIVE_ACTOR env var (attribution-only fallback — see below)
    ///   4. Default: "local" (anonymous)
    ///
    /// KHIVE_ACTOR is intentionally NOT bound as a clap `env` source on this
    /// field: doing so would make a bare shell-level `KHIVE_ACTOR` collapse
    /// into tier 1 and beat tier 2, which inverts the ratified precedence.
    /// It is read directly as the tier-3 fallback in
    /// `RuntimeConfig::default()` / `resolve_runtime_config` instead, and it
    /// sets `actor_id` only — never `default_namespace` (identity is not
    /// namespace, ADR-007 Rule 0).
    #[arg(long)]
    pub actor: Option<String>,

    /// Default namespace for operations that do not specify one (legacy alias for --actor).
    ///
    /// Use --actor for new deployments. When both --actor and --namespace are
    /// supplied, --actor wins.  When neither is supplied the value is `None`
    /// and the default `"local"` is applied after config-file resolution.
    #[arg(long, env = "KHIVE_NAMESPACE")]
    pub namespace: Option<String>,

    /// Disable local embedding model (skips vector indexing on create/update).
    #[arg(long, env = "KHIVE_NO_EMBED")]
    pub no_embed: bool,

    /// Pack to load into the verb registry. Repeat for multiple
    /// (e.g. `--pack kg --pack gtd`). When unset, falls back to `KHIVE_PACKS`
    /// (comma- or whitespace-separated), then `[runtime].packs` in the discovered
    /// config file, then the built-in production set.
    #[arg(long = "pack")]
    pub pack: Vec<String>,

    /// Detail in the advertised verb catalog, `index` unless set; `full` lists every
    /// verb's description, and full help remains available in every mode.
    #[arg(long, value_enum, default_value = "index")]
    pub catalog_verbosity: CatalogVerbosity,

    /// Path to a khive TOML config file.
    ///
    /// When provided, embedding engine and actor configuration are loaded from
    /// this file. Overrides env vars `KHIVE_EMBEDDING_MODEL` and
    /// `KHIVE_ADDITIONAL_EMBEDDING_MODELS`. The `[actor] id` in this file
    /// sets the default namespace (overridden by --actor).
    ///
    /// Default search order when this flag is absent:
    ///   1. ./khive.toml
    ///   2. ./.khive/config.toml
    ///   3. ~/.khive/config.toml
    #[arg(long = "config", env = "KHIVE_CONFIG")]
    pub config: Option<PathBuf>,

    /// Preserve repository-discovery provenance when a daemon parent forwards the selected file.
    #[arg(long, hide = true, requires_all = ["config", "daemon"])]
    pub config_discovered: bool,

    /// Run as a daemon over a Unix socket instead of a foreground transport.
    ///
    /// The daemon owns the warm pack registry (ANN indexes) and serves request
    /// frames from thin stdio clients that auto-spawn it. Bound to
    /// `~/.khive/khived.sock`. Takes precedence over `--transport`.
    #[arg(long)]
    pub daemon: bool,

    /// Limit requests on this stdio bridge to reviewed reads.
    #[arg(long, conflicts_with = "daemon")]
    pub read_only: bool,

    /// Daemon lifetime. Omitted means persistent; thin clients launch demand mode.
    #[arg(long, value_enum, requires = "daemon")]
    pub lifetime: Option<LifetimeMode>,

    /// Demand daemon's positive idle interval, in seconds (default: 1800).
    #[arg(long, requires = "daemon", value_parser = clap::value_parser!(u64).range(1..))]
    pub idle_timeout_secs: Option<u64>,

    /// Foreground serving transport (registry name). Defaults to `stdio`.
    ///
    /// Additional transports (e.g. Streamable HTTP) can be registered before
    /// serving; an unknown name errors with the registered set.
    #[arg(long)]
    pub transport: Option<String>,

    /// Bind address for network transports (e.g. `0.0.0.0:8080`). Ignored by stdio.
    #[arg(long)]
    pub bind: Option<String>,

    /// Brain profile ID for feedback routing and recall-time score boosting.
    ///
    /// When set, `memory.feedback` and `knowledge.feedback` credit this profile.
    /// Takes the highest precedence in the resolution chain.
    ///
    /// Precedence (highest to lowest):
    ///   1. --brain-profile (this flag)
    ///   2. \[runtime\] brain_profile in project khive.toml / global ~/.khive/config.toml
    ///   3. KHIVE_BRAIN_PROFILE env var
    ///   4. Namespace-bound profile (resolved at feedback time via brain.resolve)
    ///   5. Pack-local global tuning prior
    ///
    /// Note: KHIVE_BRAIN_PROFILE is NOT bound here so that the env var resolves
    /// AFTER the config-file tier (serve.rs reads it explicitly after TOML).
    #[arg(long)]
    pub brain_profile: Option<String>,

    /// Internal marker: this process is a resumed generation of a stdio
    /// bridge that just re-exec'd itself in place after detecting a stale
    /// daemon-protocol mismatch (issue #714). Never set by a normal client
    /// launch — the bridge appends it to its own preserved argv immediately
    /// before `exec()`ing the freshest on-disk binary, so the value travels
    /// with the process image across the exec by construction.
    ///
    /// When present, `KhiveMcpServer::serve_stdio` skips the MCP initialize
    /// handshake (`serve_directly`) instead of waiting for one, since the
    /// connected peer already completed a real handshake with the prior
    /// generation over this same, uninterrupted stdio pipe. It also gates the
    /// re-exec loop-breaker: a resumed generation that itself observes a
    /// protocol mismatch again takes the drain-and-exit fallback rather than
    /// exec'ing a second time (`crate::daemon`, guard rail #714 §2.2).
    #[arg(long, hide = true)]
    pub resumed_generation: Option<u32>,
}

/// Opt in to an existing daemon only. An invalid value must not open a local store.
pub fn daemon_only() -> anyhow::Result<bool> {
    let Some(value) = std::env::var_os("KHIVE_DAEMON_ONLY") else {
        return Ok(false);
    };
    if value == "0" {
        return Ok(false);
    }
    anyhow::ensure!(value == "1", "KHIVE_DAEMON_ONLY must be 0 or 1");
    #[cfg(not(unix))]
    anyhow::bail!("KHIVE_DAEMON_ONLY requires Unix");
    #[cfg(unix)]
    {
        anyhow::ensure!(
            !khive_runtime::daemon::env_truthy("KHIVE_NO_DAEMON"),
            "KHIVE_DAEMON_ONLY conflicts with KHIVE_NO_DAEMON"
        );
        Ok(true)
    }
}

impl Args {
    /// Resolve the local stdio bridge setting using the selected operator file.
    pub fn resolve_bridge_read_only(&self, configured: bool) -> anyhow::Result<bool> {
        if self.daemon {
            anyhow::ensure!(!self.read_only, "--read-only cannot be used with --daemon");
            return Ok(false);
        }
        let enabled = self.read_only || configured;
        if enabled && self.transport.as_deref().unwrap_or("stdio") != "stdio" {
            let source = if self.read_only {
                "--read-only"
            } else {
                "[mcp].read_only"
            };
            anyhow::bail!("{source} requires the stdio transport");
        }
        Ok(enabled)
    }

    pub(crate) fn daemon_options(&self) -> khive_runtime::daemon::DaemonOptions {
        khive_runtime::daemon::DaemonOptions {
            lifetime: self.lifetime.unwrap_or(LifetimeMode::Persistent).into(),
            idle_interval: std::time::Duration::from_secs(
                self.idle_timeout_secs
                    .unwrap_or(khive_runtime::daemon::DEFAULT_DEMAND_IDLE_SECS),
            ),
        }
    }
}

/// Resolve CLI namespace from `Args`. Returns `(explicit, namespace)`; errors on invalid namespace string.
pub fn resolve_cli_namespace(args: &Args) -> Result<(bool, Namespace), String> {
    let explicit = args.actor.is_some() || args.namespace.is_some();
    let raw = args
        .actor
        .as_deref()
        .or(args.namespace.as_deref())
        .unwrap_or("local");
    let ns = Namespace::parse(raw).map_err(|e| format!("invalid namespace {raw:?}: {e}"))?;
    Ok((explicit, ns))
}

#[cfg(test)]
mod lifetime_tests {
    use super::*;

    #[test]
    fn daemon_lifetime_is_explicit_and_defaults_to_persistent() {
        let persistent = Args::try_parse_from(["mcp", "--daemon"]).unwrap();
        assert_eq!(
            persistent.daemon_options().lifetime,
            khive_runtime::daemon::DaemonLifetime::Persistent
        );
        let demand = Args::try_parse_from([
            "mcp",
            "--daemon",
            "--lifetime",
            "demand",
            "--idle-timeout-secs",
            "7",
        ])
        .unwrap();
        assert_eq!(
            demand.daemon_options().lifetime,
            khive_runtime::daemon::DaemonLifetime::Demand
        );
        assert_eq!(demand.daemon_options().idle_interval.as_secs(), 7);
        assert!(Args::try_parse_from(["mcp", "--lifetime", "demand"]).is_err());
        assert!(Args::try_parse_from(["mcp", "--daemon", "--idle-timeout-secs", "0"]).is_err());
    }
}

#[cfg(test)]
mod catalog_verbosity_tests {
    use super::*;

    #[test]
    fn catalog_verbosity_defaults_to_index_and_accepts_only_declared_values() {
        assert_eq!(CatalogVerbosity::default(), CatalogVerbosity::Index);
        assert_eq!(
            Args::try_parse_from(["mcp"]).unwrap().catalog_verbosity,
            CatalogVerbosity::Index
        );
        for (value, expected) in [
            ("full", CatalogVerbosity::Full),
            ("compact", CatalogVerbosity::Compact),
            ("index", CatalogVerbosity::Index),
        ] {
            assert_eq!(
                Args::try_parse_from(["mcp", "--catalog-verbosity", value])
                    .unwrap()
                    .catalog_verbosity,
                expected
            );
        }
        for invalid in ["brief", "", "FULL", "Compact", "Index", "indexed"] {
            let error = Args::try_parse_from(["mcp", "--catalog-verbosity", invalid])
                .expect_err("undeclared catalog mode must refuse");
            assert_eq!(error.kind(), clap::error::ErrorKind::InvalidValue);
        }
        assert!(Args::try_parse_from(["mcp", "--catalog-verbosity"]).is_err());
    }
}

#[cfg(test)]
mod bridge_read_only_tests {
    use super::Args;
    use clap::Parser;

    #[test]
    fn bridge_read_only_flag_file_and_role_precedence() {
        let stdio = Args::try_parse_from(["mcp"]).unwrap();
        assert!(!stdio.resolve_bridge_read_only(false).unwrap());
        assert!(stdio.resolve_bridge_read_only(true).unwrap());

        let flagged = Args::try_parse_from(["mcp", "--transport", "stdio", "--read-only"]).unwrap();
        assert!(flagged.resolve_bridge_read_only(false).unwrap());
        let conflict = Args::try_parse_from(["mcp", "--daemon", "--read-only"]).unwrap_err();
        assert_eq!(conflict.kind(), clap::error::ErrorKind::ArgumentConflict);

        let mut daemon = Args::try_parse_from(["mcp", "--daemon", "--transport", "http"]).unwrap();
        assert!(!daemon.resolve_bridge_read_only(true).unwrap());
        daemon.read_only = true;
        assert_eq!(
            daemon
                .resolve_bridge_read_only(false)
                .unwrap_err()
                .to_string(),
            "--read-only cannot be used with --daemon"
        );

        let non_stdio = Args::try_parse_from(["mcp", "--transport", "http"]).unwrap();
        assert!(!non_stdio.resolve_bridge_read_only(false).unwrap());
        assert_eq!(
            non_stdio
                .resolve_bridge_read_only(true)
                .unwrap_err()
                .to_string(),
            "[mcp].read_only requires the stdio transport"
        );
        let flagged_http =
            Args::try_parse_from(["mcp", "--transport", "http", "--read-only"]).unwrap();
        assert_eq!(
            flagged_http
                .resolve_bridge_read_only(false)
                .unwrap_err()
                .to_string(),
            "--read-only requires the stdio transport"
        );
    }
}
