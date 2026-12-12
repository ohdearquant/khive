fn step_params(f: &Fixture, verb: &str, number: u64) -> Value {
    match verb {
        "git.pr_open" => open_refusal_params(f),
        "git.pr_review" => {
            json!({"number":number,"verdict":"comment","body":"","expected_head":f.head})
        }
        "git.pr_merge" => f.merge(number),
        _ => panic!("unlisted fixture verb"),
    }
}

async fn assert_step_refusal(
    f: &Fixture,
    actor: &str,
    verb: &str,
    params: Value,
    step: &str,
    status: u16,
    message: &str,
) {
    let writes = f.remote.writes();
    let receipts = state_receipt_count(f, actor).await;
    let error = f.call(actor, verb, params).await.unwrap_err();
    let error = reported_refusal_message(error);
    let receipt = f.last(actor).await;
    assert!(
        error.ends_with(&format!(
            "remote_refused; receipt_id={}: step={step}; status {status}: {message}",
            receipt.id
        )),
        "{error}"
    );
    assert_eq!(receipt.verb, verb);
    assert_eq!(receipt.disposition, Disposition::NotCommitted);
    assert_eq!(receipt.reason.as_deref(), Some("remote_refused"));
    assert_eq!(
        receipt.result["remote_refusal"],
        json!({"status":status,"message":message,"message_cut":false,"step":step})
    );
    assert_eq!(state_receipt_count(f, actor).await, receipts + 1);
    assert_eq!(f.remote.writes(), writes);
    assert!(f.remote.state.lock().unwrap().reported_failures.is_empty());
}

#[tokio::test]
async fn api_pr_dispatch_steps_match_replies_and_receipts_for_each_refusal_status() {
    let f = Fixture::new(true, None).await;
    let n = f.open().await;
    f.review(&f.reviewer, n).await.unwrap();
    let original = f.remote.pr(n);
    let mut phases = Vec::new();
    for verb in ["git.pr_open", "git.pr_review", "git.pr_merge"] {
        phases.push((verb, "identity_read", "GET", "user".to_owned()));
        phases.push((verb, "repository_read", "GET", format!("repos/{SLUG}")));
    }
    phases.extend([
        (
            "git.pr_open",
            "head_ref_read",
            "GET",
            format!("repos/{SLUG}/git/ref/heads/work"),
        ),
        (
            "git.pr_open",
            "create",
            "POST",
            format!("repos/{SLUG}/pulls"),
        ),
        (
            "git.pr_review",
            "pull_request_read",
            "GET",
            format!("repos/{SLUG}/pulls/{n}"),
        ),
        (
            "git.pr_review",
            "review_submit",
            "POST",
            format!("repos/{SLUG}/pulls/{n}/reviews"),
        ),
        (
            "git.pr_merge",
            "pull_request_read",
            "GET",
            format!("repos/{SLUG}/pulls/{n}"),
        ),
        (
            "git.pr_merge",
            "review_decision_read",
            "GRAPHQL",
            format!("repos/{SLUG}/pulls/{n}/review-decision"),
        ),
        (
            "git.pr_merge",
            "review_list_read",
            "GET",
            format!("repos/{SLUG}/pulls/{n}/reviews?per_page=100&page=1"),
        ),
        (
            "git.pr_merge",
            "merge",
            "PUT",
            format!("repos/{SLUG}/pulls/{n}/merge"),
        ),
    ]);
    for (verb, step, method, path) in phases {
        for status in [403, 404, 422] {
            let other = if step == "merge" { "create" } else { "merge" };
            let message = if step == "create" && status == 422 {
                format!("Validation Failed: A pull request already exists for fixture:work. Synthetic prose says step={other}.")
            } else {
                format!(
                    "Synthetic refusal prose says step={other}; that is not dispatcher evidence."
                )
            };
            set_reported_failure(
                &f,
                method,
                path.clone(),
                ApiFailure::Refused(ApiRefusal::from_response(
                    status,
                    &serde_json::to_vec(&json!({"message":message,"step":other})).unwrap(),
                    Some(SECRET),
                )),
            );
            assert_step_refusal(
                &f,
                &f.actor,
                verb,
                step_params(&f, verb, n),
                step,
                status,
                &message,
            )
            .await;
            assert_eq!(f.remote.pr(n), original);
        }
    }
}

#[tokio::test]
async fn api_installation_identity_refusals_use_the_dispatcher_identity_step() {
    let f = Fixture::new(true, None).await;
    let actor = f.app_actor("app");
    for verb in ["git.pr_open", "git.pr_review", "git.pr_merge"] {
        f.policy(&actor, verb, "allow").await;
        for status in [403, 404, 422] {
            let message = "Synthetic prose says step=merge, not an identity label.";
            set_reported_failure(
                &f,
                "GRAPHQL",
                "viewer".into(),
                ApiFailure::Refused(ApiRefusal::from_response(
                    status,
                    &serde_json::to_vec(&json!({"message":message})).unwrap(),
                    Some(INSTALLATION_SECRET),
                )),
            );
            assert_step_refusal(
                &f,
                &actor,
                verb,
                step_params(&f, verb, 1),
                "identity_read",
                status,
                message,
            )
            .await;
        }
    }
}

#[tokio::test]
async fn api_unlabelled_shared_calls_and_local_refusals_keep_their_prior_shape() {
    let f = Fixture::new(true, None).await;
    let n = f.open().await;
    for path in [
        "user".to_owned(),
        format!("repos/{SLUG}"),
        format!("repos/{SLUG}/pulls/{n}"),
    ] {
        set_reported_failure(
            &f,
            "GET",
            path,
            ApiFailure::Refused(ApiRefusal::from_response(404, b"", Some(SECRET))),
        );
        let error = f
            .call(
                &f.actor,
                "git.pr_close",
                json!({"number":n,"expected_head":f.head}),
            )
            .await
            .unwrap_err();
        let error = reported_refusal_message(error);
        let receipt = f.last(&f.actor).await;
        assert!(
            error.ends_with(&format!(
                "remote_refused; receipt_id={}: status 404",
                receipt.id
            )),
            "{error}"
        );
        assert_eq!(
            receipt.result["remote_refusal"],
            json!({"status":404,"message":null,"message_cut":false})
        );
    }
    f.policy(&f.actor, "git.pr_open", "deny").await;
    let calls = f.remote.state.lock().unwrap().calls.len();
    let error = f
        .call(&f.actor, "git.pr_open", open_refusal_params(&f))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("policy_denied"));
    assert!(!error.to_string().contains("step="));
    assert!(f
        .last(&f.actor)
        .await
        .result
        .get("remote_refusal")
        .is_none());
    assert_eq!(f.remote.state.lock().unwrap().calls.len(), calls);
}
