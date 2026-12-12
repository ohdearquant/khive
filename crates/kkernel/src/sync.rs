//! `kkernel sync`: the subcommand's arguments and handler, over the
//! `khive_vcs::sync` library boundary.
//!
//! The NDJSON-to-SQLite rebuild logic lives in `khive_vcs::sync`.

use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::Parser;

use crate::reindex;

pub(crate) use khive_vcs::sync::run_sync_with_engines;
pub use khive_vcs::sync::{
    run_sync, run_sync_remote, RemoteConfig, RemoteName, RemoteSyncReport, SyncReport,
};

#[derive(Parser, Debug)]
pub(crate) struct SyncArgs {
    /// Repository root containing .khive/kg/{entities,edges}.ndjson.
    #[arg(long, default_value = ".")]
    repo: PathBuf,

    /// Output SQLite path. Close all clients and resolve any -wal/-shm before sync.
    #[arg(long)]
    db: PathBuf,

    /// Namespace for imported records.
    #[arg(long, default_value = "local")]
    namespace: String,

    /// After the rebuild, embed the rebuilt rows: runs `kkernel reindex
    /// --stale-only --no-knowledge` on the output database with the engines
    /// the resolved config declares, and prints its report on a second line.
    #[arg(long)]
    embed: bool,

    /// Config file that selects the embedding engines (env `KHIVE_CONFIG`):
    /// sync carries verified vectors for those engines from the previous
    /// target, and `--embed` embeds with them. Absent: the same home-fallback
    /// search `kkernel reindex` uses.
    /// Not tied to `--embed` by the parser: `KHIVE_CONFIG` is commonly set in
    /// the environment, and a plain `kkernel sync` must still run there.
    #[arg(long = "config", env = "KHIVE_CONFIG")]
    config: Option<PathBuf>,
}

pub(crate) async fn cmd_sync(args: SyncArgs) -> Result<()> {
    #[cfg(any(
        not(feature = "pack-memory"),
        not(feature = "pack-knowledge"),
        not(feature = "pack-comm")
    ))]
    if args.embed {
        reindex::pack_data_guard::preflight(Some(&args.db)).await?;
    }
    let config = khive_runtime::engine_config::KhiveConfig::load_with_home_fallback(
        args.config.as_deref(),
        Some(&args.db),
    )
    .context("load sync embedding configuration")?
    .unwrap_or_else(khive_runtime::engine_config::config_from_env);
    let engines = khive_runtime::runtime_config_from_khive_config(
        &config,
        khive_runtime::RuntimeConfig::default(),
    )
    .configured_engines();
    let report = run_sync_with_engines(&args.repo, &args.db, &args.namespace, engines)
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
    if args.embed {
        let db = args
            .db
            .to_str()
            .with_context(|| {
                format!(
                    "sync --embed needs a UTF-8 database path; got {}",
                    args.db.display()
                )
            })?
            .to_owned();
        return reindex::run_reindex(sync_embed_args(db, args.namespace, args.config))
            .await
            .context("sync --embed: the database was rebuilt; embedding its rows failed");
    }
    if report.entities_without_vectors > 0 {
        eprintln!(
            "note: {} entities have no vectors, so vector search does not find them yet; run `kkernel reindex --stale-only --db {}`, or pass --embed to sync",
            report.entities_without_vectors,
            args.db.display()
        );
    }
    Ok(())
}

/// The reindex `kkernel sync --embed` runs on the database it just rebuilt:
/// entities and notes only, re-embedding the rows that have no current vector.
fn sync_embed_args(db: String, namespace: String, config: Option<PathBuf>) -> reindex::ReindexArgs {
    reindex::ReindexArgs {
        id: None,
        db: Some(db),
        config,
        model: None,
        batch_size: None,
        keep_existing: false,
        stale_only: true,
        namespace: Some(namespace),
        knowledge_only: false,
        no_knowledge: true,
        best_effort: false,
        no_sections: false,
        sections_only: false,
        rebuild_fts: false,
        fts_only: false,
        human: false,
    }
}
