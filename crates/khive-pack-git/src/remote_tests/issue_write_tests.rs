// git.issue_comment and git.issue_close (ADR-182 Amendment 37).

const COMMENT_BODY: &str = "Exact comment\nsecond line\tcaf\u{e9}\n";

/// An issue the platform already holds, written straight into the stand-in so that the
/// write counter starts at zero.
fn seeded_issue(f: &Fixture, n: u64, author: &str, state: &str) {
    f.remote.state.lock().unwrap().issues.insert(
        n,
        json!({"number":n, "html_url":format!("https://github.com/{SLUG}/issues/{n}"),
            "state":state, "title":"Issue title", "body":"", "user":{"login":author}}),
    );
}

/// Every call of `method` the pack sent under one issue's path.
fn issue_calls(f: &Fixture, method: &str) -> Vec<Value> {
    let prefix = format!("repos/{SLUG}/issues/");
    f.remote
        .state
        .lock()
        .unwrap()
        .calls
        .iter()
        .filter(|call| {
            call["method"] == method
                && call["path"]
                    .as_str()
                    .is_some_and(|path| path.starts_with(&prefix))
        })
        .cloned()
        .collect()
}

#[tokio::test]
async fn a37_issue_comment_posts_a_verified_comment_from_any_allowed_caller() {
    let f = Fixture::new(true, None).await;
    seeded_issue(&f, 7, "author", "open");
    // The caller did not open the issue: a comment needs only the verb's own policy.
    let result = f
        .call(
            &f.reviewer,
            "git.issue_comment",
            json!({"number":7, "body":COMMENT_BODY, "session_id":"comment-session"}),
        )
        .await
        .unwrap();
    let receipt = f.last(&f.reviewer).await;
    let id = result["comment_id"].as_u64().unwrap();
    assert!(id > 0);
    assert_eq!(
        result,
        json!({"repo":f.repo, "slug":SLUG, "number":7, "comment_id":id,
            "url":format!("https://github.com/{SLUG}/issues/7#issuecomment-{id}"),
            "receipt_id":receipt.id})
    );
    assert_eq!(receipt.result, result);
    assert_eq!(receipt.disposition, Disposition::Committed);
    assert_eq!(receipt.session_id.as_deref(), Some("comment-session"));
    assert!(!receipt.to_value().to_string().contains(SECRET));
    let posts = issue_calls(&f, "POST");
    assert_eq!(posts.len(), 1);
    assert_eq!(posts[0]["path"], format!("repos/{SLUG}/issues/7/comments"));
    assert_eq!(posts[0]["body"], json!({"body":COMMENT_BODY}));
    assert!(issue_calls(&f, "PATCH").is_empty());
    assert_eq!(f.remote.writes(), 1);
    let s = f.remote.state.lock().unwrap();
    assert_eq!(s.issue_comments[&7].len(), 1);
    assert_eq!(s.issue_comments[&7][0]["body"], COMMENT_BODY);
    assert_eq!(s.issues[&7]["state"], "open");
}

#[tokio::test]
async fn a37_a_pull_request_number_refuses_both_issue_writes_before_any_write() {
    let f = Fixture::new(true, None).await;
    let n = f.open().await;
    let writes = f.remote.writes();
    for (verb, params) in [
        (
            "git.issue_comment",
            json!({"number":n, "body":COMMENT_BODY}),
        ),
        ("git.issue_close", json!({"number":n})),
    ] {
        f.refusal(&f.actor, verb, params, "target_is_pull_request")
            .await;
    }
    assert_eq!(f.remote.writes(), writes);
    assert!(issue_calls(&f, "POST").is_empty());
    assert!(issue_calls(&f, "PATCH").is_empty());
    assert_eq!(f.remote.pr(n)["state"], "open");
}

#[tokio::test]
async fn a37_issue_close_admits_the_others_policy_and_never_closes_twice() {
    let f = Fixture::new(true, None).await;
    seeded_issue(&f, 3, "author", "open");
    let receipt = f
        .refusal(&f.reviewer, "git.issue_close", json!({"number":3}), "not_opener")
        .await;
    assert_eq!(receipt.result["authority"]["source"], "policy");
    assert_ne!(receipt.result["authority"]["policy"]["decision"], "allow");
    assert!(issue_calls(&f, "PATCH").is_empty());
    let id = f
        .policy(&f.reviewer, "git.issue_close.others", "allow")
        .await;
    let result = f
        .call(&f.reviewer, "git.issue_close", json!({"number":3}))
        .await
        .unwrap();
    let receipt = f.last(&f.reviewer).await;
    assert_eq!(result["authority"]["source"], "policy");
    assert_eq!(result["authority"]["policy"]["decision"], "allow");
    assert_eq!(result["authority"]["policy"]["id"], id);
    assert_eq!(
        result,
        json!({"repo":f.repo, "slug":SLUG, "number":3, "state":"closed",
            "state_reason":"completed", "authority":result["authority"],
            "receipt_id":receipt.id})
    );
    assert_eq!(receipt.result, result);
    assert_eq!(receipt.disposition, Disposition::Committed);
    let patches = issue_calls(&f, "PATCH");
    assert_eq!(patches.len(), 1);
    assert_eq!(patches[0]["path"], format!("repos/{SLUG}/issues/3"));
    assert_eq!(
        patches[0]["body"],
        json!({"state":"closed", "state_reason":"completed"})
    );
    assert_eq!(f.remote.state.lock().unwrap().issues[&3]["state"], "closed");
    // An issue already closed is not written again, whoever asks.
    f.refusal(&f.actor, "git.issue_close", json!({"number":3}), "issue_closed")
        .await;
    assert_eq!(issue_calls(&f, "PATCH").len(), 1);
    assert_eq!(f.remote.writes(), 1);
}

#[tokio::test]
async fn a37_issue_close_names_the_opener_evidence_it_used() {
    for case in ["platform_login", "issue_open_receipt", "another_actor"] {
        let f = Fixture::new(true, None).await;
        let n = if case == "platform_login" {
            seeded_issue(&f, 4, "author", "open");
            4
        } else {
            let opened = f
                .call(
                    &f.actor,
                    "git.issue_open",
                    json!({"title":"Issue title", "body":""}),
                )
                .await
                .unwrap();
            let n = opened["number"].as_u64().unwrap();
            // The platform names an author other than the caller's account.
            f.remote
                .state
                .lock()
                .unwrap()
                .issues
                .get_mut(&n)
                .unwrap()["user"]["login"] = json!("someone-else");
            n
        };
        if case == "another_actor" {
            // This actor's own open is the evidence; another actor's open is none.
            f.refusal(&f.reviewer, "git.issue_close", json!({"number":n}), "not_opener")
                .await;
            assert!(issue_calls(&f, "PATCH").is_empty());
            continue;
        }
        let result = f
            .call(&f.actor, "git.issue_close", json!({"number":n}))
            .await
            .unwrap();
        assert_eq!(result["authority"], json!({"source":case}), "{case}");
        assert_eq!(
            f.remote.state.lock().unwrap().issues[&n]["state_reason"],
            "completed"
        );
        assert_eq!(issue_calls(&f, "PATCH").len(), 1);
    }
}

#[tokio::test]
async fn a37_an_issue_open_receipt_for_another_platform_repository_is_no_evidence() {
    let f = Fixture::new(true, None).await;
    let mut numbers = Vec::new();
    for _ in 0..2 {
        let opened = f
            .call(
                &f.actor,
                "git.issue_open",
                json!({"title":"Issue title", "body":""}),
            )
            .await
            .unwrap();
        let n = opened["number"].as_u64().unwrap();
        // The platform names an author other than the caller's account, so only the receipt
        // can prove the opener.
        f.remote
            .state
            .lock()
            .unwrap()
            .issues
            .get_mut(&n)
            .unwrap()["user"]["login"] = json!("someone-else");
        numbers.push(n);
    }
    let (moved, kept) = (numbers[0], numbers[1]);
    // The first receipt reads as one recorded while this repository mapped to another platform
    // repository with an issue of the same number.
    let mut writer = f.rt.sql().writer().await.unwrap();
    let changed = writer
        .execute(SqlStatement {
            sql: "UPDATE git_receipts SET result=json_set(result,'$.slug','fixture/elsewhere') \
                  WHERE actor=?1 AND verb='git.issue_open' AND json_extract(result,'$.number')=?2"
                .into(),
            params: vec![
                SqlValue::Text(f.actor.clone()),
                SqlValue::Integer(i64::try_from(moved).unwrap()),
            ],
            label: Some("fixture_receipt_other_slug".into()),
        })
        .await
        .unwrap();
    assert_eq!(changed, 1);
    drop(writer);

    let receipt = f
        .refusal(&f.actor, "git.issue_close", json!({"number":moved}), "not_opener")
        .await;
    assert_eq!(receipt.result["authority"]["source"], "policy");
    assert_ne!(receipt.result["authority"]["policy"]["decision"], "allow");
    assert!(issue_calls(&f, "PATCH").is_empty());
    assert_eq!(f.remote.state.lock().unwrap().issues[&moved]["state"], "open");

    // Control: the receipt still recorded against this platform repository proves the opener.
    let result = f
        .call(&f.actor, "git.issue_close", json!({"number":kept}))
        .await
        .unwrap();
    assert_eq!(result["authority"], json!({"source":"issue_open_receipt"}));
    assert_eq!(issue_calls(&f, "PATCH").len(), 1);
}

#[tokio::test]
async fn a37_malformed_issue_write_arguments_refuse_before_policy_and_network() {
    let f = Fixture::new(true, None).await;
    seeded_issue(&f, 1, "author", "open");
    let checks = crate::local_handlers::policy_check_count(&f.actor);
    for (verb, params) in [
        ("git.issue_comment", json!({"number":1})),
        ("git.issue_comment", json!({"number":1, "body":""})),
        ("git.issue_comment", json!({"number":1, "body":"NUL\u{0000}"})),
        ("git.issue_comment", json!({"number":1, "body":null})),
        ("git.issue_comment", json!({"number":0, "body":"x"})),
        ("git.issue_comment", json!({"number":-1, "body":"x"})),
        ("git.issue_comment", json!({"body":"x"})),
        (
            "git.issue_comment",
            json!({"number":1, "body":"a".repeat(1024 * 1024)}),
        ),
        ("git.issue_comment", json!({"number":1, "body":"x", "title":"x"})),
        ("git.issue_close", json!({})),
        ("git.issue_close", json!({"number":0})),
        ("git.issue_close", json!({"number":null})),
        ("git.issue_close", json!({"number":1, "state_reason":"not_planned"})),
        ("git.issue_close", json!({"number":1, "reason":"duplicate"})),
        ("git.issue_close", json!({"number":1, "body":"x"})),
    ] {
        f.refusal(&f.actor, verb, params, "invalid_params").await;
    }
    assert_eq!(crate::local_handlers::policy_check_count(&f.actor), checks);
    assert!(f.remote.state.lock().unwrap().calls.is_empty());
}

#[tokio::test]
async fn a37_unverified_or_lost_issue_write_replies_leave_one_change_and_an_unknown_receipt() {
    let url = |n: u64, id: u64| format!("https://github.com/{SLUG}/issues/{n}#issuecomment-{id}");
    let comment_replies = vec![
        json!({"id":9001, "html_url":url(5, 9001), "body":"Exact comment\n", "user":{"login":"author"}}),
        json!({"id":9001, "html_url":url(6, 9001), "body":COMMENT_BODY, "user":{"login":"author"}}),
        json!({"id":9001, "html_url":url(5, 9002), "body":COMMENT_BODY, "user":{"login":"author"}}),
        json!({"id":9001, "html_url":"https://github.com/wrong/repo/issues/5#issuecomment-9001",
            "body":COMMENT_BODY, "user":{"login":"author"}}),
        json!({"id":9001, "html_url":url(5, 9001), "body":COMMENT_BODY, "user":{"login":"other"}}),
        json!({"id":0, "html_url":url(5, 0), "body":COMMENT_BODY, "user":{"login":"author"}}),
        json!([]),
    ];
    let close_replies = vec![
        json!({"number":5, "state":"open", "state_reason":null}),
        json!({"number":5, "state":"closed", "state_reason":"not_planned"}),
        json!({"number":6, "state":"closed", "state_reason":"completed"}),
        json!({"number":5, "state":"closed", "state_reason":"completed", "pull_request":{}}),
        Value::Null,
    ];
    let cases = comment_replies
        .into_iter()
        .map(|reply| ("git.issue_comment", Some(reply)))
        .chain([("git.issue_comment", None)])
        .chain(
            close_replies
                .into_iter()
                .map(|reply| ("git.issue_close", Some(reply))),
        )
        .chain([("git.issue_close", None)]);
    for (verb, reply) in cases {
        let f = Fixture::new(true, None).await;
        seeded_issue(&f, 5, "author", "open");
        let lost = reply.is_none();
        {
            let mut s = f.remote.state.lock().unwrap();
            match reply {
                Some(reply) if verb == "git.issue_comment" => s.issue_comment_reply = Some(reply),
                Some(reply) => s.issue_close_reply = Some(reply),
                None => s.lost_ack = true,
            }
        }
        let (params, method, intent) = if verb == "git.issue_comment" {
            (
                json!({"number":5, "body":COMMENT_BODY}),
                "POST",
                "comment_issue",
            )
        } else {
            (json!({"number":5}), "PATCH", "close_issue")
        };
        let error = f.call(&f.actor, verb, params).await.unwrap_err().to_string();
        let receipt = f.last(&f.actor).await;
        assert_eq!(receipt.disposition, Disposition::Unknown, "{verb}: {error}");
        assert_eq!(receipt.result["intent"], intent, "{verb}: {error}");
        assert!(!receipt.to_value().to_string().contains(SECRET));
        assert_eq!(f.remote.writes(), 1, "{verb}: {error}");
        assert_eq!(issue_calls(&f, method).len(), 1, "{verb}: {error}");
        if lost {
            let calls = f.remote.state.lock().unwrap().calls.clone();
            let result = f
                .call(&f.actor, "git.reconcile", json!({"receipt":receipt.id}))
                .await
                .unwrap();
            assert_eq!(result["receipt"]["disposition"], "unknown");
            assert_eq!(f.remote.state.lock().unwrap().calls, calls);
            assert_eq!(f.remote.writes(), 1);
        }
    }
}
