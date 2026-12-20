//! `git.issue_comment` and `git.issue_close` (ADR-182 Amendment 37): comment on an issue, or
//! close one, under the admission of the other repository writes.
//!
//! Both verbs reach this module from `perform_remote` after the shared checks: allowlist, caller
//! policy, credential, platform account and repository identity. The target is read here and has
//! to be an issue; a pull request's number refuses `target_is_pull_request` before any write.
//! Only the conversation endpoint and verification are shared with `git.pr_comment`.

use khive_runtime::engine_config::GitWriteRepositoryConfig;
#[cfg(unix)]
use khive_runtime::{NamespaceToken, RuntimeError, VerbRegistry};
#[cfg(unix)]
use khive_storage::types::{SqlStatement, SqlValue};
use serde_json::{json, Value};

#[cfg(unix)]
use super::observed_string;
use super::{endpoint, number, text, ApiRequest, Failure};
#[cfg(unix)]
use crate::local_handlers::checked_policy;
#[cfg(unix)]
use crate::receipts;
use crate::receipts::Receipt;
#[cfg(unix)]
use crate::sql::sql;
use crate::GitPack;

/// Argument rules the schema cannot state alone; called from `validate`.
pub(super) fn validate(verb: &str, params: &Value) -> Result<(), Failure> {
    number(params)?;
    if matches!(verb, "git.issue_comment" | "git.pr_comment") {
        let body = text(params, "body")?;
        if body.is_empty() || body.contains('\0') {
            return Err(Failure::invalid(
                "body must be nonempty and must not contain NUL",
            ));
        }
    }
    Ok(())
}

/// A request that was sent and then failed without a definite rejection proves no outcome.
fn sent(failure: Failure) -> Failure {
    if matches!(failure.reason, "remote_response" | "remote_unavailable") {
        Failure::unknown(failure.reason)
    } else {
        failure
    }
}

/// What `perform_remote` has already established about the caller and the repository.
pub(super) struct Caller<'a> {
    pub(super) secret: &'a str,
    pub(super) target: &'a GitWriteRepositoryConfig,
    pub(super) login: &'a str,
}

#[cfg(unix)]
impl GitPack {
    pub(super) async fn change_issue(
        &self,
        token: &NamespaceToken,
        registry: &VerbRegistry,
        verb: &str,
        params: &Value,
        receipt: &mut Receipt,
        caller: Caller<'_>,
    ) -> Result<Value, Failure> {
        let n = number(params)?;
        let issue = self
            .api(
                caller.secret,
                "GET",
                endpoint(&caller.target.slug, &format!("issues/{n}")),
                None,
            )
            .await?;
        if issue.get("number").and_then(Value::as_u64) != Some(n) {
            return Err(Failure::refused("remote_response"));
        }
        match issue.get("pull_request") {
            None | Some(Value::Null) => {}
            Some(Value::Object(_)) => return Err(Failure::refused("target_is_pull_request")),
            _ => return Err(Failure::refused("remote_response")),
        }
        let state = observed_string(&issue, "/state")?;
        if !matches!(state, "open" | "closed") {
            return Err(Failure::refused("remote_response"));
        }
        if verb == "git.issue_comment" {
            receipt.result = json!({"number":n,"slug":caller.target.slug});
            self.admit_publication(caller.target, params, receipt, "comment_issue")
                .await?;
            return self.publish_comment(n, params, receipt, &caller).await;
        }
        if state == "closed" {
            return Err(Failure::refused("issue_closed"));
        }
        receipt.result = json!({"number":n});
        let authority = self
            .issue_close_authority(token, registry, n, &issue, receipt, &caller)
            .await?;
        self.close_issue(n, authority, receipt, &caller).await
    }
}

impl GitPack {
    /// One conversation POST after the target's own admission and durable intent.
    pub(super) async fn publish_comment(
        &self,
        n: u64,
        params: &Value,
        receipt: &mut Receipt,
        caller: &Caller<'_>,
    ) -> Result<Value, Failure> {
        let body = text(params, "body")?;
        let invalid = || Failure::unknown("remote_response");
        let pr = receipt.verb == "git.pr_comment";
        let slug = &caller.target.slug;
        let path = endpoint(slug, &format!("issues/{n}/comments"));
        let payload = Some(json!({"body":body}));
        let comment = if pr {
            let (status, value) = self
                .remote_transport()
                .api_status_reported(
                    caller.secret,
                    ApiRequest {
                        method: "POST",
                        path,
                        body: payload,
                    },
                )
                .await
                .map_err(|error| sent(error.into()))?;
            if status != 201
                || value["issue_url"].as_str()
                    != Some(&format!("https://api.github.com/repos/{slug}/issues/{n}"))
            {
                return Err(invalid());
            }
            value
        } else {
            self.api(caller.secret, "POST", path, payload)
                .await
                .map_err(sent)?
        };
        let id = comment
            .get("id")
            .and_then(Value::as_u64)
            .filter(|id| *id > 0)
            .ok_or_else(invalid)?;
        let page = if pr { "pull" } else { "issues" };
        let url = format!("https://github.com/{slug}/{page}/{n}#issuecomment-{id}");
        if comment.get("html_url").and_then(Value::as_str) != Some(url.as_str())
            || comment.get("body").and_then(Value::as_str) != Some(body)
            || !comment
                .pointer("/user/login")
                .and_then(Value::as_str)
                .is_some_and(|author| author.eq_ignore_ascii_case(caller.login))
        {
            return Err(invalid());
        }
        let mut result = json!({"repo":receipt.repo, "slug":slug, "number":n,
            "comment_id":id, "url":url, "receipt_id":receipt.id});
        if pr {
            result["head_sha"] = receipt.result["head_sha"].clone();
            result["authority"] = receipt.result["authority"].clone();
        }
        receipt.result = result.clone();
        Ok(result)
    }
}

#[cfg(unix)]
impl GitPack {
    /// Who may close this issue: its opener by platform login, its opener by this actor's own
    /// successful `git.issue_open` receipt, or a caller the `git.issue_close.others` policy
    /// allows. The answer is named on the result.
    async fn issue_close_authority(
        &self,
        token: &NamespaceToken,
        registry: &VerbRegistry,
        n: u64,
        issue: &Value,
        receipt: &mut Receipt,
        caller: &Caller<'_>,
    ) -> Result<Value, Failure> {
        if issue
            .pointer("/user/login")
            .and_then(Value::as_str)
            .is_some_and(|author| author.eq_ignore_ascii_case(caller.login))
        {
            return Ok(json!({"source":"platform_login"}));
        }
        if self
            .issue_opened_by_actor(receipt, n, &caller.target.slug)
            .await?
        {
            return Ok(json!({"source":"issue_open_receipt"}));
        }
        let policy = checked_policy(registry, token, "git.issue_close.others")
            .await
            .unwrap_or_else(
                |_| json!({"decision":"deny", "source":"policy_unavailable", "id":null}),
            );
        receipt.result["authority"] = json!({"source":"policy", "policy":policy});
        receipts::persist(self.runtime(), receipt).await?;
        if policy["decision"] != "allow" {
            return Err(Failure::refused("not_opener"));
        }
        Ok(json!({"source":"policy", "policy":policy}))
    }

    /// Whether this actor holds a committed `git.issue_open` receipt for issue `n` of this local
    /// repository, recorded against `slug`, the platform repository this call resolves to. A
    /// receipt recorded against another platform repository is no evidence.
    async fn issue_opened_by_actor(
        &self,
        receipt: &Receipt,
        n: u64,
        slug: &str,
    ) -> Result<bool, Failure> {
        let mut reader = self
            .runtime()
            .sql()
            .reader()
            .await
            .map_err(RuntimeError::from)?;
        let rows = reader
            .query_all(SqlStatement {
                sql: sql!("issue_open_receipts_by_number_select").into(),
                params: vec![
                    SqlValue::Text(receipt.namespace.clone()),
                    SqlValue::Text(receipt.repo.clone()),
                    SqlValue::Text(receipt.actor.clone()),
                    SqlValue::Integer(
                        i64::try_from(n).map_err(|_| Failure::invalid("number too large"))?,
                    ),
                    SqlValue::Text(slug.to_string()),
                ],
                label: Some("git_issue_opener".into()),
            })
            .await
            .map_err(RuntimeError::from)?;
        Ok(!rows.is_empty())
    }

    /// One PATCH, verified by the issue's number, its closed state and its reason.
    async fn close_issue(
        &self,
        n: u64,
        authority: Value,
        receipt: &mut Receipt,
        caller: &Caller<'_>,
    ) -> Result<Value, Failure> {
        receipt.result = json!({"number":n, "intent":"close_issue", "authority":authority});
        receipts::persist(self.runtime(), receipt).await?;
        let reply = self
            .api(
                caller.secret,
                "PATCH",
                endpoint(&caller.target.slug, &format!("issues/{n}")),
                Some(json!({"state":"closed", "state_reason":"completed"})),
            )
            .await
            .map_err(sent)?;
        if reply.get("number").and_then(Value::as_u64) != Some(n)
            || reply.get("state").and_then(Value::as_str) != Some("closed")
            || reply.get("state_reason").and_then(Value::as_str) != Some("completed")
            || reply
                .get("pull_request")
                .is_some_and(|marker| !marker.is_null())
        {
            return Err(Failure::unknown("remote_response"));
        }
        let result = json!({"repo":receipt.repo, "slug":caller.target.slug, "number":n,
            "state":"closed", "state_reason":"completed", "authority":authority,
            "receipt_id":receipt.id});
        receipt.result = result.clone();
        Ok(result)
    }
}
