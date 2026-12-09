//! Read-only preflight for reindexing a store with unlinked pack behavior.

use anyhow::{Context, Result};
use khive_storage::types::{SqlStatement, SqlValue};
use std::path::Path;

fn unavailable(pack: &str) -> anyhow::Error {
    anyhow::anyhow!(
        "reindex found {pack} data; rebuild kkernel with the pack-{pack} or full feature"
    )
}

fn missing(pack: &str) -> bool {
    match pack {
        "memory" => !cfg!(feature = "pack-memory"),
        "knowledge" => !cfg!(feature = "pack-knowledge"),
        "comm" => !cfg!(feature = "pack-comm"),
        _ => false,
    }
}

fn check_ann(path: &Path) -> Result<()> {
    let mut root = path.as_os_str().to_os_string();
    root.push(".ann");
    let root = std::path::PathBuf::from(root);
    let entries = match std::fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error).context("inspect reindex ANN directory"),
    };
    for entry in entries {
        let entry = entry.context("inspect reindex ANN entry")?;
        let name = entry.file_name();
        let Some(hex) = name.to_str() else {
            anyhow::bail!(
                "cannot classify ANN segment name; link pack-memory and pack-knowledge before reindex"
            );
        };
        let decoded = hex
            .len()
            .is_multiple_of(2)
            .then(|| {
                (0..hex.len())
                    .step_by(2)
                    .map(|i| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok())
                    .collect::<Option<Vec<_>>>()
            })
            .flatten()
            .and_then(|bytes| String::from_utf8(bytes).ok());
        let Some(key) = decoded else {
            anyhow::bail!(
                "cannot classify ANN segment {hex:?}; link pack-memory and pack-knowledge before reindex"
            );
        };
        if key.contains("::memory_vamana::") && missing("memory") {
            return Err(unavailable("memory"));
        }
        if key.contains("::vamana::") && missing("knowledge") {
            return Err(unavailable("knowledge"));
        }
    }
    Ok(())
}

fn canonical_database_path(path: &Path) -> Result<Option<std::path::PathBuf>> {
    let canonical = match std::fs::canonicalize(path) {
        Ok(path) => path,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            match std::fs::symlink_metadata(path) {
                Ok(_) => anyhow::bail!("cannot resolve daemon claim database {}", path.display()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error).context("inspect daemon claim database"),
            }
            let parent = path
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            let parent = match std::fs::canonicalize(parent) {
                Ok(parent) => parent,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(error).context("resolve daemon claim directory"),
            };
            parent.join(path.file_name().context("database path has no filename")?)
        }
        Err(error) => return Err(error).context("resolve daemon claim database"),
    };
    Ok(Some(canonical))
}

/// Probe an existing daemon claim without creating or modifying its sidecar.
/// This observes the claim at one instant; other writers must be stopped by the operator.
#[cfg(unix)]
fn refuse_daemon_claim(path: &Path) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    let canonical = path;
    match std::fs::metadata(canonical) {
        Ok(metadata) => anyhow::ensure!(
            metadata.is_file() && metadata.nlink() == 1,
            "cannot safely inspect daemon claim for database {}; a hard link can name a different claim",
            canonical.display()
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).context("inspect canonical claim database"),
    }
    let filename = canonical
        .file_name()
        .context("database path has no filename")?;
    let mut claim_name = std::ffi::OsString::from(".");
    claim_name.push(filename);
    claim_name.push(".khived.lock");
    let claim = canonical.with_file_name(&claim_name);
    struct RefuseLinks;
    impl khive_fs::directory_walk::LinkPolicy for RefuseLinks {
        fn before_follow(
            &mut self,
            _: &khive_fs::directory_walk::LinkContext<'_>,
        ) -> std::io::Result<()> {
            Err(std::io::Error::other("canonical claim parent changed"))
        }
    }
    let parent = canonical.parent().context("database path has no parent")?;
    let mut pinned = khive_fs::directory_walk::walk_to_directory(parent, &mut RefuseLinks, 0)
        .context("open daemon claim parent")?;
    let directory = pinned
        .pop()
        .context("daemon claim directory was not opened")?;
    let ensure_parent = || -> Result<()> {
        let held = directory
            .metadata()
            .context("inspect opened daemon claim directory")?;
        let observed =
            std::fs::symlink_metadata(parent).context("inspect daemon claim directory")?;
        anyhow::ensure!(
            observed.is_dir() && held.dev() == observed.dev() && held.ino() == observed.ino(),
            "daemon claim directory changed while inspecting {}",
            claim.display()
        );
        Ok(())
    };
    ensure_parent()?;
    let file = match khive_fs::fd_relative::open_at(&directory, &claim_name, false) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            ensure_parent()?;
            return Ok(());
        }
        Err(error) => return Err(error).context("open daemon store claim read-only"),
    };
    let opened = file
        .metadata()
        .context("inspect opened daemon store claim")?;
    let at_path = khive_fs::fd_relative::FileIdentity::at(&directory, &claim_name)
        .context("recheck daemon store claim")?;
    anyhow::ensure!(
        opened.is_file()
            && opened.nlink() == 1
            && opened.len() <= 64
            && opened.dev() == at_path.dev
            && opened.ino() == at_path.ino,
        "cannot safely inspect daemon store claim {}",
        claim.display()
    );
    ensure_parent()?;
    match file.try_lock_shared() {
        Ok(()) => file.unlock().context("release daemon store claim probe")?,
        Err(std::fs::TryLockError::WouldBlock) => anyhow::bail!(
            "reindex cannot inspect {} while its daemon store claim is held; stop the daemon and retry",
            canonical.display()
        ),
        Err(std::fs::TryLockError::Error(error)) => {
            return Err(error).context("probe daemon store claim");
        }
    }
    ensure_parent()?;
    Ok(())
}

// Daemon store claims are unavailable on non-Unix hosts.
#[cfg(not(unix))]
fn refuse_daemon_claim(_path: &Path) -> Result<()> {
    Ok(())
}

pub(crate) async fn preflight(path: Option<&Path>) -> Result<()> {
    let Some(path) = path else { return Ok(()) };
    let Some(canonical) = canonical_database_path(path)? else {
        return Ok(());
    };
    refuse_daemon_claim(&canonical)?;
    // File-backed consumers may have been opened through either spelling.
    check_ann(&canonical)?;
    if canonical != path {
        check_ann(path)?;
    }
    match std::fs::metadata(path) {
        Ok(metadata) if metadata.is_file() => {}
        Ok(_) => anyhow::bail!("reindex database {} is not a regular file", path.display()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error).context("inspect reindex database"),
    }
    let backend = khive_db::StorageBackend::sqlite_read_only_with_max_readers(path, Some(1))
        .context("read-only reindex pack-data preflight")?;
    let sql = backend.sql();
    let mut reader = sql
        .reader()
        .await
        .context("open reindex preflight reader")?;
    let rows = reader
        .query_all(SqlStatement {
            sql: crate::sql::sql!("reindex_guard_tables").into(),
            params: vec![],
            label: Some("reindex.guard.tables".into()),
        })
        .await
        .context("inspect reindex pack tables")?;
    for row in rows {
        let name = row.text("name").context("read reindex table name")?;
        let owner = if name.starts_with("memory_") {
            Some("memory")
        } else if name.starts_with("knowledge_")
            || name == "fts_knowledge"
            || name == "fts_sections"
        {
            Some("knowledge")
        } else if name.starts_with("comm_") {
            Some("comm")
        } else {
            None
        };
        if let Some(pack) = owner.filter(|pack| missing(pack)) {
            // Identifier is sourced from SQLite's schema, quoted as an identifier, not a value.
            let quoted = name.replace('"', "\"\"");
            let query = crate::sql::sql!("reindex_guard_pack_table")
                .replace("\"notes\"", &format!("\"{quoted}\""));
            let present = reader
                .query_row(SqlStatement {
                    sql: query,
                    params: vec![],
                    label: Some("reindex.guard.pack_table".into()),
                })
                .await
                .context("inspect reindex pack data")?;
            if present.is_some() {
                return Err(unavailable(pack));
            }
        }
        if name == "notes" {
            for (kind, pack) in [
                ("memory", "memory"),
                ("message", "comm"),
                ("channel_health", "comm"),
            ] {
                if missing(pack)
                    && reader
                        .query_row(SqlStatement {
                            sql: crate::sql::sql!("reindex_guard_note_kind").into(),
                            params: vec![SqlValue::Text(kind.into())],
                            label: Some("reindex.guard.note".into()),
                        })
                        .await
                        .context("inspect reindex note kinds")?
                        .is_some()
                {
                    return Err(unavailable(pack));
                }
            }
        }
        if name == "ann_consumer_watermark" || name == "ann_consumer_pending" {
            for (consumer, pack) in [
                ("memory-notes:note.content", "memory"),
                ("note_search", "memory"),
                ("knowledge:knowledge.atom", "knowledge"),
            ] {
                if missing(pack) {
                    let quoted = name.replace('"', "\"\"");
                    let query = crate::sql::sql!("reindex_guard_consumer")
                        .replace("\"ann_consumer_watermark\"", &format!("\"{quoted}\""));
                    if reader
                        .query_row(SqlStatement {
                            sql: query,
                            params: vec![SqlValue::Text(consumer.into())],
                            label: Some("reindex.guard.consumer".into()),
                        })
                        .await
                        .context("inspect reindex ANN consumers")?
                        .is_some()
                    {
                        return Err(unavailable(pack));
                    }
                }
            }
        }
        if name == "ann_write_log" {
            for (field, pack) in [("knowledge.atom", "knowledge")] {
                if missing(pack)
                    && reader
                        .query_row(SqlStatement {
                            sql: crate::sql::sql!("reindex_guard_ann_field").into(),
                            params: vec![SqlValue::Text(field.into())],
                            label: Some("reindex.guard.ann_field".into()),
                        })
                        .await
                        .context("inspect reindex ANN log")?
                        .is_some()
                {
                    return Err(unavailable(pack));
                }
            }
        }
        if name == "retrieval_snapshots" {
            for (index_type, pattern, pack) in [
                ("memory_vamana", "%::memory_vamana::%", "memory"),
                ("vamana", "%::vamana::%", "knowledge"),
            ] {
                if missing(pack)
                    && reader
                        .query_row(SqlStatement {
                            sql: crate::sql::sql!("reindex_guard_snapshot_kind").into(),
                            params: vec![
                                SqlValue::Text(index_type.into()),
                                SqlValue::Text(pattern.into()),
                            ],
                            label: Some("reindex.guard.snapshot".into()),
                        })
                        .await
                        .context("inspect reindex snapshots")?
                        .is_some()
                {
                    return Err(unavailable(pack));
                }
            }
        }
    }
    Ok(())
}
