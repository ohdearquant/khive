//! Actions reads (ADR-182 A38). Only validated ids enter a path. Platform URLs
//! establish identity and are never followed as request targets.

use std::collections::BTreeSet;

use chrono::{DateTime, FixedOffset};
use khive_runtime::{NamespaceToken, RuntimeError, VerbRegistry};
use serde_json::{json, Value};

use super::check_log::{log_limit, stored_log, RUNNER_APP, TAIL_BYTES};
use super::listing::{observed_time, positive_number};
use super::pr_state::{clean, count, refuse, rows};
use super::{endpoint, observed_sha, observed_string, segment, ReadTarget};
use crate::local_handlers::{optional, required, Failure};
use crate::GitPack;

fn invalid() -> RuntimeError {
    RuntimeError::InvalidInput("invalid_params".into())
}

fn malformed() -> Failure {
    Failure::refused("remote_response")
}

// Keep the platform's sanitized refusal and rate evidence. The permission
// describes the endpoint, not the cause of a denial.
fn actions_refusal(mut error: Failure) -> RuntimeError {
    if let (Some(remote), Some(detail)) = (&error.remote_refusal, &mut error.detail) {
        if matches!(remote.evidence.status(), 401 | 403 | 404) {
            detail.push_str("; required_permission=\"actions:read\"");
        }
    }
    refuse(error)
}

fn literal<'a>(params: &'a Value, key: &str) -> Result<Option<&'a str>, RuntimeError> {
    let value = optional(params, key).map_err(|_| invalid())?;
    if value.is_some_and(|s| s.len() > 256 || s.contains('\0')) {
        return Err(invalid());
    }
    Ok(value)
}

fn id(params: &Value, key: &str) -> Result<u64, RuntimeError> {
    positive_number(params, key).map_err(|_| invalid())
}

fn paged(resource: &str, per_page: u64, page: u64) -> String {
    format!("{resource}?per_page={per_page}&page={page}")
}

fn text(value: &Value, key: &str, altered: &mut bool) -> Result<Value, Failure> {
    let raw = value.get(key).ok_or_else(malformed)?;
    if raw.is_null() && matches!(key, "head_branch" | "conclusion") {
        return Ok(Value::Null);
    }
    if !raw.is_string() {
        return Err(malformed());
    }
    let limit = if matches!(key, "status" | "conclusion") {
        40
    } else {
        256
    };
    Ok(clean(Some(raw), limit, altered))
}

fn run(row: &Value, altered: &mut bool) -> Result<Value, Failure> {
    Ok(json!({
        "id": positive_number(row, "id")?,
        "workflow_id": positive_number(row, "workflow_id")?,
        "name": text(row, "name", altered)?,
        "event": text(row, "event", altered)?,
        "head_sha": observed_sha(row, "/head_sha")?,
        "head_branch": text(row, "head_branch", altered)?,
        "status": text(row, "status", altered)?,
        "conclusion": text(row, "conclusion", altered)?,
        "created_at": observed_time(row, "/created_at")?,
        "updated_at": observed_time(row, "/updated_at")?,
        "run_attempt": positive_number(row, "run_attempt")?,
    }))
}

impl GitPack {
    async fn actions_get(&self, target: &ReadTarget, path: String) -> Result<Value, RuntimeError> {
        let path = endpoint(&target.slug, &format!("actions/{path}"));
        self.api(target.secret.value(), "GET", path, None)
            .await
            .map_err(actions_refusal)
    }

    pub(crate) async fn handle_runs(
        &self,
        token: &NamespaceToken,
        registry: &VerbRegistry,
        params: Value,
    ) -> Result<Value, RuntimeError> {
        let params = crate::params::parse("git.runs", params)?;
        let repo = required(&params, "repo").map_err(|_| invalid())?;
        let workflow = params
            .get("workflow")
            .map(|_| id(&params, "workflow"))
            .transpose()?;
        let branch = literal(&params, "branch")?;
        let event = literal(&params, "event")?;
        let status = literal(&params, "status")?;
        if let Some(s) = status {
            if !matches!(
                s,
                "completed"
                    | "action_required"
                    | "cancelled"
                    | "failure"
                    | "neutral"
                    | "skipped"
                    | "stale"
                    | "success"
                    | "timed_out"
                    | "in_progress"
                    | "queued"
                    | "requested"
                    | "waiting"
                    | "pending"
            ) {
                return Err(invalid());
            }
        }
        let limit = params
            .get("limit")
            .map(|_| id(&params, "limit"))
            .transpose()?
            .unwrap_or(20);
        if limit > 100 {
            return Err(invalid());
        }
        let target = self.read_target(token, registry, "git.runs", repo).await?;
        let mut path = match workflow {
            Some(n) => paged(&format!("workflows/{n}/runs"), limit, 1),
            None => paged("runs", limit, 1),
        };
        for (key, value) in [("branch", branch), ("event", event), ("status", status)] {
            if let Some(value) = value {
                path.push_str(&format!("&{key}={}", segment(value)));
            }
        }
        let response = self.actions_get(&target, path).await?;
        let total = count(&response, "/total_count").map_err(refuse)?;
        let list = rows(&response, "/workflow_runs").map_err(refuse)?;
        if list.len() as u64 > limit.min(total) {
            return Err(refuse(malformed()));
        }
        let mut altered = false;
        let runs = list
            .iter()
            .map(|row| run(row, &mut altered))
            .collect::<Result<Vec<_>, _>>()
            .map_err(refuse)?;
        Ok(target.reply(json!({
            "filters": {"workflow":workflow, "branch":branch, "event":event, "status":status, "limit":limit},
            "runs": runs, "total": total, "truncated": total > runs.len() as u64,
            "text_altered": altered, "trust": "untrusted",
        })))
    }
}

type Instant = DateTime<FixedOffset>;

fn instant(row: &Value, key: &str) -> Result<Option<Instant>, Failure> {
    match row.get(key) {
        None if key == "created_at" => Ok(None),
        Some(Value::Null) => Ok(None),
        Some(Value::String(time)) => DateTime::parse_from_rfc3339(time)
            .map(Some)
            .map_err(|_| malformed()),
        _ => Err(malformed()),
    }
}

fn seconds(start: Option<Instant>, end: Option<Instant>) -> Result<Option<f64>, Failure> {
    start
        .zip(end)
        .map(|(a, b)| {
            (b - a)
                .to_std()
                .map(|d| d.as_secs_f64())
                .map_err(|_| malformed())
        })
        .transpose()
}

// Jobs and steps have the same lifecycle, but only jobs have a creation time.
fn execution(row: &Value, job: bool, altered: &mut bool) -> Result<Value, Failure> {
    let start = instant(row, "started_at")?;
    let end = instant(row, "completed_at")?;
    let duration = seconds(start, end)?;
    let mut result = json!({
        "name": text(row, "name", altered)?,
        "status": text(row, "status", altered)?,
        "conclusion": text(row, "conclusion", altered)?,
        "started_at": row["started_at"], "completed_at": row["completed_at"],
    });
    if job {
        let created = instant(row, "created_at")?;
        if created.zip(end).is_some_and(|(a, b)| a > b) {
            return Err(malformed());
        }
        result["created_at"] = row["created_at"].clone();
        result["queue_seconds"] = json!(seconds(created, start)?);
        result["run_seconds"] = json!(duration);
    }
    Ok(result)
}

pub(super) fn job_check(job: &Value, slug: &str, run_id: u64) -> Result<u64, Failure> {
    let base = format!("https://api.github.com/repos/{slug}");
    if positive_number(job, "run_id")? != run_id
        || observed_string(job, "/run_url")? != format!("{base}/actions/runs/{run_id}")
    {
        return Err(malformed());
    }
    let link = observed_string(job, "/check_run_url")?;
    let check = link
        .strip_prefix(&format!("{base}/check-runs/"))
        .and_then(|n| n.parse::<u64>().ok())
        .filter(|n| *n > 0)
        .ok_or_else(malformed)?;
    if link != format!("{base}/check-runs/{check}") {
        return Err(malformed());
    }
    Ok(check)
}

fn job_row(
    job: &Value,
    slug: &str,
    run_id: u64,
    attempt: u64,
    ids: &mut BTreeSet<u64>,
    altered: &mut bool,
) -> Result<Value, Failure> {
    let job_id = positive_number(job, "id")?;
    job_check(job, slug, run_id)?;
    if !ids.insert(job_id)
        || (job.get("run_attempt").is_some() && positive_number(job, "run_attempt")? != attempt)
    {
        return Err(malformed());
    }
    let mut result = execution(job, true, altered)?;
    result["id"] = json!(job_id);
    let mut numbers = BTreeSet::new();
    let mut steps = Vec::new();
    for step in rows(job, "/steps")? {
        let number = positive_number(step, "number")?;
        if !numbers.insert(number) {
            return Err(malformed());
        }
        let mut item = execution(step, false, altered)?;
        item["number"] = json!(number);
        steps.push(item);
    }
    result["steps"] = Value::Array(steps);
    Ok(result)
}

impl GitPack {
    async fn observed_run(&self, target: &ReadTarget, run_id: u64) -> Result<Value, RuntimeError> {
        let run = self.actions_get(target, format!("runs/{run_id}")).await?;
        if positive_number(&run, "id").map_err(refuse)? != run_id {
            return Err(refuse(malformed()));
        }
        Ok(run)
    }

    pub(crate) async fn handle_run_jobs(
        &self,
        token: &NamespaceToken,
        registry: &VerbRegistry,
        params: Value,
    ) -> Result<Value, RuntimeError> {
        let params = crate::params::parse("git.run_jobs", params)?;
        let repo = required(&params, "repo").map_err(|_| invalid())?;
        let run_id = id(&params, "run_id")?;
        let target = self
            .read_target(token, registry, "git.run_jobs", repo)
            .await?;
        let run = self.observed_run(&target, run_id).await?;
        let attempt = positive_number(&run, "run_attempt").map_err(refuse)?;
        let mut total = 0;
        let mut jobs = Vec::new();
        let mut ids = BTreeSet::new();
        let mut altered = false;
        let resource = format!("runs/{run_id}/attempts/{attempt}/jobs");
        for page in 1..=10 {
            let path = paged(&resource, 100, page);
            let response = self.actions_get(&target, path).await?;
            let reported = count(&response, "/total_count").map_err(refuse)?;
            let list = rows(&response, "/jobs").map_err(refuse)?;
            if page == 1 {
                total = reported;
            }
            if reported != total || list.len() > 100 || (jobs.len() + list.len()) as u64 > total {
                return Err(refuse(malformed()));
            }
            for job in list {
                jobs.push(
                    job_row(job, &target.slug, run_id, attempt, &mut ids, &mut altered)
                        .map_err(refuse)?,
                );
            }
            if list.len() < 100 || jobs.len() as u64 == total {
                break;
            }
        }
        Ok(target.reply(json!({
            "run_id": run_id, "run_attempt": attempt, "jobs": jobs,
            "total": total, "truncated": (jobs.len() as u64) < total,
            "text_altered": altered, "trust": "untrusted",
        })))
    }
}

fn matches_tail(text: &str, grep: Option<&str>, lines: usize) -> (usize, String) {
    let mut count = 0;
    let mut remaining = TAIL_BYTES;
    let mut tail = Vec::new();
    for line in text.split_inclusive('\n').rev() {
        if grep.is_some_and(|needle| !line.strip_suffix('\n').unwrap_or(line).contains(needle)) {
            continue;
        }
        count += 1;
        if count <= lines && remaining > 0 {
            let mut start = line.len().saturating_sub(remaining);
            while !line.is_char_boundary(start) {
                start += 1;
            }
            tail.push(&line[start..]);
            remaining = remaining.saturating_sub(line.len());
        }
    }
    tail.reverse();
    (count, tail.concat())
}

impl GitPack {
    pub(crate) async fn handle_job_log(
        &self,
        token: &NamespaceToken,
        registry: &VerbRegistry,
        params: Value,
    ) -> Result<Value, RuntimeError> {
        let params = crate::params::parse("git.job_log", params)?;
        let repo = required(&params, "repo").map_err(|_| invalid())?;
        let job_id = id(&params, "job_id")?;
        let grep = literal(&params, "grep")?;
        let lines = super::check_log::tail_lines(&params)?;
        let target = self
            .read_target(token, registry, "git.job_log", repo)
            .await?;
        let slug = &target.slug;
        let job = self.actions_get(&target, format!("jobs/{job_id}")).await?;
        if positive_number(&job, "id").map_err(refuse)? != job_id {
            return Err(refuse(malformed()));
        }
        if observed_string(&job, "/status").map_err(refuse)? != "completed" {
            return Err(refuse(Failure::refused("check_not_completed")));
        }
        let run_id = positive_number(&job, "run_id").map_err(refuse)?;
        let check_id = job_check(&job, slug, run_id).map_err(refuse)?;
        let run = self.observed_run(&target, run_id).await?;
        let head = observed_sha(&job, "/head_sha").map_err(refuse)?;
        if observed_sha(&run, "/head_sha").map_err(refuse)? != head {
            return Err(refuse(malformed()));
        }
        let secret = target.secret.value();
        let check = self
            .api(
                secret,
                "GET",
                endpoint(slug, &format!("check-runs/{check_id}")),
                None,
            )
            .await
            .map_err(refuse)?;
        let details = format!("https://github.com/{slug}/actions/runs/{run_id}/job/{job_id}");
        if positive_number(&check, "id").map_err(refuse)? != check_id
            || observed_string(&check, "/app/slug").map_err(refuse)? != RUNNER_APP
            || observed_string(&check, "/status").map_err(refuse)? != "completed"
            || observed_sha(&check, "/head_sha").map_err(refuse)? != head
            || observed_string(&check, "/details_url").map_err(refuse)? != details
            || (check.get("run_id").is_some() && check["run_id"] != run_id)
        {
            return Err(refuse(malformed()));
        }
        let download = self
            .remote_transport()
            .download_reported(
                secret,
                endpoint(slug, &format!("actions/jobs/{job_id}/logs")),
                log_limit(),
            )
            .await
            .map_err(|e| actions_refusal(e.into()))?;
        let kept = download.kept.len() as u64;
        let (text, altered) = stored_log(download.kept, secret, download.total > kept);
        let bytes = text.len();
        let (matched, tail) = matches_tail(&text, grep, lines);
        let log = self
            .runtime()
            .require_blob_store()?
            .put(text.into_bytes())
            .await
            .map_err(|error| RuntimeError::Internal(format!("job log not stored: {error}")))?;
        let mut result = target.reply(json!({
            "job_id": job_id, "run_id": run_id, "check_run_id": check_id, "log": log.as_str(),
            "bytes": bytes, "kept_bytes": kept, "total_bytes": download.total, "complete": kept == download.total,
            "grep": grep, "matched_lines": matched, "match_scope": "kept_log",
            "text_altered": altered, "trust": "untrusted",
        }));
        if lines > 0 {
            result["tail"] = json!(tail);
        }
        Ok(result)
    }
}
