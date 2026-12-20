//! `git.pr_edit` and `git.pr_close` (ADR-182 Amendment 17): change a pull request's title or
//! body, or close it, under the same gates as the other pull request writes. `git.pr_ready`
//! (Amendment 28) marks a draft ready for review under the same gates, and `git.pr_update_branch`
//! (Amendment 42) asks the platform to merge the base into the head under them.
//!
//! `git.pr_comment` (Amendment 44) also uses the opener check for closed and merged requests.
//! The verbs reach this module from `perform_remote` after the shared checks: allowlist, caller
//! policy, credential, platform account, repository identity, the pull request read and the
//! `expected_head` comparison. What is decided here is who may change a pull request: the
//! account or actor that opened it, or a caller the `<verb>.others` policy allows.

use khive_runtime::engine_config::GitWriteRepositoryConfig;
use khive_runtime::{NamespaceToken, VerbRegistry};
use serde_json::{json, Map, Value};

use super::{endpoint, number, observed_sha, observed_string};
use crate::local_handlers::{checked_policy, optional, Failure};
use crate::receipts::{self, Receipt};
use crate::GitPack;

/// What `perform_remote` has already established about the pull request and the caller.
pub(super) struct Opened<'a> {
    pub(super) secret: &'a str,
    pub(super) target: &'a GitWriteRepositoryConfig,
    pub(super) pr: &'a Value,
    pub(super) head: &'a str,
    pub(super) login: &'a str,
    pub(super) credential_ref: &'a str,
}

/// The one GraphQL document `git.pr_ready` sends: the platform has no REST call that takes a pull
/// request out of draft. It is fixed here, and its only variable is the pull request's node id,
/// taken from the pack's own read of the pull request; nothing a caller supplies reaches it.
const MARK_READY: &str = "mutation($id: ID!) { markPullRequestReadyForReview(input: {pullRequestId: $id}) { pullRequest { number isDraft headRefOid } } }";

/// The PATCH body for `git.pr_edit`: the fields the caller supplied, as supplied.
///
/// The reply must carry each field as sent, so a title the platform could store altered
/// (surrounding whitespace, a line break or another control character) is refused here: its
/// edit could land and still leave the receipt unknown.
fn edit_fields(params: &Value) -> Result<Map<String, Value>, Failure> {
    let mut fields = Map::new();
    if let Some(title) = optional(params, "title")? {
        if title.trim() != title || title.chars().any(char::is_control) {
            return Err(Failure::invalid(
                "title must not start or end with whitespace or hold a control character",
            ));
        }
        fields.insert("title".into(), json!(title));
    }
    if let Some(body) = params.get("body") {
        let body = body
            .as_str()
            .ok_or_else(|| Failure::invalid("body must be a string"))?;
        fields.insert("body".into(), json!(body));
    }
    if fields.is_empty() {
        return Err(Failure::invalid("git.pr_edit needs title, body or both"));
    }
    Ok(fields)
}

/// Argument rules the schema cannot state alone; called from `validate`.
pub(super) fn validate(verb: &str, params: &Value) -> Result<(), Failure> {
    number(params)?;
    if verb == "git.pr_edit" {
        edit_fields(params)?;
    }
    Ok(())
}

impl GitPack {
    /// Who may change this pull request: its opener by platform login, its opener by a
    /// `git.pr_open` receipt of this actor or credential, or a caller the `<verb>.others`
    /// policy allows. The answer is named on the result.
    pub(super) async fn pr_change_authority(
        &self,
        token: &NamespaceToken,
        registry: &VerbRegistry,
        verb: &str,
        receipt: &mut Receipt,
        opened: &Opened<'_>,
    ) -> Result<Value, Failure> {
        let n = number(&receipt.inputs)?;
        if opened
            .login
            .eq_ignore_ascii_case(observed_string(opened.pr, "/user/login")?)
        {
            return Ok(json!({"source":"platform_login"}));
        }
        if self
            .opened_by_actor_or_reference(receipt, n, opened.credential_ref, &opened.target.slug)
            .await?
        {
            return Ok(json!({"source":"pr_open_receipt"}));
        }
        let policy = checked_policy(registry, token, &format!("{verb}.others"))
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

    pub(super) async fn change_pr(
        &self,
        token: &NamespaceToken,
        registry: &VerbRegistry,
        verb: &str,
        params: &Value,
        receipt: &mut Receipt,
        opened: Opened<'_>,
    ) -> Result<Value, Failure> {
        let n = number(params)?;
        let expected = opened.head;
        receipt.result = json!({"number":n, "head_sha":expected});
        // An open draft only, refused before any write: there is no successful no-op.
        if verb == "git.pr_ready" && opened.pr.get("draft").and_then(Value::as_bool) != Some(true) {
            return Err(Failure::refused("pull_request_not_draft"));
        }
        if verb == "git.pr_update_branch" {
            super::pr_update_branch::head_in_this_repository(&opened)?;
        }
        let authority = self
            .pr_change_authority(token, registry, verb, receipt, &opened)
            .await?;
        if verb == "git.pr_comment" {
            receipt.result["authority"] = authority;
            receipt.result["slug"] = json!(opened.target.slug);
            self.screen_public_text(&opened.target.visibility, params, receipt)?;
            receipt.result["intent"] = json!("comment_pr");
            receipts::persist(self.runtime(), receipt).await?;
            let caller = super::issue_write::Caller {
                secret: opened.secret,
                target: opened.target,
                login: opened.login,
            };
            return self.publish_comment(n, params, receipt, &caller).await;
        }
        if verb == "git.pr_update_branch" {
            return self
                .update_branch(n, expected, authority, receipt, &opened)
                .await;
        }
        if verb == "git.pr_ready" {
            return self
                .mark_ready(n, expected, authority, receipt, &opened)
                .await;
        }
        receipt.result["authority"] = authority.clone();
        let fields = if verb == "git.pr_edit" {
            let fields = edit_fields(params)?;
            self.admit_publication(opened.target, params, receipt, "edit_pr")
                .await?;
            fields
        } else {
            receipts::persist(self.runtime(), receipt).await?;
            Map::from_iter([("state".to_string(), json!("closed"))])
        };
        let reply = self
            .api(
                opened.secret,
                "PATCH",
                endpoint(&opened.target.slug, &format!("pulls/{n}")),
                Some(Value::Object(fields.clone())),
            )
            .await?;
        // The write was sent; from here a reply that does not show it is an unknown outcome.
        let unknown = |_| Failure::unknown("remote_response");
        if reply.get("number").and_then(Value::as_u64) != Some(n) {
            return Err(Failure::unknown("remote_response"));
        }
        let head = observed_sha(&reply, "/head/sha").map_err(unknown)?;
        let state = observed_string(&reply, "/state").map_err(unknown)?;
        let merged = reply.get("merged").and_then(Value::as_bool);
        let mut result = json!({"number":n, "head_sha":head, "state":state, "authority":authority});
        if verb == "git.pr_edit" {
            for (field, value) in &fields {
                // The platform answers an empty body as null.
                let now = match reply.get(field) {
                    Some(Value::Null) if field == "body" => "",
                    Some(Value::String(now)) => now.as_str(),
                    _ => return Err(Failure::unknown("remote_response")),
                };
                if Some(now) != value.as_str() {
                    return Err(Failure::unknown("remote_response"));
                }
            }
            result["edited"] = json!(fields.keys().collect::<Vec<_>>());
        } else if state != "closed" || merged != Some(false) {
            return Err(Failure::unknown("remote_response"));
        }
        receipt.result = result.clone();
        if head != expected {
            return Err(Failure::unknown("changed_head_mismatch"));
        }
        Ok(result)
    }

    /// Sends the one mutation and reads its reply. A success means the read before the call
    /// showed an open draft at `expected_head` and the reply shows the same pull request ready
    /// at that head; neither can show that no other caller marked it ready in between.
    async fn mark_ready(
        &self,
        n: u64,
        expected: &str,
        authority: Value,
        receipt: &mut Receipt,
        opened: &Opened<'_>,
    ) -> Result<Value, Failure> {
        let node_id = observed_string(opened.pr, "/node_id")?;
        receipt.result = json!({"number":n, "head_sha":expected, "authority":authority});
        receipts::persist(self.runtime(), receipt).await?;
        let reply = self
            .api(
                opened.secret,
                "POST",
                "graphql".into(),
                Some(json!({"query": MARK_READY, "variables": {"id": node_id}})),
            )
            .await?;
        // The write was sent; from here a reply that does not show it is an unknown outcome.
        // A reply carrying errors shows nothing, whatever partial data sits beside them.
        if reply.get("errors").is_some_and(|errors| {
            !errors.is_null() && errors.as_array().is_none_or(|errors| !errors.is_empty())
        }) {
            return Err(Failure::unknown("remote_response"));
        }
        let pr = reply
            .pointer("/data/markPullRequestReadyForReview/pullRequest")
            .ok_or_else(|| Failure::unknown("remote_response"))?;
        if pr.get("number").and_then(Value::as_u64) != Some(n)
            || pr.get("isDraft").and_then(Value::as_bool) != Some(false)
        {
            return Err(Failure::unknown("remote_response"));
        }
        let head =
            observed_sha(pr, "/headRefOid").map_err(|_| Failure::unknown("remote_response"))?;
        let result = json!({"number":n, "head_sha":head, "draft":false, "authority":authority});
        receipt.result = result.clone();
        if head != expected {
            return Err(Failure::unknown("changed_head_mismatch"));
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::validate;
    use serde_json::json;

    fn reason(title: &str) -> Option<&'static str> {
        let params = json!({"number": 1, "title": title, "expected_head": "a".repeat(40)});
        validate("git.pr_edit", &params)
            .err()
            .map(|failure| failure.reason)
    }

    #[test]
    fn a_title_the_platform_could_store_altered_is_refused() {
        for title in [
            " leading",
            "trailing ",
            "   ",
            "\ttab",
            "two\nlines",
            "carriage\rreturn",
        ] {
            assert_eq!(reason(title), Some("invalid_params"), "{title:?}");
        }
        for title in ["Plain title", "Inner  spaces stay", "fix(git): one word"] {
            assert_eq!(reason(title), None, "{title:?}");
        }
    }
}
