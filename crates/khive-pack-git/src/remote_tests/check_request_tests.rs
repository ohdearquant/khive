//! ADR-182 Amendment 45. Frozen API responses, distinct job and check ids.
use super::*;
use khive_runtime::engine_config::GitRepoAccess;

const RERUN: &str = "git.check_rerun";
const CANCEL: &str = "git.check_cancel";
const RUN: &str = "actions/runs/80";
const JOB: &str = "actions/jobs/7";
const CHECK: &str = "check-runs/907";
const PR: &str = "pulls/1";

fn path(suffix: &str) -> String {
    format!("repos/{SLUG}/{suffix}")
}

fn args(f: &Fixture) -> Value {
    json!({"number":1,"check_run":907,"expected_head":f.head.to_ascii_uppercase(),"session_id":"attempt"})
}

async fn execute(f: &Fixture, sql: &str) {
    f.rt.sql()
        .writer()
        .await
        .unwrap()
        .execute(SqlStatement {
            sql: sql.into(),
            params: vec![],
            label: Some("check_control".into()),
        })
        .await
        .unwrap();
}

async fn setup() -> Fixture {
    let f = Fixture::with_config(
        true,
        None,
        &[],
        || None,
        |config| {
            for actor in config.git_write.actors.values_mut() {
                if actor.credential_ref == "alias-ref" {
                    actor.credential_ref = "author-ref".into();
                }
            }
        },
    )
    .await;
    assert_eq!(f.open().await, 1);
    execute(&f, "CREATE TABLE check_intents (id TEXT, evidence TEXT)").await;
    execute(&f,"CREATE TRIGGER check_intent AFTER UPDATE ON git_receipts \
        WHEN NEW.verb IN ('git.check_rerun','git.check_cancel') AND NEW.finished_at IS NULL \
        AND json_extract(NEW.result,'$.intent') IS NOT NULL AND json_extract(NEW.result,'$.accepted') IS NULL \
        BEGIN INSERT INTO check_intents VALUES (NEW.id, NEW.result); END").await;
    f
}

pub(super) async fn post(
    remote: &Recording,
    request: ApiRequest,
) -> Result<(u16, Value), ApiFailure> {
    assert!(request.body.is_none());
    let status = if request.path == path("actions/runs/80/rerun") {
        201
    } else {
        assert_eq!(request.path, path("actions/runs/80/cancel"));
        202
    };
    let rows = remote
        .receipt_runtime
        .sql()
        .reader()
        .await
        .unwrap()
        .query_all(SqlStatement {
            sql: "SELECT i.evidence FROM check_intents i JOIN git_receipts r ON r.id=i.id \
             WHERE r.finished_at IS NULL AND r.disposition='unknown' AND r.result=i.evidence"
                .into(),
            params: vec![],
            label: Some("one_workflow_intent".into()),
        })
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    let Some(SqlValue::Text(text)) = rows[0].get("evidence") else {
        panic!("missing intent")
    };
    let intent: Value = serde_json::from_str(text).unwrap();
    assert_eq!(intent["intent"]["check_suite_id"], 13);
    assert_eq!(intent["intent"]["branch"], "work");
    assert_eq!(
        intent["intent"]["action"],
        if status == 201 { "rerun" } else { "cancel" }
    );
    assert_eq!(intent["check_run"], 907);
    assert_eq!(intent["job_id"], 7);
    assert_eq!(intent["run_id"], 80);
    assert_eq!(intent["workflow_id"], 12);
    assert!(intent["authority"]["source"].is_string());
    let mut s = remote.state.lock().unwrap();
    s.calls
        .push(json!({"method":"POST","path":request.path,"body":request.body}));
    if let Some(error) = s.reported_failures.remove(&("POST", request.path)) {
        return Err(error);
    }
    s.writes += 1;
    if s.lost_ack {
        return Err(RemoteError::Unknown.into());
    }
    if let Some(error) = s.observation_error.take() {
        s.reported_failures.insert(("GET", path(RUN)), error);
    }
    Ok((s.control_status.unwrap_or(status), Value::Null))
}

fn seed(f: &Fixture, status: &str) {
    let pr = f.remote.pr(1);
    let prs = json!([{"number":1,"head":{"ref":"work","sha":f.head}}]);
    let details = format!("https://github.com/{SLUG}/actions/runs/80/job/7");
    let check = json!({"id":907,"check_suite":{"id":13},"app":{"slug":"github-actions"},
        "head_sha":f.head,"pull_requests":prs,"details_url":details});
    let job = json!({"id":7,"run_id":80,"run_attempt":3,"head_sha":f.head,"status":"completed",
        "html_url":details,"run_url":format!("https://api.github.com/repos/{SLUG}/{RUN}"),
        "check_run_url":format!("https://api.github.com/repos/{SLUG}/{CHECK}")});
    let run = json!({"id":80,"check_suite_id":13,"workflow_id":12,"run_attempt":3,
        "head_sha":f.head,"head_branch":"work","event":"pull_request","pull_requests":prs,
        "repository":{"full_name":SLUG},"head_repository":{"full_name":SLUG},
        "status":status,"conclusion":if status=="completed" {Some("failure")} else {None}});
    let mut s = f.remote.state.lock().unwrap();
    s.calls.clear();
    s.lost_ack = false;
    s.observation_error = None;
    s.control_status = None;
    s.actions = BTreeMap::from([
        (path(PR), vec![pr.clone(), pr]),
        (path(CHECK), vec![check]),
        (path(JOB), vec![job]),
        (path(RUN), vec![run.clone(), run]),
    ]);
}

// The stand-in pops the last response first.
fn set(f: &Fixture, resource: &str, index: usize, field: &str, value: Value) {
    let mut s = f.remote.state.lock().unwrap();
    let row = &mut s.actions.get_mut(&path(resource)).unwrap()[index];
    *row.pointer_mut(field)
        .unwrap_or_else(|| panic!("invalid fixture path {field}")) = value;
}

fn sends(f: &Fixture) -> usize {
    f.remote
        .state
        .lock()
        .unwrap()
        .calls
        .iter()
        .filter(|c| c["method"] == "POST")
        .count()
}

async fn refused(f: &Fixture, actor: &str, verb: &str, why: &str) {
    f.refusal(actor, verb, args(f), why).await;
    assert_eq!(sends(f), 0);
}

#[tokio::test]
async fn a45_241_admission() {
    let f = setup().await;
    for (verb, status) in [(RERUN, "completed"), (CANCEL, "queued")] {
        seed(&f, status);
        for (field, value) in [
            ("number", json!(0)),
            ("check_run", json!(-1)),
            ("check_run", Value::Null),
            ("expected_head", Value::Null),
            ("expected_head", json!("z".repeat(40))),
            ("expected_head", json!("abc")),
            ("session_id", json!("")),
            ("run_id", json!(10)),
        ] {
            let mut input = args(&f);
            input[field] = value;
            f.refusal(&f.actor, verb, input, "invalid_params").await;
        }
        f.policy(&f.actor, verb, "deny").await;
        refused(&f, &f.actor, verb, "policy_denied").await;
        assert!(f.remote.state.lock().unwrap().calls.is_empty());
        f.policy(&f.actor, verb, "allow").await;
        for index in [0, 1] {
            for (field, value, reason) in [
                ("/state", json!("closed"), "pull_request_closed"),
                ("/merged", json!(true), "pull_request_closed"),
                ("/number", json!(2), "remote_response"),
                (
                    "/base/repo/full_name",
                    json!("fixture/other"),
                    "repository_identity_mismatch",
                ),
                (
                    "/head/repo/full_name",
                    json!("fixture/fork"),
                    "head_in_fork",
                ),
                ("/head/sha", json!(f.base), "expected_head_mismatch"),
                ("/head/ref", json!("other"), "check_run_mismatch"),
            ] {
                seed(&f, status);
                set(&f, PR, index, field, value);
                refused(&f, &f.actor, verb, reason).await;
            }
        }
        seed(&f, status);
        refused(&f, &f.reviewer, verb, "not_opener").await;
        let policy = format!("{verb}.others");
        f.policy(&f.reviewer, &policy, "deny").await;
        seed(&f, status);
        refused(&f, &f.reviewer, verb, "not_opener").await;
        let id = f.policy(&f.reviewer, &policy, "allow").await;
        seed(&f, status);
        let reply = f.call(&f.reviewer, verb, args(&f)).await.unwrap();
        assert_eq!(reply["authority"]["policy"]["id"], id);
        assert_eq!(sends(&f), 1);
        for actor in [&f.actor, &f.alias] {
            seed(&f, status);
            for index in [0, 1] {
                set(&f, PR, index, "/user/login", json!("third"));
            }
            let output = f.call(actor, verb, args(&f)).await.unwrap();
            assert_eq!(output["authority"]["source"], "pr_open_receipt");
        }
        // The first login still matches. The last read must repeat authority.
        seed(&f, status);
        set(&f, PR, 1, "/user/login", json!("third"));
        refused(&f, &f.third, verb, "not_opener").await;
    }
}

#[tokio::test]
async fn a45_241_no_repo_write_or_local_mapping_never_resolves_a_credential() {
    for read in [true, false] {
        let f = Fixture::with_config(
            true,
            None,
            &[],
            || None,
            |config| {
                if read {
                    config.git_write.allowed[0].access = GitRepoAccess::Read;
                    config.git_write.allowed[0].branches.clear();
                } else {
                    let repo = config.git_write.repositories.values_mut().next().unwrap();
                    repo.slug.clear();
                    repo.remote = "/tmp/local-remote.git".into();
                }
            },
        )
        .await;
        for verb in [CANCEL, RERUN] {
            refused(
                &f,
                &f.actor,
                verb,
                if read {
                    "repo_read_only"
                } else {
                    "remote_scheme"
                },
            )
            .await;
        }
        assert!(!f.dir.path().join("reads").exists());
        assert!(f.remote.state.lock().unwrap().calls.is_empty());
    }
}

#[tokio::test]
async fn a45_242_bindings() {
    let f = setup().await;
    // The check id is 907. The job id is 7.
    seed(&f, "completed");
    let accepted = f.call(&f.actor, RERUN, args(&f)).await.unwrap();
    assert_eq!(accepted["job_id"], 7);
    assert_eq!(accepted["check_run"], 907);
    let mismatch = "check_run_mismatch";
    let malformed = "remote_response";
    for (resource, field, bad, why) in [
        (CHECK, "/id", json!(908), malformed),
        (CHECK, "/check_suite/id", json!(0), malformed),
        (CHECK, "/check_suite/id", json!(17), mismatch),
        (CHECK, "/app/slug", json!("another"), mismatch),
        (CHECK, "/head_sha", json!(f.base), mismatch),
        (CHECK, "/pull_requests", json!([]), mismatch),
        (CHECK, "/pull_requests/0/head/sha", json!(f.base), mismatch),
        (CHECK, "/pull_requests/0/head/ref", json!("other"), mismatch),
        (CHECK, "/pull_requests/0/number", json!(2), mismatch),
        (JOB, "/id", json!(907), malformed),
        (JOB, "/run_id", json!(81), malformed),
        (
            JOB,
            "/html_url",
            json!("https://github.com/fixture/project/actions/runs/80/job/8"),
            malformed,
        ),
        (
            JOB,
            "/run_url",
            json!("https://api.github.com/repos/fixture/project/actions/runs/81"),
            malformed,
        ),
        (
            JOB,
            "/check_run_url",
            json!("https://api.github.com/repos/fixture/project/check-runs/7"),
            malformed,
        ),
        (JOB, "/head_sha", json!(f.base), mismatch),
        (JOB, "/run_attempt", json!(2), mismatch),
        (RUN, "/run_attempt", json!(4), mismatch),
        (RUN, "/id", json!(81), malformed),
        (RUN, "/workflow_id", Value::Null, malformed),
        (RUN, "/check_suite_id", json!(12), mismatch),
        (RUN, "/head_sha", json!(f.base), mismatch),
        (RUN, "/head_sha", json!("abc"), malformed),
        (RUN, "/event", json!("push"), mismatch),
        (
            RUN,
            "/repository/full_name",
            json!("other/project"),
            mismatch,
        ),
        (
            RUN,
            "/head_repository/full_name",
            json!("fork/project"),
            mismatch,
        ),
        (RUN, "/head_branch", json!("another"), mismatch),
        (RUN, "/pull_requests", json!([{}, {}]), mismatch),
        (RUN, "/pull_requests/0/head/sha", json!(f.base), mismatch),
        (RUN, "/pull_requests/0/head/ref", json!("other"), mismatch),
        (RUN, "/pull_requests/0/number", json!(2), mismatch),
    ] {
        seed(&f, "completed");
        set(&f, resource, usize::from(resource == RUN), field, bad);
        refused(&f, &f.actor, RERUN, why).await;
    }
    for suffix in [
        "080/job/7",
        "80/job/07",
        "80/job/+7",
        "0/job/7",
        "80/job/0",
        "80/job/7/",
        "80/job/7?selection=1",
        "80/job/7#log",
        "80/job/18446744073709551616",
    ] {
        seed(&f, "queued");
        set(
            &f,
            CHECK,
            0,
            "/details_url",
            json!(format!("https://github.com/{SLUG}/actions/runs/{suffix}")),
        );
        refused(&f, &f.actor, CANCEL, malformed).await;
    }
    seed(&f, "completed");
    for resource in [CHECK, JOB, RUN] {
        set(
            &f,
            resource,
            usize::from(resource == RUN),
            "/head_sha",
            json!(f.base),
        );
    }
    refused(&f, &f.actor, RERUN, mismatch).await;
}

#[tokio::test]
async fn a45_243_workflow_state() {
    let f = setup().await;
    for (verb, status, action) in [
        (RERUN, "completed", "rerun"),
        (CANCEL, "in_progress", "cancel"),
        (CANCEL, "queued", "cancel"),
    ] {
        seed(&f, status);
        let result = f.call(&f.actor, verb, args(&f)).await.unwrap();
        let receipt = f.last(&f.actor).await;
        assert_eq!(receipt.disposition, Disposition::Committed);
        assert_eq!(receipt.session_id.as_deref(), Some("attempt"));
        assert_eq!(receipt.result, result);
        assert_eq!(
            result,
            json!({"repo":f.repo,"slug":SLUG,"number":1,"head_sha":f.head,
            "authority":{"source":"platform_login"},"check_run":907,"job_id":7,"workflow_id":12,
            "run_id":80,"prior_attempt":3,"run_attempt":3,"status":status,
            "conclusion":if verb==RERUN {Some("failure")}else{None},
            "accepted":true,"receipt_id":receipt.id})
        );
        assert_eq!(sends(&f), 1);
        let s = f.remote.state.lock().unwrap();
        let paths: Vec<_> = s
            .calls
            .iter()
            .map(|call| call["path"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(
            paths,
            vec![
                "user".to_owned(),
                format!("repos/{SLUG}"),
                path(PR),
                path(CHECK),
                path(JOB),
                path(RUN),
                path(PR),
                path(&format!("{RUN}/{action}")),
                path(RUN)
            ]
        );
        for (i, call) in s.calls.iter().enumerate() {
            assert_eq!(call["method"], if i == 7 { "POST" } else { "GET" });
            assert!(call["body"].is_null());
        }
    }
    for (verb, status) in [
        (RERUN, "in_progress"),
        (RERUN, "queued"),
        (CANCEL, "completed"),
        (CANCEL, "waiting"),
    ] {
        seed(&f, status);
        refused(&f, &f.actor, verb, "workflow_state").await;
    }
    execute(
        &f,
        "CREATE TRIGGER refuse_workflow_intent BEFORE UPDATE ON git_receipts \
        WHEN NEW.finished_at IS NULL AND json_extract(NEW.result,'$.intent') IS NOT NULL \
        BEGIN SELECT RAISE(ABORT,'no intent'); END",
    )
    .await;
    for (verb, status) in [(RERUN, "completed"), (CANCEL, "queued")] {
        seed(&f, status);
        let error = f.call(&f.actor, verb, args(&f)).await.unwrap_err();
        assert!(error.to_string().contains("receipt_storage"));
        assert_eq!(sends(&f), 0);
    }
}

/// Returns the request's own receipt, read before `git.reconcile` writes a receipt of its own.
async fn uncertain(f: &Fixture, verb: &str, accepted: bool) -> Receipt {
    let error = f
        .call(&f.actor, verb, args(f))
        .await
        .unwrap_err()
        .to_string();
    let receipt = f.last(&f.actor).await;
    assert!(error.contains(&receipt.id));
    assert_eq!(receipt.disposition, Disposition::Unknown);
    assert_eq!(receipt.result.get("accepted").is_some(), accepted);
    if accepted {
        assert_eq!(receipt.result["accepted"], true);
        assert_eq!(
            receipt.result["remote_status"],
            if verb == RERUN { 201 } else { 202 }
        );
    }
    assert!(receipt.result.get("remote_refusal").is_none());
    assert_eq!(sends(f), 1);
    let before = f.remote.state.lock().unwrap().calls.len();
    let reads = std::fs::read(f.dir.path().join("reads")).unwrap();
    let reply = f
        .call(&f.actor, "git.reconcile", json!({"receipt":receipt.id}))
        .await
        .unwrap();
    assert_eq!(reply["receipt"]["disposition"], "unknown");
    assert_eq!(reply["receipt"]["id"].as_str(), Some(receipt.id.as_str()));
    assert_eq!(f.remote.state.lock().unwrap().calls.len(), before);
    assert_eq!(std::fs::read(f.dir.path().join("reads")).unwrap(), reads);
    receipt
}

#[tokio::test]
async fn a45_244_outcomes() {
    let f = setup().await;
    seed(&f, "in_progress");
    let reply = f.call(&f.actor, CANCEL, args(&f)).await.unwrap();
    assert_eq!(reply["status"], "in_progress");
    assert!(reply["conclusion"].is_null());
    seed(&f, "completed");
    set(&f, RUN, 0, "/run_attempt", json!(4));
    set(&f, RUN, 0, "/status", json!("queued"));
    set(&f, RUN, 0, "/conclusion", Value::Null);
    let reply = f.call(&f.actor, RERUN, args(&f)).await.unwrap();
    assert_eq!(reply["run_attempt"], 4);
    assert_eq!(reply["status"], "queued");
    for (field, bad) in [
        ("/id", json!(81)),
        ("/run_attempt", json!(5)),
        ("/run_attempt", json!(2)),
        ("/workflow_id", json!(9)),
        ("/check_suite_id", json!(12)),
        ("/head_sha", json!(f.base)),
        ("/pull_requests/0/number", json!(8)),
        ("/event", json!("push")),
        ("/head_branch", json!("elsewhere")),
        ("/head_repository/full_name", json!("fork/project")),
        ("/conclusion", json!(false)),
        ("/status", Value::Null),
    ] {
        seed(&f, "completed");
        set(&f, RUN, 0, field, bad);
        uncertain(&f, RERUN, true).await;
    }
    seed(&f, "completed");
    set(&f, RUN, 1, "/run_attempt", json!(u64::MAX));
    set(&f, JOB, 0, "/run_attempt", json!(u64::MAX));
    set(&f, RUN, 0, "/run_attempt", json!(1));
    uncertain(&f, RERUN, true).await;
    seed(&f, "queued");
    set(&f, RUN, 0, "/run_attempt", json!(4));
    uncertain(&f, CANCEL, true).await;
    for (verb, status) in [(CANCEL, "queued"), (RERUN, "completed")] {
        seed(&f, status);
        f.remote.state.lock().unwrap().control_status = Some(200);
        let receipt = uncertain(&f, verb, false).await;
        assert_eq!(receipt.result["remote_status"], 200);
        seed(&f, status);
        f.remote.state.lock().unwrap().observation_error = Some(ApiFailure::Refused(
            ApiRefusal::from_response(403, b"", None),
        ));
        let receipt = uncertain(&f, verb, true).await;
        assert_eq!(receipt.result["observation_error"], "remote_refused");
        seed(&f, status);
        f.remote.state.lock().unwrap().observation_error =
            Some(ApiFailure::Remote(RemoteError::RateLimited {
                reset: Some(123),
            }));
        let receipt = uncertain(&f, verb, true).await;
        assert!(receipt.result["rate_limit"]
            .as_str()
            .unwrap()
            .contains("123"));
        seed(&f, status);
        f.remote.state.lock().unwrap().lost_ack = true;
        uncertain(&f, verb, false).await;
        assert_eq!(
            f.remote.state.lock().unwrap().calls.last().unwrap()["method"],
            "POST"
        );
    }
    for code in [409, 403] {
        seed(&f, "in_progress");
        let body = json!({"message":format!("denied {SECRET}")}).to_string();
        set_reported_failure(
            &f,
            "POST",
            path("actions/runs/80/cancel"),
            ApiFailure::Refused(ApiRefusal::from_response(
                code,
                body.as_bytes(),
                Some(SECRET),
            )),
        );
        let error = f
            .call(&f.actor, CANCEL, args(&f))
            .await
            .unwrap_err()
            .to_string();
        let receipt = f.last(&f.actor).await;
        assert_eq!(receipt.disposition, Disposition::NotCommitted);
        assert_eq!(receipt.reason.as_deref(), Some("remote_refused"));
        assert_eq!(receipt.result["remote_refusal"]["status"], code);
        assert_eq!(error.contains("actions:write"), code == 403);
        assert_eq!(
            receipt.result.get("required_permission").is_some(),
            code == 403
        );
        assert!(!error.contains(SECRET) && !receipt.to_value().to_string().contains(SECRET));
        assert_eq!(sends(&f), 1);
    }
}

#[tokio::test]
async fn a45_241_unknown_or_remapped_receipts_grant_no_authority() {
    let f = setup().await;
    for change in [
        "result=json_set(result,'$.url','https://github.com/other/project/pull/1')",
        "result=json_set(result,'$.url','https://github.com/fixture/project/pull/1'), disposition='unknown'"
    ]{
        execute(&f,&format!("UPDATE git_receipts SET {change} WHERE verb='git.pr_open'")).await;
        for (verb,status) in [(RERUN,"completed"),(CANCEL,"queued")] {
            for actor in [&f.actor,&f.alias] {
                seed(&f,status);
                set(&f,PR,1,"/user/login",json!("third"));
                refused(&f,actor,verb,"not_opener").await;
            }
        }
    }
}
