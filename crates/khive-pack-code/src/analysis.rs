use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use khive_db::file_identity::{database_file_identity, DatabaseFileIdentity};
use khive_db::StorageBackend;
use khive_runtime::RuntimeError;
use rusqlite::Connection;
use serde_json::Value;

use crate::db_target::{configured_production_bases, resolve_target_db, validate_explicit_db_path};
use crate::read_common::invalid;
use crate::CodePack;

#[path = "analysis_graph.rs"]
mod graph;
#[path = "analysis_snapshot.rs"]
mod snapshot;

#[derive(Clone, Copy)]
enum Analysis {
    Modules { top_n: usize },
    Projects { top_n: usize },
    Health { top_n: usize },
    Cycles { limit: usize, max_members: usize },
}

fn bound(
    args: &serde_json::Map<String, Value>,
    key: &str,
    default: usize,
    max: usize,
) -> Result<usize, RuntimeError> {
    let Some(value) = args.get(key) else {
        return Ok(default);
    };
    value
        .as_u64()
        .filter(|&n| (1..=max as u64).contains(&n))
        .map(|n| n as usize)
        .ok_or_else(|| invalid(format!("{key} must be an integer in 1..={max}")))
}

fn parse(verb: &str, value: Value) -> Result<(String, Analysis), RuntimeError> {
    let args = value
        .as_object()
        .ok_or_else(|| invalid(format!("{verb} arguments must be an object")))?;
    let allowed: &[&str] = match verb {
        "code.coupling" => &["db", "level", "top_n"],
        "code.health" => &["db", "top_n"],
        "code.cycles" => &["db", "limit", "max_members"],
        _ => return Err(invalid("unknown code analysis verb")),
    };
    if let Some(key) = args.keys().find(|key| !allowed.contains(&key.as_str())) {
        return Err(invalid(format!("unknown {verb} argument {key:?}")));
    }
    let db = args
        .get("db")
        .and_then(Value::as_str)
        .filter(|db| !db.trim().is_empty())
        .ok_or_else(|| invalid("db is required and must be a non-empty string"))?;
    validate_explicit_db_path(db).map_err(invalid)?;
    let analysis = match verb {
        "code.coupling" => {
            let top_n = bound(args, "top_n", 50, 500)?;
            match args.get("level") {
                None => Analysis::Modules { top_n },
                Some(Value::String(level)) if level == "module" => Analysis::Modules { top_n },
                Some(Value::String(level)) if level == "project" => Analysis::Projects { top_n },
                _ => return Err(invalid("level must be module or project")),
            }
        }
        "code.health" => Analysis::Health {
            top_n: bound(args, "top_n", 10, 100)?,
        },
        "code.cycles" => Analysis::Cycles {
            limit: bound(args, "limit", 20, 100)?,
            max_members: bound(args, "max_members", 100, 1000)?,
        },
        _ => unreachable!("verb validated above"),
    };
    Ok((db.to_owned(), analysis))
}

impl CodePack {
    pub(crate) async fn handle_analysis(
        &self,
        verb: &str,
        params: Value,
    ) -> Result<Value, RuntimeError> {
        let (db, analysis) = parse(verb, params)?;
        let runtime_db = self.runtime.config().db_path.clone();
        let declared = self.runtime.declared_backend_db_paths().to_vec();
        tokio::task::spawn_blocking(move || {
            let path =
                resolve_target_db(Some(&db), Path::new(""), runtime_db.as_deref(), &declared)
                    .map_err(invalid)?;
            let bases =
                configured_production_bases(runtime_db.as_deref(), &declared).map_err(invalid)?;
            let protected = bases
                .into_iter()
                .flat_map(|base| {
                    [
                        khive_runtime::events_split::events_db_path_beside(&base),
                        base,
                    ]
                })
                .collect::<Vec<_>>();
            run(&path, &protected, analysis)
        })
        .await
        .map_err(|_| RuntimeError::Internal("code analysis could not finish".into()))?
    }
}

static RUNNING: OnceLock<Mutex<HashSet<DatabaseFileIdentity>>> = OnceLock::new();

struct Admission(DatabaseFileIdentity);

impl Admission {
    fn acquire(identity: DatabaseFileIdentity, path: &Path) -> Result<Self, RuntimeError> {
        let mut running = RUNNING
            .get_or_init(Mutex::default)
            .lock()
            .map_err(|_| RuntimeError::Internal("code analysis admission unavailable".into()))?;
        if !running.insert(identity) {
            return Err(invalid(format!(
                "code analysis busy for database {}; retry after the running analysis finishes",
                path.display()
            )));
        }
        Ok(Self(identity))
    }
}

impl Drop for Admission {
    fn drop(&mut self) {
        RUNNING
            .get_or_init(Mutex::default)
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.0);
    }
}

fn open(path: &Path, protected: &[PathBuf]) -> Result<(Connection, Admission), RuntimeError> {
    let identity = database_file_identity(path).map_err(|error| {
        invalid(format!(
            "cannot identify code map {}: {error}",
            path.display()
        ))
    })?;
    // Success proves this expected identity against SQLite's actual retained handle.
    // The analysis guard must never trust a pathname sampled after the guarded open.
    let connection = StorageBackend::open_code_map_read_only(path, identity, protected)
        .map_err(|error| invalid(format!("opening code map {}: {error}", path.display())))?;
    let admission = Admission::acquire(identity, path)?;
    Ok((connection, admission))
}

fn run(path: &Path, protected: &[PathBuf], analysis: Analysis) -> Result<Value, RuntimeError> {
    let (mut connection, _admission) = open(path, protected)?;
    let snapshot = snapshot::read(&mut connection, analysis)?;
    // Keep the verified main handle alive with its identity guard, without a read transaction.
    let report = graph::report(snapshot, analysis);
    drop(connection);
    Ok(report)
}

#[cfg(test)]
#[path = "analysis_tests.rs"]
mod tests;
