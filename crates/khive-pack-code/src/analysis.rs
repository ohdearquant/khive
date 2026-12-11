use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};

use khive_runtime::{CodeMapRegistry, FileIdentity, RuntimeError};
use serde_json::Value;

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
        "code.coupling" => &["map", "level", "top_n"],
        "code.health" => &["map", "top_n"],
        "code.cycles" => &["map", "limit", "max_members"],
        _ => return Err(invalid("unknown code analysis verb")),
    };
    if let Some(key) = args.keys().find(|key| !allowed.contains(&key.as_str())) {
        return Err(invalid(format!("unknown {verb} argument {key:?}")));
    }
    let map = args
        .get("map")
        .and_then(Value::as_str)
        .filter(|map| !map.trim().is_empty())
        .ok_or_else(|| invalid("map is required and must be a non-empty string"))?;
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
    Ok((map.to_owned(), analysis))
}

impl CodePack {
    pub(crate) async fn handle_analysis(
        &self,
        verb: &str,
        params: Value,
    ) -> Result<Value, RuntimeError> {
        let (map, analysis) = parse(verb, params)?;
        self.runtime.code_map_registry().resolve(&map)?;
        let runtime = self.runtime.clone();
        tokio::task::spawn_blocking(move || run(runtime.code_map_registry(), &map, analysis))
            .await
            .map_err(|_| RuntimeError::Internal("code analysis could not finish".into()))?
    }
}

static RUNNING: OnceLock<Mutex<HashSet<FileIdentity>>> = OnceLock::new();

struct Admission(FileIdentity);

impl Admission {
    fn acquire(identity: FileIdentity, map: &str) -> Result<Self, RuntimeError> {
        let mut running = RUNNING
            .get_or_init(Mutex::default)
            .lock()
            .map_err(|_| RuntimeError::Internal("code analysis admission unavailable".into()))?;
        if !running.insert(identity) {
            return Err(invalid(format!(
                "code analysis busy for code map {map:?}; retry after the running analysis finishes"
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

fn run(registry: &CodeMapRegistry, map: &str, analysis: Analysis) -> Result<Value, RuntimeError> {
    let identity = registry.resolve(map)?.identity();
    let _admission = Admission::acquire(identity, map)?;
    // The registry's read transaction commits before ranking and cycle detection start.
    let snapshot = registry.with_read(map, |connection| snapshot::load(connection, analysis))?;
    let mut report = graph::report(snapshot, analysis);
    // Each result names the registered map it read, as `code.list` and `code.deps` do.
    if let Some(object) = report.as_object_mut() {
        object.insert("map".to_owned(), Value::String(map.to_owned()));
    }
    Ok(report)
}

#[cfg(test)]
#[path = "analysis_tests.rs"]
mod tests;
