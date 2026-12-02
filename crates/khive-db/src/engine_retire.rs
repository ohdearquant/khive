//! Retiring embedding engines a store no longer serves.
//!
//! An engine leaves `[[engines]]`, but the store keeps everything it wrote: its
//! `_embedding_models` rows still read `active`, its `vec_<key>` table keeps
//! every vector, and the vector provenance, ANN write log and ANN consumer rows
//! that name it stay behind. Retiring an engine removes all of that in one
//! transaction and marks its registry rows `archived`, so a later registration
//! of the same model makes it `active` again and a reindex rebuilds its vectors.
//!
//! The plan opens the store read-only and counts what a retirement would
//! remove. The apply recounts inside its own immediate transaction and reports
//! the counts it removed, with the page counts before and after. Dropped pages
//! join the free list: later writes reuse them, and the file shrinks only when
//! it is vacuumed. Files outside the store are not touched.
//!
//! Refusals, each before anything is written: an engine with no registry row
//! that is not already archived; an engine named twice; an engine whose vector
//! table another engine still uses. Write-log and consumer rows are matched by
//! the model names the engine's registry rows carry, and a name that an engine
//! staying in service also carries is kept, so a retirement never removes a row
//! a live engine wrote.

use std::collections::BTreeSet;
use std::path::Path;
use std::time::Duration;

use rusqlite::{params, Connection, OpenFlags, TransactionBehavior};
use serde::Serialize;

/// Why a retirement was refused or failed.
#[derive(Debug, thiserror::Error)]
pub enum RetireError {
    /// The request names an engine that cannot be retired; nothing was written.
    #[error("invalid: {0}")]
    Invalid(String),
    /// SQLite reported an error.
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
}

/// One engine as the `_embedding_models` registry records it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RegisteredEngine {
    /// The registry's engine name.
    pub engine_name: String,
    /// Every status the engine's rows carry, sorted and without repeats.
    pub statuses: Vec<String>,
}

impl RegisteredEngine {
    /// Whether every registry row of the engine is already archived.
    pub fn retired(&self) -> bool {
        self.statuses.iter().all(|status| status == "archived")
    }
}

/// What retiring one engine removes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct EngineRetirement {
    /// The engine retired.
    pub engine_name: String,
    /// The engine's vector table.
    pub vector_table: String,
    /// Whether that table exists in the store and is counted here; false
    /// when an earlier engine of the same request already counts it.
    pub vector_table_exists: bool,
    /// Rows in the vector table.
    pub vectors: u64,
    /// Registry rows moved to `archived`.
    pub registry_rows: u64,
    /// `vector_provenance` rows of the vector table.
    pub provenance_rows: u64,
    /// `ann_write_log` rows carrying one of the engine's model names.
    pub write_log_rows: u64,
    /// `ann_consumer_watermark` and `ann_consumer_pending` rows carrying one of
    /// the engine's model names.
    pub consumer_rows: u64,
    /// Model names whose write-log and consumer rows are removed, each named
    /// by the first engine of the request that carries it.
    pub model_names: Vec<String>,
    /// Model names the engine carries that an engine staying in service also
    /// carries; their rows are kept.
    pub shared_model_names: Vec<String>,
}

/// The page accounting of a store at one moment.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct PageCounts {
    /// `PRAGMA page_size`.
    pub page_size: u64,
    /// `PRAGMA page_count`.
    pub page_count: u64,
    /// `PRAGMA freelist_count`.
    pub freelist_count: u64,
}

/// What an apply removed and the space it freed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RetireReport {
    /// One entry per engine retired, counted inside the transaction.
    pub engines: Vec<EngineRetirement>,
    /// Page counts before the transaction.
    pub before: PageCounts,
    /// Page counts at the end of the transaction, before it commits.
    pub after: PageCounts,
    /// Pages the retirement added to the free list.
    pub freed_pages: u64,
    /// `freed_pages` times the page size: space later writes reuse before the
    /// file grows again.
    pub freed_bytes: u64,
}

/// The key of an engine's vector table, `vec_<key>`: every character that is
/// not an ASCII letter or digit becomes `_`, the mapping the runtime applies
/// when it names the table.
pub fn vector_table_key(engine_name: &str) -> String {
    engine_name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}

/// Every engine the registry records, by name. A store without a registry has
/// none.
pub fn registered_engines(db: &Path) -> Result<Vec<RegisteredEngine>, RetireError> {
    let conn = open(db, false)?;
    engines_of(&conn)
}

/// Count what retiring `engines` would remove, without writing.
pub fn plan(db: &Path, engines: &[String]) -> Result<Vec<EngineRetirement>, RetireError> {
    let conn = open(db, false)?;
    retirements(&conn, engines)
}

/// Retire `engines` in one immediate transaction: drop each vector table,
/// remove its provenance, write-log and consumer rows, and archive its
/// registry rows.
pub fn apply(
    db: &Path,
    engines: &[String],
    busy_timeout: Duration,
) -> Result<RetireReport, RetireError> {
    let mut conn = open(db, true)?;
    conn.busy_timeout(busy_timeout)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // Both page readings are taken inside the transaction, so no other
    // writer's pages are counted as freed by this one.
    let before = page_counts(&tx)?;
    let retired = retirements(&tx, engines)?;
    let now = chrono::Utc::now().timestamp_micros();
    for engine in &retired {
        if engine.vector_table_exists {
            tx.execute_batch(&format!("DROP TABLE \"{}\"", engine.vector_table))?;
        }
        if engine.provenance_rows > 0 {
            tx.execute(
                "DELETE FROM vector_provenance WHERE model_key = ?1",
                params![table_key(&engine.vector_table)],
            )?;
        }
        for name in &engine.model_names {
            for table in [
                "ann_write_log",
                "ann_consumer_watermark",
                "ann_consumer_pending",
            ] {
                if table_exists(&tx, table)? {
                    tx.execute(
                        &format!("DELETE FROM {table} WHERE embedding_model = ?1"),
                        params![name],
                    )?;
                }
            }
        }
        tx.execute(
            "UPDATE _embedding_models SET status = 'archived', \
             superseded_at = COALESCE(superseded_at, ?2) \
             WHERE engine_name = ?1 AND status <> 'archived'",
            params![engine.engine_name, now],
        )?;
    }
    let after = page_counts(&tx)?;
    tx.commit()?;
    let freed_pages = after.freelist_count.saturating_sub(before.freelist_count);
    Ok(RetireReport {
        engines: retired,
        before,
        after,
        freed_pages,
        freed_bytes: freed_pages.saturating_mul(after.page_size),
    })
}

fn open(db: &Path, write: bool) -> Result<Connection, RetireError> {
    if !db.is_file() {
        return Err(RetireError::Invalid(format!(
            "database file does not exist: {}",
            db.display()
        )));
    }
    crate::extension::ensure_extensions_loaded();
    let access = if write {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    } else {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    };
    let conn = Connection::open_with_flags(
        db,
        access | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_URI,
    )?;
    conn.busy_timeout(Duration::from_secs(5))?;
    Ok(conn)
}

fn table_exists(conn: &Connection, name: &str) -> Result<bool, RetireError> {
    Ok(conn.query_row(
        "SELECT COUNT(*) > 0 FROM sqlite_master WHERE type = 'table' AND name = ?1",
        params![name],
        |row| row.get(0),
    )?)
}

fn table_key(vector_table: &str) -> &str {
    vector_table.strip_prefix("vec_").unwrap_or(vector_table)
}

fn count(conn: &Connection, sql: &str, value: &str) -> Result<u64, RetireError> {
    let rows: i64 = conn.query_row(sql, params![value], |row| row.get(0))?;
    Ok(u64::try_from(rows).unwrap_or(0))
}

fn page_counts(conn: &Connection) -> Result<PageCounts, RetireError> {
    let read = |pragma: &str| -> Result<u64, RetireError> {
        let value: i64 = conn.query_row(&format!("PRAGMA {pragma}"), [], |row| row.get(0))?;
        Ok(u64::try_from(value).unwrap_or(0))
    };
    Ok(PageCounts {
        page_size: read("page_size")?,
        page_count: read("page_count")?,
        freelist_count: read("freelist_count")?,
    })
}

fn engines_of(conn: &Connection) -> Result<Vec<RegisteredEngine>, RetireError> {
    if !table_exists(conn, "_embedding_models")? {
        return Ok(Vec::new());
    }
    let mut stmt = conn.prepare(
        "SELECT DISTINCT engine_name, status FROM _embedding_models \
         ORDER BY engine_name, status",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    let mut engines: Vec<RegisteredEngine> = Vec::new();
    for row in rows {
        let (engine_name, status) = row?;
        match engines.last_mut() {
            Some(last) if last.engine_name == engine_name => last.statuses.push(status),
            _ => engines.push(RegisteredEngine {
                engine_name,
                statuses: vec![status],
            }),
        }
    }
    Ok(engines)
}

/// The model names an engine's registry rows carry: its engine name and the
/// model id of each row.
fn model_names_of(
    conn: &Connection,
    engine_name: &str,
    rows: &str,
) -> Result<BTreeSet<String>, RetireError> {
    let mut stmt = conn.prepare(&format!(
        "SELECT engine_name, model_id FROM _embedding_models WHERE {rows}"
    ))?;
    let mut names = BTreeSet::new();
    let found = stmt.query_map(params![engine_name], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    for pair in found {
        let (engine, model) = pair?;
        names.insert(engine);
        names.insert(model);
    }
    Ok(names)
}

fn retirements(
    conn: &Connection,
    engines: &[String],
) -> Result<Vec<EngineRetirement>, RetireError> {
    let registered = engines_of(conn)?;
    let mut requested = BTreeSet::new();
    for name in engines {
        if !requested.insert(name.as_str()) {
            return Err(RetireError::Invalid(format!(
                "engine {name:?} is named more than once"
            )));
        }
        match registered.iter().find(|engine| &engine.engine_name == name) {
            None => {
                return Err(RetireError::Invalid(format!(
                    "no engine named {name:?} is registered in this store"
                )))
            }
            Some(engine) if engine.retired() => {
                return Err(RetireError::Invalid(format!(
                    "engine {name:?} is already retired"
                )))
            }
            Some(_) => {}
        }
    }

    // What engines staying in service still use: their tables and the model
    // names their write-log and consumer rows carry.
    let mut kept_tables = BTreeSet::new();
    let mut kept_names = BTreeSet::new();
    for engine in registered
        .iter()
        .filter(|engine| !engine.retired() && !requested.contains(engine.engine_name.as_str()))
    {
        kept_tables.insert(vector_table_key(&engine.engine_name));
        kept_names.extend(model_names_of(
            conn,
            &engine.engine_name,
            "engine_name = ?1 AND status <> 'archived'",
        )?);
    }

    // Two engines of one request can share a table or a model name; the first
    // claims it, so nothing is counted or removed twice.
    let mut claimed_tables = BTreeSet::new();
    let mut claimed_names = BTreeSet::new();
    let mut retired = Vec::new();
    for name in engines {
        let key = vector_table_key(name);
        if key.is_empty() {
            return Err(RetireError::Invalid(format!(
                "engine {name:?} has no vector table name"
            )));
        }
        if kept_tables.contains(&key) {
            return Err(RetireError::Invalid(format!(
                "engine {name:?} shares the vector table vec_{key} with an engine still in service"
            )));
        }
        let vector_table = format!("vec_{key}");
        let first_claim = claimed_tables.insert(key.clone());
        let vector_table_exists = first_claim && table_exists(conn, &vector_table)?;
        let vectors = if vector_table_exists {
            let rows: i64 = conn.query_row(
                &format!("SELECT COUNT(*) FROM \"{vector_table}\""),
                [],
                |row| row.get(0),
            )?;
            u64::try_from(rows).unwrap_or(0)
        } else {
            0
        };
        let registry_rows = count(
            conn,
            "SELECT COUNT(*) FROM _embedding_models \
             WHERE engine_name = ?1 AND status <> 'archived'",
            name,
        )?;
        let provenance_rows = if first_claim && table_exists(conn, "vector_provenance")? {
            count(
                conn,
                "SELECT COUNT(*) FROM vector_provenance WHERE model_key = ?1",
                &key,
            )?
        } else {
            0
        };
        let names = model_names_of(conn, name, "engine_name = ?1")?;
        let (shared, removed): (Vec<String>, Vec<String>) = names
            .into_iter()
            .partition(|name| kept_names.contains(name));
        let removed: Vec<String> = removed
            .into_iter()
            .filter(|model| claimed_names.insert(model.clone()))
            .collect();
        let mut write_log_rows = 0;
        let mut consumer_rows = 0;
        for model in &removed {
            if table_exists(conn, "ann_write_log")? {
                write_log_rows += count(
                    conn,
                    "SELECT COUNT(*) FROM ann_write_log WHERE embedding_model = ?1",
                    model,
                )?;
            }
            for table in ["ann_consumer_watermark", "ann_consumer_pending"] {
                if table_exists(conn, table)? {
                    consumer_rows += count(
                        conn,
                        &format!("SELECT COUNT(*) FROM {table} WHERE embedding_model = ?1"),
                        model,
                    )?;
                }
            }
        }
        retired.push(EngineRetirement {
            engine_name: name.clone(),
            vector_table,
            vector_table_exists,
            vectors,
            registry_rows,
            provenance_rows,
            write_log_rows,
            consumer_rows,
            model_names: removed,
            shared_model_names: shared,
        });
    }
    Ok(retired)
}
