//! ADR-182 Amendment 44. Only the recording platform accepts requests.

use super::*;
use khive_runtime::engine_config::{GitPublicWriteField, GitPublicWriteRule, GitRepoAccess};

const VERB: &str = "git.pr_comment";
const OTHERS: &str = "git.pr_comment.others";

fn args(n: u64) -> Value {
    json!({"number":n,"body":COMMENT_BODY})
}

fn posts(f: &Fixture) -> usize {
    f.remote.state.lock().unwrap().comment_sends
}

pub(super) async fn execute(rt: &KhiveRuntime, sql: &str) {
    rt.sql()
        .writer()
        .await
        .unwrap()
        .execute(SqlStatement {
            sql: sql.into(),
            params: vec![],
            label: Some("comment_fixture".into()),
        })
        .await
        .unwrap();
}

pub(super) async fn check_intent(rt: &KhiveRuntime, request: &ApiRequest) {
    // Read independently at the transport boundary, before the stand-in records any effect.
    let rows = rt.sql().reader().await.unwrap().query_all(SqlStatement {
        sql: "SELECT result FROM git_receipts WHERE verb='git.pr_comment' \
              AND disposition='unknown' AND finished_at IS NULL \
              AND json_extract(result,'$.intent')='comment_pr' \
              AND json_extract(result,'$.authority.source') IS NOT NULL \
              AND length(json_extract(result,'$.head_sha'))=40 \
              AND 'repos/'||json_extract(result,'$.slug')||'/issues/'||json_extract(result,'$.number')||'/comments'=?1".into(),
        params:vec![SqlValue::Text(request.path.clone())],label:Some("comment_intent".into()),
    }).await.unwrap();
    assert_eq!(rows.len(), 1);
}

#[tokio::test]
async fn a44_237_authority() {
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
    let n = f.open().await;
    let result = f.call(&f.actor, VERB, args(n)).await.unwrap();
    assert_eq!(result["authority"], json!({"source":"platform_login"}));
    for (actor, merged) in [(&f.actor, false), (&f.alias, true)] {
        {
            let mut s = f.remote.state.lock().unwrap();
            let pr = s.prs.get_mut(&n).unwrap();
            pr["state"] = json!("closed");
            pr["merged"] = json!(merged);
            pr["user"]["login"] = json!("another");
        }
        let result = f.call(actor, VERB, args(n)).await.unwrap();
        assert_eq!(result["authority"], json!({"source":"pr_open_receipt"}));
    }
    // A positive issue policy and a denied PR policy cannot authorize the new target.
    f.policy(&f.actor, VERB, "deny").await;
    f.refusal(&f.actor, VERB, args(n), "policy_denied").await;
    for decision in [None, Some("deny")] {
        if let Some(decision) = decision {
            f.policy(&f.reviewer, OTHERS, decision).await;
        }
        let receipt = f.refusal(&f.reviewer, VERB, args(n), "not_opener").await;
        assert_ne!(receipt.result["authority"]["policy"]["decision"], "allow");
    }
    assert_eq!(posts(&f), 3);
    let id = f.policy(&f.reviewer, OTHERS, "allow").await;
    let result = f.call(&f.reviewer, VERB, args(n)).await.unwrap();
    assert_eq!(result["authority"]["source"], "policy");
    assert_eq!(result["authority"]["policy"]["decision"], "allow");
    assert_eq!(result["authority"]["policy"]["id"], id);
    assert_eq!(posts(&f), 4);
}

#[tokio::test]
async fn a44_237_only_committed_opens_on_the_same_platform_target_grant_authority() {
    let f = Fixture::new(true, None).await;
    f.remote.state.lock().unwrap().author = "third".into();
    let n = f.open().await;
    for change in ["result=json_set(result,'$.url','https://github.com/fixture/other/pull/1')",
                    "result=json_set(result,'$.url','https://github.com/fixture/project/pull/'||json_extract(result,'$.number')), disposition='unknown'"] {
        execute(&f.rt,&format!("UPDATE git_receipts SET {change} WHERE verb='git.pr_open'")).await;
        f.refusal(&f.actor,VERB,args(n),"not_opener").await;
    }
    assert_eq!(posts(&f), 0);
}

#[tokio::test]
async fn a44_237_alternate_policy_unavailable() {
    let f = Fixture::new(true, None).await;
    let n = f.open().await;
    f.policy(&f.reviewer, OTHERS, "allow").await;
    f.remote.state.lock().unwrap().disable_policy_on_pr_read = true;
    let receipt = f.refusal(&f.reviewer, VERB, args(n), "not_opener").await;
    assert_eq!(
        receipt.result["authority"]["policy"]["source"],
        "policy_unavailable"
    );
    assert_eq!(posts(&f), 0);
}

#[tokio::test]
async fn a44_238_fresh_target() {
    let f = Fixture::new(true, None).await;
    let n = f.open().await;
    f.refusal(
        &f.actor,
        "git.issue_comment",
        args(n),
        "target_is_pull_request",
    )
    .await;
    seeded_issue(&f, n + 1, "author", "open");
    f.refusal(&f.actor, VERB, args(n + 1), "remote_refused")
        .await;
    let valid = f.remote.pr(n);
    for (path, value, reason) in [
        ("/number", json!(n + 1), "remote_response"),
        (
            "/base/repo/full_name",
            json!("wrong/repo"),
            "repository_identity_mismatch",
        ),
        ("/head/sha", json!("short"), "remote_response"),
        ("/user/login", Value::Null, "remote_response"),
        ("/state", json!("merged"), "remote_response"),
        ("/merged", json!(true), "remote_response"),
        ("/merged", Value::Null, "remote_response"),
    ] {
        let mut bad = valid.clone();
        *bad.pointer_mut(path).unwrap() = value;
        f.remote.state.lock().unwrap().prs.insert(n, bad);
        f.refusal(&f.actor, VERB, args(n), reason).await;
    }
    f.remote.state.lock().unwrap().prs.insert(n, valid);
    let mut stale = args(n);
    stale["expected_head"] = json!(f.base);
    f.refusal(&f.actor, VERB, stale, "expected_head_mismatch")
        .await;
    assert_eq!(posts(&f), 0);
    for supplied in [true, false] {
        let mut input = args(n);
        if supplied {
            input["expected_head"] = json!(f.head.to_ascii_uppercase());
        }
        {
            let mut s = f.remote.state.lock().unwrap();
            s.calls.clear();
            s.move_on_comment = !supplied;
        }
        let reply = f.call(&f.actor, VERB, input).await.unwrap();
        assert_eq!(reply["head_sha"], f.head);
        assert_eq!(f.last(&f.actor).await.result, reply);
        let s = f.remote.state.lock().unwrap();
        let calls = &s.calls;
        assert_eq!(calls.len(), 4);
        assert_eq!(calls[2]["method"], "GET");
        assert_eq!(calls[2]["path"], format!("repos/{SLUG}/pulls/{n}"));
        assert_eq!(calls[3]["method"], "POST");
        assert_eq!(
            calls[3]["path"],
            format!("repos/{SLUG}/issues/{n}/comments")
        );
        assert_eq!(calls[3]["body"], json!({"body":COMMENT_BODY}));
    }
    assert_eq!(posts(&f), 2);
    assert_ne!(f.remote.pr(n)["head"]["sha"], f.head);
}

#[tokio::test]
async fn a44_238_repository_admission() {
    for reason in [
        "remote_scheme",
        "actor_unmapped",
        "repo_read_only",
        "remote_rate_limited",
        "repository_identity_mismatch",
    ] {
        let f = Fixture::with_config(
            true,
            None,
            &[],
            || None,
            |config| {
                let write = &mut config.git_write;
                let row = write.repositories.values_mut().next().unwrap();
                match reason {
                    "remote_scheme" => {
                        row.slug.clear();
                        row.remote = "/tmp/local-remote.git".into();
                    }
                    "actor_unmapped" => write.actors.clear(),
                    "repo_read_only" => {
                        write.allowed[0].access = GitRepoAccess::Read;
                        write.allowed[0].branches.clear();
                    }
                    _ => {}
                }
            },
        )
        .await;
        if reason == "remote_rate_limited" {
            f.remote.state.lock().unwrap().rate_limited = Some(42);
        }
        if reason == "repository_identity_mismatch" {
            f.remote.state.lock().unwrap().mismatch = Some("slug");
        }
        f.refusal(&f.actor, VERB, args(1), reason).await;
        assert_eq!(posts(&f), 0);
        if matches!(
            reason,
            "repo_read_only" | "remote_scheme" | "actor_unmapped"
        ) {
            assert!(!f.dir.path().join("reads").exists());
            assert!(f.remote.state.lock().unwrap().calls.is_empty());
        }
    }
}

#[tokio::test]
async fn a44_239_input_bound() {
    let f = Fixture::new(true, None).await;
    for (field, value) in [
        ("issue", json!(1)),
        ("number", json!(0)),
        ("number", json!(-1)),
        ("session_id", json!("")),
        ("session_id", Value::Null),
        ("body", json!("")),
        ("body", json!("a\0b")),
        ("body", Value::Null),
        ("expected_head", Value::Null),
        ("expected_head", json!("abc")),
        ("expected_head", json!("x".repeat(40))),
    ] {
        let mut params = args(1);
        params[field] = value;
        f.refusal(&f.actor, VERB, params, "invalid_params").await;
    }
    let mut params = json!({"repo":f.repo,"number":1,"body":""});
    let size = 1024 * 1024 - params.to_string().len();
    params["body"] = json!("a".repeat(size + 1));
    f.refusal(&f.actor, VERB, params.clone(), "invalid_params")
        .await;
    assert!(f.remote.state.lock().unwrap().calls.is_empty());
    assert!(!f.dir.path().join("reads").exists());
    assert_eq!(f.open().await, 1);
    params["body"] = json!("a".repeat(size));
    assert_eq!(params.to_string().len(), 1024 * 1024);
    f.call(&f.actor, VERB, params).await.unwrap();
    assert_eq!(posts(&f), 1);
}

async fn screened(visibility: &str) -> Fixture {
    Fixture::with_config(
        true,
        None,
        &[],
        || None,
        |config| {
            let write = &mut config.git_write;
            write.repositories.values_mut().next().unwrap().visibility = visibility.into();
            write.public_write_rules = vec![GitPublicWriteRule {
                id: "body_rule".into(),
                fields: vec![GitPublicWriteField::Body],
                contains: "Line Marker".into(),
                ascii_case_insensitive: true,
            }];
        },
    )
    .await
}

const REFUSED: &str = "sample prefix LINE MARKER suffix";

#[tokio::test]
async fn a44_239_public_text() {
    let f = screened("public").await;
    let n = f.open().await;
    execute(
        &f.rt,
        "CREATE TABLE observed_comment_writes (inputs TEXT, evidence TEXT)",
    )
    .await;
    for event in ["INSERT", "UPDATE"] {
        execute(
            &f.rt,
            &format!(
                "CREATE TRIGGER observe_comment_{event} AFTER {event} ON git_receipts \
             WHEN NEW.verb='git.pr_comment' BEGIN \
             INSERT INTO observed_comment_writes VALUES (NEW.inputs,NEW.result); END"
            ),
        )
        .await;
    }
    let logs = Arc::new(Mutex::new(Vec::new()));
    let capture = tracing::subscriber::set_default(LogCapture(Arc::clone(&logs)));
    let error = f
        .call(&f.actor, VERB, json!({"number":n,"body":REFUSED}))
        .await
        .unwrap_err()
        .to_string();
    drop(capture);
    let receipt = f.last(&f.actor).await;
    assert_eq!(receipt.disposition, Disposition::NotCommitted);
    assert_eq!(receipt.reason.as_deref(), Some("public_text_refused"));
    assert_eq!(
        receipt.result["refusal"],
        json!({"rule_id":"body_rule","field":"body"})
    );
    assert!(error.contains(&receipt.id) && error.contains("public_text_refused"));
    assert!(error.contains(&receipt.result["refusal"].to_string()));
    assert!(receipt.result.get("intent").is_none());
    assert!(receipt.result.get("remote_refusal").is_none());
    assert_eq!(posts(&f), 0);
    let rows =
        f.rt.sql()
            .reader()
            .await
            .unwrap()
            .query_all(SqlStatement {
                sql: "SELECT inputs,evidence FROM observed_comment_writes ORDER BY rowid".into(),
                params: vec![],
                label: Some("comment_observations".into()),
            })
            .await
            .unwrap();
    assert!(rows.len() >= 3);
    for row in &rows {
        let Some(SqlValue::Text(inputs)) = row.get("inputs") else {
            panic!("missing attempt")
        };
        assert!(serde_json::from_str::<Value>(inputs)
            .unwrap()
            .get("body")
            .is_none());
    }
    let logs = logs.lock().unwrap().join("\n");
    assert!(logs.contains(VERB));
    let events = stored_events(&f).await.join("\n");
    assert!(events.contains(VERB));
    for evidence in [
        error,
        receipt.to_value().to_string(),
        logs,
        events,
        format!("{rows:?}"),
    ] {
        for fragment in ["line marker", "sample prefix", "marker suffix", SECRET] {
            assert!(!evidence.to_ascii_lowercase().contains(fragment));
        }
    }
    f.call(&f.actor, VERB, args(n)).await.unwrap();
    assert_eq!(posts(&f), 1);
}

#[tokio::test]
async fn a44_239_only_verified_public_visibility_screens() {
    for visibility in ["private", "internal", "public"] {
        let f = screened(visibility).await;
        let n = f.open().await;
        let params = json!({"number":n,"body":REFUSED});
        if visibility == "public" {
            f.refusal(&f.reviewer, VERB, params.clone(), "not_opener")
                .await;
            f.remote.state.lock().unwrap().mismatch = Some("visibility");
            f.refusal(&f.actor, VERB, params, "repository_identity_mismatch")
                .await;
            assert_eq!(posts(&f), 0);
        } else {
            f.call(&f.actor, VERB, params).await.unwrap();
            assert_eq!(
                f.remote.state.lock().unwrap().issue_comments[&n][0]["body"],
                REFUSED
            );
        }
    }
}

#[tokio::test]
async fn a44_239_intent_failure_prevents_publication() {
    let f = Fixture::new(true, None).await;
    let n = f.open().await;
    execute(
        &f.rt,
        "CREATE TRIGGER refuse_comment_intent BEFORE UPDATE ON git_receipts \
        WHEN NEW.verb='git.pr_comment' AND json_extract(NEW.result,'$.intent')='comment_pr' \
        AND NEW.finished_at IS NULL BEGIN SELECT RAISE(ABORT,'no intent'); END",
    )
    .await;
    let before = f.remote.writes();
    f.call(&f.actor, VERB, args(n)).await.unwrap_err();
    assert_eq!(posts(&f), 0);
    assert_eq!(f.remote.writes(), before);
    let receipt = f.last(&f.actor).await;
    assert_eq!(receipt.disposition, Disposition::Unknown);
    assert_eq!(receipt.reason.as_deref(), Some("receipt_storage"));
}

#[tokio::test]
async fn a44_240_publication() {
    let f = Fixture::new(true, None).await;
    let n = f.open().await;
    let mut params = args(n);
    params["session_id"] = json!("conversation");
    let reply = f.call(&f.actor, VERB, params).await.unwrap();
    let receipt = f.last(&f.actor).await;
    assert_eq!(receipt.disposition, Disposition::Committed);
    assert_eq!(receipt.session_id.as_deref(), Some("conversation"));
    assert_eq!(receipt.result, reply);
    assert_eq!(
        reply,
        json!({"repo":f.repo,"slug":SLUG,"number":n,"head_sha":f.head,
        "comment_id":9001,"url":format!("https://github.com/{SLUG}/pull/{n}#issuecomment-9001"),
        "authority":{"source":"platform_login"},"receipt_id":receipt.id})
    );
    let valid = f.remote.state.lock().unwrap().issue_comments[&n][0].clone();
    for (path, value) in [
        (
            "/html_url",
            json!(format!(
                "https://github.com/{SLUG}/issues/{n}#issuecomment-9001"
            )),
        ),
        (
            "/html_url",
            json!(format!(
                "https://github.com/{SLUG}/pull/{n}#issuecomment-99"
            )),
        ),
        (
            "/issue_url",
            json!(format!(
                "https://api.github.com/repos/{SLUG}/issues/{}",
                n + 1
            )),
        ),
        ("/issue_url", Value::Null),
        ("/id", json!(0)),
        ("/id", json!("9001")),
        ("/body", json!(COMMENT_BODY.trim_end())),
        ("/user/login", json!("other")),
        ("status", json!(200)),
        ("lost", Value::Null),
    ] {
        {
            let mut s = f.remote.state.lock().unwrap();
            s.comment_status = 201;
            match path {
                "status" => s.comment_status = 200,
                "lost" => s.lost_ack = true,
                _ => {
                    let mut bad = valid.clone();
                    *bad.pointer_mut(path).unwrap() = value;
                    s.issue_comment_reply = Some(bad);
                }
            }
        }
        let before = posts(&f);
        let error = f
            .call(&f.actor, VERB, args(n))
            .await
            .unwrap_err()
            .to_string();
        let receipt = f.last(&f.actor).await;
        assert_eq!(receipt.disposition, Disposition::Unknown, "{path}");
        assert_eq!(receipt.result["intent"], "comment_pr");
        assert!(error.contains(&receipt.id));
        assert_eq!(posts(&f), before + 1);
        let calls = f.remote.state.lock().unwrap().calls.len();
        let observed = f
            .call(&f.actor, "git.reconcile", json!({"receipt":receipt.id}))
            .await
            .unwrap();
        assert_eq!(observed["receipt"]["disposition"], "unknown");
        assert_eq!(f.remote.state.lock().unwrap().calls.len(), calls);
    }
    f.remote.state.lock().unwrap().lost_ack = false;
    let before = posts(&f);
    set_reported_failure(
        &f,
        "POST",
        format!("repos/{SLUG}/issues/{n}/comments"),
        ApiFailure::Refused(ApiRefusal::from_response(422, b"", Some(SECRET))),
    );
    let refused = f.refusal(&f.actor, VERB, args(n), "remote_refused").await;
    assert_eq!(refused.result["remote_refusal"]["status"], 422);
    assert!(!refused.to_value().to_string().contains(SECRET));
    assert_eq!(posts(&f), before + 1);
}
