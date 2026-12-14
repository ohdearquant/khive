use std::collections::BTreeMap;
use std::path::Path;

use khive_runtime::engine_config::{
    GitIdentityProof, GitWriteAuthorConfig, GitWriteRepositoryConfig,
};
use khive_runtime::{NamespaceToken, RuntimeError, VerbRegistry};
use khive_storage::types::{SqlStatement, SqlValue};
use serde_json::{json, Value};

use crate::local_handlers::{
    checked_policy, denied, gate_reason, oid, optional, required, validate_keys, Failure,
};
use crate::receipts::{self, Disposition, Receipt};
use crate::remote_refusal::RefusalStep;
use crate::remote_transport::{
    ApiRequest, FetchFailure, FetchRequest, Fetched, PushFailure, PushRefusal, PushRequest,
    RemoteError,
};
use crate::sql::sql;
use crate::write_argv::{reject_force, validate_ref_name, validate_repo_path};
use crate::{credentials, local_git, GitPack};

impl Failure {
    fn unknown(reason: &'static str) -> Self {
        Self {
            reason,
            ambiguous: true,
            detail: None,
            remote_refusal: None,
        }
    }
}

impl From<RemoteError> for Failure {
    fn from(error: RemoteError) -> Self {
        match error {
            RemoteError::Refused => Self::refused("remote_refused"),
            RemoteError::RateLimited { reset } => Self {
                reason: "remote_rate_limited",
                ambiguous: false,
                detail: reset.map(|at| format!("the allowance returns at epoch second {at}")),
                remote_refusal: None,
            },
            RemoteError::Unavailable => Self::refused("remote_unavailable"),
            RemoteError::InvalidResponse => Self::refused("remote_response"),
            RemoteError::Unknown => Self::unknown("remote_unknown"),
        }
    }
}

/// A push the remote refused, reported as ADR-182 Amendment 26 says: the case joins the receipt's
/// result and the reply, and the status line goes to the reply alone.
fn push_refusal(receipt: &mut Receipt, refusal: PushRefusal) -> Failure {
    let detail = match refusal {
        PushRefusal::RemoteRejected { status_line } => {
            receipt.result["refusal_case"] = json!("remote_rejected");
            json!({"refusal_case":"remote_rejected", "remote_status_line":status_line})
        }
        PushRefusal::AlreadyAtTarget => {
            receipt.result["refusal_case"] = json!("already_at_target");
            json!({"refusal_case":"already_at_target"})
        }
    };
    let mut failure = Failure::refused("remote_refused");
    failure.detail = Some(detail.to_string());
    failure
}

fn fetch_failure(receipt: &mut Receipt, failure: FetchFailure) -> Failure {
    match failure {
        FetchFailure::Remote(error) => error.into(),
        FetchFailure::Transport(diagnostic) => {
            let class = diagnostic.class().as_str();
            let mut transport = json!({"class":class});
            if let Some(status) = diagnostic.http_status() {
                transport["http_status"] = json!(status);
            }
            receipt.result["transport"] = transport;
            let mut failure = Failure::refused("remote_unavailable");
            failure.detail = Some(match diagnostic.http_status() {
                Some(status) => format!("transport_class={class} http_status={status}"),
                None => format!("transport_class={class}"),
            });
            failure
        }
    }
}

fn keys(verb: &str) -> &'static [&'static str] {
    match verb {
        "git.issue_open" => &["repo", "title", "body", "session_id"],
        "git.check_rerun" | "git.check_cancel" => {
            &["repo", "number", "check_run", "expected_head", "session_id"]
        }
        "git.issue_comment" => &["repo", "number", "body", "session_id"],
        "git.pr_comment" => &["repo", "number", "body", "expected_head", "session_id"],
        "git.issue_close" => &["repo", "number", "session_id"],
        "git.push" => &[
            "repo",
            "branch",
            "expected_local",
            "expected_remote",
            "force",
            "session_id",
        ],
        "git.fetch" => &["repo", "ref", "expected_remote", "session_id"],
        "git.pr_open" => &[
            "repo",
            "head",
            "base",
            "title",
            "body",
            "expected_head",
            "draft",
            "session_id",
        ],
        "git.pr_review" => &[
            "repo",
            "number",
            "verdict",
            "body",
            "expected_head",
            "session_id",
        ],
        "git.pr_merge" => &[
            "repo",
            "number",
            "method",
            "subject",
            "body",
            "expected_head",
            "session_id",
        ],
        "git.pr_edit" => &[
            "repo",
            "number",
            "title",
            "body",
            "expected_head",
            "session_id",
        ],
        "git.pr_close" | "git.pr_ready" | "git.pr_update_branch" => {
            &["repo", "number", "expected_head", "session_id"]
        }
        _ => &[],
    }
}

fn text<'a>(value: &'a Value, name: &str) -> Result<&'a str, Failure> {
    value
        .get(name)
        .and_then(Value::as_str)
        .ok_or_else(|| Failure::invalid(format!("{name} must be a string")))
}

fn number(params: &Value) -> Result<u64, Failure> {
    params
        .get("number")
        .and_then(Value::as_u64)
        .filter(|n| *n > 0)
        .ok_or_else(|| Failure::invalid("number must be a positive integer"))
}

fn validate(verb: &str, params: &Value) -> Result<(), Failure> {
    crate::params::parse(verb, params.clone())
        .map_err(|error| Failure::invalid(error.to_string()))?;
    validate_keys(params, keys(verb))?;
    if verb == "git.push" {
        let force = match params.get("force") {
            None => None,
            Some(Value::Bool(force)) => Some(*force),
            Some(_) => return Err(Failure::invalid("force must be a boolean")),
        };
        reject_force(force).map_err(|error| Failure {
            reason: "force_denied",
            ambiguous: false,
            detail: Some(error.to_string()),
            remote_refusal: None,
        })?;
    }
    validate_repo_path(Path::new(required(params, "repo")?))
        .map_err(|_| Failure::invalid("repo must be an absolute repository path"))?;
    optional(params, "session_id")?;
    // Bound durable input and CLI stdin, including malformed calls.
    if params.to_string().len() > 1024 * 1024 {
        return Err(Failure::invalid("inputs exceed limit"));
    }
    if verb == "git.push" {
        validate_ref_name("branch", required(params, "branch")?)
            .map_err(|_| Failure::invalid("invalid branch"))?;
        oid(required(params, "expected_local")?)?;
        match params.get("expected_remote") {
            None => {
                return Err(Failure::invalid(
                    "expected_remote is required; use null only for an absent remote branch",
                ));
            }
            Some(Value::Null) => {}
            Some(Value::String(sha)) => oid(sha)?,
            _ => {
                return Err(Failure::invalid(
                    "expected_remote must be a 40-hex SHA or null",
                ));
            }
        }
    } else if verb == "git.fetch" {
        local_git::fetch_refs(required(params, "ref")?)
            .ok_or_else(|| Failure::invalid("ref must be a branch name or pull/<N>"))?;
        match params.get("expected_remote") {
            None => {}
            Some(Value::String(sha)) => oid(sha)?,
            _ => {
                return Err(Failure::invalid(
                    "expected_remote must be a 40-hex SHA when given",
                ));
            }
        }
    } else if matches!(verb, "git.check_rerun" | "git.check_cancel") {
        number(params)?;
        if params["check_run"].as_u64().is_none_or(|id| id == 0) {
            return Err(Failure::invalid("check_run must be a positive integer"));
        }
        oid(required(params, "expected_head")?)?;
    } else if verb == "git.issue_open" {
        issue_open::validate(params)?;
    } else if matches!(
        verb,
        "git.issue_comment" | "git.issue_close" | "git.pr_comment"
    ) {
        issue_write::validate(verb, params)?;
        if let Some(sha) = optional(params, "expected_head")? {
            oid(sha)?;
        }
    } else if matches!(
        verb,
        "git.pr_edit" | "git.pr_close" | "git.pr_ready" | "git.pr_update_branch"
    ) {
        oid(required(params, "expected_head")?)?;
        pr_edit::validate(verb, params)?;
    } else {
        oid(required(params, "expected_head")?)?;
        text(params, "body")?;
        if verb == "git.pr_open" {
            for field in ["head", "base"] {
                validate_ref_name(field, required(params, field)?)
                    .map_err(|_| Failure::invalid("invalid branch"))?;
            }
            required(params, "title")?;
            // Null included: an absent draft is the only way to ask for a ready pull request
            // without saying so (ADR-182 Amendment 28, A28.1).
            if params.get("draft").is_some_and(|draft| !draft.is_boolean()) {
                return Err(Failure::invalid("draft must be a boolean"));
            }
        } else {
            number(params)?;
            match verb {
                "git.pr_review"
                    if matches!(
                        required(params, "verdict")?,
                        "approve" | "request_changes" | "comment"
                    ) => {}
                "git.pr_merge" if matches!(required(params, "method")?, "squash" | "merge") => {
                    required(params, "subject")?;
                }
                _ => return Err(Failure::invalid("unsupported verdict or merge method")),
            }
        }
    }
    Ok(())
}

fn safe_inputs(verb: &str, params: &Value) -> Value {
    let mut result = serde_json::Map::new();
    for key in keys(verb)
        .iter()
        .filter(|key| !matches!(**key, "repo" | "session_id"))
        .filter(|key| {
            !(matches!(
                verb,
                "git.pr_open"
                    | "git.pr_edit"
                    | "git.pr_comment"
                    | "git.issue_open"
                    | "git.issue_comment"
            ) && matches!(**key, "title" | "body"))
        })
    {
        if let Some(value) = params.get(*key) {
            if value.is_null()
                || value.is_u64()
                || (matches!(*key, "force" | "draft") && value.is_boolean())
                || value.as_str().is_some_and(|s| s.len() <= 1024 * 1024)
            {
                result.insert((*key).into(), value.clone());
            }
        }
    }
    Value::Object(result)
}

fn endpoint(slug: &str, suffix: &str) -> String {
    format!("repos/{slug}/{suffix}")
}
fn segment(value: &str) -> String {
    let mut encoded = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

fn observed_string<'a>(value: &'a Value, pointer: &str) -> Result<&'a str, Failure> {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Failure::refused("remote_response"))
}
fn observed_sha(value: &Value, pointer: &str) -> Result<String, Failure> {
    let sha = observed_string(value, pointer)?;
    oid(sha).map_err(|_| Failure::refused("remote_response"))?;
    Ok(sha.to_ascii_lowercase())
}
fn after_effect(error: Failure) -> Failure {
    Failure::unknown(error.reason)
}

fn decode_file_path(path: &str) -> Result<String, Failure> {
    if !path.starts_with('/') {
        return Err(Failure::refused("remote_scheme"));
    }
    let mut decoded = Vec::with_capacity(path.len());
    let mut bytes = path.bytes();
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let high = bytes.next().and_then(|b| char::from(b).to_digit(16));
            let low = bytes.next().and_then(|b| char::from(b).to_digit(16));
            match (high, low) {
                (Some(high), Some(low)) => decoded.push((high * 16 + low) as u8),
                _ => return Err(Failure::refused("remote_scheme")),
            }
        } else {
            decoded.push(byte);
        }
    }
    String::from_utf8(decoded).map_err(|_| Failure::refused("remote_scheme"))
}

/// The refusal payload a `repository_unmapped` receipt carries (ADR-182 Amendment 10).
/// The reason alone reads as a statement about the allowlist, which is a different
/// table and is usually the one such a configuration does have.
fn repository_refusal(path: &str) -> Value {
    json!({"refusal": {"table": "git_write.repositories", "key": path}})
}

impl GitPack {
    /// The commit identity the `[git_write.repositories]` row for `repo` names, with the row's
    /// key, matched as `remote_repository` matches (ADR-182 Amendment 20). No row, or a row with
    /// no `author`, answers `None` and the actor's own identity applies.
    pub(crate) fn repository_author(
        &self,
        repo: &Path,
    ) -> Result<Option<(String, GitWriteAuthorConfig)>, Failure> {
        let configured = &self.runtime().config().git_write.repositories;
        let mut matches = configured
            .iter()
            .filter(|(path, _)| std::fs::canonicalize(path).ok().as_deref() == Some(repo));
        let Some((path, row)) = matches.next() else {
            return Ok(None);
        };
        if matches.next().is_some() {
            return Err(Failure::refused("repository_ambiguous"));
        }
        Ok(row.author.clone().map(|author| (path.clone(), author)))
    }

    pub(crate) fn remote_repository(
        &self,
        repo: &Path,
    ) -> Result<GitWriteRepositoryConfig, Failure> {
        let configured = &self.runtime().config().git_write.repositories;
        let mut matches = configured
            .iter()
            .filter(|(path, _)| std::fs::canonicalize(path).ok().as_deref() == Some(repo));
        let row = matches
            .next()
            .map(|(_, row)| row.clone())
            .ok_or_else(|| Failure::refused("repository_unmapped"))?;
        if matches.next().is_some() {
            return Err(Failure::refused("repository_ambiguous"));
        }
        // Git decodes file URL paths before opening them; plain paths keep literal '%'.
        let path = match row.remote.strip_prefix("file://") {
            Some(path) => decode_file_path(path)?,
            None => row.remote.clone(),
        };
        if row.slug.is_empty()
            && path.starts_with('/')
            && !path.starts_with("//")
            && !path.chars().any(char::is_control)
        {
            if !matches!(row.visibility.as_str(), "public" | "private" | "internal") {
                return Err(Failure::refused("repository_identity"));
            }
            return Ok(row);
        }
        let rest = row
            .remote
            .strip_prefix("https://")
            .ok_or_else(|| Failure::refused("remote_scheme"))?;
        let (host, path) = rest
            .split_once('/')
            .ok_or_else(|| Failure::refused("remote_scheme"))?;
        if host.is_empty()
            || !host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
            || path.is_empty()
            || !path
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-._/".contains(&b))
            || path.split('/').any(|s| matches!(s, "" | "." | ".."))
        {
            return Err(Failure::refused("remote_scheme"));
        }
        if row.slug.split('/').count() != 2
            || row.slug.split('/').any(|s| {
                s.is_empty()
                    || !s
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b))
            })
            || !matches!(row.visibility.as_str(), "public" | "private" | "internal")
        {
            return Err(Failure::refused("repository_identity"));
        }
        Ok(row)
    }

    /// Only the verified repository and the host configuration decide whether to screen.
    /// The caller has already checked the target and authority. Never retain matched text.
    fn screen_public_text(
        &self,
        visibility: &str,
        params: &Value,
        receipt: &mut Receipt,
    ) -> Result<(), Failure> {
        use khive_runtime::engine_config::GitPublicWriteField::{Body, Title};
        if visibility != "public" {
            return Ok(());
        }
        let rules = &self.runtime().config().git_write.public_write_rules;
        for (field, key) in [(Title, "title"), (Body, "body")] {
            let Some(text) = params[key].as_str() else {
                continue;
            };
            let mut folded = None;
            for rule in rules.iter().filter(|rule| rule.fields.contains(&field)) {
                let matched = if rule.ascii_case_insensitive {
                    folded
                        .get_or_insert_with(|| text.to_ascii_lowercase())
                        .contains(&rule.contains.to_ascii_lowercase())
                } else {
                    text.contains(&rule.contains)
                };
                if matched {
                    let detail = json!({"field":key, "rule_id":rule.id});
                    let mut failure = Failure::refused("public_text_refused");
                    failure.detail = Some(detail.to_string());
                    receipt.result["refusal"] = detail;
                    return Err(failure);
                }
            }
        }
        Ok(())
    }

    async fn admit_publication(
        &self,
        target: &GitWriteRepositoryConfig,
        params: &Value,
        receipt: &mut Receipt,
        intent: &str,
    ) -> Result<(), Failure> {
        self.screen_public_text(&target.visibility, params, receipt)?;
        receipts::record_publication(self.runtime(), receipt, params, intent).await?;
        Ok(())
    }

    pub(crate) async fn handle_remote(
        &self,
        token: &NamespaceToken,
        registry: &VerbRegistry,
        verb: &str,
        params: Value,
    ) -> Result<Value, RuntimeError> {
        let actor = token.actor().label();
        let mut receipt = Receipt::new(
            token.namespace().as_str(),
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
        let preflight = self
            .remote_preflight(token, registry, verb, &params, &mut receipt)
            .await;
        self.require_receipt_storage(
            token,
            &receipt,
            receipts::insert(self.runtime(), &receipt).await,
        )
        .await?;
        let outcome = match preflight {
            Err(error) => Err(error),
            Ok(()) => {
                self.perform_remote(token, registry, verb, &params, &mut receipt)
                    .await
            }
        };
        let outcome = if outcome.is_ok() && self.runtime().config().git_write.contract_faults {
            match self.runtime().config().git_write.fault.as_deref() {
                Some(fault) if fault == format!("{verb}:reply-lost-after-effect") => {
                    Err(Failure::unknown("post_effect_fault"))
                }
                _ => outcome,
            }
        } else {
            outcome
        };
        self.finish_local(token, receipt, outcome).await
    }

    async fn remote_preflight(
        &self,
        token: &NamespaceToken,
        registry: &VerbRegistry,
        verb: &str,
        params: &Value,
        receipt: &mut Receipt,
    ) -> Result<(), Failure> {
        validate(verb, params)?;
        let branch = match verb {
            "git.push" => params["branch"].as_str(),
            "git.pr_open" => params["head"].as_str(),
            _ => None,
        };
        let policy =
            crate::write_policy::GitWritePolicy::from_config(&self.runtime().config().git_write);
        let (canonical, index) = policy
            .match_entry(
                Path::new(&receipt.repo),
                crate::write_policy::repo_access(verb),
                branch,
            )
            .map_err(|error| {
                let reason = gate_reason(&error);
                receipt.gate = denied(reason);
                Failure::refused(reason)
            })?;
        receipt.repo = canonical.display().to_string();
        receipt.gate = json!({"decision":"allow", "source":"git_write.allowed", "id":index});
        receipt.policy = checked_policy(registry, token, verb).await.unwrap_or_else(
            |_| json!({"decision":"deny", "source":"policy_unavailable", "id":null}),
        );
        if receipt.policy["decision"] != "allow" {
            return Err(Failure::refused(
                if receipt.policy["source"] == "policy_unavailable" {
                    "policy_unavailable"
                } else {
                    "policy_denied"
                },
            ));
        }
        Ok(())
    }

    async fn api(
        &self,
        secret: &str,
        method: &'static str,
        path: String,
        body: Option<Value>,
    ) -> Result<Value, Failure> {
        self.remote_transport()
            .api_reported(secret, ApiRequest { method, path, body })
            .await
            .map_err(Failure::from)
    }

    #[cfg(not(unix))]
    async fn perform_remote(
        &self,
        _token: &NamespaceToken,
        _registry: &VerbRegistry,
        _verb: &str,
        _params: &Value,
        _receipt: &mut Receipt,
    ) -> Result<Value, Failure> {
        Err(Failure::refused("actor_unmapped"))
    }

    #[cfg(unix)]
    async fn perform_remote(
        &self,
        token: &NamespaceToken,
        registry: &VerbRegistry,
        verb: &str,
        params: &Value,
        receipt: &mut Receipt,
    ) -> Result<Value, Failure> {
        let repo = std::path::PathBuf::from(&receipt.repo);
        let repo_key = receipt.repo.clone();
        let target = self.remote_repository(&repo).inspect_err(|failure| {
            if failure.reason == "repository_unmapped" {
                receipt.result = repository_refusal(&repo_key);
            }
        })?;
        if target.slug.is_empty() {
            receipt.credential = json!({"source":"none"});
            if verb != "git.push" && verb != "git.fetch" {
                return Err(Failure::refused("remote_scheme"));
            }
        }
        if verb == "git.push" {
            let (version, supported) = local_git::push_marker_support(
                self.runtime().config().git_write.git_program(),
                &repo,
            )
            .await?;
            if !supported {
                receipt.result = json!({"toolchain":{"git_version":version,"git_program":self.runtime().config().git_write.git_program(),"missing_capability":"reflog write"}});
                return Err(Failure::refused("unsupported_toolchain"));
            }
            let expected = required(params, "expected_local")?.to_ascii_lowercase();
            if local_git::branch_head(
                self.runtime().config().git_write.git_program(),
                &repo,
                required(params, "branch")?,
            )
            .await?
                != expected
            {
                return Err(Failure::refused("expected_local_mismatch"));
            }
        }
        if target.slug.is_empty() {
            if verb == "git.fetch" {
                return self.fetch_exact(None, &target, params, receipt).await;
            }
            return self.push_exact(None, &target, params, receipt).await;
        }
        let config = &self.runtime().config().git_write;
        let (identity, secret) = match credentials::resolve_remote(config, &receipt.actor).await {
            Ok(resolved) => resolved,
            Err(_) => {
                receipt.result = credentials::actor_refusal(config, &receipt.actor);
                return Err(Failure::refused("actor_unmapped"));
            }
        };
        receipt.credential = json!({"source":"actor", "ref":identity.credential_ref, "platform_identity":identity.platform_identity});
        receipts::persist(self.runtime(), receipt).await?;
        let secret = secret.value();
        if verb == "git.fetch" {
            return self
                .fetch_exact(Some(secret), &target, params, receipt)
                .await;
        }
        if verb == "git.push" {
            return self
                .push_exact(Some(secret), &target, params, receipt)
                .await;
        }
        // gh's GitHub endpoint must name the same repository as configured Git.
        if target.remote.trim_end_matches(".git") != format!("https://github.com/{}", target.slug) {
            return Err(Failure::refused("repository_identity"));
        }
        let account = match identity.identity_proof {
            GitIdentityProof::User => self
                .api(secret, "GET", "user".into(), None)
                .await
                .map_err(|error| error.at_pr_step(verb, RefusalStep::IdentityRead))?,
            GitIdentityProof::Installation => self
                .remote_transport()
                .viewer_reported(secret)
                .await
                .map_err(|error| {
                    Failure::from(error).at_pr_step(verb, RefusalStep::IdentityRead)
                })?,
        };
        let login = observed_string(&account, "/login")?;
        if !login.eq_ignore_ascii_case(&identity.platform_identity) {
            return Err(Failure::refused("platform_identity_mismatch"));
        }
        let remote = self
            .api(secret, "GET", format!("repos/{}", target.slug), None)
            .await
            .map_err(|error| error.at_pr_step(verb, RefusalStep::RepositoryRead))?;
        if observed_string(&remote, "/full_name")? != target.slug
            || observed_string(&remote, "/visibility")? != target.visibility
        {
            return Err(Failure::refused("repository_identity_mismatch"));
        }
        if verb == "git.issue_open" {
            return self
                .open_issue(secret, &target, login, params, receipt)
                .await;
        }
        if matches!(verb, "git.issue_comment" | "git.issue_close") {
            let caller = issue_write::Caller {
                secret,
                target: &target,
                login,
            };
            return self
                .change_issue(token, registry, verb, params, receipt, caller)
                .await;
        }
        if verb == "git.pr_open" {
            return self.open_pr(secret, &target, params, receipt).await;
        }
        let n = number(params)?;
        let pr = self
            .api(
                secret,
                "GET",
                endpoint(&target.slug, &format!("pulls/{n}")),
                None,
            )
            .await
            .map_err(|error| error.at_pr_step(verb, RefusalStep::PullRequestRead))?;
        let expected = observed_sha(&pr, "/head/sha")?;
        if verb == "git.pr_comment"
            && (pr["number"].as_u64() != Some(n)
                || !matches!(
                    (pr["state"].as_str(), pr["merged"].as_bool()),
                    (Some("open"), Some(false)) | (Some("closed"), Some(_))
                ))
        {
            return Err(Failure::refused("remote_response"));
        }
        if optional(params, "expected_head")?.map_or(verb != "git.pr_comment", |sha| {
            !sha.eq_ignore_ascii_case(&expected)
        }) {
            return Err(Failure::refused("expected_head_mismatch"));
        }
        // Editing and conversation comments remain available after closure.
        if !matches!(verb, "git.pr_edit" | "git.pr_comment")
            && (pr.get("merged").and_then(Value::as_bool) == Some(true)
                || pr.get("state").and_then(Value::as_str) != Some("open"))
        {
            return Err(Failure::refused("pull_request_closed"));
        }
        if observed_string(&pr, "/base/repo/full_name")? != target.slug {
            return Err(Failure::refused("repository_identity_mismatch"));
        }
        if matches!(
            verb,
            "git.pr_edit"
                | "git.pr_close"
                | "git.pr_ready"
                | "git.pr_update_branch"
                | "git.pr_comment"
                | "git.check_rerun"
                | "git.check_cancel"
        ) {
            let opened = pr_edit::Opened {
                secret,
                target: &target,
                pr: &pr,
                head: &expected,
                login,
                credential_ref: &identity.credential_ref,
            };
            if matches!(verb, "git.check_rerun" | "git.check_cancel") {
                return self
                    .request_check(token, registry, verb, receipt, opened)
                    .await;
            }
            return self
                .change_pr(token, registry, verb, params, receipt, opened)
                .await;
        }
        let author = observed_string(&pr, "/user/login")?;
        let fork = observed_string(&pr, "/head/repo/full_name")? != target.slug;
        if fork && (verb == "git.pr_merge" || params["verdict"] == "approve") {
            receipt.fork_policy = checked_policy(registry, token, &format!("{verb}.fork"))
                .await
                .unwrap_or_else(
                    |_| json!({"decision":"deny", "source":"policy_unavailable", "id":null}),
                );
            receipts::persist(self.runtime(), receipt).await?;
            if receipt.fork_policy["decision"] != "allow" {
                return Err(Failure::refused("fork_policy_denied"));
            }
        }
        let last_pusher = if verb == "git.pr_merge" || params["verdict"] == "approve" {
            self.last_pusher(receipt, &pr, &expected).await?
        } else {
            Value::Null
        };
        receipt.result = json!({"number":n, "head_sha":expected, "last_pusher":last_pusher});
        if verb == "git.pr_review" {
            if params["verdict"] == "approve" {
                if last_pusher["platform_identity"]
                    .as_str()
                    .is_some_and(|pusher| login.eq_ignore_ascii_case(pusher))
                {
                    return Err(Failure::refused("last_pusher"));
                }
                // A different runtime actor on the same platform account is not a reviewer.
                if login.eq_ignore_ascii_case(author) {
                    return Err(Failure::refused("self_approval"));
                }
                if self
                    .opened_by_actor_or_reference(
                        receipt,
                        n,
                        &identity.credential_ref,
                        &target.slug,
                    )
                    .await?
                {
                    return Err(Failure::refused("self_approval"));
                }
            }
            let verdict = match required(params, "verdict")? {
                "approve" => "APPROVE",
                "request_changes" => "REQUEST_CHANGES",
                _ => "COMMENT",
            };
            receipt.result["reviewer"] = json!(login);
            receipts::persist(self.runtime(), receipt).await?;
            let reply = self
                .api(
                    secret,
                    "POST",
                    endpoint(&target.slug, &format!("pulls/{n}/reviews")),
                    Some(
                        json!({"event":verdict, "body":text(params,"body")?, "commit_id":expected}),
                    ),
                )
                .await
                .map_err(|error| error.at_step(RefusalStep::ReviewSubmit))?;
            let sha = observed_sha(&reply, "/commit_id").map_err(after_effect)?;
            let state = observed_string(&reply, "/state")
                .map_err(after_effect)?
                .to_ascii_lowercase();
            let id = reply
                .get("id")
                .and_then(Value::as_u64)
                .ok_or_else(|| Failure::unknown("remote_response"))?;
            if sha != expected
                || state
                    != match verdict {
                        "APPROVE" => "approved",
                        "REQUEST_CHANGES" => "changes_requested",
                        _ => "commented",
                    }
            {
                return Err(Failure::unknown("remote_response"));
            }
            let result =
                json!({"review_id":id, "head_sha":sha, "state":state, "last_pusher":last_pusher});
            receipt.result = result.clone();
            return Ok(result);
        }
        // Repository merge dispatch refusals (ADR-182 Amendment 7), named on
        // the receipt and decided before any platform write.
        if target.refuses_merge_by("opener") {
            let evidence = if login.eq_ignore_ascii_case(author) {
                Some("platform_login")
            } else if self
                .opened_by_actor_or_reference(receipt, n, &identity.credential_ref, &target.slug)
                .await?
            {
                Some("pr_open_receipt")
            } else {
                None
            };
            if let Some(evidence) = evidence {
                receipt.result["merge_refusal"] = json!({"name":"merge_by_opener",
                    "source":"git_write.repositories.merge_refusals", "evidence":evidence});
                return Err(Failure::refused("merge_by_opener"));
            }
        }
        if target.refuses_merge_by("last_pusher")
            && last_pusher["platform_identity"]
                .as_str()
                .is_some_and(|pusher| login.eq_ignore_ascii_case(pusher))
        {
            receipt.result["merge_refusal"] = json!({"name":"merge_by_last_pusher",
                "source":"git_write.repositories.merge_refusals", "evidence":"git.push.receipt"});
            return Err(Failure::refused("merge_by_last_pusher"));
        }
        let review = self
            .remote_transport()
            .review_decision_reported(secret, &target.slug, n)
            .await
            .map_err(|error| Failure::from(error).at_step(RefusalStep::ReviewDecisionRead))?;
        receipt.result["review_decision"] = json!({
            "source":"github.pullRequest.reviewDecision",
            "value":review.get("reviewDecision"),
            "head_sha":review.get("headRefOid"),
        });
        if observed_sha(&review, "/headRefOid")? != expected {
            return Err(Failure::refused("expected_head_mismatch"));
        }
        if review.get("reviewDecision").and_then(Value::as_str) != Some("APPROVED") {
            return Err(Failure::refused("review_decision"));
        }
        self.require_review(secret, &target.slug, n, &expected, author, &last_pusher)
            .await?;
        receipt.result["merged_head_sha"] = json!(expected);
        receipt.result["slug"] = json!(target.slug);
        receipt.result["remote"] = json!(target.remote);
        receipts::persist(self.runtime(), receipt).await?;
        let merged = self.api(secret, "PUT", endpoint(&target.slug, &format!("pulls/{n}/merge")), Some(json!({"merge_method":params["method"], "commit_title":params["subject"], "commit_message":params["body"], "sha":expected}))).await.map_err(|error| error.at_step(RefusalStep::Merge))?;
        match merged.get("merged").and_then(Value::as_bool) {
            Some(true) => {}
            Some(false) => return Err(Failure::refused("merge_refused")),
            None => return Err(Failure::unknown("remote_response")),
        }
        let sha = observed_sha(&merged, "/sha").map_err(after_effect)?;
        receipt.result["merged_sha"] = json!(sha);
        Ok(receipt.result.clone())
    }

    async fn push_exact(
        &self,
        secret: Option<&str>,
        target: &GitWriteRepositoryConfig,
        params: &Value,
        receipt: &mut Receipt,
    ) -> Result<Value, Failure> {
        let branch = required(params, "branch")?;
        let expected = required(params, "expected_local")?.to_ascii_lowercase();
        let old = params["expected_remote"]
            .as_str()
            .map(str::to_ascii_lowercase);
        if old.as_deref() == Some(expected.as_str()) {
            return Err(Failure::refused("already_at_target"));
        }
        let observed = self
            .remote_transport()
            .remote_ref(secret, &target.remote, branch)
            .await?;
        if observed != old {
            return Err(Failure::refused("expected_remote_mismatch"));
        }
        if let Some(old) = &old {
            if !local_git::is_ancestor(
                self.runtime().config().git_write.git_program(),
                Path::new(&receipt.repo),
                old,
                &expected,
            )
            .await?
            {
                return Err(Failure::refused("non_fast_forward"));
            }
        }
        let result = json!({"ref":format!("refs/heads/{branch}"), "sha":expected, "remote":target.remote, "refspec":format!("{expected}:refs/heads/{branch}")});
        receipt.result = result.clone();
        receipts::persist(self.runtime(), receipt).await?;
        let pushed = self
            .remote_transport()
            .push_reported(
                secret,
                PushRequest {
                    repo: receipt.repo.clone().into(),
                    remote: target.remote.clone(),
                    branch: branch.into(),
                    expected_local: expected.clone(),
                    expected_remote: old,
                },
            )
            .await;
        match pushed {
            Ok(()) => {}
            Err(PushFailure::Refused(refusal)) => return Err(push_refusal(receipt, refusal)),
            Err(PushFailure::Remote(error)) => return Err(error.into()),
        }
        let observed = self
            .remote_transport()
            .remote_ref(secret, &target.remote, branch)
            .await
            .map_err(|_| Failure::unknown("remote_readback_unavailable"))?;
        if observed.as_deref() != Some(&expected) {
            return Err(Failure::unknown("remote_readback_mismatch"));
        }
        // A marker records an acknowledged effect, never an intention to push.
        local_git::record_push_marker(
            self.runtime().config().git_write.git_program(),
            Path::new(&receipt.repo),
            branch,
            &expected,
            &receipt.id,
        )
        .await
        .map_err(|_| Failure::unknown("marker_unavailable"))?;
        Ok(result)
    }

    /// Fetch into the clone's object store, then move the destination from the value read before
    /// the transfer and only from it.
    async fn fetch_exact(
        &self,
        secret: Option<&str>,
        target: &GitWriteRepositoryConfig,
        params: &Value,
        receipt: &mut Receipt,
    ) -> Result<Value, Failure> {
        let (source, destination) = local_git::fetch_refs(required(params, "ref")?)
            .ok_or_else(|| Failure::invalid("ref must be a branch name or pull/<N>"))?;
        let expected = params
            .get("expected_remote")
            .and_then(Value::as_str)
            .map(str::to_ascii_lowercase);
        let config = &self.runtime().config().git_write;
        let program = config.git_program();
        let repo = std::path::PathBuf::from(&receipt.repo);
        let previous = local_git::exact_ref(program, &repo, &destination).await?;
        let haves = local_git::fetch_haves(program, &repo).await?;
        receipt.result = json!({"ref":destination, "source":source, "remote":target.remote,
            "previous_sha":previous});
        receipts::persist(self.runtime(), receipt).await?;
        let fetched = self
            .remote_transport()
            .fetch_reported(
                secret,
                FetchRequest {
                    repo: repo.clone(),
                    remote: target.remote.clone(),
                    source,
                    haves,
                    expected: expected.clone(),
                },
            )
            .await
            .map_err(|failure| fetch_failure(receipt, failure))?;
        let sha = match fetched {
            Fetched::Commit(sha) => sha,
            Fetched::Mismatch(sha) => {
                receipt.result["sha"] = json!(sha);
                return Err(Failure::refused("expected_remote_mismatch"));
            }
            Fetched::Absent => return Err(Failure::refused("remote_ref_absent")),
            Fetched::ObjectsRefused => return Err(Failure::refused("objects_refused")),
        };
        receipt.result["sha"] = json!(sha);
        if expected.as_deref().is_some_and(|expected| expected != sha) {
            return Err(Failure::refused("expected_remote_mismatch"));
        }
        let result = json!({"ref":destination, "sha":sha, "previous_sha":previous,
            "remote":target.remote});
        if previous.as_deref() == Some(sha.as_str()) {
            return Ok(result);
        }
        receipts::persist(self.runtime(), receipt).await?;
        match local_git::update_fetched_ref(
            program,
            &repo,
            &destination,
            &sha,
            previous.as_deref(),
            &receipt.id,
        )
        .await?
        {
            local_git::FetchedRefUpdate::Moved => Ok(result),
            local_git::FetchedRefUpdate::RefMoved => Err(Failure::refused("ref_moved")),
            local_git::FetchedRefUpdate::RefLocked => Err(Failure::refused("ref_locked")),
            // Git gave no answer: the destination itself says whether the move happened.
            local_git::FetchedRefUpdate::Unknown => {
                match local_git::exact_ref(program, &repo, &destination).await {
                    Ok(Some(now)) if now == sha => Ok(result),
                    Ok(_) => Err(Failure::refused("ref_update_failed")),
                    Err(_) => Err(Failure::unknown("ref_update_unknown")),
                }
            }
        }
    }

    async fn open_pr(
        &self,
        secret: &str,
        target: &GitWriteRepositoryConfig,
        params: &Value,
        receipt: &mut Receipt,
    ) -> Result<Value, Failure> {
        let head = required(params, "head")?;
        let expected = required(params, "expected_head")?.to_ascii_lowercase();
        let branch = self
            .api(
                secret,
                "GET",
                endpoint(&target.slug, &format!("git/ref/heads/{}", segment(head))),
                None,
            )
            .await
            .map_err(|error| error.at_step(RefusalStep::HeadRefRead))?;
        if observed_sha(&branch, "/object/sha")? != expected {
            return Err(Failure::refused("expected_head_mismatch"));
        }
        receipt.result = json!({"slug":target.slug,"head_sha":expected});
        self.admit_publication(target, params, receipt, "open_pr")
            .await?;
        let draft = params.get("draft").and_then(Value::as_bool) == Some(true);
        let mut request = json!({"head":head,"base":params["base"],"title":params["title"],"body":params["body"]});
        // Without draft, or with draft false, the request is the one sent before draft existed.
        if draft {
            request["draft"] = json!(true);
        }
        let reply = self
            .api(
                secret,
                "POST",
                endpoint(&target.slug, "pulls"),
                Some(request),
            )
            .await
            .map_err(|error| error.at_step(RefusalStep::Create))?;
        let sha = observed_sha(&reply, "/head/sha").map_err(after_effect)?;
        let n = reply
            .get("number")
            .and_then(Value::as_u64)
            .ok_or_else(|| Failure::unknown("remote_response"))?;
        let url = observed_string(&reply, "/html_url").map_err(after_effect)?;
        if url != format!("https://github.com/{}/pull/{n}", target.slug) {
            return Err(Failure::unknown("remote_response"));
        }
        // The platform reports a pull request opened ready with draft false or without the field.
        let reported_draft = reply.get("draft").and_then(Value::as_bool) == Some(true);
        let result = json!({"number":n,"url":url,"head_sha":sha,"draft":reported_draft});
        receipt.result = result.clone();
        if reported_draft != draft {
            // A pull request exists, in a state the caller did not ask for.
            return Err(Failure::unknown("remote_response"));
        }
        if sha != expected {
            return Err(Failure::unknown("opened_head_mismatch"));
        }
        Ok(result)
    }

    async fn opened_by_actor_or_reference(
        &self,
        receipt: &Receipt,
        number: u64,
        reference: &str,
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
                sql: sql!("pr_open_receipts_by_number_select").into(),
                params: vec![
                    SqlValue::Text(receipt.namespace.clone()),
                    SqlValue::Text(receipt.repo.clone()),
                    SqlValue::Integer(
                        i64::try_from(number).map_err(|_| Failure::invalid("number too large"))?,
                    ),
                    // Comments and workflow requests need a committed open on the current target.
                    // Keep the broader evidence used to refuse a review or merge.
                    SqlValue::Text(
                        if matches!(
                            receipt.verb.as_str(),
                            "git.pr_comment" | "git.check_rerun" | "git.check_cancel"
                        ) {
                            format!("https://github.com/{slug}/pull/{number}")
                        } else {
                            String::new()
                        },
                    ),
                ],
                label: Some("git_pr_opener".into()),
            })
            .await
            .map_err(RuntimeError::from)?;
        if rows.len() > 1000 {
            return Err(Failure::refused("opener_evidence_limit"));
        }
        for row in rows {
            if matches!(row.get("actor"),Some(SqlValue::Text(actor)) if actor==&receipt.actor) {
                return Ok(true);
            }
            let credential = match row.get("credential") {
                Some(SqlValue::Text(value)) => serde_json::from_str::<Value>(value)
                    .map_err(|_| Failure::refused("opener_evidence_invalid"))?,
                Some(SqlValue::Json(value)) => value.clone(),
                _ => Value::Null,
            };
            if credential.get("ref").and_then(Value::as_str) == Some(reference) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Cross-actor evidence is intentionally restricted to this namespace and
    /// the PR's exact head repository/ref/SHA, including fork heads.
    async fn last_pusher(
        &self,
        receipt: &Receipt,
        pr: &Value,
        expected: &str,
    ) -> Result<Value, Failure> {
        let slug = observed_string(pr, "/head/repo/full_name")?;
        let branch = observed_string(pr, "/head/ref")?;
        let remote = format!("https://github.com/{slug}").to_ascii_lowercase();
        let mut reader = self
            .runtime()
            .sql()
            .reader()
            .await
            .map_err(RuntimeError::from)?;
        let rows = reader
            .query_all(SqlStatement {
                sql: sql!("push_receipts_by_head_select").into(),
                params: vec![
                    SqlValue::Text(receipt.namespace.clone()),
                    SqlValue::Text(expected.into()),
                    SqlValue::Text(format!("refs/heads/{branch}")),
                    SqlValue::Text(remote.clone()),
                    SqlValue::Text(format!("{remote}.git")),
                ],
                label: Some("git_last_pusher".into()),
            })
            .await
            .map_err(RuntimeError::from)?;
        // No SQL reader is held across local Git process execution.
        drop(reader);
        for row in rows.iter().take(1000) {
            let column = |key| match row.get(key) {
                Some(SqlValue::Text(value)) => Ok(value.as_str()),
                _ => Err(Failure::refused("push_evidence_invalid")),
            };
            let id = column("id")?;
            if column("disposition")? != "committed"
                && !local_git::operation_recorded(
                    self.runtime().config().git_write.git_program(),
                    Path::new(column("repo")?),
                    branch,
                    expected,
                    id,
                )
                .await
                .unwrap_or(false)
            {
                // A durable intent or a lost transport ACK is not push evidence.
                continue;
            }
            let credential = match row.get("credential") {
                Some(SqlValue::Text(value)) => serde_json::from_str::<Value>(value)
                    .map_err(|_| Failure::refused("push_evidence_invalid"))?,
                Some(SqlValue::Json(value)) => value.clone(),
                _ => return Err(Failure::refused("push_evidence_invalid")),
            };
            let login = credential
                .get("platform_identity")
                .and_then(Value::as_str)
                .filter(|login| !login.is_empty())
                .ok_or_else(|| Failure::refused("push_evidence_invalid"))?;
            return Ok(json!({"state":"known","source":"git.push.receipt",
                "platform_identity":login,"push_receipt_id":id}));
        }
        if rows.len() > 1000 {
            return Err(Failure::refused("push_evidence_limit"));
        }
        Ok(json!({"state":"unknown","reason":"no_push_receipt"}))
    }

    async fn require_review(
        &self,
        secret: &str,
        slug: &str,
        number: u64,
        expected: &str,
        author: &str,
        last_pusher: &Value,
    ) -> Result<(), Failure> {
        let mut latest = BTreeMap::<String, (String, String)>::new();
        for page in 1..=10 {
            let rows = self
                .api(
                    secret,
                    "GET",
                    endpoint(
                        slug,
                        &format!("pulls/{number}/reviews?per_page=100&page={page}"),
                    ),
                    None,
                )
                .await
                .map_err(|error| error.at_step(RefusalStep::ReviewListRead))?;
            let rows = rows
                .as_array()
                .ok_or_else(|| Failure::refused("remote_response"))?;
            for review in rows {
                let login = observed_string(review, "/user/login")?.to_ascii_lowercase();
                let state = observed_string(review, "/state")?.to_string();
                // Comment-only reviews do not dismiss a prior approval.
                if state != "COMMENTED" && state != "PENDING" {
                    latest.insert(login, (state, observed_sha(review, "/commit_id")?));
                }
            }
            if rows.len() < 100 {
                let approved: Vec<_> = latest
                    .iter()
                    .filter(|(login, (state, sha))| {
                        !login.eq_ignore_ascii_case(author)
                            && state == "APPROVED"
                            && sha == expected
                    })
                    .collect();
                if approved.iter().any(|(login, _)| {
                    !last_pusher["platform_identity"]
                        .as_str()
                        .is_some_and(|pusher| login.eq_ignore_ascii_case(pusher))
                }) {
                    return Ok(());
                }
                if !approved.is_empty() {
                    return Err(Failure::refused("last_pusher"));
                }
                return Err(Failure::refused("missing_review"));
            }
        }
        Err(Failure::refused("review_evidence_limit"))
    }

    #[cfg(unix)]
    pub(crate) async fn reconcile_remote(
        &self,
        repo: &Path,
        prior: &mut Receipt,
    ) -> Result<(), Failure> {
        if prior.disposition != Disposition::Unknown {
            return Ok(());
        }
        let repo_key = prior.repo.clone();
        let target = self.remote_repository(repo).inspect_err(|failure| {
            if failure.reason == "repository_unmapped" {
                prior.result = repository_refusal(&repo_key);
            }
        })?;
        let config = &self.runtime().config().git_write;
        let secret = if target.slug.is_empty() {
            if prior.verb != "git.push" {
                return Err(Failure::refused("remote_scheme"));
            }
            None
        } else {
            match credentials::resolve_remote(config, &prior.actor).await {
                Ok(resolved) => Some(resolved.1),
                Err(_) => {
                    prior.result = credentials::actor_refusal(config, &prior.actor);
                    return Err(Failure::refused("actor_unmapped"));
                }
            }
        };
        let committed = match prior.verb.as_str() {
            "git.push" => {
                let branch = required(&prior.inputs, "branch")?;
                let sha = required(&prior.inputs, "expected_local")?.to_ascii_lowercase();
                if prior.result.get("remote").and_then(Value::as_str) != Some(&target.remote) {
                    return Ok(());
                }
                local_git::operation_recorded(
                    self.runtime().config().git_write.git_program(),
                    repo,
                    branch,
                    &sha,
                    &prior.id,
                )
                .await
                .unwrap_or(false)
                    && self
                        .remote_transport()
                        .remote_ref(
                            secret.as_ref().map(|secret| secret.value()),
                            &target.remote,
                            branch,
                        )
                        .await
                        .ok()
                        .flatten()
                        .as_deref()
                        == Some(sha.as_str())
            }
            "git.pr_merge" => {
                if prior.result.get("slug").and_then(Value::as_str) != Some(&target.slug)
                    || prior.result.get("remote").and_then(Value::as_str) != Some(&target.remote)
                {
                    return Ok(());
                }
                let n = number(&prior.inputs)?;
                let pr = self
                    .api(
                        secret
                            .as_ref()
                            .ok_or_else(|| Failure::refused("remote_scheme"))?
                            .value(),
                        "GET",
                        endpoint(&target.slug, &format!("pulls/{n}")),
                        None,
                    )
                    .await?;
                if pr.get("merged").and_then(Value::as_bool) == Some(true)
                    && observed_sha(&pr, "/head/sha")?
                        == required(&prior.inputs, "expected_head")?.to_ascii_lowercase()
                {
                    prior.result["number"] = json!(n);
                    prior.result["merged_head_sha"] = pr["head"]["sha"].clone();
                    prior.result["merged_sha"] = json!(observed_sha(&pr, "/merge_commit_sha")?);
                    true
                } else {
                    false
                }
            }
            _ => false,
        };
        if committed {
            prior.disposition = Disposition::Committed;
            prior.finished_at = Some(khive_storage::now_micros());
            prior.reason = None;
            receipts::persist(self.runtime(), prior).await?;
        }
        Ok(())
    }

    #[cfg(not(unix))]
    pub(crate) async fn reconcile_remote(
        &self,
        _repo: &Path,
        _prior: &mut Receipt,
    ) -> Result<(), Failure> {
        Err(Failure::refused("actor_unmapped"))
    }
}

/// The policy gate, authenticated repository and credential for one remote read.
/// Keep the credential in its non-printable wrapper until the request is made.
#[cfg(unix)]
struct ReadTarget {
    repo: String,
    index: usize,
    slug: String,
    secret: credentials::Secret,
}

#[cfg(unix)]
impl ReadTarget {
    fn reply(&self, mut result: Value) -> Value {
        result["repo"] = json!(self.repo);
        result["gate"] =
            json!({"decision":"allow", "source":"git_write.allowed", "id": self.index});
        result["slug"] = json!(self.slug);
        result
    }
}

#[cfg(unix)]
impl GitPack {
    async fn read_target(
        &self,
        token: &NamespaceToken,
        registry: &VerbRegistry,
        verb: &'static str,
        repo: &str,
    ) -> Result<ReadTarget, RuntimeError> {
        use pr_state::refuse;
        let (canonical, index) = self.read_gate(token, registry, verb, repo).await?;
        let target = self.remote_repository(&canonical).map_err(refuse)?;
        if target.slug.is_empty() {
            return Err(refuse(Failure::refused("remote_scheme")));
        }
        if target.remote.trim_end_matches(".git") != format!("https://github.com/{}", target.slug) {
            return Err(refuse(Failure::refused("repository_identity")));
        }
        // Fail before a credential lookup or an API request when storage is unavailable.
        if matches!(verb, "git.check_log" | "git.job_log") {
            self.runtime().require_blob_store()?;
        }
        let config = &self.runtime().config().git_write;
        let (_, secret) = credentials::resolve_remote(config, &token.actor().label())
            .await
            .map_err(|_| refuse(Failure::refused("actor_unmapped")))?;
        self.same_repository(secret.value(), &target.slug, &target.visibility)
            .await
            .map_err(refuse)?;
        Ok(ReadTarget {
            repo: canonical.display().to_string(),
            index,
            slug: target.slug,
            secret,
        })
    }
}

#[path = "pr_state.rs"]
mod pr_state;
pub(crate) use pr_state::hidden;

#[path = "issue.rs"]
mod issue;

#[path = "listing.rs"]
mod listing;

#[path = "issue_open.rs"]
mod issue_open;
#[path = "issue_write.rs"]
mod issue_write;
#[path = "pr_edit.rs"]
mod pr_edit;
#[path = "pr_update_branch.rs"]
pub(crate) mod pr_update_branch;

#[path = "check_log.rs"]
mod check_log;

#[cfg(unix)]
#[path = "check_request.rs"]
mod check_request;

#[cfg(unix)]
#[path = "actions.rs"]
mod actions;

#[path = "check_runs.rs"]
mod check_runs;

#[path = "inline_diff.rs"]
pub(crate) mod inline_diff;

#[path = "branch_delete.rs"]
pub(crate) mod branch_delete;
