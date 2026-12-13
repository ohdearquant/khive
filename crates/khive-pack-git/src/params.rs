//! Closed argument objects at each handler's established refusal boundary.
//!
//! Values deliberately retain their JSON representation: the established
//! handlers own their type, null, range and cross-field rules. In particular,
//! omission is not interchangeable with null (`tree` routing and
//! `expected_remote`), and digest's signed budget must keep its clamp policy.

use khive_runtime::RuntimeError;
use serde::{de::DeserializeOwned, Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

#[derive(Default)]
enum Supplied {
    #[default]
    Absent,
    Value(Value),
}

impl Supplied {
    fn is_absent(&self) -> bool {
        matches!(self, Self::Absent)
    }
}

impl<'de> Deserialize<'de> for Supplied {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Value::deserialize(deserializer).map(Self::Value)
    }
}

impl Serialize for Supplied {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Value(value) => value.serialize(serializer),
            Self::Absent => serializer.serialize_none(),
        }
    }
}

macro_rules! arguments {
    ($name:ident { $($field:ident),+ $(,)? }) => {
        #[derive(Deserialize, Serialize)]
        #[serde(deny_unknown_fields)]
        struct $name {
            $(
                #[serde(default, skip_serializing_if = "Supplied::is_absent")]
                $field: Supplied,
            )+
        }
    };
}

arguments!(Digest {
    source,
    project,
    max_items,
    include
});
arguments!(IngestCursor {
    project,
    source_kind
});
arguments!(Commit {
    repo,
    message,
    paths,
    author,
    tree,
    branch,
    expected_head,
    merge_parent,
    session_id
});
arguments!(Branch {
    repo,
    name,
    from,
    expected,
    session_id
});
arguments!(UpdateRef {
    repo,
    branch,
    to,
    expected,
    require_fast_forward,
    reason,
    session_id
});
arguments!(Merge {
    repo,
    branch,
    expected_head,
    base,
    message,
    session_id
});
arguments!(BranchDelete {
    repo,
    name,
    expected,
    session_id
});
arguments!(Push {
    repo,
    branch,
    expected_local,
    expected_remote,
    force,
    session_id
});
arguments!(PrOpen {
    repo,
    head,
    base,
    title,
    body,
    expected_head,
    draft,
    session_id
});
arguments!(PrReview {
    repo,
    number,
    verdict,
    body,
    expected_head,
    session_id
});
arguments!(PrMerge {
    repo,
    number,
    method,
    subject,
    body,
    expected_head,
    session_id
});
arguments!(PrState {
    repo,
    number,
    conclusions
});
arguments!(Issue {
    repo,
    number,
    comments_from
});
arguments!(IssueOpen {
    repo,
    title,
    body,
    session_id
});
arguments!(IssueComment {
    repo,
    number,
    body,
    session_id
});
arguments!(IssueClose {
    repo,
    number,
    session_id
});
arguments!(PrList {
    repo,
    state,
    limit,
    head
});
arguments!(IssueList {
    repo,
    state,
    limit,
    label
});
arguments!(CheckLog {
    repo,
    check_run,
    tail_lines
});
arguments!(CheckRuns {
    repo,
    commit,
    branch,
    conclusions
});
arguments!(Runs {
    repo,
    workflow,
    branch,
    event,
    status,
    limit
});
arguments!(RunJobs { repo, run_id });
arguments!(JobLog {
    repo,
    job_id,
    tail_lines,
    grep
});
arguments!(PrEdit {
    repo,
    number,
    title,
    body,
    expected_head,
    session_id
});
arguments!(PrComment {
    repo,
    number,
    body,
    expected_head,
    session_id
});
arguments!(CheckRequest {
    repo,
    number,
    check_run,
    expected_head,
    session_id
});
arguments!(PrClose {
    repo,
    number,
    expected_head,
    session_id
});
arguments!(PrReady {
    repo,
    number,
    expected_head,
    session_id
});
arguments!(PrUpdateBranch {
    repo,
    number,
    expected_head,
    session_id
});
arguments!(Fetch {
    repo,
    r#ref,
    expected_remote,
    session_id
});
arguments!(Init {
    repo,
    branch,
    session_id
});
arguments!(Checkout {
    repo,
    r#ref,
    paths,
    session_id
});
arguments!(Diff {
    repo,
    input_kind,
    base,
    head,
    inline,
    session_id
});
arguments!(Reconcile { receipt });
arguments!(Receipts {
    repo,
    actor,
    session_id,
    limit,
    offset
});
arguments!(Gates { repo });
arguments!(Status {
    repo,
    untracked,
    limit
});
arguments!(Log {
    repo,
    r#ref,
    limit,
    path,
    body
});
arguments!(IsAncestor { repo, base, head });

fn decode<T: DeserializeOwned + Serialize>(
    verb: &str,
    params: Value,
) -> Result<Value, RuntimeError> {
    let args: T = serde_json::from_value(params)
        .map_err(|error| RuntimeError::InvalidInput(format!("{verb}: {error}")))?;
    serde_json::to_value(args)
        .map_err(|error| RuntimeError::Internal(format!("{verb} arguments: {error}")))
}

pub(crate) fn parse(verb: &str, params: Value) -> Result<Value, RuntimeError> {
    if !params.is_object() {
        return Err(RuntimeError::InvalidInput(format!(
            "{verb} arguments must be an object with named fields"
        )));
    }
    match verb {
        "git.digest" => decode::<Digest>(verb, params),
        "git.ingest_cursor" => decode::<IngestCursor>(verb, params),
        "git.commit" => decode::<Commit>(verb, params),
        "git.branch" => decode::<Branch>(verb, params),
        "git.update_ref" => decode::<UpdateRef>(verb, params),
        "git.merge" => decode::<Merge>(verb, params),
        "git.branch_delete" => decode::<BranchDelete>(verb, params),
        "git.push" => decode::<Push>(verb, params),
        "git.pr_open" => decode::<PrOpen>(verb, params),
        "git.pr_review" => decode::<PrReview>(verb, params),
        "git.pr_merge" => decode::<PrMerge>(verb, params),
        "git.pr_state" => decode::<PrState>(verb, params),
        "git.pr_list" => decode::<PrList>(verb, params),
        "git.issue" => decode::<Issue>(verb, params),
        "git.issue_open" => decode::<IssueOpen>(verb, params),
        "git.issue_comment" => decode::<IssueComment>(verb, params),
        "git.issue_close" => decode::<IssueClose>(verb, params),
        "git.issue_list" => decode::<IssueList>(verb, params),
        "git.check_rerun" | "git.check_cancel" => decode::<CheckRequest>(verb, params),
        "git.check_log" => decode::<CheckLog>(verb, params),
        "git.check_runs" => decode::<CheckRuns>(verb, params),
        "git.runs" => decode::<Runs>(verb, params),
        "git.run_jobs" => decode::<RunJobs>(verb, params),
        "git.job_log" => decode::<JobLog>(verb, params),
        "git.pr_edit" => decode::<PrEdit>(verb, params),
        "git.pr_comment" => decode::<PrComment>(verb, params),
        "git.pr_close" => decode::<PrClose>(verb, params),
        "git.pr_ready" => decode::<PrReady>(verb, params),
        "git.pr_update_branch" => decode::<PrUpdateBranch>(verb, params),
        "git.fetch" => decode::<Fetch>(verb, params),
        "git.init" => decode::<Init>(verb, params),
        "git.checkout" => decode::<Checkout>(verb, params),
        "git.diff" => decode::<Diff>(verb, params),
        "git.reconcile" => decode::<Reconcile>(verb, params),
        "git.receipts" => decode::<Receipts>(verb, params),
        "git.gates" => decode::<Gates>(verb, params),
        "git.status" => decode::<Status>(verb, params),
        "git.log" => decode::<Log>(verb, params),
        "git.is_ancestor" => decode::<IsAncestor>(verb, params),
        _ => Err(RuntimeError::InvalidInput(format!(
            "git pack does not handle verb {verb:?}"
        ))),
    }
}

#[cfg(test)]
#[path = "params_unit_tests.rs"]
mod tests;
