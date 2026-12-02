// git.pr_ready, and git.pr_open with draft (ADR-182 Amendment 28).

/// The mutation the pack sends, pinned here so a change to it fails a test.
const READY_MUTATION: &str = "mutation($id: ID!) { markPullRequestReadyForReview(input: {pullRequestId: $id}) { pullRequest { number isDraft headRefOid } } }";

fn ready(f: &Fixture, n: u64) -> Value {
    json!({"number":n, "expected_head":f.head})
}

fn draft_open_params(f: &Fixture, draft: Option<Value>) -> Value {
    let mut params =
        json!({"head":"work","base":"main","title":"Fixture","body":"","expected_head":f.head});
    if let Some(draft) = draft {
        params["draft"] = draft;
    }
    params
}

async fn open_draft(f: &Fixture) -> u64 {
    f.call(
        &f.actor,
        "git.pr_open",
        draft_open_params(f, Some(json!(true))),
    )
    .await
    .unwrap()["number"]
        .as_u64()
        .unwrap()
}

fn ready_mutations(f: &Fixture) -> Vec<Value> {
    f.remote
        .state
        .lock()
        .unwrap()
        .calls
        .iter()
        .filter(|call| call["path"] == "graphql")
        .cloned()
        .collect()
}

fn last_open_request(f: &Fixture) -> Value {
    f.remote
        .state
        .lock()
        .unwrap()
        .calls
        .iter()
        .rev()
        .find(|call| call["method"] == "POST" && call["path"] == format!("repos/{SLUG}/pulls"))
        .cloned()
        .expect("a pull request open call")["body"]
        .clone()
}

#[tokio::test]
async fn draft_true_opens_a_draft_and_false_or_absent_sends_the_request_unchanged() {
    for (draft, expected) in [
        (Some(json!(true)), true),
        (Some(json!(false)), false),
        (None, false),
    ] {
        let f = Fixture::new(true, None).await;
        let result = f
            .call(
                &f.actor,
                "git.pr_open",
                draft_open_params(&f, draft.clone()),
            )
            .await
            .unwrap();
        let n = result["number"].as_u64().unwrap();
        assert_eq!(result["draft"], expected, "{draft:?}");
        assert_eq!(result["head_sha"], f.head);
        assert_eq!(f.remote.pr(n)["draft"] == true, expected, "{draft:?}");
        let sent = last_open_request(&f);
        if expected {
            assert_eq!(sent["draft"], true);
        } else {
            assert!(sent.get("draft").is_none(), "{draft:?}: {sent}");
        }
        let receipt = f.last(&f.actor).await;
        assert_eq!(receipt.verb, "git.pr_open");
        assert_eq!(receipt.disposition, Disposition::Committed);
        assert_eq!(receipt.result["draft"], expected);
    }
}

#[tokio::test]
async fn a_draft_that_is_not_a_boolean_refuses_before_any_platform_call() {
    let f = Fixture::new(true, None).await;
    let calls = f.remote.state.lock().unwrap().calls.len();
    let writes = f.remote.writes();
    for draft in [Value::Null, json!("true"), json!(1), json!([true])] {
        let error = f
            .call(
                &f.actor,
                "git.pr_open",
                draft_open_params(&f, Some(draft.clone())),
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("invalid_params"), "{draft}: {error}");
    }
    assert_eq!(f.remote.state.lock().unwrap().calls.len(), calls);
    assert_eq!(f.remote.writes(), writes);
    assert!(f.remote.state.lock().unwrap().prs.is_empty());
}

#[tokio::test]
async fn an_open_reply_reporting_another_draft_state_leaves_the_receipt_unknown() {
    for (draft, reported) in [
        (Some(json!(true)), false),
        (None, true),
        (Some(json!(false)), true),
    ] {
        let f = Fixture::new(true, None).await;
        f.remote.state.lock().unwrap().open_draft_reply = Some(reported);
        assert!(f
            .call(
                &f.actor,
                "git.pr_open",
                draft_open_params(&f, draft.clone())
            )
            .await
            .is_err());
        let receipt = f.last(&f.actor).await;
        assert_eq!(receipt.disposition, Disposition::Unknown, "{draft:?}");
        assert_eq!(
            receipt.reason.as_deref(),
            Some("remote_response"),
            "{draft:?}"
        );
        assert_eq!(receipt.result["draft"], reported);
    }
}

#[tokio::test]
async fn the_opener_marks_a_draft_ready_with_one_fixed_mutation() {
    let f = Fixture::new(true, None).await;
    let n = open_draft(&f).await;
    let before = f.remote.writes();
    let result = f
        .call(&f.actor, "git.pr_ready", ready(&f, n))
        .await
        .unwrap();
    assert_eq!(result["number"], n);
    assert_eq!(result["head_sha"], f.head);
    assert_eq!(result["draft"], false);
    assert_eq!(result["authority"], json!({"source":"platform_login"}));
    assert_eq!(f.remote.writes(), before + 1);
    assert_eq!(f.remote.pr(n)["draft"], false);
    let sent = ready_mutations(&f);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["method"], "POST");
    // The document is the pack's constant; its only variable is the node id the pack read.
    assert_eq!(
        sent[0]["body"],
        json!({"query":READY_MUTATION, "variables":{"id":format!("PR_fixture_{n}")}})
    );
    let receipt = f.last(&f.actor).await;
    assert_eq!(receipt.verb, "git.pr_ready");
    assert_eq!(receipt.disposition, Disposition::Committed);
    assert_eq!(receipt.result["draft"], false);
}

#[tokio::test]
async fn only_an_open_draft_can_be_marked_ready() {
    // Opened ready: there is no successful no-op.
    let f = Fixture::new(true, None).await;
    let n = f.open().await;
    f.refusal(
        &f.actor,
        "git.pr_ready",
        ready(&f, n),
        "pull_request_not_draft",
    )
    .await;
    drop(f);
    // Marked ready once: the second call refuses.
    let f = Fixture::new(true, None).await;
    let n = open_draft(&f).await;
    f.call(&f.actor, "git.pr_ready", ready(&f, n))
        .await
        .unwrap();
    f.refusal(
        &f.actor,
        "git.pr_ready",
        ready(&f, n),
        "pull_request_not_draft",
    )
    .await;
    drop(f);
    // A closed draft and a merged one.
    for merged in [false, true] {
        let f = Fixture::new(true, None).await;
        let n = open_draft(&f).await;
        {
            let mut s = f.remote.state.lock().unwrap();
            let pr = s.prs.get_mut(&n).unwrap();
            pr["state"] = json!("closed");
            pr["merged"] = json!(merged);
        }
        f.refusal(
            &f.actor,
            "git.pr_ready",
            ready(&f, n),
            "pull_request_closed",
        )
        .await;
        assert!(ready_mutations(&f).is_empty());
    }
}

#[tokio::test]
async fn a_caller_who_did_not_open_the_draft_needs_the_others_policy() {
    let f = Fixture::new(true, None).await;
    let n = open_draft(&f).await;
    let receipt = f
        .refusal(&f.reviewer, "git.pr_ready", ready(&f, n), "not_opener")
        .await;
    assert_eq!(receipt.result["authority"]["source"], "policy");
    assert_ne!(receipt.result["authority"]["policy"]["decision"], "allow");
    assert!(ready_mutations(&f).is_empty());
    let id = f.policy(&f.reviewer, "git.pr_ready.others", "allow").await;
    let result = f
        .call(&f.reviewer, "git.pr_ready", ready(&f, n))
        .await
        .unwrap();
    assert_eq!(result["authority"]["source"], "policy");
    assert_eq!(result["authority"]["policy"]["id"], id);
    assert_eq!(f.remote.pr(n)["draft"], false);
}

#[tokio::test]
async fn a_stale_expected_head_refuses_before_the_mutation() {
    let f = Fixture::new(true, None).await;
    let n = open_draft(&f).await;
    let mut params = ready(&f, n);
    params["expected_head"] = json!(f.base);
    f.refusal(&f.actor, "git.pr_ready", params, "expected_head_mismatch")
        .await;
    assert!(ready_mutations(&f).is_empty());
    assert_eq!(f.remote.pr(n)["draft"], true);
}

#[tokio::test]
async fn a_reply_that_does_not_show_the_draft_ready_at_the_head_leaves_the_receipt_unknown() {
    let shown = |n: u64, draft: Value, head: Value| {
        json!({"data":{"markPullRequestReadyForReview":{"pullRequest":{
            "number":n,"isDraft":draft,"headRefOid":head}}}})
    };
    for case in 0..6 {
        let f = Fixture::new(true, None).await;
        let n = open_draft(&f).await;
        let reply = match case {
            0 => shown(n, json!(true), json!(f.head)),
            1 => shown(99, json!(false), json!(f.head)),
            2 => shown(n, Value::Null, json!(f.head)),
            3 => shown(n, json!(false), json!("not-a-commit")),
            4 => {
                let mut reply = shown(n, json!(false), json!(f.head));
                reply["errors"] = json!([{"message":"fixture"}]);
                reply
            }
            _ => json!({"data":null}),
        };
        f.remote.state.lock().unwrap().graphql_reply = Some(reply.clone());
        assert!(f
            .call(&f.actor, "git.pr_ready", ready(&f, n))
            .await
            .is_err());
        let receipt = f.last(&f.actor).await;
        assert_eq!(receipt.disposition, Disposition::Unknown, "{reply}");
        assert_eq!(
            receipt.reason.as_deref(),
            Some("remote_response"),
            "{reply}"
        );
        assert_eq!(ready_mutations(&f).len(), 1);
    }
}

#[tokio::test]
async fn a_head_that_moves_during_the_mutation_leaves_the_receipt_unknown() {
    let f = Fixture::new(true, None).await;
    let n = open_draft(&f).await;
    f.remote.state.lock().unwrap().merge_race = Some(f.middle.clone());
    assert!(f
        .call(&f.actor, "git.pr_ready", ready(&f, n))
        .await
        .is_err());
    let receipt = f.last(&f.actor).await;
    assert_eq!(receipt.disposition, Disposition::Unknown);
    assert_eq!(receipt.reason.as_deref(), Some("changed_head_mismatch"));
    assert_eq!(receipt.result["head_sha"], f.middle);
    drop(f);
    // A lost reply cannot show the write either way.
    let f = Fixture::new(true, None).await;
    let n = open_draft(&f).await;
    f.remote.state.lock().unwrap().lost_ack = true;
    assert!(f
        .call(&f.actor, "git.pr_ready", ready(&f, n))
        .await
        .is_err());
    let receipt = f.last(&f.actor).await;
    assert_eq!(receipt.disposition, Disposition::Unknown);
    assert_eq!(f.remote.pr(n)["draft"], false);
}
