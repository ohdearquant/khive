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
        let decoded = (hex.len() % 2 == 0)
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

pub(crate) async fn preflight(path: Option<&Path>) -> Result<()> {
    let Some(path) = path else { return Ok(()) };
    check_ann(path)?;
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
            let query = format!("SELECT 1 AS present FROM \"{quoted}\" LIMIT 1");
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
                    let query = format!(
                        "SELECT 1 AS present FROM \"{quoted}\" WHERE consumer = ?1 LIMIT 1"
                    );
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
