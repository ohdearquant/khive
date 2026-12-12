//! `kkernel db move-namespace`: move records out of one namespace by a route map, one
//! backend at a time (ADR-189 Amendment 5, Decision 3).
//!
//! The route map names a target namespace for each subject class (`note:<kind>`,
//! `entity:<kind>`, `edge`, `edge:<relation>`, `atom`, `domain`). Each backend the
//! command addresses gets the same map, applied by
//! [`khive_db::namespace_move::move_namespace`] inside one `BEGIN IMMEDIATE` taken through
//! that backend's writer, so each backend moves whole or not at all. SQLite has no
//! transaction across files, so a store split over several backends is not moved
//! atomically: the command stops at the first backend that refuses or fails, reports
//! the backends before it as moved and the ones after it as not run, and exits nonzero.
//! Running the same command again resumes: a backend already moved has nothing left in
//! the source namespace and reports zero for every routed class.
//!
//! A backend's file must exist and carry this build's current schema; the command never
//! creates or migrates one (`kkernel db migrate` does). It runs in this process against
//! the files the configuration names. No verb, server or daemon request reaches it.

use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use khive_db::namespace_move::{
    move_namespace, MoveCounts, MoveError, MoveRequest, MoveRoute, SubjectClass,
};
use khive_db::SqliteError;
use khive_types::Namespace;
use serde_json::{json, Value};

#[derive(clap::Parser, Debug)]
#[command(
    long_about = "Move records out of one namespace by a route map, applied to each configured \
                  backend in turn. Every subject class with rows in the source namespace must be \
                  routed: an unrouted class, a note that belongs to a stream, or a row that would \
                  collide with one already in the target refuses the move before anything is \
                  written. Each backend moves whole or not at all. The command stops at the first \
                  backend that refuses or fails and exits nonzero; the same command run again \
                  resumes."
)]
pub struct DbMoveNamespaceArgs {
    /// Database path (defaults to `~/.khive/khive.db`).
    #[arg(long, env = "KHIVE_DB")]
    pub db: Option<String>,

    /// Explicit khive config path (otherwise use normal discovery).
    #[arg(long, env = "KHIVE_CONFIG")]
    pub config: Option<PathBuf>,

    /// Move within one configured backend only.
    #[arg(long)]
    pub backend: Option<String>,

    /// The namespace the records leave.
    #[arg(long)]
    pub source: String,

    /// One route, `<class>=<target namespace>`, where the class is `note:<kind>`,
    /// `entity:<kind>`, `edge`, `edge:<relation>`, `atom` or `domain`. Repeat for each class.
    #[arg(long = "route", value_name = "CLASS=TARGET", required = true)]
    pub routes: Vec<String>,

    /// Print human-readable output instead of JSON.
    #[arg(long)]
    pub human: bool,
}

/// What happened to one backend.
#[derive(Debug)]
enum Outcome {
    Moved(MoveCounts),
    /// The move's own refusal, raised before any write.
    Refused(MoveError),
    /// The backend could not be opened, is not at the current schema, or a write failed.
    Failed(String),
    /// An earlier backend stopped the command.
    NotRun,
}

/// Validate the source, every route key and every target before any backend is opened.
fn parse_request(source: &str, routes: &[String]) -> Result<MoveRequest> {
    Namespace::parse(source).map_err(|error| anyhow!("--source {source:?}: {error}"))?;
    let mut parsed = Vec::with_capacity(routes.len());
    for route in routes {
        let (class, target) = route
            .split_once('=')
            .ok_or_else(|| anyhow!("--route {route:?}: expected <class>=<target namespace>"))?;
        let class =
            SubjectClass::parse(class).map_err(|error| anyhow!("--route {route:?}: {error}"))?;
        Namespace::parse(target).map_err(|error| anyhow!("--route {route:?}: {error}"))?;
        parsed.push(MoveRoute {
            class,
            target: target.to_string(),
        });
    }
    Ok(MoveRequest::new(source, parsed))
}

fn move_backend(path: Option<&Path>, request: &MoveRequest, latest: u32) -> Outcome {
    let Some(path) = path else {
        return Outcome::Failed(
            "an in-memory backend holds no stored records; name the stored backends with --backend"
                .to_string(),
        );
    };
    if !path.exists() {
        return Outcome::Failed(format!("{} does not exist", path.display()));
    }
    let backend = match khive_db::StorageBackend::sqlite(path) {
        Ok(backend) => backend,
        Err(error) => return Outcome::Failed(format!("open {}: {error}", path.display())),
    };

    // The schema is checked on the writing connection inside the move's own
    // transaction, so nothing can migrate or replace the file between the check and
    // the move. The transaction settles on the closure's result, so a refusal has to
    // leave it as an error for the rollback; the refusal itself is kept here.
    let mut schema_error = None;
    let mut refusal = None;
    let result = backend.pool().writer().and_then(|writer| {
        writer.transaction(|conn| {
            let version = khive_db::read_schema_version(conn)?;
            if version != latest {
                let message = if version < latest {
                    format!(
                        "schema V{version}, this build expects V{latest}; \
                         run `kkernel db migrate` first"
                    )
                } else {
                    format!("schema V{version} is newer than this build's V{latest}")
                };
                schema_error = Some(message.clone());
                return Err(SqliteError::InvalidData(message));
            }
            khive_db::migrations::validate_schema_is_current(conn)?;
            move_namespace(conn, request).map_err(|error| {
                let message = error.to_string();
                refusal = Some(error);
                SqliteError::InvalidData(message)
            })
        })
    });
    match (result, schema_error, refusal) {
        (Ok(counts), _, _) => Outcome::Moved(counts),
        (Err(_), Some(message), _) => Outcome::Failed(message),
        (Err(_), None, Some(MoveError::Sqlite(error))) => Outcome::Failed(error.to_string()),
        (Err(_), None, Some(refusal)) => Outcome::Refused(refusal),
        (Err(error), None, None) => Outcome::Failed(error.to_string()),
    }
}

fn refusal_kind(error: &MoveError) -> &'static str {
    match error {
        MoveError::UnknownSubjectClass { .. } => "unknown_subject_class",
        MoveError::DuplicateRoute { .. } => "duplicate_route",
        MoveError::TargetIsSource { .. } => "target_is_source",
        MoveError::UnknownTable { .. } => "unknown_table",
        MoveError::PinnedPackTable { .. } => "pinned_pack_table",
        MoveError::UnroutedClass { .. } => "unrouted_class",
        MoveError::StreamMembers { .. } => "stream_members",
        MoveError::UnroutableVector { .. } => "unroutable_vector",
        MoveError::Collisions { .. } => "collisions",
        MoveError::Sqlite(_) => "sqlite",
    }
}

/// Apply the request to each target in order, stopping at the first that does not move.
fn apply(
    targets: Vec<(String, Option<PathBuf>)>,
    request: &MoveRequest,
    latest: u32,
) -> Vec<(String, Outcome)> {
    let mut outcomes = Vec::with_capacity(targets.len());
    let mut stopped = false;
    for (backend, path) in targets {
        let outcome = if stopped {
            Outcome::NotRun
        } else {
            move_backend(path.as_deref(), request, latest)
        };
        stopped = stopped || !matches!(outcome, Outcome::Moved(_));
        outcomes.push((backend, outcome));
    }
    outcomes
}

fn backend_report(backend: &str, outcome: &Outcome) -> Value {
    match outcome {
        Outcome::Moved(counts) => json!({
            "backend": backend,
            "status": "moved",
            "subjects": counts.subjects,
            "rows": counts.rows,
            "left_behind": counts.left_behind,
            "ann_log_appended": counts.ann_log_appended,
            "live_policies_left_behind": counts.live_policies_left_behind,
            "grants_in_force_left_behind": counts.grants_in_force_left_behind,
        }),
        Outcome::Refused(error) => json!({
            "backend": backend,
            "status": "refused",
            "refusal": refusal_kind(error),
            "error": error.to_string(),
        }),
        Outcome::Failed(error) => json!({
            "backend": backend,
            "status": "failed",
            "error": error,
        }),
        Outcome::NotRun => json!({
            "backend": backend,
            "status": "not_run",
        }),
    }
}

fn report(request: &MoveRequest, outcomes: &[(String, Outcome)]) -> Value {
    let routes = request
        .routes
        .iter()
        .map(|route| json!({"class": route.class.render(), "target": route.target}))
        .collect::<Vec<_>>();
    json!({
        "source": request.source,
        "routes": routes,
        "complete": outcomes.iter().all(|(_, outcome)| matches!(outcome, Outcome::Moved(_))),
        "backends": outcomes
            .iter()
            .map(|(backend, outcome)| backend_report(backend, outcome))
            .collect::<Vec<_>>(),
    })
}

fn human_line(backend: &str, outcome: &Outcome) -> String {
    match outcome {
        Outcome::Moved(counts) => {
            let subjects = counts
                .subjects
                .iter()
                .map(|(class, count)| format!("{class} {count}"))
                .collect::<Vec<_>>()
                .join(", ");
            let left_behind: u64 = counts.left_behind.values().sum();
            format!("{backend}: moved ({subjects}); {left_behind} row(s) left in the source")
        }
        Outcome::Refused(error) => format!("{backend}: refused ({}): {error}", refusal_kind(error)),
        Outcome::Failed(error) => format!("{backend}: failed: {error}"),
        Outcome::NotRun => format!("{backend}: not run"),
    }
}

/// The report, its human-readable lines, and the backend that stopped the command.
struct Executed {
    report: Value,
    lines: Vec<String>,
    stopped_at: Option<String>,
}

/// Move per `args` over `targets`, the backends the command addresses in order, each with
/// its file path (`None` for an in-memory backend).
async fn execute(
    args: &DbMoveNamespaceArgs,
    targets: Vec<(String, Option<PathBuf>)>,
) -> Result<Executed> {
    let request = parse_request(&args.source, &args.routes)?;
    let latest = khive_db::migrations::latest_schema_version();
    let (request, outcomes) = tokio::task::spawn_blocking(move || {
        let outcomes = apply(targets, &request, latest);
        (request, outcomes)
    })
    .await
    .context("namespace move task")?;
    let lines = outcomes
        .iter()
        .map(|(backend, outcome)| human_line(backend, outcome))
        .collect();
    let stopped_at = outcomes
        .iter()
        .find(|(_, outcome)| !matches!(outcome, Outcome::Moved(_)))
        .map(|(backend, _)| backend.clone());
    Ok(Executed {
        report: report(&request, &outcomes),
        lines,
        stopped_at,
    })
}

pub async fn run(args: DbMoveNamespaceArgs, targets: Vec<(String, Option<PathBuf>)>) -> Result<()> {
    let executed = execute(&args, targets).await?;
    if args.human {
        for line in &executed.lines {
            println!("{line}");
        }
    } else {
        println!(
            "{}",
            serde_json::to_string(&executed.report).expect("serialize")
        );
    }
    if let Some(stopped) = executed.stopped_at {
        bail!(
            "namespace move stopped at backend {stopped}; backends before it are moved, \
             and the same \
             command run again resumes"
        );
    }
    Ok(())
}

#[cfg(test)]
#[path = "db_move_namespace_tests.rs"]
mod tests;
