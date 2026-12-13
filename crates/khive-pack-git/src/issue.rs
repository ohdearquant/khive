//! `git.issue`: one issue and its discussion as reported by the platform.

use khive_runtime::{NamespaceToken, RuntimeError, VerbRegistry};
use serde_json::{json, Value};

use super::pr_state::refuse;
use super::{endpoint, number, observed_string};
use crate::local_handlers::{required, validate_keys, Failure};
use crate::GitPack;

/// Comment pages read per call: ten pages of one hundred, starting at the page that holds
/// `comments_from`. A longer discussion continues from `comments_next` in the next call.
#[cfg(unix)]
const COMMENT_PAGES: u64 = 10;

/// Comment body bytes returned per call, counted after cleaning: 1 MiB. Comments are returned
/// whole. The comment that would take the total past the budget is left for the next call and
/// named by `comments_next`; a first comment larger than the budget is returned alone.
#[cfg(unix)]
const COMMENT_BYTES: usize = 1_048_576;

/// Text that may span lines (a body), cleaned as `git.check_log` cleans a log: line breaks and
/// tabs kept, terminal escapes and the hidden characters `git.pr_state` removes taken out.
/// Nothing is cut. `altered` is set when anything was removed.
#[cfg(unix)]
fn lines(text: &str, altered: &mut bool) -> String {
    let (cleaned, changed) = super::check_log::clean_log(text.as_bytes());
    if changed {
        *altered = true;
    }
    cleaned
}

/// One-line text (a title, a label, a login) with the hidden characters removed.
#[cfg(unix)]
pub(super) fn line(text: &str, altered: &mut bool) -> String {
    let kept: String = text
        .chars()
        .filter(|c| !super::pr_state::hidden(*c))
        .collect();
    if kept != text {
        *altered = true;
    }
    kept
}

#[cfg(unix)]
fn body(value: &Value, pointer: &str, altered: &mut bool) -> Result<String, Failure> {
    match value.pointer(pointer) {
        Some(Value::String(body)) => Ok(lines(body, altered)),
        Some(Value::Null) | None => Ok(String::new()),
        _ => Err(Failure::refused("remote_response")),
    }
}

#[cfg(unix)]
pub(super) fn author(value: &Value, pointer: &str, altered: &mut bool) -> Result<Value, Failure> {
    match value.pointer(pointer) {
        Some(Value::String(login)) => Ok(json!(line(login, altered))),
        Some(Value::Null) | None => Ok(Value::Null),
        _ => Err(Failure::refused("remote_response")),
    }
}

#[cfg(unix)]
pub(super) fn labels(value: &Value, altered: &mut bool) -> Result<Vec<String>, Failure> {
    let labels = value
        .pointer("/labels")
        .and_then(Value::as_array)
        .ok_or_else(|| Failure::refused("remote_response"))?;
    labels
        .iter()
        .map(|label| observed_string(label, "/name").map(|name| line(name, altered)))
        .collect()
}

impl GitPack {
    /// Validate arguments and policy before resolving credentials or reading the platform.
    #[cfg(unix)]
    pub(crate) async fn handle_issue(
        &self,
        token: &NamespaceToken,
        registry: &VerbRegistry,
        params: Value,
    ) -> Result<Value, RuntimeError> {
        let params = crate::params::parse("git.issue", params)?;
        let invalid = || RuntimeError::InvalidInput("invalid_params".into());
        validate_keys(&params, &["repo", "number", "comments_from"]).map_err(|_| invalid())?;
        let repo = required(&params, "repo").map_err(|_| invalid())?;
        let n = number(&params).map_err(|_| invalid())?;
        let from = match params.get("comments_from") {
            None => 0,
            Some(from) => from.as_u64().ok_or_else(invalid)?,
        };
        let target = self.read_target(token, registry, "git.issue", repo).await?;
        let mut issue = self
            .read_issue(target.secret.value(), &target.slug, n, from)
            .await
            .map_err(refuse)?;
        issue["number"] = json!(n);
        Ok(target.reply(issue))
    }

    #[cfg(unix)]
    async fn read_issue(
        &self,
        secret: &str,
        slug: &str,
        n: u64,
        from: u64,
    ) -> Result<Value, Failure> {
        let issue = self
            .api(secret, "GET", endpoint(slug, &format!("issues/{n}")), None)
            .await?;
        let comments_total = issue
            .pointer("/comments")
            .and_then(Value::as_u64)
            .ok_or_else(|| Failure::refused("remote_response"))?;
        let mut altered = false;
        let labels = labels(&issue, &mut altered)?;
        let is_pull_request = match issue.get("pull_request") {
            None | Some(Value::Null) => false,
            Some(Value::Object(_)) => true,
            _ => return Err(Failure::refused("remote_response")),
        };
        // `next` is the index of the first comment not returned. It is set when the byte budget
        // stops the read, or when the page bound stops it with a full last page and the platform
        // counts more comments than were reached.
        let first_page = from / 100 + 1;
        let mut skip = (from % 100) as usize;
        let mut position = from;
        let mut comments = Vec::new();
        let mut bytes = 0usize;
        let mut next = None;
        let mut last_page_full = false;
        'pages: for page in first_page..first_page + COMMENT_PAGES {
            let reply = self
                .api(
                    secret,
                    "GET",
                    endpoint(
                        slug,
                        &format!("issues/{n}/comments?per_page=100&page={page}"),
                    ),
                    None,
                )
                .await?;
            let batch = reply
                .as_array()
                .ok_or_else(|| Failure::refused("remote_response"))?;
            last_page_full = batch.len() >= 100;
            for comment in batch.iter().skip(skip) {
                let mut changed = false;
                let text = body(comment, "/body", &mut changed)?;
                if !comments.is_empty() && bytes + text.len() > COMMENT_BYTES {
                    next = Some(position);
                    break 'pages;
                }
                bytes += text.len();
                altered |= changed;
                comments.push(json!({
                    "author": author(comment, "/user/login", &mut altered)?,
                    "created_at": observed_string(comment, "/created_at")?,
                    "body": text,
                }));
                position += 1;
            }
            skip = 0;
            if !last_page_full {
                break;
            }
        }
        if next.is_none() && last_page_full && position < comments_total {
            next = Some(position);
        }
        let body = body(&issue, "/body", &mut altered)?;

        Ok(json!({
            "title": line(observed_string(&issue, "/title")?, &mut altered),
            "state": observed_string(&issue, "/state")?,
            "author": author(&issue, "/user/login", &mut altered)?,
            "created_at": observed_string(&issue, "/created_at")?,
            "updated_at": observed_string(&issue, "/updated_at")?,
            "labels": labels,
            "body": body,
            "is_pull_request": is_pull_request,
            "comments": comments,
            "comments_total": comments_total,
            "comments_from": from,
            "comments_next": next,
            // Also true when the listing ends before the platform's count is reached: the count
            // and the pages disagree, comments are missing, and no index resumes the read.
            "comments_truncated": next.is_some() || position < comments_total,
            "comments_budget_bytes": COMMENT_BYTES,
            "text_altered": altered,
            "trust": "untrusted",
        }))
    }
}
