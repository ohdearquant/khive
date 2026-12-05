//! `git.commit` / `git.branch` / `git.push` verb handlers (ADR-108, amended
//! by the ADR-108 Amendment).
//!
//! Thin, 1:1 wrappers over system `git`, shelled via
//! `std::process::Command::args` (never a shell string) with every
//! caller-supplied value validated and assembled into an argv vector by
//! `crate::write_argv` before it reaches the process boundary. `repo` is an
//! ordinary verb argument like every other khive verb — the Gate (ADR-018)
//! still decides allow/deny before any of these functions run, but it is no
//! longer the only enforcement point: `enforce_write_policy` below is a
//! handler-level precondition, fail-closed independent of Gate
//! configuration, resolved by `crate::write_policy` against the operator's
//! `[git_write]` allowlist (ADR-108 Amendment).
//!
//! Both enforcement points run before the repository is touched: the
//! ADR-180 use policy (`tool.check`, consulted by `checked_policy`) and then
//! the `[git_write]` allowlist. The first is operator-configurable and the
//! second is not, and a write proceeds only when both permit it (#2572).
//!
//! `enforce_write_policy` returns the **canonical** repo path on success, and
//! every git invocation for that call uses it from that point on — never the
//! raw caller-supplied `repo` (ADR-108 review r2 High finding: reusing the
//! raw path after only canonicalizing it for the comparison is a symlink
//! TOCTOU). The check and the mutation are additionally serialized per-repo
//! via the private `repo_write_lock` helper so a concurrent khive-mediated write to the same
//! repo cannot interleave between the policy check and the git command it
//! guards.
//!
//! Every write attempt — allowed or denied, whether git itself then
//! succeeds or fails — appends exactly one `git.write`-shaped `Event` (kind
//! `Audit`, ADR-108 rule 2) via `emit_write_audit`, carrying
//! `repo`/`branch`/`decision` and, on success, `sha`. This is in addition
//! to, not a replacement for, the dispatch-level gate-check audit that
//! fires for every verb.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};

use serde_json::{json, Value};
use tokio::sync::Mutex as AsyncMutex;

use khive_runtime::{NamespaceToken, RuntimeError, VerbRegistry};
use khive_storage::event::Event;
use khive_types::{EventKind, EventOutcome, SubstrateKind};

use crate::local_handlers::checked_policy;
use crate::write_argv::{build_add_argv, build_commit_argv, validate_repo_path, GitArgError};
use crate::write_policy::{GitWritePolicy, GitWritePolicyError};
use crate::GitPack;

fn to_invalid_input(e: GitArgError) -> RuntimeError {
    RuntimeError::InvalidInput(e.to_string())
}

fn to_policy_denied(e: GitWritePolicyError) -> RuntimeError {
    RuntimeError::InvalidInput(e.to_string())
}

/// Process-wide per-repo advisory lock registry, keyed by canonical repo
/// path. Guards the window between `enforce_write_policy`'s check and the
/// mutating git command it authorizes, so two concurrent khive-mediated
/// writes to the same repo (e.g. two overlapping `git.commit` calls) cannot
/// interleave a check from one call with the mutation of another (ADR-108
/// review r2 High finding).
static REPO_LOCKS: OnceLock<StdMutex<HashMap<PathBuf, Arc<AsyncMutex<()>>>>> = OnceLock::new();

#[cfg(test)]
thread_local! {
    static REPO_DROP_AFTER_UNLOCK: std::cell::RefCell<Option<Arc<std::sync::Barrier>>> = const { std::cell::RefCell::new(None) };
}

pub(crate) struct RepoLock {
    key: PathBuf,
    lock: Option<Arc<AsyncMutex<()>>>,
}

impl std::ops::Deref for RepoLock {
    type Target = AsyncMutex<()>;

    fn deref(&self) -> &Self::Target {
        self.lock.as_deref().expect("live repository lock handle")
    }
}

impl Drop for RepoLock {
    fn drop(&mut self) {
        let registry = REPO_LOCKS.get_or_init(|| StdMutex::new(HashMap::new()));
        let mut guard = registry.lock().unwrap_or_else(|e| e.into_inner());
        let matches = self.lock.as_ref().is_some_and(|lock| {
            guard
                .get(&self.key)
                .is_some_and(|registered| Arc::ptr_eq(registered, lock))
        });
        // Both final handles must relinquish their Arc under the same registry
        // guard, so concurrent drops cannot both observe an extra live handle.
        drop(self.lock.take());
        if matches
            && guard
                .get(&self.key)
                .is_some_and(|registered| Arc::strong_count(registered) == 1)
        {
            guard.remove(&self.key);
            let live_entries = guard.len();
            if guard.capacity() > live_entries.saturating_mul(4) {
                guard.shrink_to(live_entries);
            }
        }
        drop(guard);
        #[cfg(test)]
        REPO_DROP_AFTER_UNLOCK.with(|sync| {
            if let Some(sync) = sync.borrow().as_ref() {
                sync.wait();
            }
        });
    }
}

pub(crate) fn repo_write_lock(repo: &Path) -> RepoLock {
    let key = std::fs::canonicalize(repo).unwrap_or_else(|_| repo.to_path_buf());
    let registry = REPO_LOCKS.get_or_init(|| StdMutex::new(HashMap::new()));
    let mut guard = registry.lock().unwrap_or_else(|e| e.into_inner());
    let lock = guard
        .entry(key.clone())
        .or_insert_with(|| Arc::new(AsyncMutex::new(())))
        .clone();
    RepoLock {
        key,
        lock: Some(lock),
    }
}

pub(crate) async fn repo_write_lock_async(repo: &Path) -> Result<RepoLock, RuntimeError> {
    let repo = repo.to_path_buf();
    tokio::task::spawn_blocking(move || repo_write_lock(&repo))
        .await
        .map_err(|_| RuntimeError::InvalidInput("repository lock worker did not complete".into()))
}

fn parse_repo_param(params: &Value) -> Result<PathBuf, RuntimeError> {
    match params.get("repo") {
        Some(Value::String(raw)) => Ok(PathBuf::from(raw)),
        None | Some(Value::Null) => Err(RuntimeError::InvalidInput("repo is required".into())),
        Some(other) => Err(RuntimeError::InvalidInput(format!(
            "repo must be a string, got {other:?}"
        ))),
    }
}

fn parse_optional_string<'a>(
    params: &'a Value,
    name: &str,
) -> Result<Option<&'a str>, RuntimeError> {
    match params.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value)),
        Some(other) => Err(RuntimeError::InvalidInput(format!(
            "{name} must be a string, got {other:?}"
        ))),
    }
}

fn parse_paths_param(params: &Value) -> Result<Vec<String>, RuntimeError> {
    match params.get("paths") {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(arr)) => arr
            .iter()
            .map(|v| {
                v.as_str().map(str::to_string).ok_or_else(|| {
                    RuntimeError::InvalidInput("paths entries must be strings".into())
                })
            })
            .collect(),
        Some(other) => Err(RuntimeError::InvalidInput(format!(
            "paths must be an array of strings, got {other:?}"
        ))),
    }
}

/// Runs the paths form under the same environment and repository-configuration
/// hardening as local object plumbing. Identity still comes from the repository
/// unless the caller supplied the paths form's validated `--author` argument.
fn run_git(program: &Path, repo: &Path, argv: &[String]) -> Result<String, RuntimeError> {
    let argv_refs: Vec<&str> = argv.iter().map(String::as_str).collect();
    let mut command = crate::local_git::git_command(program, repo, &argv_refs, None)
        .map_err(|error| RuntimeError::InvalidInput(error.to_string()))?;
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let output = khive_runtime::process_retry::spawn_retrying_executable_busy(
        &khive_runtime::process_retry::EXECUTABLE_BUSY_BACKOFF_MS,
        || command.spawn(),
    )
    .and_then(|child| child.wait_with_output())
    .map_err(|e| RuntimeError::InvalidInput(format!("spawning git {argv:?}: {e}")))?;
    if !output.status.success() {
        return Err(RuntimeError::InvalidInput(format!(
            "git {argv:?} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Read optional metadata only after `git commit` has reported success. Do not
/// infer a commit id from localized stdout or retry a mutation to fill a field.
fn committed_paths_result(program: &Path, repo: &Path, branch: &str) -> Value {
    let mut result = json!({"repo": repo.display().to_string()});
    let sha = match run_git(program, repo, &["rev-parse".into(), "HEAD".into()]) {
        Ok(sha) if crate::local_git::validate_oid(sha.trim(), "commit").is_ok() => {
            sha.trim().to_string()
        }
        _ => {
            result["disposition"] = json!("committed");
            result["unavailable"] = json!({
                "sha": "head_read_failed", "git_tree": "sha_unavailable"
            });
            result["branch"] = json!(branch);
            return result;
        }
    };
    result["sha"] = json!(sha);
    match crate::local_git::commit_root_tree(program, repo, &sha) {
        Ok(tree) => result["git_tree"] = json!(tree),
        Err(_) => {
            result["disposition"] = json!("committed");
            result["unavailable"] = json!({"git_tree": "tree_read_failed"});
        }
    }
    result
}

/// Reads the repo's currently checked-out branch via `git symbolic-ref`.
/// `git.commit` has no explicit branch argument — the branch it actually
/// writes to is whatever is checked out — so this is what
/// `enforce_write_policy` checks the allowlist against for that verb.
/// Errors (e.g. detached HEAD) surface as an ordinary handler error.
fn current_branch(program: &Path, repo: &Path) -> Result<String, RuntimeError> {
    let out = run_git(
        program,
        repo,
        &[
            "symbolic-ref".to_string(),
            "--short".to_string(),
            "HEAD".to_string(),
        ],
    )?;
    Ok(out.trim().to_string())
}

struct WritePreflightError {
    error: RuntimeError,
    branch: Option<String>,
    outcome: EventOutcome,
}

impl WritePreflightError {
    fn denied(error: RuntimeError, branch: Option<&str>) -> Self {
        Self {
            error,
            branch: branch.map(str::to_string),
            outcome: EventOutcome::Denied,
        }
    }

    fn runtime(error: RuntimeError) -> Self {
        Self {
            error,
            branch: None,
            outcome: EventOutcome::Error,
        }
    }
}

struct CommitPreflight {
    branch: String,
    add_argv: Option<Vec<String>>,
    commit_argv: Vec<String>,
}

fn prepare_commit(
    program: &Path,
    repo: &Path,
    params: &Value,
) -> Result<CommitPreflight, WritePreflightError> {
    validate_repo_path(repo)
        .map_err(to_invalid_input)
        .map_err(|e| WritePreflightError::denied(e, None))?;
    let branch = current_branch(program, repo).map_err(WritePreflightError::runtime)?;
    let message = params
        .get("message")
        .and_then(Value::as_str)
        .ok_or_else(|| RuntimeError::InvalidInput("git.commit requires message".into()))
        .map_err(|e| WritePreflightError::denied(e, Some(&branch)))?;
    let paths =
        parse_paths_param(params).map_err(|e| WritePreflightError::denied(e, Some(&branch)))?;
    let author = parse_optional_string(params, "author")
        .map_err(|e| WritePreflightError::denied(e, Some(&branch)))?;
    let add_argv = if paths.is_empty() {
        None
    } else {
        Some(
            build_add_argv(&paths)
                .map_err(to_invalid_input)
                .map_err(|e| WritePreflightError::denied(e, Some(&branch)))?,
        )
    };
    let commit_argv = build_commit_argv(message, &paths, author)
        .map_err(to_invalid_input)
        .map_err(|e| WritePreflightError::denied(e, Some(&branch)))?;
    Ok(CommitPreflight {
        branch,
        add_argv,
        commit_argv,
    })
}

impl GitPack {
    /// Handler-level fail-closed precondition (ADR-108 Amendment), enforced
    /// before the legacy paths form of `git.commit` mutates a repository: write
    /// verbs are unavailable unless a `[git_write]` policy is configured,
    /// and even then `repo`/`branch` must resolve to an allowlisted entry.
    /// This runs in addition to, not instead of, the Gate (ADR-018) —
    /// deliberately not dependent on Gate configuration, the same
    /// enforcement class as [`crate::write_argv::reject_force`]'s
    /// unconditional force-push denial.
    ///
    /// Reads the already-resolved `[git_write]` policy from
    /// `RuntimeConfig::git_write` (threaded in at boot from `--config` /
    /// `KHIVE_CONFIG` discovery, see `crate::write_policy`'s module doc) —
    /// never re-runs config discovery itself, so an explicit `--config` path
    /// reaches this check even when not also exported as `KHIVE_CONFIG`.
    ///
    /// On success, returns the **canonical** repo path — callers must use it
    /// for every subsequent git invocation, never the raw `repo` argument
    /// (see the module doc's TOCTOU note).
    fn enforce_write_policy(&self, repo: &Path, branch: &str) -> Result<PathBuf, RuntimeError> {
        let policy = GitWritePolicy::from_config(&self.runtime().config().git_write);
        policy.check(repo, branch).map_err(to_policy_denied)
    }

    async fn audit_early_failure(
        &self,
        token: &NamespaceToken,
        verb: &str,
        repo: &Path,
        branch: Option<&str>,
        outcome: EventOutcome,
        error: RuntimeError,
    ) -> RuntimeError {
        self.emit_write_audit(token, verb, repo, branch, "deny", outcome, None)
            .await;
        error
    }

    async fn parse_audited_repo(
        &self,
        token: &NamespaceToken,
        verb: &str,
        params: &Value,
    ) -> Result<PathBuf, RuntimeError> {
        match parse_repo_param(params) {
            Ok(repo) => Ok(repo),
            Err(error) => Err(self
                .audit_early_failure(
                    token,
                    verb,
                    Path::new("<invalid-repo>"),
                    None,
                    EventOutcome::Denied,
                    error,
                )
                .await),
        }
    }

    pub(crate) async fn handle_commit(
        &self,
        token: &NamespaceToken,
        registry: &VerbRegistry,
        params: Value,
    ) -> Result<Value, RuntimeError> {
        if let Err(error) = crate::params::parse("git.commit", params.clone()) {
            let repo = Path::new(
                params
                    .get("repo")
                    .and_then(Value::as_str)
                    .unwrap_or("<invalid-repo>"),
            );
            return Err(self
                .audit_early_failure(token, "git.commit", repo, None, EventOutcome::Denied, error)
                .await);
        }
        let repo = self
            .parse_audited_repo(token, "git.commit", &params)
            .await?;
        if let Err(failure) = crate::local_handlers::validate_keys(
            &params,
            &[
                "repo",
                "message",
                "paths",
                "author",
                "session_id",
                "branch",
                "expected_head",
            ],
        ) {
            return Err(self
                .audit_early_failure(
                    token,
                    "git.commit",
                    &repo,
                    None,
                    EventOutcome::Denied,
                    RuntimeError::InvalidInput(
                        failure.detail.unwrap_or_else(|| failure.reason.into()),
                    ),
                )
                .await);
        }
        let program = self.runtime().config().git_write.git_program();

        // #2572: every other git verb, including the `tree` form of this one,
        // refuses unless `tool.check` answers `allow`; the `paths` form consulted
        // only the `[git_write]` allowlist below. An operator who allowlisted a
        // repository and then restricted `git.*` through policy got reads that
        // honoured the restriction and a write that ignored it, which is the
        // permissive direction on the one verb in the set that mutates a
        // repository. The decision is taken before the repo lock and before any
        // git process starts, and a denial is audited like the allowlist denial.
        //
        // When the policy surface itself is unreachable — the tool pack is not
        // loaded at all — this form keeps committing, which is the behaviour
        // `arm30_tool_pack_absence_refuses_tree_commit_but_preserves_legacy_paths`
        // pins deliberately: the `tree` form refuses there and the `paths` form
        // does not. That asymmetry is a compatibility decision, not part of this
        // fix; the `[git_write]` allowlist is still enforced below either way.
        if let Ok(decision) = checked_policy(registry, token, "git.commit").await {
            if decision["decision"] != "allow" {
                return Err(self
                    .audit_early_failure(
                        token,
                        "git.commit",
                        &repo,
                        None,
                        EventOutcome::Denied,
                        RuntimeError::InvalidInput("policy_denied".into()),
                    )
                    .await);
            }
        }

        let lock = match repo_write_lock_async(&repo).await {
            Ok(lock) => lock,
            Err(error) => {
                return Err(self
                    .audit_early_failure(
                        token,
                        "git.commit",
                        &repo,
                        None,
                        EventOutcome::Error,
                        error,
                    )
                    .await)
            }
        };
        let _guard = lock.lock().await;
        let CommitPreflight {
            branch,
            add_argv,
            commit_argv,
        } = match prepare_commit(program, &repo, &params) {
            Ok(preflight) => preflight,
            Err(failure) => {
                return Err(self
                    .audit_early_failure(
                        token,
                        "git.commit",
                        &repo,
                        failure.branch.as_deref(),
                        failure.outcome,
                        failure.error,
                    )
                    .await)
            }
        };

        let canonical_repo = match self.enforce_write_policy(&repo, &branch) {
            Ok(p) => p,
            Err(e) => {
                self.emit_write_audit(
                    token,
                    "git.commit",
                    &repo,
                    Some(&branch),
                    "deny",
                    EventOutcome::Denied,
                    None,
                )
                .await;
                return Err(e);
            }
        };

        let exec: Result<(), RuntimeError> = (|| {
            if let Some(add_argv) = &add_argv {
                run_git(program, &canonical_repo, add_argv)?;
            }
            run_git(program, &canonical_repo, &commit_argv)?;
            Ok(())
        })();

        match exec {
            Ok(()) => {
                // The successful commit process establishes the write. A later
                // metadata read cannot turn it into a failed mutation (#7371).
                let result = committed_paths_result(program, &canonical_repo, &branch);
                self.emit_write_result_audit_with_unavailable(
                    token,
                    "git.commit",
                    &canonical_repo,
                    Some(&branch),
                    "allow",
                    EventOutcome::Success,
                    result.get("sha").and_then(Value::as_str),
                    result.get("git_tree").and_then(Value::as_str),
                    result.get("unavailable"),
                )
                .await;
                Ok(result)
            }
            Err(e) => {
                self.emit_write_audit(
                    token,
                    "git.commit",
                    &canonical_repo,
                    Some(&branch),
                    "allow",
                    EventOutcome::Error,
                    None,
                )
                .await;
                Err(e)
            }
        }
    }

    /// Legacy unit-test convenience: the production dispatch path supplies the
    /// real registry, which is where `git.commit`'s use-policy decision comes
    /// from (#2572).
    #[cfg(test)]
    pub(crate) async fn handle_commit_fixture(
        &self,
        token: &NamespaceToken,
        params: Value,
    ) -> Result<Value, RuntimeError> {
        let registry = self.fixture_registry();
        self.handle_commit(token, &registry, params).await
    }

    #[cfg(test)]
    fn fixture_registry(&self) -> khive_runtime::VerbRegistry {
        let mut builder = khive_runtime::VerbRegistryBuilder::new();
        builder.register(khive_pack_kg::KgPack::new(self.runtime().clone()));
        builder.register(khive_pack_tool::ToolPack::new(self.runtime().clone()));
        builder
            .with_runtime_event_store(self.runtime())
            .expect("fixture audit store");
        builder.build().expect("fixture registry")
    }

    #[cfg(test)]
    pub(crate) async fn handle_branch(
        &self,
        token: &NamespaceToken,
        params: Value,
    ) -> Result<Value, RuntimeError> {
        // Legacy unit tests call this crate-private convenience directly; production
        // dispatch always supplies the actual registry and its per-pack backends.
        let registry = self.fixture_registry();
        self.handle_local(token, &registry, "git.branch", params)
            .await
    }

    /// Appends exactly one supplementary audit `Event` (ADR-108 rule 2) per
    /// write attempt, on every exit path — handler-allowlist-denied,
    /// git-failed, and success alike — carrying `repo`/`branch`/`decision`
    /// and, on success, `sha`. This is in addition to, not a replacement
    /// for, the dispatch-level gate-check audit
    /// (`khive-runtime::pack::VerbRegistry::dispatch_with_identity`, fired
    /// automatically for every verb): that audit only ever records the
    /// Gate's own allow/deny decision, so without this call a
    /// handler-allowlist denial left only a Gate "Allow" audit paired with
    /// an errored outcome — a misleading trail (ADR-108 review r2 finding).
    /// `decision` is `"allow"` when this handler's own precondition passed
    /// (`enforce_write_policy` returned `Ok`, regardless of whether git
    /// itself then succeeded) and `"deny"` when it did not. Best-effort: a
    /// store failure is logged and swallowed, exactly like every other audit
    /// write in this codebase (ADR-018 "audit storage failures don't
    /// propagate") — it must never fail a write that git itself completed.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn emit_write_audit(
        &self,
        token: &NamespaceToken,
        verb: &str,
        repo: &Path,
        branch: Option<&str>,
        decision: &str,
        outcome: EventOutcome,
        sha: Option<&str>,
    ) {
        self.emit_write_result_audit(token, verb, repo, branch, decision, outcome, sha, None)
            .await;
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn emit_write_result_audit(
        &self,
        token: &NamespaceToken,
        verb: &str,
        repo: &Path,
        branch: Option<&str>,
        decision: &str,
        outcome: EventOutcome,
        sha: Option<&str>,
        git_tree: Option<&str>,
    ) {
        self.emit_write_result_audit_with_unavailable(
            token, verb, repo, branch, decision, outcome, sha, git_tree, None,
        )
        .await;
    }

    #[allow(clippy::too_many_arguments)]
    async fn emit_write_result_audit_with_unavailable(
        &self,
        token: &NamespaceToken,
        verb: &str,
        repo: &Path,
        branch: Option<&str>,
        decision: &str,
        outcome: EventOutcome,
        sha: Option<&str>,
        git_tree: Option<&str>,
        unavailable: Option<&Value>,
    ) {
        if outcome == EventOutcome::Success
            && self.runtime().config().git_write.contract_faults
            && self.runtime().config().git_write.fault.as_deref()
                == Some(&format!("{verb}:audit-fails-after-effect"))
        {
            tracing::warn!(target: "khive.git", verb, "contract fault: audit append unavailable after effect");
            return;
        }
        let Ok(store) = self.runtime().events(token) else {
            return;
        };
        let mut payload = json!({
            "repo": repo.display().to_string(),
            "decision": decision,
        });
        if let Some(b) = branch {
            payload["branch"] = json!(b);
        }
        if let Some(s) = sha {
            payload["sha"] = json!(s);
        }
        if let Some(tree) = git_tree {
            payload["git_tree"] = json!(tree);
        }
        if let Some(unavailable) = unavailable {
            payload["disposition"] = json!("committed");
            payload["unavailable"] = unavailable.clone();
        }
        let event = Event::new(
            token.namespace().as_str(),
            verb,
            EventKind::Audit,
            SubstrateKind::Event,
            token.actor().id.clone(),
        )
        .with_outcome(outcome)
        .with_payload(payload);
        if let Err(e) = store.append_event(event).await {
            tracing::warn!(
                verb,
                error = %e,
                "git write audit event store write failed (non-fatal)"
            );
        }
    }
}

#[cfg(all(test, unix))]
#[path = "repo_lock_async_tests.rs"]
mod repo_lock_async_tests;

#[cfg(test)]
#[path = "write_handlers_repo_lock_tests.rs"]
mod repo_lock_tests;
