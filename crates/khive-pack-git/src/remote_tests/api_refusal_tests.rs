fn set_reported_failure(f: &Fixture, method: &'static str, path: String, failure: ApiFailure) {
    let previous = f
        .remote
        .state
        .lock()
        .unwrap()
        .reported_failures
        .insert((method, path), failure);
    assert!(
        previous.is_none(),
        "a preceding fixture answer was not consumed"
    );
}

fn open_refusal_params(f: &Fixture) -> Value {
    json!({"head":"work","base":"main","title":"Fixture","body":"","expected_head":f.head})
}

fn reported_refusal_message(error: RuntimeError) -> String {
    let message = error.to_string();
    let value =
        khive_runtime::runtime_error_value(error, khive_runtime::DomainDisposition::Unknown);
    assert_eq!(value["domain_disposition"], "not_committed");
    assert_eq!(value["message"], message);
    message
}

#[tokio::test]
async fn api_pr_open_distinguishes_refusals_and_preserves_the_receipt() {
    let f = Fixture::new(true, None).await;
    let writes = f.remote.writes();
    let mut replies = Vec::new();
    for (body, message) in [
        (
            json!({"message":"Validation Failed","errors":[{"resource":"PullRequest",
                "code":"custom","message":"A pull request already exists for o:b."}]}),
            "Validation Failed: A pull request already exists for o:b.",
        ),
        (
            json!({"message":"Validation Failed","errors":[{"resource":"PullRequest",
                "field":"head","code":"invalid"}]}),
            "Validation Failed: PullRequest head invalid",
        ),
    ] {
        set_reported_failure(
            &f,
            "POST",
            format!("repos/{SLUG}/pulls"),
            ApiFailure::Refused(ApiRefusal::from_response(
                422,
                &serde_json::to_vec(&body).unwrap(),
                Some(SECRET),
            )),
        );
        let error = f
            .call(&f.actor, "git.pr_open", open_refusal_params(&f))
            .await
            .unwrap_err();
        let error = reported_refusal_message(error);
        let receipt = f.last(&f.actor).await;
        assert!(
            error.ends_with(&format!(
                "remote_refused; receipt_id={}: step=create; status 422: {message}",
                receipt.id
            )),
            "{error}"
        );
        assert_eq!(receipt.verb, "git.pr_open");
        assert_eq!(receipt.disposition, Disposition::NotCommitted);
        assert_eq!(receipt.reason.as_deref(), Some("remote_refused"));
        assert_eq!(
            receipt.result["remote_refusal"],
            json!({"status":422,"message":message,"message_cut":false,"step":"create"}),
        );
        assert_eq!(f.remote.writes(), writes);
        replies.push(error);
    }
    assert_ne!(replies[0], replies[1]);
}

#[tokio::test]
async fn api_pr_close_keeps_status_with_no_usable_message() {
    let f = Fixture::new(true, None).await;
    let n = f.open().await;
    let writes = f.remote.writes();
    for body in ["", "not JSON", "{\"message\":\"\\u200b \\u200b\"}"] {
        set_reported_failure(
            &f,
            "PATCH",
            format!("repos/{SLUG}/pulls/{n}"),
            ApiFailure::Refused(ApiRefusal::from_response(
                404,
                body.as_bytes(),
                Some(SECRET),
            )),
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
        assert_eq!(receipt.disposition, Disposition::NotCommitted);
        assert_eq!(
            receipt.result["remote_refusal"],
            json!({"status":404,"message":null,"message_cut":false}),
        );
        assert_eq!(f.remote.writes(), writes);
        assert_eq!(f.remote.pr(n)["state"], "open");
    }
}

#[tokio::test]
async fn api_read_refusals_surface_status_but_write_no_receipt() {
    let f = Fixture::new(true, None).await;
    let n = f.open().await;
    f.policy(&f.actor, "git.pr_state", "allow").await;
    f.policy(&f.actor, "git.check_log", "allow").await;
    log_store(&f);
    log_ready(&f, b"synthetic log");
    let receipts = state_receipt_count(&f, &f.actor).await;
    let writes = f.remote.writes();

    for (status, message) in [
        (404, "Not Found"),
        (403, "Resource not accessible by integration"),
    ] {
        set_reported_failure(
            &f,
            "GET",
            format!("repos/{SLUG}/pulls/{n}"),
            ApiFailure::Refused(ApiRefusal::from_response(
                status,
                &serde_json::to_vec(&json!({"message":message})).unwrap(),
                Some(SECRET),
            )),
        );
        let error = f
            .call(&f.actor, "git.pr_state", json!({"number":n}))
            .await
            .unwrap_err();
        let error = reported_refusal_message(error);
        assert!(
            error.ends_with(&format!("remote_refused: status {status}: {message}")),
            "{error}"
        );
    }

    set_reported_failure(
        &f,
        "DOWNLOAD",
        format!("repos/{SLUG}/actions/jobs/7/logs"),
        ApiFailure::Refused(ApiRefusal::from_response(410, b"", None)),
    );
    let error = f
        .call(&f.actor, "git.check_log", json!({"check_run":7}))
        .await
        .unwrap_err();
    let error = reported_refusal_message(error);
    assert!(error.ends_with("remote_refused: status 410"), "{error}");
    assert_eq!(state_receipt_count(&f, &f.actor).await, receipts);
    assert_eq!(f.remote.writes(), writes);
}

#[tokio::test]
async fn legacy_and_ambiguous_failures_do_not_gain_api_refusal_records() {
    let f = Fixture::new(true, None).await;
    for (class, reason, disposition) in [
        (
            RemoteError::Refused,
            "remote_refused",
            Disposition::NotCommitted,
        ),
        (RemoteError::Unknown, "remote_unknown", Disposition::Unknown),
        (
            RemoteError::Unavailable,
            "remote_unavailable",
            Disposition::NotCommitted,
        ),
        (
            RemoteError::InvalidResponse,
            "remote_response",
            Disposition::NotCommitted,
        ),
        (
            RemoteError::RateLimited { reset: None },
            "remote_rate_limited",
            Disposition::NotCommitted,
        ),
    ] {
        set_reported_failure(
            &f,
            "POST",
            format!("repos/{SLUG}/pulls"),
            ApiFailure::Remote(class),
        );
        let error = f
            .call(&f.actor, "git.pr_open", open_refusal_params(&f))
            .await
            .unwrap_err();
        assert_eq!(error.batch_write_disposition(), None);
        let error = error.to_string();
        let receipt = f.last(&f.actor).await;
        assert!(
            error.ends_with(&format!("{reason}; receipt_id={}", receipt.id)),
            "{error}"
        );
        assert_eq!(receipt.disposition, disposition);
        assert!(receipt.result.get("remote_refusal").is_none());
    }

    // A successful write followed by an unacceptable reported state may have taken effect.
    f.remote.state.lock().unwrap().open_draft_reply = Some(true);
    let error = f
        .call(&f.actor, "git.pr_open", open_refusal_params(&f))
        .await
        .unwrap_err()
        .to_string();
    let receipt = f.last(&f.actor).await;
    assert!(error.contains("remote_response"), "{error}");
    assert_eq!(receipt.disposition, Disposition::Unknown);
    assert!(receipt.result.get("remote_refusal").is_none());
    assert_eq!(f.remote.writes(), 1);
}

#[tokio::test]
async fn api_refusal_cut_marker_is_reported_separately_from_the_message() {
    let f = Fixture::new(true, None).await;
    let message = "漢".repeat(1_000);
    let body = serde_json::to_vec(&json!({"message":format!("{message}字")})).unwrap();
    set_reported_failure(
        &f,
        "POST",
        format!("repos/{SLUG}/pulls"),
        ApiFailure::Refused(ApiRefusal::from_response(422, &body, Some(SECRET))),
    );
    let error = f
        .call(&f.actor, "git.pr_open", open_refusal_params(&f))
        .await
        .unwrap_err();
    let error = reported_refusal_message(error);
    let receipt = f.last(&f.actor).await;
    assert!(
        error.ends_with(&format!("status 422: {message} [cut at 1000 characters]")),
        "{error}"
    );
    assert_eq!(
        receipt.result["remote_refusal"],
        json!({"status":422,"message":message,"message_cut":true,"step":"create"}),
    );
}
