//! `khive-pack-git` — the git-lifecycle pack (ADR-088, amended by ADR-088
//! Amendments 1 and 2, plus ADR-108).
//!
//! Contributes three note kinds (`commit`, `issue`, `pull_request`) that make
//! repository provenance queryable through the KG graph, an ingest
//! agent-facing verb, `git.digest(source, project?, max_items?, include?)`
//! (`handlers`), that drives the batch, cursor-based ingester (`ingest`)
//! against either a local path or a remote `https://` URL (cloned/fetched
//! into a daemon-owned scratch cache, `cache`), persisted position inspection
//! (`ingest_cursor`), local object operations, and
//! policy-gated remote writes (ADR-182). Git children use hardened,
//! allowlisted argv construction; platform operations use actor credentials. See
//! `docs/adr/ADR-088-git-lifecycle-pack.md`,
//! `docs/adr/ADR-088-amendment-1-git-digest.md`,
//! `docs/adr/ADR-088-amendment-2-anchor-identity.md`, and
//! `docs/adr/ADR-108-git-write-surface.md` and
//! `docs/adr/ADR-182-git-dev-loop-verbs.md`. The pack's input schema describes
//! the complete local and remote wire surface.
//!
//! | Verb | Args | What it does |
//! | ---- | ---- | ------------ |
//! | `git.ingest_cursor` | `project`, `source_kind` | Read the exact stored ingest cursor/checkpoint pair in one snapshot |
//! | `git.digest` | `source`, `project?`, `max_items?`, `include?` | Ingest commit/issue/PR provenance from a local path or `https://` URL, bounded and cursor-resumable |
//! | `git.commit` | `repo`, `message`, `paths?`, `author?` | Stage and commit against a local repo; returns the resulting SHA |
//! | `git.branch` | `repo`, `name`, `from?` | Create a branch, optionally from a named ref/SHA |
//! | `git.update_ref` | `repo`, `branch`, `to`, `expected`, `require_fast_forward?`, `reason?` | Move an existing branch to an existing commit with an exact expected-head compare |
//! | `git.push` | `repo`, `branch`, `expected_local`, `expected_remote`, `force?` | Compare both heads and push to the configured remote; null remote means absent; force=true always refuses force_denied |
//! | `git.merge` | `repo`, `branch`, `expected_head`, `base`, `message` | Write a two-parent merge commit of a commit into a local branch at an expected head; a conflict refuses and writes nothing |
//! | `git.pr_open` | `repo`, `head`, `base`, `title`, `body`, `expected_head`, `draft?` | Open a pull request, optionally as a draft, after checking repository identity and head |
//! | `git.pr_review` | `repo`, `number`, `verdict`, `body`, `expected_head` | Review the expected commit; self-approval refuses |
//! | `git.pr_merge` | `repo`, `number`, `method`, `subject`, `body`, `expected_head` | Merge with an exact head comparison and an independent approval |
//! | `git.pr_state` | `repo`, `number`, `conclusions?` | Read a pull request's state, head, checks, statuses and reviews as the platform reports them |
//! | `git.pr_list` | `repo`, `state?`, `limit?`, `head?` | List pull requests in platform order, filtered by state and optionally by one head branch of the repository; default 100 platform entries, maximum 1000 |
//! | `git.issue` | `repo`, `number`, `comments_from?` | Read an issue's title, state, author, dates, labels, whole body and its whole comments, at most ten pages of one hundred or 1 MiB of comment text per call, naming the comment to read on from when more exist |
//! | `git.issue_list` | `repo`, `state?`, `limit?`, `label?` | List issues in platform order, filtered by state and optionally by one label; default 100 platform entries, maximum 1000 before omitting pull requests |
//! | `git.issue_open` | `repo`, `title`, `body`, `session_id?` | Open one issue with a durable receipt and actor-bound identity proof |
//! | `git.issue_comment` | `repo`, `number`, `body`, `session_id?` | Comment on one issue with a durable receipt and a verified returned body |
//! | `git.issue_close` | `repo`, `number`, `session_id?` | Close one open issue as completed; its opener, or a caller `git.issue_close.others` allows |
//! | `git.fetch` | `repo`, `ref`, `expected_remote?` | Fetch one branch or one pull request's head from the configured remote into a remote-tracking ref by compare-and-swap |
//! | `git.pr_edit` | `repo`, `number`, `title?`, `body?`, `expected_head` | Change a pull request's title or body; its opener, or a caller `git.pr_edit.others` allows |
//! | `git.pr_comment` | `repo`, `number`, `body`, `expected_head?`, `session_id?` | Post one conversation comment and report the head observed before publication |
//! | `git.pr_close` | `repo`, `number`, `expected_head` | Close an open pull request without merging; its opener, or a caller `git.pr_close.others` allows |
//! | `git.pr_ready` | `repo`, `number`, `expected_head` | Mark a draft pull request ready for review; its opener, or a caller `git.pr_ready.others` allows |
//! | `git.pr_update_branch` | `repo`, `number`, `expected_head` | Ask the platform to merge the base into an open pull request's head; committed only when a re-read shows the merge; its opener, or a caller `git.pr_update_branch.others` allows |
//! | `git.branch_delete` | `repo`, `name`, `expected` | Delete one local branch at an expected tip when no worktree has it checked out and no open pull request has it as its head |
//! | `git.check_rerun` | `repo`, `number`, `check_run`, `expected_head`, `session_id?` | Request another attempt of the completed workflow run owning the check |
//! | `git.check_cancel` | `repo`, `number`, `check_run`, `expected_head`, `session_id?` | Request ordinary cancellation of the queued or running workflow owning the check |
//! | `git.check_log` | `repo`, `check_run`, `tail_lines?` | Read one completed runner job's log into the blob store, bounded by its end, with its last lines inline |
//! | `git.check_runs` | `repo`, `commit?`, `branch?`, `conclusions?` | Read the check runs at one commit, or at a branch's head read once, in the checks shape of `git.pr_state` |
//! | `git.runs` | `repo`, `workflow?`, `branch?`, `event?`, `status?`, `limit?` | List the first page of Actions runs in platform order |
//! | `git.run_jobs` | `repo`, `run_id` | List jobs and steps for the run attempt observed at the start of the call |
//! | `git.job_log` | `repo`, `job_id`, `tail_lines?`, `grep?` | Store a completed Actions job's cleaned log and count matching lines in its retained portion |
//! | `git.log` | `repo`, `ref?`, `path?`, `limit?`, `body?` | Read commit history with ordered parent ids and opt-in complete bodies |
//! | `git.is_ancestor` | `repo`, `base`, `head` | Compare captured commit ids for ancestry, without changing the repository |
//!
//! `kkernel git-ingest` remains the unbounded, all-kinds admin CLI path over
//! the same shared `ingest::run_ingest` core.

mod sql;

#[cfg(test)]
mod backend_policy_tests;
pub mod cache;
mod credentials;
pub mod dedup;
mod git_env;
pub mod handlers;
pub mod hook;
pub mod ingest;
mod ingest_cursor;
mod input_schema;
mod local_git;
mod local_handlers;
#[cfg(all(test, unix))]
mod local_remote_tests;
mod local_vocab;
mod object_id;
mod pack;
mod params;
#[cfg(all(test, unix))]
mod params_tests;
#[cfg(test)]
mod policy_tests;
mod receipts;
pub mod reconcile;
#[cfg(test)]
mod recovery_tests;
pub mod refs;
mod remote_handlers;
mod remote_refusal;
#[cfg(all(test, unix))]
mod remote_tests;
pub mod remote_transport;
mod remote_vocab;
pub mod source;
#[cfg(test)]
mod test_process;
#[cfg(all(test, unix))]
mod test_process_tests;
pub(crate) mod vocab;
pub mod write_argv;
pub mod write_handlers;
#[cfg(test)]
mod write_handlers_tests;
pub mod write_policy;

pub use pack::GitPack;

use khive_runtime::{NamespaceToken, RequestIdentity, RuntimeError, VerbRegistry};
use serde_json::Value;

/// Re-enter the registry for one Git-pack child operation without replacing
/// the caller's authority or storage namespace with the warm registry's baked
/// defaults.
///
/// `git.digest` performs its writes through the canonical KG verbs so their
/// validation, gate, audit, and indexing contracts remain authoritative. A
/// bare `VerbRegistry::dispatch`, however, would mint a fresh default token:
/// explicit non-local requests would read through `token` but write and audit
/// through `local`, and a warm daemon could substitute its own actor. Carry
/// both the explicit transport namespace and the token-derived identity. The
/// registry consumes/removes `namespace` before forwarding these KG params.
pub(crate) async fn dispatch_from_token(
    registry: &VerbRegistry,
    token: &NamespaceToken,
    verb: &str,
    mut params: Value,
) -> Result<Value, RuntimeError> {
    let object = params.as_object_mut().ok_or_else(|| {
        RuntimeError::InvalidInput(format!(
            "nested {verb} dispatch requires an object argument"
        ))
    })?;
    object.insert(
        "namespace".to_string(),
        Value::String(token.namespace().as_str().to_string()),
    );
    registry
        .dispatch_with_identity(verb, params, Some(RequestIdentity::from_token(token)))
        .await
}
