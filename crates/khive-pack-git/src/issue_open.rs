//! Repository-level issue creation (ADR-182 Amendment 36).

#[cfg(unix)]
use super::{endpoint, GitPack, GitWriteRepositoryConfig, Receipt};
use super::{text, Failure};
#[cfg(unix)]
use crate::receipts;
#[cfg(unix)]
use serde_json::json;
use serde_json::Value;

pub(super) fn validate(params: &Value) -> Result<(), Failure> {
    let title = text(params, "title")?;
    let body = text(params, "body")?;
    if title.is_empty() || title.trim() != title || title.chars().any(char::is_control) {
        return Err(Failure::invalid(
            "title must be nonempty, without surrounding whitespace or control characters",
        ));
    }
    if body.contains('\0') {
        return Err(Failure::invalid("body must not contain NUL"));
    }
    Ok(())
}

#[cfg(unix)]
impl GitPack {
    // The common remote path already checked the repository write allowlist, this verb's
    // policy, actor credential, account and repository identity. No branch grant is involved.
    pub(super) async fn open_issue(
        &self,
        secret: &str,
        target: &GitWriteRepositoryConfig,
        login: &str,
        params: &Value,
        receipt: &mut Receipt,
    ) -> Result<Value, Failure> {
        receipt.result = json!({"slug":target.slug, "remote":target.remote, "intent":"open_issue"});
        receipts::persist(self.runtime(), receipt).await?;
        let issue = self
            .api(
                secret,
                "POST",
                endpoint(&target.slug, "issues"),
                Some(json!({"title":params["title"], "body":params["body"]})),
            )
            .await
            .map_err(|failure| {
                // A rejected request proves no effect. Invalid or unavailable post-send
                // evidence does not, including transports supplied by an embedding caller.
                if matches!(failure.reason, "remote_response" | "remote_unavailable") {
                    Failure::unknown(failure.reason)
                } else {
                    failure
                }
            })?;
        let invalid = || Failure::unknown("remote_response");
        let number = issue
            .get("number")
            .and_then(Value::as_u64)
            .filter(|number| *number > 0)
            .ok_or_else(invalid)?;
        let url = format!("https://github.com/{}/issues/{number}", target.slug);
        if issue.get("html_url").and_then(Value::as_str) != Some(url.as_str())
            || issue.get("state").and_then(Value::as_str) != Some("open")
            || issue.get("title") != params.get("title")
            || !(issue.get("body") == params.get("body")
                || (issue.get("body") == Some(&Value::Null)
                    && params.get("body").and_then(Value::as_str) == Some("")))
            || !issue
                .pointer("/user/login")
                .and_then(Value::as_str)
                .is_some_and(|author| author.eq_ignore_ascii_case(login))
            || issue
                .get("pull_request")
                .is_some_and(|marker| !marker.is_null())
        {
            return Err(invalid());
        }
        Ok(
            json!({"repo":receipt.repo, "slug":target.slug, "number":number,
            "url":url, "state":"open", "receipt_id":receipt.id}),
        )
    }
}
