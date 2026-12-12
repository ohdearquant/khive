//! `git.pr_list` and `git.issue_list`: bounded listings from the platform.

#[cfg(unix)]
use std::collections::BTreeSet;

use khive_runtime::{NamespaceToken, RuntimeError, VerbRegistry};
use serde_json::{json, Value};

#[cfg(unix)]
use super::issue::{author, labels, line};
use super::{endpoint, observed_sha, observed_string, segment};
use crate::local_handlers::{required, validate_keys, Failure};
#[cfg(unix)]
use crate::write_argv::validate_ref_name;
use crate::{credentials, GitPack};

/// Rows the platform returns per page.
#[cfg(unix)]
const PAGE: u64 = 100;

#[cfg(unix)]
const DEFAULT_LIMIT: u64 = 100;

#[cfg(unix)]
const MAX_LIMIT: u64 = 1000;

/// What a listing resolved to before its first listing request.
#[cfg(unix)]
struct ListTarget {
    repo: String,
    index: usize,
    slug: String,
    state: String,
    limit: u64,
    /// The head branch (`git.pr_list`) or the label (`git.issue_list`) the listing is narrowed to.
    filter: Option<String>,
    /// `filter` as the encoded query pair each listing request carries, or empty.
    query: String,
    secret: credentials::Secret,
}

fn refuse(failure: Failure) -> RuntimeError {
    super::pr_state::refuse(failure)
}

#[cfg(unix)]
fn requested_state(params: &Value) -> Result<&str, RuntimeError> {
    match params.get("state") {
        None => Ok("open"),
        Some(Value::String(state)) if matches!(state.as_str(), "open" | "closed" | "all") => {
            Ok(state.as_str())
        }
        _ => Err(RuntimeError::InvalidInput("invalid_params".into())),
    }
}

#[cfg(unix)]
fn requested_limit(params: &Value) -> Result<u64, RuntimeError> {
    match params.get("limit") {
        None => Ok(DEFAULT_LIMIT),
        Some(value) => value
            .as_u64()
            .filter(|limit| (1..=MAX_LIMIT).contains(limit))
            .ok_or_else(|| RuntimeError::InvalidInput("invalid_params".into())),
    }
}

/// The head branch a pull request listing is narrowed to: a branch name git accepts, so the
/// `owner:branch` pair the platform reads cannot be split another way.
#[cfg(unix)]
fn requested_head(params: &Value) -> Result<Option<String>, RuntimeError> {
    match params.get("head") {
        None => Ok(None),
        Some(Value::String(branch)) if validate_ref_name("head", branch).is_ok() => {
            Ok(Some(branch.clone()))
        }
        _ => Err(RuntimeError::InvalidInput("invalid_params".into())),
    }
}

/// The longest label a listing is narrowed to, in UTF-8 bytes.
#[cfg(unix)]
const MAX_LABEL_BYTES: usize = 256;

/// The one literal label an issue listing is narrowed to. The platform reads a comma as a
/// separator between labels, so a name holding one could not be asked for alone.
#[cfg(unix)]
fn requested_label(params: &Value) -> Result<Option<String>, RuntimeError> {
    match params.get("label") {
        None => Ok(None),
        Some(Value::String(label))
            if !label.is_empty()
                && label.len() <= MAX_LABEL_BYTES
                && !label.contains(['\0', ',']) =>
        {
            Ok(Some(label.clone()))
        }
        _ => Err(RuntimeError::InvalidInput("invalid_params".into())),
    }
}

/// Whether a pull request's head is `branch` of the repository itself. A head filter the
/// platform did not apply returns other rows, and those are no answer to the request.
#[cfg(unix)]
fn head_matches(pull_request: &Value, slug: &str, branch: &str) -> bool {
    pull_request.pointer("/head/ref").and_then(Value::as_str) == Some(branch)
        && pull_request
            .pointer("/head/repo/full_name")
            .and_then(Value::as_str)
            == Some(slug)
}

/// Whether an entry carries `label`. The platform treats label names without regard to case.
#[cfg(unix)]
fn label_matches(issue: &Value, label: &str) -> bool {
    issue
        .pointer("/labels")
        .and_then(Value::as_array)
        .is_some_and(|labels| {
            labels.iter().any(|entry| {
                entry
                    .pointer("/name")
                    .and_then(Value::as_str)
                    .is_some_and(|name| name.eq_ignore_ascii_case(label))
            })
        })
}

#[cfg(unix)]
fn positive_number(value: &Value, field: &str) -> Result<u64, Failure> {
    value
        .get(field)
        .and_then(Value::as_u64)
        .filter(|number| *number > 0)
        .ok_or_else(|| Failure::refused("remote_response"))
}

#[cfg(unix)]
fn observed_state(value: &Value) -> Result<&str, Failure> {
    let state = observed_string(value, "/state")?;
    if !matches!(state, "open" | "closed") {
        return Err(Failure::refused("remote_response"));
    }
    Ok(state)
}

#[cfg(unix)]
fn observed_time<'a>(value: &'a Value, pointer: &str) -> Result<&'a str, Failure> {
    let time = observed_string(value, pointer)?;
    chrono::DateTime::parse_from_rfc3339(time).map_err(|_| Failure::refused("remote_response"))?;
    Ok(time)
}

/// The listing request for one page. The order is named in the request, never left to the
/// platform's default. `filter` is the encoded query pair that narrows the listing, or empty.
#[cfg(unix)]
fn page_path(
    slug: &str,
    resource: &str,
    state: &str,
    filter: &str,
    per_page: u64,
    page: u64,
) -> String {
    endpoint(
        slug,
        &format!(
            "{resource}?state={state}{filter}&sort=created&direction=desc&per_page={per_page}&page={page}"
        ),
    )
}

impl GitPack {
    #[cfg(not(unix))]
    pub(crate) async fn handle_pr_list(
        &self,
        _token: &NamespaceToken,
        _registry: &VerbRegistry,
        _params: Value,
    ) -> Result<Value, RuntimeError> {
        Err(refuse(Failure::refused("actor_unmapped")))
    }

    /// Validate arguments and policy before resolving credentials or reading the platform.
    #[cfg(unix)]
    pub(crate) async fn handle_pr_list(
        &self,
        token: &NamespaceToken,
        registry: &VerbRegistry,
        params: Value,
    ) -> Result<Value, RuntimeError> {
        let target = self
            .list_target(token, registry, "git.pr_list", params)
            .await?;
        let (rows, truncated) = self
            .read_list(
                target.secret.value(),
                &target.slug,
                "pulls",
                &target.state,
                &target.query,
                target.limit,
            )
            .await
            .map_err(refuse)?;
        if let Some(branch) = &target.filter {
            if !rows
                .iter()
                .all(|pull_request| head_matches(pull_request, &target.slug, branch))
            {
                return Err(refuse(Failure::refused("remote_response")));
            }
        }
        let mut altered = false;
        let pull_requests = rows
            .iter()
            .map(|pull_request| {
                let draft = pull_request
                    .get("draft")
                    .and_then(Value::as_bool)
                    .ok_or_else(|| Failure::refused("remote_response"))?;
                Ok(json!({
                    "number": positive_number(pull_request, "number")?,
                    "title": line(observed_string(pull_request, "/title")?, &mut altered),
                    "state": observed_state(pull_request)?,
                    "draft": draft,
                    "author": author(pull_request, "/user/login", &mut altered)?,
                    "head_ref": line(observed_string(pull_request, "/head/ref")?, &mut altered),
                    "head_sha": observed_sha(pull_request, "/head/sha")?,
                    "base_ref": line(observed_string(pull_request, "/base/ref")?, &mut altered),
                    "created_at": observed_time(pull_request, "/created_at")?,
                    "updated_at": observed_time(pull_request, "/updated_at")?,
                }))
            })
            .collect::<Result<Vec<_>, Failure>>()
            .map_err(refuse)?;
        let mut reply = json!({
            "repo": target.repo,
            "gate": {"decision":"allow", "source":"git_write.allowed", "id": target.index},
            "slug": target.slug,
            "state": target.state,
            "pull_requests": pull_requests,
            "truncated": truncated,
            "text_altered": altered,
            "trust": "untrusted",
        });
        if let Some(branch) = target.filter {
            reply["head"] = json!(branch);
        }
        Ok(reply)
    }

    #[cfg(not(unix))]
    pub(crate) async fn handle_issue_list(
        &self,
        _token: &NamespaceToken,
        _registry: &VerbRegistry,
        _params: Value,
    ) -> Result<Value, RuntimeError> {
        Err(refuse(Failure::refused("actor_unmapped")))
    }

    /// Validate arguments and policy before resolving credentials or reading the platform.
    #[cfg(unix)]
    pub(crate) async fn handle_issue_list(
        &self,
        token: &NamespaceToken,
        registry: &VerbRegistry,
        params: Value,
    ) -> Result<Value, RuntimeError> {
        let target = self
            .list_target(token, registry, "git.issue_list", params)
            .await?;
        let (rows, truncated) = self
            .read_list(
                target.secret.value(),
                &target.slug,
                "issues",
                &target.state,
                &target.query,
                target.limit,
            )
            .await
            .map_err(refuse)?;
        if let Some(label) = &target.filter {
            if !rows.iter().all(|issue| label_matches(issue, label)) {
                return Err(refuse(Failure::refused("remote_response")));
            }
        }
        let mut altered = false;
        let mut issues = Vec::new();
        let mut pull_requests_omitted = 0u64;
        for issue in &rows {
            match issue.get("pull_request") {
                None | Some(Value::Null) => {}
                Some(Value::Object(_)) => {
                    pull_requests_omitted += 1;
                    continue;
                }
                _ => return Err(refuse(Failure::refused("remote_response"))),
            }
            let comments = issue
                .get("comments")
                .and_then(Value::as_u64)
                .ok_or_else(|| refuse(Failure::refused("remote_response")))?;
            issues.push(json!({
                "number": positive_number(issue, "number").map_err(refuse)?,
                "title": line(observed_string(issue, "/title").map_err(refuse)?, &mut altered),
                "state": observed_state(issue).map_err(refuse)?,
                "author": author(issue, "/user/login", &mut altered).map_err(refuse)?,
                "labels": labels(issue, &mut altered).map_err(refuse)?,
                "comments": comments,
                "created_at": observed_time(issue, "/created_at").map_err(refuse)?,
                "updated_at": observed_time(issue, "/updated_at").map_err(refuse)?,
            }));
        }
        let mut reply = json!({
            "repo": target.repo,
            "gate": {"decision":"allow", "source":"git_write.allowed", "id": target.index},
            "slug": target.slug,
            "state": target.state,
            "issues": issues,
            "pull_requests_omitted": pull_requests_omitted,
            "truncated": truncated,
            "text_altered": altered,
            "trust": "untrusted",
        });
        if let Some(label) = target.filter {
            reply["label"] = json!(label);
        }
        Ok(reply)
    }

    /// Arguments, the repo-only allowlist match, the verb's own policy, the repository mapping and
    /// the dispatching actor's credential, in that order, before any platform request.
    #[cfg(unix)]
    async fn list_target(
        &self,
        token: &NamespaceToken,
        registry: &VerbRegistry,
        verb: &'static str,
        params: Value,
    ) -> Result<ListTarget, RuntimeError> {
        let params = crate::params::parse(verb, params)?;
        let invalid = || RuntimeError::InvalidInput("invalid_params".into());
        let pulls = verb == "git.pr_list";
        let keys: &[&str] = if pulls {
            &["repo", "state", "limit", "head"]
        } else {
            &["repo", "state", "limit", "label"]
        };
        validate_keys(&params, keys).map_err(|_| invalid())?;
        let repo = required(&params, "repo").map_err(|_| invalid())?;
        let state = requested_state(&params)?.to_owned();
        let limit = requested_limit(&params)?;
        let filter = if pulls {
            requested_head(&params)?
        } else {
            requested_label(&params)?
        };
        let (canonical, index) = self.read_gate(token, registry, verb, repo).await?;
        let target = self.remote_repository(&canonical).map_err(refuse)?;
        if target.slug.is_empty() {
            return Err(refuse(Failure::refused("remote_scheme")));
        }
        if target.remote.trim_end_matches(".git") != format!("https://github.com/{}", target.slug) {
            return Err(refuse(Failure::refused("repository_identity")));
        }
        let config = &self.runtime().config().git_write;
        let (_, secret) = credentials::resolve_remote(config, &token.actor().label())
            .await
            .map_err(|_| refuse(Failure::refused("actor_unmapped")))?;
        let remote = self
            .api(
                secret.value(),
                "GET",
                format!("repos/{}", target.slug),
                None,
            )
            .await
            .map_err(refuse)?;
        let matches = observed_string(&remote, "/full_name").map_err(refuse)? == target.slug
            && observed_string(&remote, "/visibility").map_err(refuse)? == target.visibility;
        if !matches {
            return Err(refuse(Failure::refused("repository_identity_mismatch")));
        }
        let query = match &filter {
            None => String::new(),
            Some(branch) if pulls => {
                // The platform names a head branch as `owner:branch`.
                let owner = target
                    .slug
                    .split_once('/')
                    .map(|(owner, _)| owner)
                    .ok_or_else(|| refuse(Failure::refused("repository_identity")))?;
                format!("&head={}:{}", segment(owner), segment(branch))
            }
            Some(label) => format!("&labels={}", segment(label)),
        };
        Ok(ListTarget {
            repo: canonical.display().to_string(),
            index,
            slug: target.slug,
            state,
            limit,
            filter,
            query,
            secret,
        })
    }

    /// Read at most the requested number of platform entries before removing repeats.
    /// A partial final page or a one-row lookahead establishes whether any entries remain.
    #[cfg(unix)]
    async fn read_list(
        &self,
        secret: &str,
        slug: &str,
        resource: &str,
        state: &str,
        filter: &str,
        limit: u64,
    ) -> Result<(Vec<Value>, bool), Failure> {
        let mut rows = Vec::new();
        let mut seen = BTreeSet::new();
        let per_page = PAGE.min(limit);
        let mut remaining = limit;
        for page in 1..=limit.div_ceil(per_page) {
            let reply = self
                .api(
                    secret,
                    "GET",
                    page_path(slug, resource, state, filter, per_page, page),
                    None,
                )
                .await?;
            let batch = reply
                .as_array()
                .filter(|batch| batch.len() as u64 <= per_page)
                .ok_or_else(|| Failure::refused("remote_response"))?;
            let take = (batch.len() as u64).min(remaining);
            for row in batch.iter().take(take as usize) {
                if seen.insert(positive_number(row, "number")?) {
                    rows.push(row.clone());
                }
            }
            remaining -= take;
            if batch.len() as u64 > take {
                return Ok((rows, true));
            }
            if (batch.len() as u64) < per_page {
                return Ok((rows, false));
            }
        }
        let next = self
            .api(
                secret,
                "GET",
                page_path(slug, resource, state, filter, 1, limit + 1),
                None,
            )
            .await?;
        let next = next
            .as_array()
            .filter(|batch| batch.len() <= 1)
            .ok_or_else(|| Failure::refused("remote_response"))?;
        Ok((rows, !next.is_empty()))
    }
}
