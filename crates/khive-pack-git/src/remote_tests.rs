// The remote-head and platform-account mutation controls are declared in the
// implementation plan before execution. Native Git refs and SQL receipt reads
// are independent of the recording platform's request ledger.

use crate::receipts::{self, Disposition, Receipt};
use crate::remote_handlers::pr_update_branch::clock;
use crate::remote_transport::{
    ApiFailure, ApiRefusal, ApiRequest, Download, FetchRequest, Fetched, PushFailure, PushRefusal,
    PushRequest, RemoteError, RemoteTransport,
};
use crate::GitPack;
use async_trait::async_trait;
use khive_pack_kg::KgPack;
use khive_pack_tool::ToolPack;
use khive_runtime::engine_config::{
    GitIdentityProof, GitWriteActorConfig, GitWriteEntryConfig, GitWriteRepositoryConfig,
    GitWriteSectionConfig,
};
use khive_runtime::{
    KhiveRuntime, RequestIdentity, RuntimeConfig, RuntimeError, VerbRegistry, VerbRegistryBuilder,
};
use khive_storage::types::{SqlStatement, SqlValue};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

const SLUG: &str = "fixture/project";
const REMOTE: &str = "https://github.com/fixture/project.git";
const SECRET: &str = "synthetic-author-secret";
const INSTALLATION_SECRET: &str = "synthetic-installation-secret";
/// Actors that present the app installation credential: the actor suffix, the configured
/// platform identity and the identity proof.
const APP_ACTORS: [(&str, &str, GitIdentityProof); 3] = [
    ("app", "fleet-app[bot]", GitIdentityProof::Installation),
    ("app-as-user", "fleet-app[bot]", GitIdentityProof::User),
    (
        "app-other",
        "another-app[bot]",
        GitIdentityProof::Installation,
    ),
];
fn git(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "Fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
        .env("GIT_COMMITTER_NAME", "Fixture")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid")
        .args(["-c", "core.hooksPath=/dev/null", "-C"])
        .arg(repo)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "native Git {:?}: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().into()
}
fn remote_head(remote: &Path) -> Option<String> {
    let out = Command::new("git")
        .arg("--git-dir")
        .arg(remote)
        .args(["rev-parse", "--verify", "refs/heads/work"])
        .output()
        .unwrap();
    out.status
        .success()
        .then(|| String::from_utf8(out.stdout).unwrap().trim().into())
}
fn quote(p: &Path) -> String {
    format!("'{}'", p.display().to_string().replace('\'', "'\\''"))
}

struct Recording {
    bare: PathBuf,
    receipt_runtime: KhiveRuntime,
    state: Mutex<State>,
}
struct State {
    head: String,
    author: String,
    fork: bool,
    mismatch: Option<&'static str>,
    prs: BTreeMap<u64, Value>,
    issues: BTreeMap<u64, Value>,
    issue_comments: BTreeMap<u64, Vec<Value>>,
    reviews: Vec<Value>,
    calls: Vec<Value>,
    push_calls: usize,
    writes: usize,
    remote_race: Option<String>,
    /// A destination status row the push reports in place of running, as a platform's
    /// receiving end would write it.
    push_rejection: Option<String>,
    merge_race: Option<String>,
    lost_ack: bool,
    api_failure: bool,
    disable_policy_on_pr_read: bool,
    reported_failures: BTreeMap<(&'static str, String), ApiFailure>,
    rate_limited: Option<u64>,
    malformed_merge_reply: bool,
    patch_reply: Option<Value>,
    review_decision: Value,
    decision_head: Option<String>,
    check_runs: Vec<Value>,
    /// Branch reference replies the exact-name reference endpoint answers, by branch name.
    refs: BTreeMap<String, Value>,
    combined: Value,
    jobs: BTreeMap<u64, Value>,
    actions: BTreeMap<String, Vec<Value>>,
    control_status: Option<u16>,
    observation_error: Option<ApiFailure>,
    logs: BTreeMap<u64, Vec<u8>>,
    log_failure: Option<RemoteError>,
    open_pulls_reply: Option<Value>,
    pull_request_list_reply: Option<Value>,
    issue_list_reply: Option<Value>,
    issue_open_reply: Option<Value>,
    issue_open_error: Option<RemoteError>,
    /// A reply to an issue comment in place of the comment the platform stored.
    issue_comment_reply: Option<Value>,
    comment_status: u16,
    comment_sends: usize,
    move_on_comment: bool,
    /// A reply to an issue close in place of the issue the platform stored.
    issue_close_reply: Option<Value>,
    /// The draft state an open reports in place of the one asked for.
    open_draft_reply: Option<bool>,
    /// A reply to the ready mutation in place of the platform's own.
    graphql_reply: Option<Value>,
    /// The success status an accepted branch update answers with.
    update_status: u16,
    /// Which read of the pull request after an accepted update first shows the new head;
    /// `None` leaves the head where it was, as an update the platform accepted and never applied.
    update_move_on_read: Option<usize>,
    /// The parents the new head is given in place of the expected head and the reported base.
    update_parents: Option<Vec<String>>,
    /// The read of the new head's commit fails.
    update_commit_read_fails: bool,
    /// Reads left before the pending new head shows, and that head.
    pending_update: Option<(usize, String)>,
    /// Commits the platform answers a plain commit read with, by sha.
    commits: BTreeMap<String, Value>,
    /// How long each read of the pull request after an accepted update takes on the update's
    /// clock, in seconds and in order; a read past the list takes none.
    update_read_secs: Vec<u64>,
    /// When the update request arrived on that clock, and when each read after it started.
    update_sent_at: Option<std::time::Duration>,
    update_read_at: Vec<std::time::Duration>,
    /// A read after an accepted update never answers.
    update_read_hangs: bool,
    /// Check that each write's text intent is durable before the stand-in effects it.
    observe_publication: bool,
    /// How many writes that check ran on.
    observed_publications: usize,
}
/// Whether a query is the one the listing verbs send. The branch delete asks the same
/// resource for open pull requests filtered by head, which this must not answer.
fn is_listing_query(query: &str) -> bool {
    query.starts_with("state=") && query.contains("&sort=created&direction=desc&")
}

/// One page of a listing reply as the platform pages it: `per_page` rows starting after
/// `(page - 1) * per_page`. A reply that is not an array is returned as it stands.
fn listing_page(reply: Option<Value>, query: &str) -> Value {
    let field = |name: &str| {
        query
            .split('&')
            .find_map(|pair| pair.strip_prefix(name))
            .and_then(|value| value.parse::<usize>().ok())
    };
    match reply {
        Some(Value::Array(rows)) => {
            let per_page = field("per_page=").unwrap_or(30);
            let page = field("page=").unwrap_or(1).max(1);
            json!(rows
                .into_iter()
                .skip((page - 1) * per_page)
                .take(per_page)
                .collect::<Vec<_>>())
        }
        Some(other) => other,
        None => json!([]),
    }
}

impl Recording {
    fn login(token: &str) -> &str {
        if token.contains("installation") {
            "fleet-app[bot]"
        } else if token.contains("third") {
            "third"
        } else if token.contains("reviewer") {
            "reviewer"
        } else {
            "author"
        }
    }
    fn pr(&self, n: u64) -> Value {
        self.state.lock().unwrap().prs[&n].clone()
    }
    /// Whether this is a read after an accepted update that never answers. It is recorded as
    /// every call is, and the caller waits outside the state lock.
    fn read_hangs(&self, token: &str, request: &ApiRequest) -> bool {
        let mut s = self.state.lock().unwrap();
        let Some(sent) = s
            .update_sent_at
            .filter(|_| s.update_read_hangs && request.method == "GET")
        else {
            return false;
        };
        s.calls.push(json!({"method":request.method,"path":request.path,"body":request.body,"token_hash":blake3::hash(token.as_bytes()).to_hex().to_string()}));
        s.update_read_at.push(clock::now() - sent);
        true
    }
    fn writes(&self) -> usize {
        self.state.lock().unwrap().writes
    }
    fn take_reported_failure(&self, method: &'static str, path: &str) -> Option<ApiFailure> {
        self.state
            .lock()
            .unwrap()
            .reported_failures
            .remove(&(method, path.to_owned()))
    }
}
#[async_trait]
impl RemoteTransport for Recording {
    async fn review_decision(
        &self,
        token: &str,
        slug: &str,
        number: u64,
    ) -> Result<Value, RemoteError> {
        assert_eq!(slug, SLUG);
        let mut s = self.state.lock().unwrap();
        s.calls.push(json!({"op":"review_decision","number":number,
            "token_hash":blake3::hash(token.as_bytes()).to_hex().to_string()}));
        if s.api_failure {
            return Err(RemoteError::Unavailable);
        }
        // The separate field models a head moving between REST and GraphQL.
        let head = s
            .decision_head
            .as_ref()
            .map_or_else(|| s.prs[&number]["head"]["sha"].clone(), |head| json!(head));
        Ok(json!({"reviewDecision":s.review_decision,"headRefOid":head}))
    }
    async fn viewer(&self, token: &str) -> Result<Value, RemoteError> {
        let mut s = self.state.lock().unwrap();
        s.calls.push(json!({"op":"viewer",
            "token_hash":blake3::hash(token.as_bytes()).to_hex().to_string()}));
        if s.api_failure {
            return Err(RemoteError::Unavailable);
        }
        Ok(json!({"login":Self::login(token)}))
    }
    async fn viewer_reported(&self, token: &str) -> Result<Value, ApiFailure> {
        if let Some(failure) = self.take_reported_failure("GRAPHQL", "viewer") {
            return Err(failure);
        }
        self.viewer(token).await.map_err(ApiFailure::Remote)
    }
    async fn review_decision_reported(
        &self,
        token: &str,
        slug: &str,
        number: u64,
    ) -> Result<Value, ApiFailure> {
        if let Some(failure) = self.take_reported_failure(
            "GRAPHQL",
            &format!("repos/{slug}/pulls/{number}/review-decision"),
        ) {
            return Err(failure);
        }
        self.review_decision(token, slug, number)
            .await
            .map_err(ApiFailure::Remote)
    }
    async fn remote_ref(
        &self,
        token: Option<&str>,
        _remote: &str,
        _branch: &str,
    ) -> Result<Option<String>, RemoteError> {
        let mut s = self.state.lock().unwrap();
        s.calls.push(json!({"op":"remote_ref","token_hash":blake3::hash(token.expect("platform credential").as_bytes()).to_hex().to_string()}));
        if s.api_failure {
            return Err(RemoteError::Unavailable);
        }
        Ok(remote_head(&self.bare))
    }
    async fn push(&self, token: Option<&str>, request: PushRequest) -> Result<(), RemoteError> {
        self.push_reported(token, request)
            .await
            .map_err(RemoteError::from)
    }
    async fn push_reported(
        &self,
        token: Option<&str>,
        mut request: PushRequest,
    ) -> Result<(), PushFailure> {
        let (race, lost, rejected) = {
            let mut s = self.state.lock().unwrap();
            s.push_calls += 1;
            s.calls.push(json!({"op":"push","sha":request.expected_local,"expected_remote":request.expected_remote}));
            (s.remote_race.take(), s.lost_ack, s.push_rejection.take())
        };
        if let Some(sha) = race {
            git(&self.bare, &["update-ref", "refs/heads/work", &sha]);
        }
        // A status row as a platform's receiving end writes it, run through the same reading as
        // a native push's own rows.
        if let Some(row) = rejected {
            return Err(PushFailure::Refused(PushRefusal::RemoteRejected {
                status_line: crate::remote_transport::strip_status_line(&row, token),
            }));
        }
        request.remote = self.bare.display().to_string();
        crate::remote_transport::push_native_reported(Path::new("git"), token, request, true)
            .await?;
        self.state.lock().unwrap().writes += 1;
        if lost {
            Err(PushFailure::Remote(RemoteError::Unknown))
        } else {
            Ok(())
        }
    }
    async fn fetch(
        &self,
        token: Option<&str>,
        mut request: FetchRequest,
    ) -> Result<Fetched, RemoteError> {
        {
            let mut s = self.state.lock().unwrap();
            s.calls.push(json!({"op":"fetch","source":request.source,
                "token_hash":token.map(|token| blake3::hash(token.as_bytes()).to_hex().to_string())}));
            if s.api_failure {
                return Err(RemoteError::Unavailable);
            }
        }
        request.remote = self.bare.display().to_string();
        crate::remote_transport::fetch_native(Path::new("git"), None, request, true).await
    }
    async fn api(&self, token: &str, request: ApiRequest) -> Result<Value, RemoteError> {
        let observe = request.method != "GET" && {
            let mut s = self.state.lock().unwrap();
            if s.observe_publication {
                s.observed_publications += 1;
            }
            s.observe_publication
        };
        if observe {
            public_text_tests::check_intent(&self.receipt_runtime, &request).await;
        }
        if self.read_hangs(token, &request) {
            return std::future::pending().await;
        }
        let disable_policy = request.method == "GET"
            && request.path.starts_with(&format!("repos/{SLUG}/pulls/"))
            && std::mem::take(&mut self.state.lock().unwrap().disable_policy_on_pr_read);
        if disable_policy {
            pr_comment_tests::execute(
                &self.receipt_runtime,
                "ALTER TABLE tool_policy RENAME TO unavailable_policy",
            )
            .await;
        }
        if request.method == "POST" && request.path == format!("repos/{SLUG}/issues") {
            // Independent SQL read before the stand-in effects the write: the intent must
            // already be durable, not inferred later from the successful reply.
            let rows = receipts::list_owned(
                &self.receipt_runtime,
                "local",
                self.receipt_runtime
                    .config()
                    .git_write
                    .actors
                    .iter()
                    .find(|(_, row)| row.platform_identity == Self::login(token))
                    .expect("fixture actor")
                    .0,
                None,
                None,
                500,
                0,
            )
            .await
            .unwrap();
            assert!(rows
                .receipts
                .iter()
                .any(|receipt| receipt.verb == "git.issue_open"
                    && receipt.disposition == Disposition::Unknown
                    && receipt.result["intent"] == "open_issue"
                    && receipt.result["slug"] == SLUG
                    && request
                        .body
                        .as_ref()
                        .is_some_and(|body| receipt.inputs["title"] == body["title"]
                            && receipt.inputs["body"] == body["body"])));
        }
        let mut s = self.state.lock().unwrap();
        s.calls.push(json!({"method":request.method,"path":request.path,"body":request.body,"token_hash":blake3::hash(token.as_bytes()).to_hex().to_string()}));
        if s.api_failure {
            return Err(RemoteError::Unavailable);
        }
        if let Some(reset) = s.rate_limited {
            return Err(RemoteError::RateLimited { reset: Some(reset) });
        }
        let path = request.path.as_str();
        if let Some(replies) = s.actions.get_mut(path) {
            assert_eq!(request.method, "GET");
            assert!(request.body.is_none());
            return Ok(if replies.len() == 1 {
                replies[0].clone()
            } else {
                replies.pop().expect("frozen Actions response")
            });
        }
        if path == "user" {
            // The platform refuses an app installation credential here.
            if token.contains("installation") {
                return Err(RemoteError::Refused);
            }
            return Ok(json!({"login":Self::login(token)}));
        }
        if path == "graphql" && request.method == "POST" {
            // The platform finds the pull request by the node id the mutation names.
            let id = request
                .body
                .as_ref()
                .map(|body| body["variables"]["id"].clone())
                .unwrap_or(Value::Null);
            let n = s
                .prs
                .iter()
                .find(|(_, pr)| pr["node_id"] == id)
                .map(|(n, _)| *n)
                .ok_or(RemoteError::Refused)?;
            if let Some(sha) = s.merge_race.take() {
                s.prs.get_mut(&n).unwrap()["head"]["sha"] = json!(sha);
            }
            let pr = s.prs.get_mut(&n).unwrap();
            pr["draft"] = json!(false);
            let head = pr["head"]["sha"].clone();
            s.writes += 1;
            if s.lost_ack {
                return Err(RemoteError::Unknown);
            }
            return Ok(s.graphql_reply.take().unwrap_or_else(|| {
                json!({"data":{"markPullRequestReadyForReview":{"pullRequest":{
                    "number":n,"isDraft":false,"headRefOid":head}}}})
            }));
        }
        if path == format!("repos/{SLUG}") {
            let visibility = &self
                .receipt_runtime
                .config()
                .git_write
                .repositories
                .values()
                .next()
                .unwrap()
                .visibility;
            return Ok(
                json!({"full_name":if s.mismatch==Some("slug"){"wrong/repo"}else{SLUG},"visibility":if s.mismatch==Some("visibility"){if visibility == "private" {"public"} else {"private"}}else{visibility}}),
            );
        }
        if path == format!("repos/{SLUG}/issues") && request.method == "POST" {
            if let Some(error) = s.issue_open_error.take() {
                return Err(error);
            }
            let n = s.issues.len() as u64 + 1;
            let body = request.body.as_ref().unwrap();
            let issue = json!({"number":n, "html_url":format!("https://github.com/{SLUG}/issues/{n}"),
                "state":"open", "title":body["title"], "body":body["body"],
                "user":{"login":Self::login(token)}});
            s.issues.insert(n, issue.clone());
            s.writes += 1;
            if s.lost_ack {
                return Err(RemoteError::Unknown);
            }
            return Ok(s.issue_open_reply.take().unwrap_or(issue));
        }
        if let Some(query) = path.strip_prefix(&format!("repos/{SLUG}/issues?")) {
            if is_listing_query(query) {
                return Ok(listing_page(s.issue_list_reply.clone(), query));
            }
        }
        if let Some(rest) = path.strip_prefix(&format!("repos/{SLUG}/issues/")) {
            if request.method == "POST" {
                let number = rest
                    .strip_suffix("/comments")
                    .and_then(|number| number.parse::<u64>().ok())
                    .ok_or(RemoteError::Refused)?;
                if !s.issues.contains_key(&number) && !s.prs.contains_key(&number) {
                    return Err(RemoteError::Refused);
                }
                let id = 9000 + s.issue_comments.values().map(Vec::len).sum::<usize>() as u64 + 1;
                let page = if s.prs.contains_key(&number) {
                    "pull"
                } else {
                    "issues"
                };
                if s.move_on_comment {
                    s.prs.get_mut(&number).unwrap()["head"]["sha"] = json!("f".repeat(40));
                }
                let comment = json!({"id":id,
                    "issue_url":format!("https://api.github.com/repos/{SLUG}/issues/{number}"),
                    "html_url":format!("https://github.com/{SLUG}/{page}/{number}#issuecomment-{id}"),
                    "body":request.body.as_ref().unwrap()["body"],
                    "user":{"login":Self::login(token)},
                    "created_at":"2026-11-21T15:00:00Z", "updated_at":"2026-11-21T15:00:00Z"});
                s.issue_comments
                    .entry(number)
                    .or_default()
                    .push(comment.clone());
                s.writes += 1;
                if s.lost_ack {
                    return Err(RemoteError::Unknown);
                }
                return Ok(s.issue_comment_reply.take().unwrap_or(comment));
            }
            if request.method == "PATCH" {
                let number = rest.parse::<u64>().map_err(|_| RemoteError::Refused)?;
                let body = request.body.clone().unwrap_or(Value::Null);
                let issue = s.issues.get_mut(&number).ok_or(RemoteError::Refused)?;
                issue["state"] = body["state"].clone();
                issue["state_reason"] = body["state_reason"].clone();
                let issue = issue.clone();
                s.writes += 1;
                if s.lost_ack {
                    return Err(RemoteError::Unknown);
                }
                return Ok(s.issue_close_reply.take().unwrap_or(issue));
            }
            // The platform pages one hundred comments at a time.
            if let Some((number, page)) = rest.split_once("/comments?per_page=100&page=") {
                let number = number
                    .parse::<u64>()
                    .map_err(|_| RemoteError::InvalidResponse)?;
                let page = page
                    .parse::<usize>()
                    .ok()
                    .filter(|page| *page > 0)
                    .ok_or(RemoteError::InvalidResponse)?;
                if !s.issues.contains_key(&number) && !s.prs.contains_key(&number) {
                    return Err(RemoteError::Refused);
                }
                let comments: Vec<Value> = s
                    .issue_comments
                    .get(&number)
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .skip((page - 1) * 100)
                    .take(100)
                    .collect();
                return Ok(json!(comments));
            }
            let number = rest
                .parse::<u64>()
                .map_err(|_| RemoteError::InvalidResponse)?;
            if let Some(issue) = s.issues.get(&number) {
                return Ok(issue.clone());
            }
            if let Some(pr) = s.prs.get(&number) {
                let mut issue = pr.clone();
                issue["pull_request"] = json!({
                    "url":format!("https://api.github.com/repos/{SLUG}/pulls/{number}")
                });
                let fields = issue.as_object_mut().unwrap();
                fields.entry("labels").or_insert(json!([]));
                fields.entry("comments").or_insert(json!(0));
                fields
                    .entry("created_at")
                    .or_insert(json!("2026-11-21T15:00:00Z"));
                fields
                    .entry("updated_at")
                    .or_insert(json!("2026-11-21T15:00:00Z"));
                return Ok(issue);
            }
            return Err(RemoteError::Refused);
        }
        if let Some(branch) = path.strip_prefix(&format!("repos/{SLUG}/git/ref/heads/")) {
            // A test that sets branch references is answered from them alone, a branch it did
            // not set being one the platform does not hold; any other answers with the head.
            if !s.refs.is_empty() {
                return s.refs.get(branch).cloned().ok_or(RemoteError::Refused);
            }
        }
        if path.contains("/git/ref/heads/") {
            return Ok(json!({"object":{"sha":s.head}}));
        }
        if path == format!("repos/{SLUG}/pulls") && request.method == "POST" {
            let n = s.prs.len() as u64 + 1;
            let opened = request.body.clone().unwrap_or(Value::Null);
            let mut pr = json!({
                "number":n,
                "node_id":format!("PR_fixture_{n}"),
                "html_url":format!("https://github.com/{SLUG}/pull/{n}"),
                "state":"open",
                "merged":false,
                "title":opened["title"],
                "body":opened["body"],
                "labels":[],
                "comments":0,
                "created_at":"2026-11-21T15:00:00Z",
                "updated_at":"2026-11-21T15:00:00Z",
                "head":{"sha":s.head,"ref":"work","repo":{"full_name":if s.fork{"fork/project"}else{SLUG}}},
                "base":{"repo":{"full_name":SLUG}},
                "user":{"login":s.author}
            });
            if opened["draft"] == true {
                pr["draft"] = json!(true);
            }
            if let Some(draft) = s.open_draft_reply {
                pr["draft"] = json!(draft);
            }
            s.prs.insert(n, pr.clone());
            s.writes += 1;
            return Ok(pr);
        }
        if path.contains("/reviews?") {
            return Ok(json!(s.reviews));
        }
        if let Some(rest) = path.strip_prefix(&format!("repos/{SLUG}/commits/")) {
            if !rest.contains('/') {
                if s.update_commit_read_fails {
                    return Err(RemoteError::Unavailable);
                }
                return s.commits.get(rest).cloned().ok_or(RemoteError::Refused);
            }
            if rest.contains("/status?") {
                return Ok(s.combined.clone());
            }
            // The platform pages one hundred check runs at a time and repeats the full count.
            let page = rest
                .split_once("/check-runs?per_page=100&page=")
                .and_then(|(_, page)| page.parse::<usize>().ok())
                .filter(|page| *page > 0)
                .ok_or(RemoteError::InvalidResponse)?;
            let rows: Vec<Value> = s
                .check_runs
                .iter()
                .skip((page - 1) * 100)
                .take(100)
                .cloned()
                .collect();
            return Ok(json!({"total_count":s.check_runs.len(),"check_runs":rows}));
        }
        if let Some(id) = path.strip_prefix(&format!("repos/{SLUG}/check-runs/")) {
            let id = id
                .parse::<u64>()
                .map_err(|_| RemoteError::InvalidResponse)?;
            return s
                .check_runs
                .iter()
                .find(|run| run["id"] == id)
                .cloned()
                .ok_or(RemoteError::Refused);
        }
        if let Some(id) = path.strip_prefix(&format!("repos/{SLUG}/actions/jobs/")) {
            let id = id
                .parse::<u64>()
                .map_err(|_| RemoteError::InvalidResponse)?;
            return s.jobs.get(&id).cloned().ok_or(RemoteError::Refused);
        }
        if let Some(query) = path.strip_prefix(&format!("repos/{SLUG}/pulls?")) {
            if is_listing_query(query) {
                return Ok(listing_page(s.pull_request_list_reply.clone(), query));
            }
            if let Some(reply) = s.open_pulls_reply.clone() {
                return Ok(reply);
            }
            // The platform's `head` filter names the branch as `owner:branch`.
            let head = query
                .split('&')
                .find_map(|pair| pair.strip_prefix("head="))
                .ok_or(RemoteError::InvalidResponse)?;
            let open: Vec<Value> = s
                .prs
                .values()
                .filter(|pr| {
                    pr["state"] == "open"
                        && pr["head"]["ref"]
                            .as_str()
                            .is_some_and(|branch| format!("fixture:{branch}") == head)
                })
                .cloned()
                .collect();
            return Ok(json!(open));
        }
        let part = path
            .strip_prefix(&format!("repos/{SLUG}/pulls/"))
            .ok_or(RemoteError::InvalidResponse)?;
        let n = part
            .split('/')
            .next()
            .unwrap()
            .parse::<u64>()
            .map_err(|_| RemoteError::InvalidResponse)?;
        if part.ends_with("/reviews") && request.method == "POST" {
            let b = request.body.unwrap();
            let state = match b["event"].as_str().unwrap() {
                "APPROVE" => "APPROVED",
                "REQUEST_CHANGES" => "CHANGES_REQUESTED",
                _ => "COMMENTED",
            };
            let review = json!({"id":s.reviews.len()+1,"commit_id":b["commit_id"],"state":state,"user":{"login":Self::login(token)}});
            s.reviews.push(review.clone());
            s.writes += 1;
            return Ok(review);
        }
        if part.ends_with("/update-branch") && request.method == "PUT" {
            let body = request.body.unwrap();
            let pr = s.prs.get(&n).ok_or(RemoteError::Refused)?;
            // The platform refuses an expected head that is not the pull request's head.
            if pr["head"]["sha"] != body["expected_head_sha"] {
                return Err(RemoteError::Refused);
            }
            let expected = body["expected_head_sha"].as_str().unwrap().to_string();
            let base = pr["base"]["sha"].as_str().unwrap_or_default().to_string();
            let head = "e".repeat(40);
            let parents = s
                .update_parents
                .clone()
                .unwrap_or_else(|| vec![expected, base]);
            s.commits.insert(
                head.clone(),
                json!({"sha":head, "parents":parents.iter().map(|sha| json!({"sha":sha})).collect::<Vec<_>>()}),
            );
            s.pending_update = s.update_move_on_read.map(|reads| (reads, head));
            s.update_sent_at = Some(clock::now());
            s.writes += 1;
            if s.lost_ack {
                return Err(RemoteError::Unknown);
            }
            return Ok(json!({"message":"Updating pull request branch.",
                "url":format!("https://api.github.com/repos/{SLUG}/pulls/{n}")}));
        }
        if part.ends_with("/merge") {
            if let Some(sha) = s.merge_race.take() {
                s.prs.get_mut(&n).unwrap()["head"]["sha"] = json!(sha);
            }
            let body = request.body.unwrap();
            let pr = s.prs.get_mut(&n).ok_or(RemoteError::Refused)?;
            if pr["head"]["sha"] != body["sha"] {
                return Err(RemoteError::Refused);
            }
            if pr["merged"] == true {
                return Err(RemoteError::Refused);
            }
            pr["merged"] = json!(true);
            pr["state"] = json!("closed");
            pr["merge_commit_sha"] = json!("d".repeat(40));
            s.writes += 1;
            if s.lost_ack {
                return Err(RemoteError::Unknown);
            }
            if s.malformed_merge_reply {
                return Ok(json!({"sha":"d".repeat(40)}));
            }
            return Ok(json!({"merged":true,"sha":"d".repeat(40)}));
        }
        if request.method == "PATCH" {
            // The head may move between the read and the write, as on the platform.
            if let Some(sha) = s.merge_race.take() {
                s.prs.get_mut(&n).unwrap()["head"]["sha"] = json!(sha);
            }
            let body = request.body.unwrap();
            let pr = s.prs.get_mut(&n).ok_or(RemoteError::Refused)?;
            for (field, value) in body.as_object().unwrap() {
                // The platform stores an empty body as null.
                pr[field] = if field == "body" && value == "" {
                    Value::Null
                } else {
                    value.clone()
                };
            }
            let pr = pr.clone();
            s.writes += 1;
            if s.lost_ack {
                return Err(RemoteError::Unknown);
            }
            return Ok(s.patch_reply.take().unwrap_or(pr));
        }
        if let Some(sent) = s.update_sent_at.filter(|_| request.method == "GET") {
            let index = s.update_read_at.len();
            s.update_read_at.push(clock::now() - sent);
            let spent = s.update_read_secs.get(index).copied().unwrap_or(0);
            clock::spend(std::time::Duration::from_secs(spent));
        }
        // An accepted update shows its new head from the read the fixture names.
        if let Some((reads, head)) = s.pending_update.take() {
            if reads <= 1 {
                s.prs.get_mut(&n).ok_or(RemoteError::Refused)?["head"]["sha"] = json!(head);
            } else {
                s.pending_update = Some((reads - 1, head));
            }
        }
        s.prs.get(&n).cloned().ok_or(RemoteError::Refused)
    }
    async fn api_reported(&self, token: &str, request: ApiRequest) -> Result<Value, ApiFailure> {
        if let Some(failure) = self.take_reported_failure(request.method, &request.path) {
            return Err(failure);
        }
        self.api(token, request).await.map_err(ApiFailure::Remote)
    }
    async fn api_status_reported(
        &self,
        token: &str,
        request: ApiRequest,
    ) -> Result<(u16, Value), ApiFailure> {
        if request.method == "POST" && request.path.contains("/actions/runs/") {
            return check_request_tests::post(self, request).await;
        }
        let update = request.method == "PUT" && request.path.ends_with("/update-branch");
        let comment = request.method == "POST" && request.path.ends_with("/comments");
        if comment {
            self.state.lock().unwrap().comment_sends += 1;
            pr_comment_tests::check_intent(&self.receipt_runtime, &request).await;
        }
        let value = self.api_reported(token, request).await?;
        let status = if comment {
            self.state.lock().unwrap().comment_status
        } else if update {
            self.state.lock().unwrap().update_status
        } else {
            200
        };
        Ok((status, value))
    }
    async fn download_reported(
        &self,
        token: &str,
        path: String,
        limit: u64,
    ) -> Result<Download, ApiFailure> {
        if let Some(failure) = self.take_reported_failure("DOWNLOAD", &path) {
            return Err(failure);
        }
        self.download(token, path, limit)
            .await
            .map_err(ApiFailure::Remote)
    }
    async fn download(
        &self,
        token: &str,
        path: String,
        limit: u64,
    ) -> Result<Download, RemoteError> {
        let mut s = self.state.lock().unwrap();
        s.calls
            .push(json!({"op":"download","path":path,"limit":limit,
            "token_hash":blake3::hash(token.as_bytes()).to_hex().to_string()}));
        if let Some(error) = s.log_failure {
            return Err(error);
        }
        let id = path
            .strip_prefix(&format!("repos/{SLUG}/actions/jobs/"))
            .and_then(|rest| rest.strip_suffix("/logs"))
            .and_then(|id| id.parse::<u64>().ok())
            .ok_or(RemoteError::InvalidResponse)?;
        let log = s.logs.get(&id).ok_or(RemoteError::Refused)?;
        let keep = usize::try_from(limit).unwrap_or(usize::MAX).min(log.len());
        Ok(Download {
            kept: log[log.len() - keep..].to_vec(),
            total: log.len() as u64,
        })
    }
}

thread_local! {
    /// Whether a `Fixture` built on this thread is still alive. Each one holds `ENV_MUTEX` until
    /// it drops, so a second one built beside it would wait forever for a lock its own test holds.
    static FIXTURE_ALIVE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

struct Fixture {
    _env_guard: tokio::sync::MutexGuard<'static, ()>,
    dir: tempfile::TempDir,
    repo: PathBuf,
    base: String,
    middle: String,
    head: String,
    actor: String,
    reviewer: String,
    alias: String,
    third: String,
    rt: KhiveRuntime,
    registry: VerbRegistry,
    remote: Arc<Recording>,
}
impl Fixture {
    async fn new(allowed: bool, fault: Option<&str>) -> Self {
        Self::with_merge_refusals(allowed, fault, &[]).await
    }
    async fn with_merge_refusals(
        allowed: bool,
        fault: Option<&str>,
        merge_refusals: &[&str],
    ) -> Self {
        Self::with_program(allowed, fault, merge_refusals, || None).await
    }

    async fn with_program(
        allowed: bool,
        fault: Option<&str>,
        merge_refusals: &[&str],
        program: impl FnOnce() -> Option<PathBuf>,
    ) -> Self {
        Self::with_config(allowed, fault, merge_refusals, program, |_| {}).await
    }

    async fn with_config(
        allowed: bool,
        fault: Option<&str>,
        merge_refusals: &[&str],
        program: impl FnOnce() -> Option<PathBuf>,
        configure: impl FnOnce(&mut RuntimeConfig),
    ) -> Self {
        assert!(
            !FIXTURE_ALIVE.with(std::cell::Cell::get),
            "a second Fixture would wait forever for the environment lock the first one holds; \
             drop the first before building another"
        );
        let env_guard = crate::cache::ENV_MUTEX.lock().await;
        let program = program();
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        let repo = std::fs::canonicalize(repo).unwrap();
        git(&repo, &["init", "-q", "-b", "work"]);
        git(&repo, &["commit", "--allow-empty", "-qm", "base"]);
        let base = git(&repo, &["rev-parse", "HEAD"]);
        git(&repo, &["commit", "--allow-empty", "-qm", "middle"]);
        let middle = git(&repo, &["rev-parse", "HEAD"]);
        git(&repo, &["commit", "--allow-empty", "-qm", "head"]);
        let head = git(&repo, &["rev-parse", "HEAD"]);
        let bare = dir.path().join("remote.git");
        git(
            &repo,
            &[
                "clone",
                "-q",
                "--bare",
                repo.to_str().unwrap(),
                bare.to_str().unwrap(),
            ],
        );
        git(&bare, &["update-ref", "refs/heads/work", &base]);
        let resolver = dir.path().join("resolver");
        std::fs::write(
            &resolver,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$1\" >> {}\nexec /bin/cat {}/\"$1\"\n",
                quote(&dir.path().join("reads")),
                quote(dir.path())
            ),
        )
        .unwrap();
        std::fs::set_permissions(&resolver, std::fs::Permissions::from_mode(0o755)).unwrap();
        for (reference, value) in [
            ("author-ref", SECRET),
            ("reviewer-ref", "synthetic-reviewer-secret"),
            ("alias-ref", "synthetic-alias-secret"),
            ("third-ref", "synthetic-third-secret"),
            ("app-ref", INSTALLATION_SECRET),
        ] {
            std::fs::write(dir.path().join(reference), value).unwrap();
        }
        let actor = format!("remote:{}", uuid::Uuid::new_v4());
        let reviewer = format!("{actor}:reviewer");
        let alias = format!("{actor}:alias");
        let third = format!("{actor}:third");
        let app_actors = APP_ACTORS.map(|(suffix, ..)| format!("{actor}:{suffix}"));
        let mut actors = BTreeMap::new();
        for (actor, reference, login, identity_proof) in [
            (&actor, "author-ref", "author", GitIdentityProof::User),
            (
                &reviewer,
                "reviewer-ref",
                "reviewer",
                GitIdentityProof::User,
            ),
            (&alias, "alias-ref", "author", GitIdentityProof::User),
            (&third, "third-ref", "third", GitIdentityProof::User),
        ]
        .into_iter()
        .chain(
            app_actors
                .iter()
                .zip(APP_ACTORS)
                .map(|(actor, (_, login, proof))| (actor, "app-ref", login, proof)),
        ) {
            actors.insert(
                actor.clone(),
                GitWriteActorConfig {
                    name: "Fixture".into(),
                    email: "fixture@example.invalid".into(),
                    credential_ref: reference.into(),
                    platform_identity: login.into(),
                    identity_proof,
                },
            );
        }
        let mut config = RuntimeConfig {
            db_path: None,
            git_write: GitWriteSectionConfig {
                program,
                allowed: if allowed {
                    vec![GitWriteEntryConfig {
                        repo: repo.display().to_string(),
                        branches: vec!["work".into()],
                        access: Default::default(),
                    }]
                } else {
                    vec![]
                },
                actors,
                repositories: BTreeMap::from([(
                    repo.display().to_string(),
                    GitWriteRepositoryConfig {
                        remote: REMOTE.into(),
                        slug: SLUG.into(),
                        visibility: "private".into(),
                        merge_refusals: merge_refusals.iter().map(|e| e.to_string()).collect(),
                        author: None,
                    },
                )]),
                credential_resolver: vec![resolver.display().to_string(), "{ref}".into()],
                contract_faults: fault.is_some(),
                fault: fault.map(str::to_string),
                ..Default::default()
            },
            ..RuntimeConfig::no_embeddings()
        };
        configure(&mut config);
        let rt = KhiveRuntime::new(config).unwrap();
        let remote = Arc::new(Recording {
            bare,
            receipt_runtime: rt.clone(),
            state: Mutex::new(State {
                head: head.clone(),
                author: "author".into(),
                fork: false,
                mismatch: None,
                prs: BTreeMap::new(),
                issues: BTreeMap::new(),
                issue_comments: BTreeMap::new(),
                reviews: vec![],
                calls: vec![],
                push_calls: 0,
                writes: 0,
                remote_race: None,
                push_rejection: None,
                merge_race: None,
                lost_ack: false,
                api_failure: false,
                disable_policy_on_pr_read: false,
                reported_failures: BTreeMap::new(),
                rate_limited: None,
                malformed_merge_reply: false,
                patch_reply: None,
                review_decision: json!("APPROVED"),
                decision_head: None,
                check_runs: vec![],
                refs: BTreeMap::new(),
                combined: json!({"state":"pending","total_count":0,"statuses":[]}),
                jobs: BTreeMap::new(),
                actions: BTreeMap::new(),
                control_status: None,
                observation_error: None,
                logs: BTreeMap::new(),
                log_failure: None,
                open_pulls_reply: None,
                pull_request_list_reply: None,
                issue_list_reply: None,
                issue_open_reply: None,
                issue_open_error: None,
                issue_comment_reply: None,
                comment_status: 201,
                comment_sends: 0,
                move_on_comment: false,
                issue_close_reply: None,
                open_draft_reply: None,
                graphql_reply: None,
                update_status: 202,
                update_move_on_read: Some(1),
                update_parents: None,
                update_commit_read_fails: false,
                pending_update: None,
                commits: BTreeMap::new(),
                update_read_secs: Vec::new(),
                update_sent_at: None,
                update_read_at: Vec::new(),
                update_read_hangs: false,
                observe_publication: false,
                observed_publications: 0,
            }),
        });
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some(actor.clone()));
        builder.register(KgPack::new(rt.clone()));
        builder.register(ToolPack::new(rt.clone()));
        builder.register(GitPack::with_remote_transport(rt.clone(), remote.clone()));
        builder.with_runtime_event_store(&rt).unwrap();
        let registry = builder.build().unwrap();
        registry.apply_schema_plans(rt.backend());
        rt.install_edge_rules(registry.all_edge_rules());
        let f = Self {
            _env_guard: env_guard,
            dir,
            repo,
            base,
            middle,
            head,
            actor,
            reviewer,
            alias,
            third,
            rt,
            registry,
            remote,
        };
        FIXTURE_ALIVE.with(|alive| alive.set(true));
        let app_actors = APP_ACTORS.map(|(suffix, ..)| f.app_actor(suffix));
        for actor in [&f.actor, &f.reviewer, &f.alias, &f.third]
            .into_iter()
            .chain(&app_actors)
        {
            for verb in [
                "git.push",
                "git.pr_open",
                "git.issue_open",
                "git.issue_comment",
                "git.issue_close",
                "git.pr_review",
                "git.pr_merge",
                "git.pr_edit",
                "git.pr_close",
                "git.pr_comment",
                "git.pr_ready",
                "git.pr_update_branch",
                "git.check_rerun",
                "git.check_cancel",
                "git.reconcile",
            ] {
                f.policy(actor, verb, "allow").await;
            }
        }
        f
    }
    async fn call(&self, actor: &str, verb: &str, mut p: Value) -> Result<Value, RuntimeError> {
        if verb != "git.reconcile" {
            p["repo"] = json!(self.repo);
        }
        self.registry
            .dispatch_with_identity(
                verb,
                p,
                Some(RequestIdentity {
                    namespace: "local".into(),
                    actor_id: Some(actor.into()),
                    ..Default::default()
                }),
            )
            .await
    }
    async fn policy(&self, actor: &str, verb: &str, decision: &str) -> String {
        let mut writer = self.rt.sql().writer().await.unwrap();
        writer
            .execute(SqlStatement {
                sql: "DELETE FROM tool_policy WHERE namespace='local' AND actor=?1 AND tool=?2"
                    .into(),
                params: vec![SqlValue::Text(actor.into()), SqlValue::Text(verb.into())],
                label: Some("fixture_replace_policy".into()),
            })
            .await
            .unwrap();
        drop(writer);
        self.registry
            .dispatch(
                "tool.policy",
                json!({"actor":actor,"tool":verb,"decision":decision}),
            )
            .await
            .unwrap()["policy"]["id"]
            .as_str()
            .unwrap()
            .into()
    }
    /// The fixture actor holding the app installation credential under one of `APP_ACTORS`.
    fn app_actor(&self, suffix: &str) -> String {
        format!("{}:{suffix}", self.actor)
    }
    fn push(&self) -> Value {
        json!({"branch":"work","expected_local":self.head,"expected_remote":self.base})
    }
    fn merge(&self, n: u64) -> Value {
        json!({"number":n,"method":"merge","subject":"Fixture merge","body":"","expected_head":self.head})
    }
    async fn open(&self) -> u64 {
        let reply = self
            .call(
                &self.actor,
                "git.pr_open",
                json!({"head":"work","base":"main","title":"Fixture","body":"","expected_head":self.head}),
            )
            .await;
        if let Err(error) = &reply {
            let receipt = self.last(&self.actor).await;
            eprintln!(
                "remote fixture refusal: {error}; receipt_actor={:?} reason={:?} table={:?} key={:?} cause={:?}",
                receipt.actor,
                receipt.reason,
                receipt.result["refusal"]["table"],
                receipt.result["refusal"]["key"],
                receipt.result["refusal"]["cause"],
            );
        }
        reply.unwrap()["number"].as_u64().unwrap()
    }
    async fn review(&self, actor: &str, n: u64) -> Result<Value, RuntimeError> {
        self.call(
            actor,
            "git.pr_review",
            json!({"number":n,"verdict":"approve","body":"","expected_head":self.head}),
        )
        .await
    }
    async fn last(&self, actor: &str) -> Receipt {
        receipts::list_owned(&self.rt, "local", actor, None, None, 500, 0)
            .await
            .unwrap()
            .receipts
            .pop()
            .unwrap()
    }
    async fn refusal(&self, actor: &str, verb: &str, p: Value, reason: &str) -> Receipt {
        let before = self.remote.writes();
        // for-each-ref, not show-ref: show-ref exits 1 once the repository holds no ref at all.
        let local = git(&self.repo, &["for-each-ref"]);
        let remote = remote_head(&self.remote.bare);
        let error = self.call(actor, verb, p).await.unwrap_err().to_string();
        assert!(error.contains(reason), "{error}");
        let receipt = self.last(actor).await;
        assert_eq!(receipt.disposition, Disposition::NotCommitted);
        assert!(error.contains(&receipt.id));
        assert_eq!(self.remote.writes(), before);
        assert_eq!(git(&self.repo, &["for-each-ref"]), local);
        assert_eq!(remote_head(&self.remote.bare), remote);
        receipt
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        FIXTURE_ALIVE.with(|alive| alive.set(false));
    }
}

include!("remote_tests/review_provenance_tests.rs");

include!("remote_tests/push_admission_tests.rs");

include!("remote_tests/pull_request_decisions_tests.rs");

include!("remote_tests/pull_request_state_tests.rs");

include!("remote_tests/issue_tests.rs");

include!("remote_tests/listing_tests.rs");

include!("remote_tests/outcome_reconciliation_tests.rs");

include!("remote_tests/schema_and_effect_controls_tests.rs");

include!("remote_tests/pull_request_change_tests.rs");

#[path = "remote_tests/pr_comment_tests.rs"]
mod pr_comment_tests;

#[path = "remote_tests/public_text_tests.rs"]
mod public_text_tests;

include!("remote_tests/pull_request_ready_tests.rs");

include!("remote_tests/pull_request_update_branch_tests.rs");

include!("remote_tests/fetch_credential_tests.rs");

include!("remote_tests/check_log_tests.rs");

include!("remote_tests/check_runs_tests.rs");

#[path = "remote_tests/actions_tests.rs"]
mod actions_tests;

#[path = "remote_tests/check_request_tests.rs"]
mod check_request_tests;

include!("remote_tests/identity_proof_tests.rs");

include!("remote_tests/branch_delete_tests.rs");

include!("remote_tests/issue_open_tests.rs");

include!("remote_tests/issue_write_tests.rs");

include!("remote_tests/api_refusal_tests.rs");

include!("remote_tests/api_refusal_step_tests.rs");
