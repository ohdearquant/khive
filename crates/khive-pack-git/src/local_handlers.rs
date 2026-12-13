//! Local Git operations: allowlist, tool policy, durable intent, then object plumbing.

use std::path::{Path, PathBuf};

use khive_runtime::{NamespaceToken, RuntimeError, VerbRegistry};
use khive_types::EventOutcome;
use serde_json::{json, Value};

use crate::credentials;
use crate::local_git::{self, LocalGitError};
use crate::receipts::{self, Disposition, Receipt};
use crate::write_argv::{validate_message, validate_ref_name, validate_repo_path};
#[cfg(test)]
use crate::write_handlers::repo_write_lock;
use crate::write_handlers::repo_write_lock_async;
use crate::write_policy::{repo_access, GitRepoAccess, GitWritePolicy, GitWritePolicyError};
use crate::GitPack;

pub(crate) struct Failure {
    pub(crate) reason: &'static str,
    pub(crate) ambiguous: bool,
    pub(crate) detail: Option<String>,
    pub(crate) remote_refusal: Option<crate::remote_refusal::ReportedRefusal>,
}

impl Failure {
    pub(crate) fn invalid(detail: impl Into<String>) -> Self {
        Self {
            reason: "invalid_params",
            ambiguous: false,
            detail: Some(detail.into()),
            remote_refusal: None,
        }
    }

    pub(crate) fn refused(reason: &'static str) -> Self {
        Self {
            reason,
            ambiguous: false,
            detail: None,
            remote_refusal: None,
        }
    }
}

/// #2539: the read verbs used to surface the classification code alone, so a
/// `git_failed` from a real `git` non-zero exit and one from an unparseable
/// record were the same four words and neither named an exit status. Every
/// `LocalGitError` message is an authored literal — `git`'s stderr is retained
/// for classification and never reaches one — so rendering the whole error is
/// bounded and carries nothing the caller did not cause.
fn read_refusal(error: LocalGitError) -> RuntimeError {
    RuntimeError::InvalidInput(error.to_string())
}

impl From<LocalGitError> for Failure {
    fn from(error: LocalGitError) -> Self {
        Self {
            reason: error.code(),
            ambiguous: error.is_ambiguous(),
            detail: None,
            remote_refusal: None,
        }
    }
}

impl From<RuntimeError> for Failure {
    fn from(_: RuntimeError) -> Self {
        Self {
            reason: "receipt_storage",
            ambiguous: true,
            detail: None,
            remote_refusal: None,
        }
    }
}

pub(crate) fn required<'a>(params: &'a Value, key: &str) -> Result<&'a str, Failure> {
    match params.get(key) {
        None => Err(Failure::invalid(format!("{key} is required"))),
        Some(value) => value.as_str().filter(|s| !s.is_empty()).ok_or_else(|| {
            Failure::invalid(format!("{key} must be a string and must not be empty"))
        }),
    }
}

pub(crate) fn optional<'a>(params: &'a Value, key: &str) -> Result<Option<&'a str>, Failure> {
    if params.get(key).is_none() {
        Ok(None)
    } else {
        required(params, key).map(Some)
    }
}

pub(crate) fn validate_keys(params: &Value, allowed: &[&str]) -> Result<(), Failure> {
    let map = params
        .as_object()
        .ok_or_else(|| Failure::refused("invalid_params"))?;
    if map.keys().any(|key| !allowed.contains(&key.as_str())) {
        return Err(Failure::refused("invalid_params"));
    }
    Ok(())
}

pub(crate) fn oid(value: &str) -> Result<(), Failure> {
    if crate::object_id::is_40_hex(value.as_bytes()) {
        Ok(())
    } else {
        Err(Failure::refused("invalid_params"))
    }
}

fn lowercase_oid(value: &str) -> Result<(), Failure> {
    if value.len() == 40 && khive_types::is_lowercase_hex(value) {
        Ok(())
    } else {
        Err(Failure::invalid(
            "expected must be a 40-character lowercase hexadecimal object id",
        ))
    }
}

fn path_refusal(reason: &'static str, detail: String) -> Failure {
    Failure {
        reason,
        ambiguous: false,
        detail: Some(detail),
        remote_refusal: None,
    }
}

/// A `git.checkout`'s `paths`, checked before git runs and returned in canonical order; `None`
/// when the call names none (ADR-182 Amendment 24, item 1).
fn checkout_paths(params: &Value) -> Result<Option<Vec<String>>, Failure> {
    let Some(value) = params.get("paths") else {
        return Ok(None);
    };
    let items = value
        .as_array()
        .ok_or_else(|| Failure::invalid("paths must be an array of strings"))?;
    let limit = khive_runtime::blob_tree::MAX_SCOPE_PATHS;
    if items.is_empty() || items.len() > limit {
        return Err(Failure::invalid(format!(
            "paths names 1 to {limit} paths; this call names {}",
            items.len()
        )));
    }
    let mut paths = Vec::with_capacity(items.len());
    for item in items {
        let path = item
            .as_str()
            .ok_or_else(|| Failure::invalid("paths must be an array of strings"))?;
        // A leading or trailing slash surfaces here as an empty component.
        khive_runtime::blob_tree::validate_relative_path(path, "checkout").map_err(|error| {
            path_refusal(
                "invalid_path",
                match error {
                    RuntimeError::InvalidInput(message) => message,
                    other => other.to_string(),
                },
            )
        })?;
        paths.push(path.to_owned());
    }
    paths.sort();
    for (index, path) in paths.iter().enumerate() {
        for other in &paths[index + 1..] {
            // In sorted order a path inside another always comes after it.
            let relation = if other == path {
                "repeats"
            } else if other
                .strip_prefix(path.as_str())
                .is_some_and(|rest| rest.starts_with('/'))
            {
                "lies inside"
            } else {
                continue;
            };
            return Err(path_refusal(
                "overlapping_paths",
                format!("{other:?} {relation} {path:?}"),
            ));
        }
    }
    Ok(Some(paths))
}

/// A checkout refusal whose message the caller acts on carries it: which named path matched
/// nothing, and that a checkout over the tree limit may name paths.
fn checkout_failure(error: LocalGitError) -> Failure {
    let detail = matches!(error.code(), "path_not_found" | "output_limit")
        .then(|| error.message().to_owned());
    let mut failure = Failure::from(error);
    failure.detail = detail;
    failure
}

fn validate_operation(verb: &str, params: &Value) -> Result<(), Failure> {
    crate::params::parse(verb, params.clone())
        .map_err(|error| Failure::invalid(error.to_string()))?;
    let keys: &[&str] = match verb {
        "git.checkout" => &["repo", "ref", "paths", "session_id"],
        "git.diff" => &["repo", "input_kind", "base", "head", "inline", "session_id"],
        "git.branch" => &["repo", "name", "from", "expected", "session_id"],
        "git.update_ref" => &[
            "repo",
            "branch",
            "to",
            "expected",
            "require_fast_forward",
            "reason",
            "session_id",
        ],
        "git.commit" => &[
            "repo",
            "branch",
            "tree",
            "message",
            "expected_head",
            "merge_parent",
            "session_id",
        ],
        "git.merge" => &[
            "repo",
            "branch",
            "expected_head",
            "base",
            "message",
            "session_id",
        ],
        "git.reconcile" => &["receipt"],
        "git.init" => &["repo", "branch", "session_id"],
        _ => return Err(Failure::refused("invalid_params")),
    };
    validate_keys(params, keys)?;
    optional(params, "session_id")?;
    if verb == "git.reconcile" {
        required(params, "receipt")?;
        return Ok(());
    }
    // `git.init` is the one local verb whose target is deliberately NOT a repository yet, so the
    // shared validate_repo_path check below, which requires a `.git` entry, would refuse every
    // legitimate call. Its own preconditions are checked in local_git::init against the live path.
    if verb == "git.init" {
        let repo = Path::new(required(params, "repo")?);
        if !repo.is_absolute() {
            return Err(Failure::refused("invalid_params"));
        }
        if let Some(branch) = optional(params, "branch")? {
            validate_ref_name("branch", branch).map_err(|_| Failure::refused("invalid_params"))?;
        }
        return Ok(());
    }
    let repo = Path::new(required(params, "repo")?);
    if verb == "git.update_ref" {
        if !repo.is_absolute() {
            return Err(Failure::refused("invalid_params"));
        }
        validate_ref_name("branch", required(params, "branch")?)
            .map_err(|_| Failure::refused("invalid_params"))?;
        let to = required(params, "to")?;
        oid(to)?;
        if to == "0000000000000000000000000000000000000000" {
            return Err(Failure::refused("invalid_params"));
        }
        lowercase_oid(required(params, "expected")?)?;
        if params
            .get("require_fast_forward")
            .is_some_and(|value| !value.is_boolean())
            || params.get("reason").is_some_and(|value| !value.is_string())
        {
            return Err(Failure::refused("invalid_params"));
        }
        return Ok(());
    }
    validate_repo_path(repo).map_err(|_| Failure::refused("invalid_params"))?;
    match verb {
        "git.checkout" => {
            required(params, "ref")?;
            checkout_paths(params)?;
        }
        "git.diff" => {
            if !matches!(required(params, "input_kind")?, "commits" | "trees") {
                return Err(Failure::refused("invalid_params"));
            }
            required(params, "base")?;
            required(params, "head")?;
            if params
                .get("inline")
                .is_some_and(|value| !value.is_boolean())
            {
                return Err(Failure::refused("invalid_params"));
            }
        }
        "git.branch" => {
            validate_ref_name("name", required(params, "name")?)
                .map_err(|error| Failure::invalid(error.to_string()))?;
            optional(params, "from")?;
            if let Some(expected) = optional(params, "expected")? {
                oid(expected)?;
            }
        }
        "git.commit" => {
            validate_ref_name("branch", required(params, "branch")?)
                .map_err(|_| Failure::refused("invalid_params"))?;
            required(params, "tree")?;
            validate_message(required(params, "message")?)
                .map_err(|_| Failure::refused("invalid_params"))?;
            oid(required(params, "expected_head")?)?;
            if let Some(merge_parent) = optional(params, "merge_parent")? {
                oid(merge_parent)?;
            }
        }
        "git.merge" => {
            validate_ref_name("branch", required(params, "branch")?)
                .map_err(|_| Failure::refused("invalid_params"))?;
            validate_message(required(params, "message")?)
                .map_err(|_| Failure::refused("invalid_params"))?;
            oid(required(params, "expected_head")?)?;
            oid(required(params, "base")?)?;
        }
        _ => {}
    }
    Ok(())
}

fn safe_inputs(verb: &str, params: &Value) -> Value {
    let keys: &[&str] = match verb {
        "git.diff" => &["input_kind", "base", "head"],
        "git.checkout" => &["ref"],
        "git.branch" => &["name", "from", "expected"],
        "git.update_ref" => &["branch", "to", "expected", "reason"],
        "git.commit" => &["branch", "tree", "message", "expected_head", "merge_parent"],
        "git.merge" => &["branch", "expected_head", "base"],
        "git.reconcile" => &["receipt"],
        "git.init" => &["branch"],
        _ => &[],
    };
    let mut inputs = serde_json::Map::new();
    for key in keys {
        if let Some(value) = params.get(*key).and_then(Value::as_str) {
            inputs.insert((*key).into(), Value::String(value.into()));
        }
    }
    if verb == "git.checkout" {
        if let Ok(Some(paths)) = checkout_paths(params) {
            inputs.insert("paths".into(), json!(paths));
        }
    }
    if let Some(value @ Value::Bool(_)) = params.get("require_fast_forward") {
        if verb == "git.update_ref" {
            inputs.insert("require_fast_forward".into(), value.clone());
        }
    }
    Value::Object(inputs)
}

pub(crate) fn denied(reason: &str) -> Value {
    json!({"decision":"deny", "source":"git_write.allowed", "id":format!("deny:{reason}")})
}

pub(crate) fn gate_reason(error: &GitWritePolicyError) -> &'static str {
    match error {
        GitWritePolicyError::NotConfigured => "not_configured",
        GitWritePolicyError::RepoNotAllowlisted(_) => "repo_not_allowlisted",
        GitWritePolicyError::BranchNotAllowed { .. } => "branch_not_allowed",
        GitWritePolicyError::RepoReadOnly(_) => "repo_read_only",
    }
}

fn wire_error(receipt: &Receipt) -> RuntimeError {
    let reason = receipt.reason.as_deref().unwrap_or("unknown");
    let message = format!("{reason}; receipt_id={}", receipt.id);
    if receipt.disposition == Disposition::Unknown {
        RuntimeError::Internal(message)
    } else {
        RuntimeError::InvalidInput(message)
    }
}

pub(crate) async fn checked_policy(
    registry: &VerbRegistry,
    token: &NamespaceToken,
    verb: &str,
) -> Result<Value, RuntimeError> {
    let actor = token.actor().label();
    #[cfg(test)]
    record_policy_check(&actor);
    // The registry routes this call to ToolPack's assigned backend. The identity
    // comes from the resolved token, never a request override or a daemon label.
    let result = crate::dispatch_from_token(registry, token, "tool.check", json!({"tool":verb}))
        .await
        .map_err(|_| RuntimeError::Internal("policy_unavailable".into()))?;
    let decision = result
        .get("decision")
        .and_then(Value::as_str)
        .filter(|value| matches!(*value, "allow" | "deny" | "ask"));
    let source = result.get("source").and_then(Value::as_str);
    if result.get("actor").and_then(Value::as_str) != Some(actor.as_str()) {
        return Err(RuntimeError::Internal("policy_unavailable".into()));
    }
    let (Some(decision), Some(source)) = (decision, source) else {
        return Err(RuntimeError::Internal("policy_unavailable".into()));
    };
    let id = result
        .get("grant_id")
        .filter(|value| !value.is_null())
        .or_else(|| result.get("policy_id").filter(|value| !value.is_null()))
        .or_else(|| result.get("id"))
        .cloned()
        .unwrap_or(Value::Null);
    if !id.is_null() && !id.is_string() {
        return Err(RuntimeError::Internal("policy_unavailable".into()));
    }
    // No git verb spends a counted grant's use (ADR-180 Amendment 9 item 7), so an
    // allow from a counted grant does not admit one: admitting would allow calls past
    // the count. The decision recorded names the grant.
    if decision == "allow" && result.get("uses_left").is_some_and(|uses| !uses.is_null()) {
        return Ok(json!({"decision":"deny","source":"counted_grant","id":id}));
    }
    Ok(json!({"decision":decision,"source":source,"id":id}))
}

async fn update_ref_ancestry(
    program: &Path,
    repo: &Path,
    branch: &str,
    from: &str,
    to: &str,
) -> Result<bool, Failure> {
    let fast_forward = local_git::is_ancestor(program, repo, from, to).await?;
    #[cfg(not(test))]
    let _ = branch;
    #[cfg(test)]
    run_update_ref_race_hook(repo, branch);
    Ok(fast_forward)
}

#[cfg(test)]
type UpdateRefRaceHook = std::sync::Arc<dyn Fn(&Path, &str) + Send + Sync>;

#[cfg(test)]
static UPDATE_REF_RACE_HOOK: std::sync::OnceLock<std::sync::Mutex<Option<UpdateRefRaceHook>>> =
    std::sync::OnceLock::new();

#[cfg(test)]
fn update_ref_race_hook_slot() -> &'static std::sync::Mutex<Option<UpdateRefRaceHook>> {
    UPDATE_REF_RACE_HOOK.get_or_init(|| std::sync::Mutex::new(None))
}

#[cfg(test)]
fn run_update_ref_race_hook(repo: &Path, branch: &str) {
    let hook = update_ref_race_hook_slot()
        .lock()
        .expect("update-ref race hook mutex")
        .clone();
    if let Some(hook) = hook {
        assert!(
            repo_write_lock(repo).try_lock().is_err(),
            "ancestry answer was not protected by the repository write lock"
        );
        hook(repo, branch);
    }
}

#[cfg(test)]
fn set_update_ref_race_hook(hook: Option<UpdateRefRaceHook>) {
    *update_ref_race_hook_slot()
        .lock()
        .expect("update-ref race hook mutex") = hook;
}

impl GitPack {
    pub(crate) async fn handle_local(
        &self,
        token: &NamespaceToken,
        registry: &VerbRegistry,
        verb: &str,
        params: Value,
    ) -> Result<Value, RuntimeError> {
        let actor = token.actor().label();
        let namespace = token.namespace().as_str();
        let mut receipt = Receipt::new(
            namespace,
            &actor,
            verb,
            params
                .get("repo")
                .and_then(Value::as_str)
                .unwrap_or("<invalid-repo>"),
            safe_inputs(verb, &params),
            denied("invalid_params"),
            Value::Null,
        );
        receipt.session_id = params
            .get("session_id")
            .and_then(Value::as_str)
            .map(str::to_owned);
        if let Err(error) = validate_operation(verb, &params) {
            self.require_receipt_storage(
                token,
                &receipt,
                receipts::insert(self.runtime(), &receipt).await,
            )
            .await?;
            return self.finish_local(token, receipt, Err(error)).await;
        }

        // Reconcile reads only caller-owned intent before deciding the repo gate.
        let prior = if verb == "git.reconcile" {
            match receipts::load_owned(
                self.runtime(),
                namespace,
                &actor,
                params["receipt"].as_str().unwrap_or_default(),
            )
            .await
            {
                Ok(prior) => {
                    receipt.repo = prior.repo.clone();
                    Some(prior)
                }
                Err(error) => {
                    let failure = match error {
                        RuntimeError::NotFound(_) => Failure::refused("receipt_not_found"),
                        error => Failure::from(error),
                    };
                    receipt.gate = denied(failure.reason);
                    self.require_receipt_storage(
                        token,
                        &receipt,
                        receipts::insert(self.runtime(), &receipt).await,
                    )
                    .await?;
                    return self.finish_local(token, receipt, Err(failure)).await;
                }
            }
        } else {
            None
        };
        let branch = match verb {
            "git.commit" | "git.merge" => params["branch"].as_str(),
            "git.branch" => params["name"].as_str(),
            "git.update_ref" => params["branch"].as_str(),
            _ => None,
        };
        let check_policy_before_gate = verb == "git.update_ref";
        if check_policy_before_gate {
            match checked_policy(registry, token, verb).await {
                Ok(decision) => receipt.policy = decision,
                Err(_) => {
                    receipt.policy =
                        json!({"decision":"deny", "source":"policy_unavailable", "id":null});
                    self.require_receipt_storage(
                        token,
                        &receipt,
                        receipts::insert(self.runtime(), &receipt).await,
                    )
                    .await?;
                    return self
                        .finish_local(token, receipt, Err(Failure::refused("policy_unavailable")))
                        .await;
                }
            }
            if receipt.policy["decision"] != "allow" {
                self.require_receipt_storage(
                    token,
                    &receipt,
                    receipts::insert(self.runtime(), &receipt).await,
                )
                .await?;
                return self
                    .finish_local(token, receipt, Err(Failure::refused("policy_denied")))
                    .await;
            }
        }

        let allowlist = GitWritePolicy::from_config(&self.runtime().config().git_write);
        let canonical =
            match allowlist.match_entry(Path::new(&receipt.repo), repo_access(verb), branch) {
                Ok((repo, index)) => {
                    receipt.repo = repo.display().to_string();
                    receipt.gate =
                        json!({"decision":"allow", "source":"git_write.allowed", "id":index});
                    repo
                }
                Err(error) => {
                    let reason = gate_reason(&error);
                    receipt.gate = denied(reason);
                    self.require_receipt_storage(
                        token,
                        &receipt,
                        receipts::insert(self.runtime(), &receipt).await,
                    )
                    .await?;
                    let mut failure = Failure::refused(reason);
                    failure.detail = Some(error.to_string());
                    return self.finish_local(token, receipt, Err(failure)).await;
                }
            };
        if verb == "git.update_ref" {
            if let Err(error) = validate_repo_path(&canonical) {
                self.require_receipt_storage(
                    token,
                    &receipt,
                    receipts::insert(self.runtime(), &receipt).await,
                )
                .await?;
                return self
                    .finish_local(token, receipt, Err(Failure::invalid(error.to_string())))
                    .await;
            }
        }
        // No receipt writer or repository lock is held across the nested decision.
        if !check_policy_before_gate {
            match checked_policy(registry, token, verb).await {
                Ok(decision) => receipt.policy = decision,
                Err(_) => {
                    receipt.policy =
                        json!({"decision":"deny", "source":"policy_unavailable", "id":null});
                    self.require_receipt_storage(
                        token,
                        &receipt,
                        receipts::insert(self.runtime(), &receipt).await,
                    )
                    .await?;
                    return self
                        .finish_local(token, receipt, Err(Failure::refused("policy_unavailable")))
                        .await;
                }
            }
        }
        self.require_receipt_storage(
            token,
            &receipt,
            receipts::insert(self.runtime(), &receipt).await,
        )
        .await?;
        if receipt.policy["decision"] != "allow" {
            return self
                .finish_local(token, receipt, Err(Failure::refused("policy_denied")))
                .await;
        }
        let lock = match repo_write_lock_async(&canonical).await {
            Ok(lock) => lock,
            Err(_) => {
                return self
                    .finish_local(token, receipt, Err(Failure::refused("git_failed")))
                    .await;
            }
        };
        let _guard = lock.lock().await;
        let outcome = self
            .perform_local(verb, &params, &canonical, &mut receipt, prior)
            .await;
        self.finish_local(token, receipt, outcome).await
    }

    pub(crate) async fn require_receipt_storage(
        &self,
        token: &NamespaceToken,
        receipt: &Receipt,
        stored: Result<(), RuntimeError>,
    ) -> Result<(), RuntimeError> {
        if stored.is_err()
            && matches!(
                receipt.verb.as_str(),
                "git.branch" | "git.commit" | "git.merge" | "git.update_ref" | "git.branch_delete"
            )
        {
            self.emit_write_audit(
                token,
                &receipt.verb,
                Path::new(&receipt.repo),
                receipt
                    .inputs
                    .get("branch")
                    .or_else(|| receipt.inputs.get("name"))
                    .and_then(Value::as_str),
                receipt.gate["decision"].as_str().unwrap_or("deny"),
                EventOutcome::Error,
                None,
            )
            .await;
        }
        stored.map_err(|_| {
            RuntimeError::Internal(format!(
                "receipt storage unavailable; receipt_id={}",
                receipt.id
            ))
        })
    }

    async fn perform_local(
        &self,
        verb: &str,
        params: &Value,
        repo: &Path,
        receipt: &mut Receipt,
        prior: Option<Receipt>,
    ) -> Result<Value, Failure> {
        match verb {
            "git.init" => {
                let branch = optional(params, "branch")?.unwrap_or("main");
                let head = local_git::init(
                    self.runtime().config().git_write.git_program(),
                    repo,
                    branch,
                )
                .await?;
                let result = json!({"repo":repo.display().to_string(), "branch":head,
                    "receipt_id":receipt.id});
                receipt.result = result.clone();
                receipts::persist(self.runtime(), receipt).await?;
                Ok(result)
            }
            "git.checkout" => {
                let paths = checkout_paths(params)?;
                let result = local_git::checkout_reusing(
                    self.runtime(),
                    repo,
                    required(params, "ref")?,
                    Some(&receipt.namespace),
                    paths.as_deref(),
                )
                .await
                .map_err(checkout_failure)?;
                let mut reply =
                    json!({"commit":result.commit, "tree":result.tree, "git_tree":result.git_tree});
                if let Some(paths) = paths {
                    reply["paths"] = json!(paths);
                }
                Ok(reply)
            }
            "git.diff" => {
                let result = local_git::diff(
                    self.runtime(),
                    repo,
                    required(params, "input_kind")?,
                    required(params, "base")?,
                    required(params, "head")?,
                    params
                        .get("inline")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                )
                .await?;
                Ok(json!(result))
            }
            "git.branch" => {
                let name = required(params, "name")?;
                let from = optional(params, "from")?;
                let sha = local_git::resolve_commit(
                    self.runtime().config().git_write.git_program(),
                    repo,
                    from.unwrap_or("HEAD"),
                )
                .await?;
                if optional(params, "expected")?
                    .is_some_and(|expected| !sha.eq_ignore_ascii_case(expected))
                {
                    return Err(Failure::refused("expected_mismatch"));
                }
                let result = json!({"repo":repo.display().to_string(), "name":name, "from":from,
                    "sha":sha, "ref":format!("refs/heads/{name}"), "receipt_id":receipt.id});
                receipt.result = result.clone();
                receipts::persist(self.runtime(), receipt).await?;
                local_git::create_branch_ref(
                    self.runtime().config().git_write.git_program(),
                    repo,
                    name,
                    &sha,
                    &receipt.id,
                )
                .await?;
                Ok(result)
            }
            "git.update_ref" => {
                let branch = required(params, "branch")?;
                let expected = required(params, "expected")?;
                let from = local_git::branch_head(
                    self.runtime().config().git_write.git_program(),
                    repo,
                    branch,
                )
                .await?;
                if !from.eq_ignore_ascii_case(expected) {
                    return Err(Failure::refused("expected_head_mismatch"));
                }
                let to = local_git::resolve_commit_object_id(
                    self.runtime().config().git_write.git_program(),
                    repo,
                    required(params, "to")?,
                )
                .await?;
                let fast_forward = update_ref_ancestry(
                    self.runtime().config().git_write.git_program(),
                    repo,
                    branch,
                    &from,
                    &to,
                )
                .await?;
                let require_fast_forward = params
                    .get("require_fast_forward")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                if require_fast_forward && !fast_forward {
                    return Err(Failure::refused("non_fast_forward"));
                }
                let marker_git_version = if to.eq_ignore_ascii_case(&from) {
                    let (version, supported) = local_git::push_marker_support(
                        self.runtime().config().git_write.git_program(),
                        repo,
                    )
                    .await?;
                    if !supported {
                        receipt.result = json!({"toolchain":{"git_version":version,"git_program":self.runtime().config().git_write.git_program(),"missing_capability":"reflog write"}});
                        return Err(Failure::refused("unsupported_toolchain"));
                    }
                    Some(version)
                } else {
                    None
                };
                let result = json!({
                    "repo":repo.display().to_string(),
                    "ref":format!("refs/heads/{branch}"),
                    "from":from,
                    "to":to,
                    "fast_forward":fast_forward,
                    "receipt_id":receipt.id
                });
                receipt.result = result.clone();
                receipts::persist(self.runtime(), receipt).await?;
                let moved = local_git::update_branch(
                    self.runtime().config().git_write.git_program(),
                    repo,
                    branch,
                    &to,
                    &expected.to_ascii_lowercase(),
                    &receipt.id,
                )
                .await;
                if let Err(error) = moved {
                    if error.code() == "not_committed" {
                        return Err(Failure::refused("expected_head_mismatch"));
                    }
                    if error.code() == "unsupported_toolchain" {
                        // The synchronous worker also probes before CAS. If
                        // the configured Git changed between probes, keep the
                        // first observed version and receipt the refusal.
                        receipt.result = json!({"toolchain":{"git_version":marker_git_version,"git_program":self.runtime().config().git_write.git_program(),"missing_capability":"reflog write"}});
                        return Err(Failure::refused("unsupported_toolchain"));
                    }
                    return Err(error.into());
                }
                Ok(result)
            }
            "git.commit" => {
                let branch = required(params, "branch")?;
                let expected = required(params, "expected_head")?.to_ascii_lowercase();
                let tree = required(params, "tree")?;
                // A commit reads its manifest as the whole tree, and a path the manifest omits is a
                // deletion, so a scoped tree would delete everything outside its scope. Refused
                // before any git command runs (ADR-182 Amendment 24, item 3). A tree that does not
                // load is left to the manifest write below, which reports it as before.
                if let Ok(khive_runtime::blob_tree::Tree {
                    scope: Some(scope), ..
                }) = khive_runtime::blob_tree::load_tree(self.runtime(), tree).await
                {
                    receipt.result = json!({ "scope": scope });
                    let mut failure = Failure::refused("scoped_tree");
                    failure.detail = Some(format!(
                        "tree {tree} is scoped to {}; a commit needs a whole tree",
                        scope.join(", ")
                    ));
                    return Err(failure);
                }
                if local_git::branch_head(
                    self.runtime().config().git_write.git_program(),
                    repo,
                    branch,
                )
                .await?
                    != expected
                {
                    return Err(Failure::refused("expected_head_mismatch"));
                }
                let merge_parent = optional(params, "merge_parent")?.map(str::to_ascii_lowercase);
                if let Some(merge_parent) = merge_parent.as_deref() {
                    local_git::verify_merge_parent(
                        self.runtime().config().git_write.git_program(),
                        repo,
                        merge_parent,
                        &expected,
                    )
                    .await?;
                }
                let config = &self.runtime().config().git_write;
                let actor = match credentials::resolve_actor(config, &receipt.actor).await {
                    Ok(actor) => actor,
                    Err(_) => {
                        receipt.result = credentials::actor_refusal(config, &receipt.actor);
                        return Err(Failure::refused("actor_unmapped"));
                    }
                };
                // A repository row's own identity replaces the actor's name and email; the actor
                // row has already authorized the call (ADR-182 Amendment 20).
                let repository_author = self.repository_author(repo)?;
                let (author_name, author_email) = match &repository_author {
                    Some((_, author)) => (author.name.as_str(), author.email.as_str()),
                    None => (actor.name.as_str(), actor.email.as_str()),
                };
                receipt.credential = json!({"source":"actor", "ref":actor.credential_ref, "platform_identity":actor.platform_identity});
                receipts::persist(self.runtime(), receipt).await?;
                let git_tree = local_git::write_manifest_tree(self.runtime(), repo, tree).await?;
                let sha = local_git::create_commit(
                    self.runtime().config().git_write.git_program(),
                    repo,
                    &git_tree,
                    &expected,
                    merge_parent.as_deref(),
                    required(params, "message")?,
                    author_name,
                    author_email,
                )
                .await?;
                let mut result = json!({"repo":repo.display().to_string(), "sha":sha, "parent":expected,
                    "tree":tree, "git_tree":git_tree, "ref":format!("refs/heads/{branch}"), "receipt_id":receipt.id});
                // Present only on a two-parent commit, so a one-parent result is unchanged.
                if let Some(merge_parent) = &merge_parent {
                    result["merge_parent"] = json!(merge_parent);
                }
                // Present only when a repository row supplied the identity, so a commit under the
                // actor's own identity reads as before.
                if let Some((key, _)) = &repository_author {
                    result["author_source"] =
                        json!({"table": "git_write.repositories", "key": key});
                }
                receipt.result = result.clone();
                // The candidate SHA is durable before update-ref can have an effect.
                receipts::persist(self.runtime(), receipt).await?;
                local_git::update_branch(
                    self.runtime().config().git_write.git_program(),
                    repo,
                    branch,
                    &sha,
                    &expected,
                    &receipt.id,
                )
                .await?;
                Ok(result)
            }
            "git.merge" => {
                let branch = required(params, "branch")?;
                let expected = required(params, "expected_head")?.to_ascii_lowercase();
                let base = required(params, "base")?.to_ascii_lowercase();
                let program = self.runtime().config().git_write.git_program();
                // Before any merge is computed (ADR-182 Amendment 27, A27.2).
                if local_git::branch_head(program, repo, branch).await? != expected {
                    return Err(Failure::refused("expected_head_mismatch"));
                }
                // The same three checks as a tree commit's merge_parent, in the same order and
                // with the same refusals: an existing commit, the tip of a remote-tracking ref,
                // and not already in expected_head's history.
                local_git::verify_merge_parent(program, repo, &base, &expected).await?;
                let (git_version, missing) =
                    local_git::merge_support(program, repo, &expected).await?;
                if let Some(missing) = missing {
                    receipt.result = json!({"toolchain":{"git_version":git_version,
                        "git_program":program, "missing_capability":missing}});
                    return Err(Failure::refused("unsupported_toolchain"));
                }
                let config = &self.runtime().config().git_write;
                let actor = match credentials::resolve_actor(config, &receipt.actor).await {
                    Ok(actor) => actor,
                    Err(_) => {
                        receipt.result = credentials::actor_refusal(config, &receipt.actor);
                        return Err(Failure::refused("actor_unmapped"));
                    }
                };
                // The merge commit is authored as a tree commit is (ADR-182 Amendment 20).
                let repository_author = self.repository_author(repo)?;
                let (author_name, author_email) = match &repository_author {
                    Some((_, author)) => (author.name.as_str(), author.email.as_str()),
                    None => (actor.name.as_str(), actor.email.as_str()),
                };
                receipt.credential = json!({"source":"actor", "ref":actor.credential_ref, "platform_identity":actor.platform_identity});
                receipts::persist(self.runtime(), receipt).await?;
                let git_tree = match local_git::merge_trees(program, repo, &expected, &base).await?
                {
                    local_git::MergeOutcome::Clean(tree) => tree,
                    local_git::MergeOutcome::Conflicted(conflicts) => {
                        // Nothing is committed and no ref moves. The receipt keeps the count and
                        // the response carries every path: a path name can reveal content, so it
                        // stays out of the durable row (A27.3, A27.5).
                        receipt.result = json!({ "conflict_count": conflicts.len() });
                        let mut failure = Failure::refused("merge_conflict");
                        failure.detail = Some(
                            json!({ "count": conflicts.len(), "conflicts": conflicts }).to_string(),
                        );
                        return Err(failure);
                    }
                };
                // expected_head stays the first parent, so the branch's first-parent line shows
                // the merge as one step, including when expected_head is an ancestor of base.
                let sha = local_git::create_commit(
                    program,
                    repo,
                    &git_tree,
                    &expected,
                    Some(&base),
                    required(params, "message")?,
                    author_name,
                    author_email,
                )
                .await?;
                // `git_tree` is git's object id, distinct from a khive tree manifest reference.
                let mut result = json!({"repo":repo.display().to_string(), "sha":sha, "parent":expected,
                    "merge_parent":base, "git_tree":git_tree, "ref":format!("refs/heads/{branch}"),
                    "receipt_id":receipt.id});
                if let Some((key, _)) = &repository_author {
                    result["author_source"] =
                        json!({"table": "git_write.repositories", "key": key});
                }
                receipt.result = result.clone();
                // The candidate SHA is durable before update-ref can have an effect.
                receipts::persist(self.runtime(), receipt).await?;
                local_git::update_branch(program, repo, branch, &sha, &expected, &receipt.id)
                    .await?;
                Ok(result)
            }
            "git.reconcile" => {
                let prior = prior.ok_or_else(|| Failure::refused("receipt_not_found"))?;
                // The original operation may have settled while this call waited for the repo lock.
                let mut prior = receipts::load_owned(
                    self.runtime(),
                    &receipt.namespace,
                    &receipt.actor,
                    &prior.id,
                )
                .await?;
                if matches!(prior.verb.as_str(), "git.push" | "git.pr_merge") {
                    self.reconcile_remote(repo, &mut prior).await?;
                    return Ok(json!({"receipt":prior.to_value()}));
                }
                if matches!(
                    prior.verb.as_str(),
                    "git.pr_open"
                        | "git.issue_open"
                        | "git.issue_comment"
                        | "git.issue_close"
                        | "git.pr_review"
                        | "git.pr_edit"
                        | "git.pr_comment"
                        | "git.pr_close"
                        | "git.pr_ready"
                        | "git.pr_update_branch"
                        | "git.check_cancel"
                        | "git.check_rerun"
                ) {
                    // No such platform operation has receipt-specific evidence. An absent PR or
                    // review cannot prove that the original write did not happen, and a later
                    // matching object cannot prove this receipt caused it. Preserve unknown
                    // without resolving a credential or touching the platform.
                    return Ok(json!({"receipt":prior.to_value()}));
                }
                if prior.verb == "git.branch_delete" {
                    let observed = self.reconcile_branch_delete(repo, &prior).await?;
                    return Ok(json!({"receipt":prior.to_value(), "observed":observed}));
                }
                if prior.verb == "git.fetch" {
                    // A fetch is settled by reading its destination ref, and it is safe to run
                    // again; an unknown fetch receipt stays unknown here.
                    return Ok(json!({"receipt":prior.to_value()}));
                }
                if !matches!(
                    prior.verb.as_str(),
                    "git.branch" | "git.commit" | "git.merge" | "git.update_ref"
                ) {
                    return Err(Failure::refused("local_receipt_required"));
                }
                if prior.disposition == Disposition::Unknown {
                    let branch = prior
                        .result
                        .get("ref")
                        .and_then(Value::as_str)
                        .and_then(|r| r.strip_prefix("refs/heads/"));
                    let sha = prior
                        .result
                        .get(if prior.verb == "git.update_ref" {
                            "to"
                        } else {
                            "sha"
                        })
                        .and_then(Value::as_str);
                    if let (Some(branch), Some(sha)) = (branch, sha) {
                        // Settlement requires both the operation marker and current reachability.
                        // Missing/pruned evidence or a rewound ref leaves the prior row unknown.
                        if local_git::operation_recorded(
                            self.runtime().config().git_write.git_program(),
                            repo,
                            branch,
                            sha,
                            &prior.id,
                        )
                        .await
                        .unwrap_or(false)
                        {
                            prior.disposition = Disposition::Committed;
                            prior.finished_at = Some(khive_storage::now_micros());
                            prior.reason = None;
                            receipts::persist(self.runtime(), &prior).await?;
                        }
                    }
                }
                Ok(json!({"receipt":prior.to_value()}))
            }
            _ => Err(Failure::refused("invalid_params")),
        }
    }

    pub(crate) async fn finish_local(
        &self,
        token: &NamespaceToken,
        mut receipt: Receipt,
        outcome: Result<Value, Failure>,
    ) -> Result<Value, RuntimeError> {
        let outcome = match outcome {
            Ok(mut result) => {
                result["receipt_id"] = json!(receipt.id);
                receipt.result = result.clone();
                receipt.disposition = Disposition::Committed;
                receipt.reason = None;
                Ok(result)
            }
            Err(failure) => {
                if let (false, "remote_refused", Some(refusal)) =
                    (failure.ambiguous, failure.reason, &failure.remote_refusal)
                {
                    receipt.result["remote_refusal"] = json!({
                        "status": refusal.evidence.status(),
                        "message": refusal.evidence.message(),
                        "message_cut": refusal.evidence.message_cut(),
                    });
                    if let Some(step) = refusal.step {
                        receipt.result["remote_refusal"]["step"] = json!(step.as_str());
                    }
                }
                receipt.disposition = if failure.ambiguous {
                    Disposition::Unknown
                } else {
                    Disposition::NotCommitted
                };
                receipt.reason = Some(failure.reason.into());
                Err(failure)
            }
        };
        receipt.finished_at = Some(khive_storage::now_micros());
        let settled = receipts::persist(self.runtime(), &receipt).await.is_ok();
        if matches!(
            receipt.verb.as_str(),
            "git.branch"
                | "git.commit"
                | "git.merge"
                | "git.update_ref"
                | "git.branch_delete"
                | "git.push"
                | "git.fetch"
                | "git.pr_open"
                | "git.issue_open"
                | "git.issue_comment"
                | "git.issue_close"
                | "git.pr_review"
                | "git.pr_merge"
                | "git.pr_edit"
                | "git.pr_comment"
                | "git.pr_close"
                | "git.pr_ready"
                | "git.pr_update_branch"
                | "git.check_cancel"
                | "git.check_rerun"
        ) {
            self.emit_write_result_audit(
                token,
                &receipt.verb,
                Path::new(&receipt.repo),
                receipt
                    .inputs
                    .get("branch")
                    .or_else(|| receipt.inputs.get("name"))
                    .and_then(Value::as_str),
                receipt.gate["decision"].as_str().unwrap_or("deny"),
                if outcome.is_ok() {
                    EventOutcome::Success
                } else if receipt.disposition == Disposition::NotCommitted {
                    EventOutcome::Denied
                } else {
                    EventOutcome::Error
                },
                receipt
                    .result
                    .get("sha")
                    .or_else(|| receipt.result.get("to"))
                    .and_then(Value::as_str),
                receipt
                    .result
                    .get("git_tree")
                    .filter(|_| receipt.verb == "git.commit")
                    .and_then(Value::as_str),
            )
            .await;
        }
        if !settled {
            // The independent audit attempt above must not depend on receipt storage health.
            return Err(RuntimeError::Internal(format!(
                "receipt settlement unknown; receipt_id={}",
                receipt.id
            )));
        }
        if outcome.is_ok()
            && self.runtime().config().git_write.contract_faults
            && self.runtime().config().git_write.fault.as_deref()
                == Some(&format!("{}:audit-fails-after-effect", receipt.verb))
        {
            return Err(RuntimeError::Internal(format!(
                "audit append fault after committed effect; receipt_id={}",
                receipt.id
            )));
        }
        outcome.map_err(|failure| {
            let mut error = wire_error(&receipt);
            if let (RuntimeError::InvalidInput(message), Some(detail)) =
                (&mut error, failure.detail)
            {
                message.push_str(": ");
                message.push_str(&detail);
            }
            // An explicit API refusal proves that the requested remote effect did not commit.
            if receipt.disposition == Disposition::NotCommitted && failure.remote_refusal.is_some()
            {
                error.before_requested_write()
            } else {
                error
            }
        })
    }

    pub(crate) async fn handle_receipts(
        &self,
        token: &NamespaceToken,
        registry: &VerbRegistry,
        params: Value,
    ) -> Result<Value, RuntimeError> {
        let params = crate::params::parse("git.receipts", params)?;
        let actor = token.actor().label();
        let invalid = || RuntimeError::InvalidInput("invalid_params".into());
        validate_keys(&params, &["repo", "actor", "session_id", "limit", "offset"])
            .map_err(|_| invalid())?;
        if optional(&params, "actor")
            .map_err(|_| invalid())?
            .is_some_and(|supplied| supplied != actor)
        {
            return Err(RuntimeError::InvalidInput("foreign_actor".into()));
        }
        let repo = optional(&params, "repo").map_err(|_| invalid())?;
        // Audit history is retained even if the repo disappears or its allowlist row is removed.
        let repo = repo.map(|raw| {
            std::fs::canonicalize(raw)
                .unwrap_or_else(|_| PathBuf::from(raw))
                .display()
                .to_string()
        });
        let session = optional(&params, "session_id").map_err(|_| invalid())?;
        let limit = match params.get("limit") {
            None => 100,
            Some(value) => value
                .as_u64()
                .filter(|n| (1..=500).contains(n))
                .ok_or_else(invalid)? as u32,
        };
        let offset = match params.get("offset") {
            None => 0,
            Some(value) => value.as_u64().ok_or_else(invalid)?,
        };
        let decision = checked_policy(registry, token, "git.receipts").await?;
        if decision["decision"] != "allow" {
            return Err(RuntimeError::InvalidInput("policy_denied".into()));
        }
        let page = receipts::list_owned(
            self.runtime(),
            token.namespace().as_str(),
            &actor,
            repo.as_deref(),
            session,
            limit,
            offset,
        )
        .await?;
        Ok(page.to_value())
    }

    /// The allowlist match, the gate decision and the read, in that order, for a verb that owns
    /// no credential and writes no receipt. `git.gates` established this shape (ADR-182
    /// Amendment 4 item 4): the match is repo-only, and `gate.id` is the lowest matching entry
    /// index, so removing a duplicate row never changes which id a caller already saw.
    pub(crate) async fn read_gate(
        &self,
        token: &NamespaceToken,
        registry: &VerbRegistry,
        verb: &'static str,
        repo: &str,
    ) -> Result<(PathBuf, usize), RuntimeError> {
        let allowlist = GitWritePolicy::from_config(&self.runtime().config().git_write);
        let (canonical, index) = allowlist
            .match_entry(Path::new(repo), GitRepoAccess::Read, None)
            .map_err(|error| RuntimeError::InvalidInput(gate_reason(&error).into()))?;
        let decision = checked_policy(registry, token, verb).await?;
        if decision["decision"] != "allow" {
            return Err(RuntimeError::InvalidInput("policy_denied".into()));
        }
        Ok((canonical, index))
    }

    pub(crate) async fn handle_status(
        &self,
        token: &NamespaceToken,
        registry: &VerbRegistry,
        params: Value,
    ) -> Result<Value, RuntimeError> {
        let params = crate::params::parse("git.status", params)?;
        let invalid = || RuntimeError::InvalidInput("invalid_params".into());
        validate_keys(&params, &["repo", "untracked", "limit"]).map_err(|_| invalid())?;
        let repo = required(&params, "repo").map_err(|_| invalid())?;
        let untracked = optional(&params, "untracked")
            .map_err(|_| invalid())?
            .unwrap_or("normal");
        let limit = match params.get("limit") {
            None => 1000,
            Some(value) => value
                .as_u64()
                .filter(|n| (1..=5000).contains(n))
                .ok_or_else(invalid)? as usize,
        };
        let (canonical, index) = self.read_gate(token, registry, "git.status", repo).await?;
        let result = local_git::status(
            self.runtime().config().git_write.git_program(),
            &canonical,
            untracked,
            limit,
        )
        .await
        .map_err(read_refusal)?;
        let entries = serde_json::to_value(&result.entries)
            .map_err(|_| RuntimeError::Internal("status entries did not serialize".into()))?;
        let branch = serde_json::to_value(&result.branch)
            .map_err(|_| RuntimeError::Internal("status branch did not serialize".into()))?;
        Ok(json!({
            "repo": canonical.display().to_string(),
            "gate": {"decision":"allow", "source":"git_write.allowed", "id": index},
            "branch": branch,
            "entries": entries,
            "total": result.total,
            "truncated": result.total > result.entries.len(),
            "clean": result.total == 0,
        }))
    }

    pub(crate) async fn handle_log(
        &self,
        token: &NamespaceToken,
        registry: &VerbRegistry,
        params: Value,
    ) -> Result<Value, RuntimeError> {
        let params = crate::params::parse("git.log", params)?;
        let invalid = || RuntimeError::InvalidInput("invalid_params".into());
        validate_keys(&params, &["repo", "ref", "limit", "path", "body"]).map_err(|_| invalid())?;
        let repo = required(&params, "repo").map_err(|_| invalid())?;
        let reference = optional(&params, "ref")
            .map_err(|_| invalid())?
            .unwrap_or("HEAD");
        let path = optional(&params, "path").map_err(|_| invalid())?;
        let body = match params.get("body") {
            None => false,
            Some(value) => value.as_bool().ok_or_else(invalid)?,
        };
        let limit = match params.get("limit") {
            None => 100,
            Some(value) => value
                .as_u64()
                .filter(|n| (1..=500).contains(n))
                .ok_or_else(invalid)? as usize,
        };
        let (canonical, index) = self.read_gate(token, registry, "git.log", repo).await?;
        let commits = local_git::log(
            self.runtime().config().git_write.git_program(),
            &canonical,
            reference,
            limit,
            path,
            body,
        )
        .await
        .map_err(read_refusal)?;
        let truncated = commits.len() == limit;
        let commits = serde_json::to_value(&commits)
            .map_err(|_| RuntimeError::Internal("log entries did not serialize".into()))?;
        let mut reply = json!({
            "repo": canonical.display().to_string(),
            "gate": {"decision":"allow", "source":"git_write.allowed", "id": index},
            "ref": reference,
            "commits": commits,
            "truncated": truncated,
        });
        if body {
            reply["trust"] = json!("untrusted");
        }
        Ok(reply)
    }

    pub(crate) async fn handle_is_ancestor(
        &self,
        token: &NamespaceToken,
        registry: &VerbRegistry,
        params: Value,
    ) -> Result<Value, RuntimeError> {
        let params = crate::params::parse("git.is_ancestor", params)?;
        let invalid = || RuntimeError::InvalidInput("invalid_params".into());
        validate_keys(&params, &["repo", "base", "head"]).map_err(|_| invalid())?;
        let repo = required(&params, "repo").map_err(|_| invalid())?;
        let base = required(&params, "base").map_err(|_| invalid())?;
        let head = required(&params, "head").map_err(|_| invalid())?;
        let (canonical, index) = self
            .read_gate(token, registry, "git.is_ancestor", repo)
            .await?;
        let (base, head, is_ancestor) = local_git::compare_ancestry(
            self.runtime().config().git_write.git_program(),
            &canonical,
            base,
            head,
        )
        .await
        .map_err(read_refusal)?;
        Ok(json!({
            "repo": canonical.display().to_string(),
            "gate": {"decision":"allow", "source":"git_write.allowed", "id":index},
            "base": base,
            "head": head,
            "is_ancestor": is_ancestor,
        }))
    }

    pub(crate) async fn handle_gates(
        &self,
        token: &NamespaceToken,
        registry: &VerbRegistry,
        params: Value,
    ) -> Result<Value, RuntimeError> {
        let params = crate::params::parse("git.gates", params)?;
        let invalid = || RuntimeError::InvalidInput("invalid_params".into());
        validate_keys(&params, &["repo"]).map_err(|_| invalid())?;
        let repo = required(&params, "repo").map_err(|_| invalid())?;
        let config = &self.runtime().config().git_write;
        let allowlist = GitWritePolicy::from_config(config);
        let (canonical, index) = allowlist
            .match_entry(Path::new(repo), GitRepoAccess::Read, None)
            .map_err(|error| RuntimeError::InvalidInput(gate_reason(&error).into()))?;
        let decision = checked_policy(registry, token, "git.gates").await?;
        if decision["decision"] != "allow" {
            return Err(RuntimeError::InvalidInput("policy_denied".into()));
        }
        let rows: Vec<Value> = config.allowed.iter().enumerate().filter_map(|(id, row)| {
            std::fs::canonicalize(&row.repo).ok().filter(|path| *path == canonical)
                .map(|_| json!({"id":id, "repo":canonical.display().to_string(), "branches":row.branches, "access":row.access}))
        }).collect();
        let target = match self.remote_repository(&canonical) {
            Ok(target) => json!({
                "kind": if target.slug.is_empty() { "local" } else { "platform" },
                "remote": target.remote, "slug": target.slug, "visibility": target.visibility,
            }),
            Err(error) if error.reason == "repository_unmapped" => Value::Null,
            Err(error) => json!({"kind":"unavailable", "reason":error.reason}),
        };
        Ok(
            json!({"repo":canonical.display().to_string(), "gate":{"decision":"allow","source":"git_write.allowed","id":index},"gates":rows,"target":target}),
        )
    }
}

// Counts actual local authorization attempts only in unit-test builds. Actor-scoped
// counters let concurrently running fixtures prove order without sharing a total.
#[cfg(test)]
static POLICY_CHECKS: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<String, usize>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

#[cfg(test)]
fn record_policy_check(actor: &str) {
    *POLICY_CHECKS
        .lock()
        .expect("policy counter mutex")
        .entry(actor.into())
        .or_default() += 1;
}

#[cfg(test)]
pub(crate) fn policy_check_count(actor: &str) -> usize {
    POLICY_CHECKS
        .lock()
        .expect("policy counter mutex")
        .get(actor)
        .copied()
        .unwrap_or(0)
}

#[cfg(test)]
#[path = "local_handlers_update_ref_tests.rs"]
mod update_ref_tests;

#[cfg(test)]
#[path = "local_handlers_checkout_paths_tests.rs"]
mod checkout_paths_tests;
