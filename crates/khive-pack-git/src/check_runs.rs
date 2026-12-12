//! `git.check_runs` (ADR-182 Amendment 43): the check runs at one commit, or at a branch's head
//! resolved once by exact name, in the checks shape `git.pr_state` returns.
//!
//! A job that runs only on a push to a branch runs on a commit no pull request names, so
//! `git.pr_state` never lists it. This read returns its check run id, which `git.check_log`
//! takes unchanged. It writes no receipt and changes nothing on the platform.

use khive_runtime::{NamespaceToken, RuntimeError, VerbRegistry};
use serde_json::{json, Value};

use super::pr_state::{conclusions_filter, refuse};
use super::{endpoint, observed_sha, segment};
use crate::local_handlers::{required, validate_keys, Failure};
use crate::write_argv::validate_ref_name;
use crate::{credentials, GitPack};

/// What the call reads the runs at: a commit as given, or a branch whose head is read once.
enum Selector {
    Commit(String),
    Branch(String),
}

/// A full 40-character hexadecimal commit id in either case, in lower case.
fn requested_commit(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|text| text.len() == 40 && text.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .map(str::to_ascii_lowercase)
}

/// Exactly one of `commit` and `branch`. A branch is one the branch name validator accepts;
/// null, a short or non-hexadecimal commit and both or neither refuse `invalid_params`.
fn requested_selector(params: &Value) -> Result<Selector, RuntimeError> {
    let invalid = || RuntimeError::InvalidInput("invalid_params".into());
    match (params.get("commit"), params.get("branch")) {
        (Some(commit), None) => requested_commit(commit)
            .map(Selector::Commit)
            .ok_or_else(invalid),
        (None, Some(Value::String(branch))) if validate_ref_name("branch", branch).is_ok() => {
            Ok(Selector::Branch(branch.clone()))
        }
        _ => Err(invalid()),
    }
}

/// The branch as the reference endpoint's path names it: each part between separators encoded
/// on its own and the separators kept, so a branch holding `/` is read as that one branch.
fn branch_path(branch: &str) -> String {
    branch.split('/').map(segment).collect::<Vec<_>>().join("/")
}

/// The commit a branch reference reply names. The reply must name the branch's own full ref and
/// an object of type `commit`: anything else is a reply about something other than the head.
fn branch_head(reply: &Value, branch: &str) -> Result<String, Failure> {
    let full = format!("refs/heads/{branch}");
    if reply.get("ref").and_then(Value::as_str) != Some(full.as_str())
        || reply.pointer("/object/type").and_then(Value::as_str) != Some("commit")
    {
        return Err(Failure::refused("remote_response"));
    }
    observed_sha(reply, "/object/sha")
}

impl GitPack {
    #[cfg(not(unix))]
    pub(crate) async fn handle_check_runs(
        &self,
        _token: &NamespaceToken,
        _registry: &VerbRegistry,
        _params: Value,
    ) -> Result<Value, RuntimeError> {
        Err(refuse(Failure::refused("actor_unmapped")))
    }

    /// Order: arguments, allowlist match, policy decision, repository mapping, credential,
    /// platform reads, as `git.pr_state` does. A local mapping refuses `remote_scheme` before
    /// any credential is resolved.
    #[cfg(unix)]
    pub(crate) async fn handle_check_runs(
        &self,
        token: &NamespaceToken,
        registry: &VerbRegistry,
        params: Value,
    ) -> Result<Value, RuntimeError> {
        let params = crate::params::parse("git.check_runs", params)?;
        let invalid = || RuntimeError::InvalidInput("invalid_params".into());
        validate_keys(&params, &["repo", "commit", "branch", "conclusions"])
            .map_err(|_| invalid())?;
        let repo = required(&params, "repo").map_err(|_| invalid())?;
        let selector = requested_selector(&params)?;
        let conclusions = conclusions_filter(&params)?;
        let (canonical, index) = self
            .read_gate(token, registry, "git.check_runs", repo)
            .await?;
        let target = self.remote_repository(&canonical).map_err(refuse)?;
        if target.slug.is_empty() {
            return Err(refuse(Failure::refused("remote_scheme")));
        }
        // gh's GitHub endpoint must name the same repository as configured Git.
        if target.remote.trim_end_matches(".git") != format!("https://github.com/{}", target.slug) {
            return Err(refuse(Failure::refused("repository_identity")));
        }
        let config = &self.runtime().config().git_write;
        let (_, secret) = credentials::resolve_remote(config, &token.actor().label())
            .await
            .map_err(|_| refuse(Failure::refused("actor_unmapped")))?;
        let mut altered = false;
        let (commit, checks) = self
            .read_check_runs(
                secret.value(),
                &target.slug,
                &target.visibility,
                &selector,
                conclusions.as_deref(),
                &mut altered,
            )
            .await
            .map_err(refuse)?;
        let branch = match selector {
            Selector::Branch(branch) => Some(branch),
            Selector::Commit(_) => None,
        };
        Ok(json!({
            "repo": canonical.display().to_string(),
            "gate": {"decision":"allow", "source":"git_write.allowed", "id": index},
            "slug": target.slug,
            "commit": commit,
            "branch": branch,
            "checks": checks,
            "text_altered": altered,
        }))
    }

    #[cfg(unix)]
    async fn read_check_runs(
        &self,
        secret: &str,
        slug: &str,
        visibility: &str,
        selector: &Selector,
        conclusions: Option<&[&str]>,
        altered: &mut bool,
    ) -> Result<(String, Value), Failure> {
        self.same_repository(secret, slug, visibility).await?;
        let commit = match selector {
            Selector::Commit(commit) => commit.clone(),
            // The singular reference endpoint answers an exact name and never a prefix. The head
            // is read once: a branch that moves after this read is not followed.
            Selector::Branch(branch) => {
                let reply = self
                    .api(
                        secret,
                        "GET",
                        endpoint(slug, &format!("git/ref/heads/{}", branch_path(branch))),
                        None,
                    )
                    .await?;
                branch_head(&reply, branch)?
            }
        };
        let checks = self
            .read_checks(secret, slug, &commit, conclusions, altered)
            .await?;
        Ok((commit, checks))
    }
}

#[cfg(test)]
mod tests {
    use super::{branch_head, branch_path, requested_commit, requested_selector, Selector};
    use serde_json::{json, Value};

    #[test]
    fn a_commit_is_forty_hexadecimal_characters_in_either_case() {
        let upper = "ABCDEF0123456789ABCDEF0123456789ABCDEF01";
        assert_eq!(
            requested_commit(&json!(upper)).as_deref(),
            Some("abcdef0123456789abcdef0123456789abcdef01")
        );
        for refused in [
            json!(&upper[..39]),
            json!(format!("{upper}0")),
            json!(format!("g{}", &upper[1..])),
            json!(""),
            Value::Null,
            json!(40),
        ] {
            assert_eq!(requested_commit(&refused), None, "{refused}");
        }
    }

    #[test]
    fn exactly_one_selector_is_accepted() {
        let commit = "a".repeat(40);
        assert!(matches!(
            requested_selector(&json!({"commit": commit})),
            Ok(Selector::Commit(_))
        ));
        assert!(matches!(
            requested_selector(&json!({"branch": "release/1.2"})),
            Ok(Selector::Branch(branch)) if branch == "release/1.2"
        ));
        for refused in [
            json!({}),
            json!({"commit": commit, "branch": "main"}),
            json!({"commit": null}),
            json!({"branch": null}),
            json!({"branch": ""}),
            json!({"branch": "-main"}),
            json!({"branch": "a..b"}),
            json!({"branch": "main.lock"}),
            json!({"branch": "a b"}),
        ] {
            assert!(requested_selector(&refused).is_err(), "{refused}");
        }
    }

    #[test]
    fn a_branch_path_keeps_its_separators() {
        assert_eq!(branch_path("main"), "main");
        assert_eq!(branch_path("work/a.b_c-d"), "work/a.b_c-d");
    }

    #[test]
    fn a_branch_reply_must_name_the_branch_and_a_commit() {
        let sha = "B".repeat(40);
        let good = json!({"ref":"refs/heads/main","object":{"type":"commit","sha":sha}});
        assert_eq!(branch_head(&good, "main").ok(), Some("b".repeat(40)));
        for reply in [
            json!({"ref":"refs/heads/main-old","object":{"type":"commit","sha":sha}}),
            json!({"ref":"refs/tags/main","object":{"type":"commit","sha":sha}}),
            json!({"ref":"refs/heads/main","object":{"type":"tag","sha":sha}}),
            json!({"ref":"refs/heads/main","object":{"type":"commit","sha":"b".repeat(39)}}),
            json!([{"ref":"refs/heads/main","object":{"type":"commit","sha":sha}}]),
        ] {
            assert!(branch_head(&reply, "main").is_err(), "{reply}");
        }
    }
}
