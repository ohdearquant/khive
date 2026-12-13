//! ADR-182 Amendment 45. The platform URLs are evidence only. Every request path
//! is built from the configured repository and verified numeric identifiers.

use khive_runtime::{NamespaceToken, VerbRegistry};
use serde_json::{json, Value};

use super::actions::job_check;
use super::check_log::RUNNER_APP;
use super::listing::positive_number as id;
use super::pr_edit::Opened;
use super::pr_update_branch::head_in_this_repository;
use super::{after_effect, endpoint, number, observed_sha, observed_string};
use crate::local_handlers::Failure;
use crate::receipts::{self, Receipt};
use crate::remote_transport::ApiRequest;
use crate::GitPack;

fn malformed() -> Failure {
    Failure::refused("remote_response")
}

fn matches_check(matches: bool) -> Result<(), Failure> {
    if matches {
        Ok(())
    } else {
        Err(Failure::refused("check_run_mismatch"))
    }
}

fn branch<'a>(opened: &Opened<'a>, n: u64) -> Result<&'a str, Failure> {
    let pr = opened.pr;
    if id(pr, "number")? != n {
        return Err(malformed());
    }
    if observed_string(pr, "/state")? != "open" || pr["merged"].as_bool().ok_or_else(malformed)? {
        return Err(Failure::refused("pull_request_closed"));
    }
    if observed_sha(pr, "/head/sha")? != opened.head {
        return Err(Failure::refused("expected_head_mismatch"));
    }
    if observed_string(pr, "/base/repo/full_name")? != opened.target.slug {
        return Err(Failure::refused("repository_identity_mismatch"));
    }
    head_in_this_repository(opened)?;
    observed_string(pr, "/head/ref")
}

fn job_ids(details: &str, slug: &str) -> Result<(u64, u64), Failure> {
    let (run, job) = details
        .strip_prefix(&format!("https://github.com/{slug}/actions/runs/"))
        .and_then(|s| s.split_once("/job/"))
        .ok_or_else(malformed)?;
    let parse = |s: &str| {
        s.parse::<u64>()
            .ok()
            .filter(|v| *v > 0 && v.to_string() == s)
            .ok_or_else(malformed)
    };
    Ok((parse(run)?, parse(job)?))
}

struct Pull<'a> {
    slug: &'a str,
    number: u64,
    head: &'a str,
    branch: &'a str,
}

impl Pull<'_> {
    fn association(&self, row: &Value) -> Result<(), Failure> {
        let [pr] = row["pull_requests"]
            .as_array()
            .ok_or_else(malformed)?
            .as_slice()
        else {
            return Err(Failure::refused("check_run_mismatch"));
        };
        // A link can have moved to the latest revision while the check or run
        // still describes an earlier commit.
        matches_check(
            id(pr, "number")? == self.number
                && observed_string(pr, "/head/ref")? == self.branch
                && observed_sha(pr, "/head/sha")? == self.head
                && observed_sha(row, "/head_sha")? == self.head,
        )
    }

    fn run(&self, row: &Value, run_id: u64, suite: u64) -> Result<Run, Failure> {
        if id(row, "id")? != run_id {
            return Err(malformed());
        }
        self.association(row)?;
        matches_check(
            id(row, "check_suite_id")? == suite
                && observed_string(row, "/event")? == "pull_request"
                && observed_string(row, "/repository/full_name")? == self.slug
                && observed_string(row, "/head_repository/full_name")? == self.slug
                && observed_string(row, "/head_branch")? == self.branch,
        )?;
        let status = observed_string(row, "/status")?;
        let conclusion = match row.get("conclusion") {
            Some(Value::Null) => None,
            Some(Value::String(value)) if !value.is_empty() => Some(value.clone()),
            _ => return Err(malformed()),
        };
        Ok(Run {
            workflow: id(row, "workflow_id")?,
            attempt: id(row, "run_attempt")?,
            status: status.into(),
            conclusion,
        })
    }
}

struct Run {
    workflow: u64,
    attempt: u64,
    status: String,
    conclusion: Option<String>,
}

impl GitPack {
    pub(super) async fn request_check(
        &self,
        token: &NamespaceToken,
        registry: &VerbRegistry,
        verb: &str,
        receipt: &mut Receipt,
        opened: Opened<'_>,
    ) -> Result<Value, Failure> {
        let slug = opened.target.slug.as_str();
        let number = number(&receipt.inputs)?;
        let expected = opened.head;
        let check_run = id(&receipt.inputs, "check_run")?;
        let pull = Pull {
            slug,
            number,
            head: expected,
            branch: branch(&opened, number)?,
        };
        receipt.result =
            json!({"slug":slug,"number":number,"head_sha":expected,"check_run":check_run});
        let authority = self
            .pr_change_authority(token, registry, verb, receipt, &opened)
            .await?;
        receipt.result["authority"] = authority;
        let get = |suffix: &str| self.api(opened.secret, "GET", endpoint(slug, suffix), None);
        let check = get(&format!("check-runs/{check_run}")).await?;
        if id(&check, "id")? != check_run {
            return Err(malformed());
        }
        matches_check(observed_string(&check, "/app/slug")? == RUNNER_APP)?;
        pull.association(&check)?;
        let suite = id(&check["check_suite"], "id")?;
        let details = observed_string(&check, "/details_url")?;
        let (run_id, job_id) = job_ids(details, slug)?;
        let job = get(&format!("actions/jobs/{job_id}")).await?;
        if id(&job, "id")? != job_id
            || observed_string(&job, "/html_url")? != details
            || job_check(&job, slug, run_id)? != check_run
        {
            return Err(malformed());
        }
        matches_check(observed_sha(&job, "/head_sha")? == expected)?;
        let path = format!("actions/runs/{run_id}");
        let prior = pull.run(&get(&path).await?, run_id, suite)?;
        matches_check(id(&job, "run_attempt")? == prior.attempt)?;
        let (action, accepted) = match (verb, prior.status.as_str()) {
            ("git.check_rerun", "completed") => ("rerun", 201),
            ("git.check_cancel", "queued" | "in_progress") => ("cancel", 202),
            _ => return Err(Failure::refused("workflow_state")),
        };

        let fresh = get(&format!("pulls/{number}")).await?;
        let current = Opened {
            pr: &fresh,
            ..opened
        };
        matches_check(branch(&current, number)? == pull.branch)?;
        let authority = self
            .pr_change_authority(token, registry, verb, receipt, &current)
            .await?;
        let mut result = json!({"repo":receipt.repo,"slug":slug,"number":number,"head_sha":expected,
            "authority":authority,"check_run":check_run,"job_id":job_id,"workflow_id":prior.workflow,
            "run_id":run_id,"prior_attempt":prior.attempt,"receipt_id":receipt.id});
        receipt.result = result.clone();
        receipt.result["intent"] = json!({"action":action,"branch":pull.branch,"check_suite_id":suite,
            "status":prior.status,"conclusion":prior.conclusion});
        receipts::persist(self.runtime(), receipt).await?;
        let request = ApiRequest {
            method: "POST",
            path: endpoint(slug, &format!("{path}/{action}")),
            body: None,
        };
        let (status, _) = self
            .remote_transport()
            .api_status_reported(current.secret, request)
            .await
            .map_err(|error| {
                let mut failure = Failure::from(error);
                if matches!(failure.reason, "remote_response" | "remote_unavailable") {
                    return after_effect(failure);
                }
                if let (Some(remote), Some(detail)) = (&failure.remote_refusal, &mut failure.detail)
                {
                    if matches!(remote.evidence.status(), 401 | 403 | 404) {
                        detail.push_str("; required_permission=\"actions:write\"");
                        receipt.result["required_permission"] = json!("actions:write");
                    }
                }
                failure
            })?;
        receipt.result["remote_status"] = json!(status);
        if status != accepted {
            return Err(Failure::unknown("remote_response"));
        }
        receipt.result["accepted"] = json!(true);
        receipts::persist(self.runtime(), receipt).await?;

        // An observation cannot reject an already acknowledged request. In
        // particular, a rejected GET supplies no rejection evidence for the POST.
        let observed = get(&path).await.map_err(|failure| {
            receipt.result["observation_error"] = json!(failure.reason);
            if failure.reason == "remote_rate_limited" {
                receipt.result["rate_limit"] = json!(failure.detail);
            }
            Failure::unknown("observation_failed")
        })?;
        let seen = pull.run(&observed, run_id, suite).map_err(after_effect)?;
        if seen.workflow != prior.workflow
            || (seen.attempt != prior.attempt
                && !(action == "rerun" && prior.attempt.checked_add(1) == Some(seen.attempt)))
        {
            return Err(Failure::unknown("check_run_mismatch"));
        }
        result["accepted"] = json!(true);
        result["run_attempt"] = json!(seen.attempt);
        result["status"] = json!(seen.status);
        result["conclusion"] = json!(seen.conclusion);
        Ok(result)
    }
}
