// git.pr_update_branch (ADR-182 Amendment 42).

fn update(f: &Fixture, n: u64) -> Value {
    json!({"number":n, "expected_head":f.head})
}

/// Opens a pull request whose base the platform reports at `f.base`.
async fn open_behind(f: &Fixture) -> u64 {
    let n = f.open().await;
    f.remote.state.lock().unwrap().prs.get_mut(&n).unwrap()["base"]["sha"] = json!(f.base);
    n
}

/// The update requests sent, then the pull request reads and the commit reads after the first.
fn after_update(f: &Fixture, n: u64) -> (usize, usize, usize) {
    let calls = f.remote.state.lock().unwrap().calls.clone();
    let put = format!("repos/{SLUG}/pulls/{n}/update-branch");
    let is_put = |call: &Value| call["method"] == "PUT" && call["path"] == put;
    let puts = calls.iter().filter(|call| is_put(call)).count();
    let start = calls
        .iter()
        .position(is_put)
        .map_or(calls.len(), |index| index + 1);
    let pull = format!("repos/{SLUG}/pulls/{n}");
    let commits = format!("repos/{SLUG}/commits/");
    let reads = calls[start..]
        .iter()
        .filter(|call| call["method"] == "GET" && call["path"] == pull)
        .count();
    let commit_reads = calls[start..]
        .iter()
        .filter(|call| {
            call["method"] == "GET"
                && call["path"]
                    .as_str()
                    .is_some_and(|path| path.starts_with(&commits))
        })
        .count();
    (puts, reads, commit_reads)
}

#[tokio::test]
async fn the_opener_updates_the_branch_and_the_receipt_commits_on_its_two_parents() {
    let f = Fixture::new(true, None).await;
    let n = open_behind(&f).await;
    let writes = f.remote.writes();
    let result = f
        .call(&f.actor, "git.pr_update_branch", update(&f, n))
        .await
        .unwrap();
    assert_eq!(result["number"], n);
    assert_eq!(result["slug"], SLUG);
    assert_eq!(result["previous_head"], f.head);
    assert_eq!(result["head_sha"], "e".repeat(40));
    assert_eq!(result["base_sha"], f.base);
    assert_eq!(result["authority"], json!({"source":"platform_login"}));
    assert_eq!(f.remote.writes(), writes + 1);
    let put = f
        .remote
        .state
        .lock()
        .unwrap()
        .calls
        .iter()
        .find(|call| call["method"] == "PUT")
        .cloned()
        .expect("one PUT");
    assert_eq!(put["path"], format!("repos/{SLUG}/pulls/{n}/update-branch"));
    assert_eq!(put["body"], json!({"expected_head_sha":f.head}));
    assert_eq!(after_update(&f, n), (1, 1, 1));
    let receipt = f.last(&f.actor).await;
    assert_eq!(receipt.verb, "git.pr_update_branch");
    assert_eq!(receipt.disposition, Disposition::Committed);
    assert_eq!(result["receipt_id"], receipt.id);
    assert_eq!(result["repo"], receipt.repo);
}

#[tokio::test]
async fn a_caller_who_did_not_open_the_pull_request_needs_the_update_policy() {
    let f = Fixture::new(true, None).await;
    let n = open_behind(&f).await;
    let receipt = f
        .refusal(&f.reviewer, "git.pr_update_branch", update(&f, n), "not_opener")
        .await;
    assert_eq!(receipt.result["authority"]["source"], "policy");
    assert_ne!(receipt.result["authority"]["policy"]["decision"], "allow");
    assert_eq!(after_update(&f, n).0, 0);
    // Control: the same call succeeds once the policy row allows it, and names that row.
    let id = f
        .policy(&f.reviewer, "git.pr_update_branch.others", "allow")
        .await;
    let result = f
        .call(&f.reviewer, "git.pr_update_branch", update(&f, n))
        .await
        .unwrap();
    assert_eq!(result["authority"]["source"], "policy");
    assert_eq!(result["authority"]["policy"]["decision"], "allow");
    assert_eq!(result["authority"]["policy"]["id"], id);
    assert_eq!(after_update(&f, n).0, 1);
}

#[tokio::test]
async fn a_pr_open_receipt_admits_the_opener_when_the_platform_login_differs() {
    let f = Fixture::new(true, None).await;
    f.remote.state.lock().unwrap().author = "third".into();
    let n = open_behind(&f).await;
    let result = f
        .call(&f.actor, "git.pr_update_branch", update(&f, n))
        .await
        .unwrap();
    assert_eq!(result["authority"], json!({"source":"pr_open_receipt"}));
}

#[tokio::test]
async fn a_closed_pull_request_a_stale_head_and_a_head_in_a_fork_refuse_before_any_write() {
    let f = Fixture::new(true, None).await;
    let n = open_behind(&f).await;
    let mut stale = update(&f, n);
    stale["expected_head"] = json!(f.base);
    f.refusal(&f.actor, "git.pr_update_branch", stale, "expected_head_mismatch")
        .await;
    for merged in [false, true] {
        {
            let mut s = f.remote.state.lock().unwrap();
            let pr = s.prs.get_mut(&n).unwrap();
            pr["state"] = json!("closed");
            pr["merged"] = json!(merged);
        }
        f.refusal(&f.actor, "git.pr_update_branch", update(&f, n), "pull_request_closed")
            .await;
    }
    for repo in [json!({"full_name":"fork/project"}), Value::Null] {
        {
            let mut s = f.remote.state.lock().unwrap();
            let pr = s.prs.get_mut(&n).unwrap();
            pr["state"] = json!("open");
            pr["merged"] = json!(false);
            pr["head"]["repo"] = repo;
        }
        f.refusal(&f.actor, "git.pr_update_branch", update(&f, n), "head_in_fork")
            .await;
        // The fork check comes before the opener check.
        f.refusal(&f.reviewer, "git.pr_update_branch", update(&f, n), "head_in_fork")
            .await;
    }
    assert_eq!(after_update(&f, n).0, 0);
    let calls = f.remote.state.lock().unwrap().calls.len();
    for params in [
        json!({"number":0, "expected_head":f.head}),
        json!({"number":n, "expected_head":&f.head[..12]}),
        json!({"number":n, "expected_head":f.head, "base":"main"}),
    ] {
        let error = f
            .call(&f.actor, "git.pr_update_branch", params.clone())
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("invalid_params"), "{params}: {error}");
    }
    assert_eq!(f.remote.state.lock().unwrap().calls.len(), calls);
}

#[tokio::test]
async fn an_accepted_update_whose_head_never_moves_stays_unknown_after_five_reads() {
    // Also the shape of a conflict the platform accepts with a 202 and never applies.
    let f = Fixture::new(true, None).await;
    let n = open_behind(&f).await;
    f.remote.state.lock().unwrap().update_move_on_read = None;
    let error = f
        .call(&f.actor, "git.pr_update_branch", update(&f, n))
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("head_not_moved"), "{error}");
    let receipt = f.last(&f.actor).await;
    assert!(error.contains(&receipt.id), "{error}");
    assert_eq!(receipt.disposition, Disposition::Unknown);
    assert_eq!(receipt.reason.as_deref(), Some("head_not_moved"));
    assert_eq!(receipt.result["last_read_head"], f.head);
    assert_eq!(receipt.result["previous_head"], f.head);
    assert_eq!(after_update(&f, n), (1, 5, 0));
}

#[tokio::test]
async fn a_head_that_moves_on_the_third_read_stops_the_reads_there() {
    let f = Fixture::new(true, None).await;
    let n = open_behind(&f).await;
    f.remote.state.lock().unwrap().update_move_on_read = Some(3);
    let result = f
        .call(&f.actor, "git.pr_update_branch", update(&f, n))
        .await
        .unwrap();
    assert_eq!(result["head_sha"], "e".repeat(40));
    assert_eq!(after_update(&f, n), (1, 3, 1));
}

#[tokio::test]
async fn a_new_head_without_the_expected_two_parents_stays_unknown() {
    for case in ["one", "three", "first", "second", "unread"] {
        let f = Fixture::new(true, None).await;
        let n = open_behind(&f).await;
        let parents = match case {
            "one" => Some(vec![f.head.clone()]),
            "three" => Some(vec![f.head.clone(), f.base.clone(), f.middle.clone()]),
            // Someone else's push between the request and the read lands here too.
            "first" => Some(vec![f.middle.clone(), f.base.clone()]),
            "second" => Some(vec![f.head.clone(), f.middle.clone()]),
            _ => None,
        };
        {
            let mut s = f.remote.state.lock().unwrap();
            s.update_parents = parents.clone();
            s.update_commit_read_fails = parents.is_none();
        }
        let error = f
            .call(&f.actor, "git.pr_update_branch", update(&f, n))
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("parents_mismatch"), "{case}: {error}");
        let receipt = f.last(&f.actor).await;
        assert_eq!(receipt.disposition, Disposition::Unknown, "{case}");
        assert_eq!(receipt.reason.as_deref(), Some("parents_mismatch"), "{case}");
        assert_eq!(receipt.result["head_sha"], "e".repeat(40), "{case}");
        assert_eq!(receipt.result["base_sha"], f.base, "{case}");
        assert_eq!(receipt.result["parents"], json!(parents), "{case}");
        assert_eq!(after_update(&f, n), (1, 1, 1), "{case}");
    }
}

#[tokio::test]
async fn a_refused_update_is_not_committed_and_carries_the_platform_status() {
    let f = Fixture::new(true, None).await;
    let n = open_behind(&f).await;
    let path = format!("repos/{SLUG}/pulls/{n}/update-branch");
    for (status, message) in [
        (422, "merge conflict between base and head"),
        (422, "expected head sha didn't match current head ref."),
        (403, "Resource not accessible by integration"),
    ] {
        set_reported_failure(
            &f,
            "PUT",
            path.clone(),
            ApiFailure::Refused(ApiRefusal::from_response(
                status,
                &serde_json::to_vec(&json!({"message":message})).unwrap(),
                Some(SECRET),
            )),
        );
        let receipt = f
            .refusal(&f.actor, "git.pr_update_branch", update(&f, n), "remote_refused")
            .await;
        assert_eq!(receipt.reason.as_deref(), Some("remote_refused"));
        assert_eq!(receipt.result["remote_refusal"]["status"], status);
        assert_eq!(receipt.result["remote_refusal"]["message"], message);
    }
    assert_eq!(f.remote.pr(n)["head"]["sha"], f.head);
}

#[tokio::test]
async fn a_lost_reply_or_another_success_status_stays_unknown_with_one_request() {
    for (lost, status, reason) in [(true, 202, "remote_unknown"), (false, 200, "remote_response")] {
        let f = Fixture::new(true, None).await;
        let n = open_behind(&f).await;
        {
            let mut s = f.remote.state.lock().unwrap();
            s.lost_ack = lost;
            s.update_status = status;
        }
        assert!(f
            .call(&f.actor, "git.pr_update_branch", update(&f, n))
            .await
            .is_err());
        let receipt = f.last(&f.actor).await;
        assert_eq!(receipt.disposition, Disposition::Unknown, "{reason}");
        assert_eq!(receipt.reason.as_deref(), Some(reason));
        assert_eq!(after_update(&f, n), (1, 0, 0), "{reason}");
    }
}

/// When each read after the update started, in seconds after the request on the update's clock.
fn read_offsets(f: &Fixture) -> Vec<u64> {
    f.remote
        .state
        .lock()
        .unwrap()
        .update_read_at
        .iter()
        .map(std::time::Duration::as_secs)
        .collect()
}

#[tokio::test]
async fn a_read_that_overruns_its_slot_delays_the_later_reads_and_skips_none() {
    for (secs, offsets) in [
        // Control: reads that answer at once land on their slots.
        (vec![], vec![1, 2, 4, 8, 15]),
        // The first read takes 20 seconds, past every later slot, and each slot still reads.
        (vec![20], vec![1, 21, 21, 21, 21]),
    ] {
        let f = Fixture::new(true, None).await;
        let n = open_behind(&f).await;
        {
            let mut s = f.remote.state.lock().unwrap();
            s.update_move_on_read = None;
            s.update_read_secs = secs;
        }
        let error = f
            .call(&f.actor, "git.pr_update_branch", update(&f, n))
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("head_not_moved"), "{offsets:?}: {error}");
        assert_eq!(read_offsets(&f), offsets);
        assert_eq!(after_update(&f, n), (1, 5, 0), "{offsets:?}");
        let receipt = f.last(&f.actor).await;
        assert_eq!(receipt.disposition, Disposition::Unknown, "{offsets:?}");
        assert_eq!(receipt.reason.as_deref(), Some("head_not_moved"));
    }
}

#[tokio::test]
async fn reads_that_each_take_the_whole_call_limit_still_end_on_the_parents_verdict() {
    for wrong_parents in [false, true] {
        let f = Fixture::new(true, None).await;
        let n = open_behind(&f).await;
        {
            let mut s = f.remote.state.lock().unwrap();
            s.update_move_on_read = Some(5);
            s.update_read_secs = vec![crate::remote_transport::CALL_SECONDS; 5];
            if wrong_parents {
                s.update_parents = Some(vec![f.middle.clone(), f.base.clone()]);
            }
        }
        let reply = f
            .call(&f.actor, "git.pr_update_branch", update(&f, n))
            .await;
        let sent = f.remote.state.lock().unwrap().update_sent_at.unwrap();
        assert_eq!(read_offsets(&f), [1, 61, 121, 181, 241]);
        // The fifth read ends 301 seconds after the request; this platform reads the commit at once.
        assert_eq!((clock::now() - sent).as_secs(), 301);
        assert_eq!(after_update(&f, n), (1, 5, 1));
        let receipt = f.last(&f.actor).await;
        if wrong_parents {
            let error = reply.unwrap_err().to_string();
            assert!(error.contains("parents_mismatch"), "{error}");
            assert_eq!(receipt.disposition, Disposition::Unknown);
        } else {
            assert_eq!(reply.unwrap()["head_sha"], "e".repeat(40));
            assert_eq!(receipt.disposition, Disposition::Committed);
        }
    }
}

#[tokio::test]
async fn a_handler_cut_after_the_request_leaves_the_receipt_it_persisted_before_sending() {
    let f = Fixture::new(true, None).await;
    let n = open_behind(&f).await;
    f.remote.state.lock().unwrap().update_read_hangs = true;
    let writes = f.remote.writes();
    {
        let call = f.call(&f.actor, "git.pr_update_branch", update(&f, n));
        tokio::pin!(call);
        // Drive the call until its first read after the request hangs, then drop it there, as a
        // process exit or a cancelled in-process call would.
        while f.remote.state.lock().unwrap().update_read_at.is_empty() {
            tokio::select! {
                biased;
                reply = &mut call => panic!("the call returned while its read hangs: {reply:?}"),
                () = tokio::task::yield_now() => {}
            }
        }
    }
    assert_eq!(f.remote.writes(), writes + 1);
    assert_eq!(after_update(&f, n), (1, 1, 0));
    let receipt = f.last(&f.actor).await;
    assert_eq!(receipt.verb, "git.pr_update_branch");
    assert_eq!(receipt.disposition, Disposition::Unknown);
    assert_eq!(receipt.reason, None);
    assert_eq!(receipt.finished_at, None);
    assert_eq!(
        receipt.result,
        json!({"repo":receipt.repo, "slug":SLUG, "number":n, "previous_head":f.head,
            "authority":{"source":"platform_login"}})
    );
}
