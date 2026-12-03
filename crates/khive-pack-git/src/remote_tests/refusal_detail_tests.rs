// What a refused platform request said (ADR-182 Amendment 30), read through the verbs.

fn refuse_with(f: &Fixture, method: &'static str, suffix: &str, status: u16, message: Option<&str>) {
    f.remote.state.lock().unwrap().api_refusal = Some((
        method,
        suffix.into(),
        ApiRefusal {
            status,
            message: message.map(str::to_string),
            message_cut: false,
        },
    ));
}

/// The reply text of a refused call, without the error kind's display prefix.
async fn refused(f: &Fixture, verb: &str, params: Value) -> String {
    match f.call(&f.actor, verb, params).await.unwrap_err() {
        RuntimeError::InvalidInput(message) => message,
        other => panic!("{other}"),
    }
}

#[tokio::test]
async fn remote_write_refusal_names_its_status_and_message_and_the_receipt_keeps_them() {
    let f = Fixture::new(true, None).await;
    let exists = "Validation Failed: A pull request already exists for o:b.";
    refuse_with(&f, "POST", "/pulls", 422, Some(exists));
    let error = refused(&f, "git.pr_open", open_params(&f)).await;
    let receipt = f.last(&f.actor).await;
    // 161
    assert_eq!(
        error,
        format!("remote_refused; receipt_id={}: status 422: {exists}", receipt.id)
    );
    assert_eq!(receipt.disposition, Disposition::NotCommitted);
    assert_eq!(receipt.reason.as_deref(), Some("remote_refused"));
    assert_eq!(
        receipt.result["remote_refusal"],
        json!({"status":422, "message":exists, "message_cut":false})
    );
    drop(f);
    // 171: a head that does not exist names the same status in different words.
    let f = Fixture::new(true, None).await;
    refuse_with(
        &f,
        "POST",
        "/pulls",
        422,
        Some("Validation Failed: PullRequest head invalid"),
    );
    let other = refused(&f, "git.pr_open", open_params(&f)).await;
    assert!(
        other.ends_with(": status 422: Validation Failed: PullRequest head invalid"),
        "{other}"
    );
    assert_ne!(
        other.split_once(": ").unwrap().1,
        error.split_once(": ").unwrap().1
    );
}

#[tokio::test]
async fn remote_write_refusal_without_a_message_names_the_status_alone() {
    // 163
    let f = Fixture::new(true, None).await;
    refuse_with(&f, "POST", "/pulls", 404, None);
    let error = refused(&f, "git.pr_open", open_params(&f)).await;
    let receipt = f.last(&f.actor).await;
    assert_eq!(
        error,
        format!("remote_refused; receipt_id={}: status 404", receipt.id)
    );
    assert_eq!(
        receipt.result["remote_refusal"],
        json!({"status":404, "message":null, "message_cut":false})
    );
}

#[tokio::test]
async fn remote_write_refusal_cut_message_says_so_in_the_reply() {
    let f = Fixture::new(true, None).await;
    let kept = "a".repeat(crate::remote_transport::REFUSAL_MESSAGE_LIMIT);
    f.remote.state.lock().unwrap().api_refusal = Some((
        "POST",
        "/pulls".into(),
        ApiRefusal {
            status: 422,
            message: Some(kept.clone()),
            message_cut: true,
        },
    ));
    let error = refused(&f, "git.pr_open", open_params(&f)).await;
    assert!(
        error.ends_with(&format!(": status 422: {kept} [cut at 1000 characters]")),
        "{error}"
    );
    assert_eq!(
        f.last(&f.actor).await.result["remote_refusal"]["message_cut"],
        true
    );
}

#[tokio::test]
async fn remote_read_refusal_names_its_status_and_message() {
    let f = Fixture::new(true, None).await;
    let n = f.open().await;
    f.policy(&f.actor, "git.pr_state", "allow").await;
    // 166
    refuse_with(&f, "GET", &format!("/pulls/{n}"), 404, Some("Not Found"));
    let error = refused(&f, "git.pr_state", json!({"number":n})).await;
    assert_eq!(error, "remote_refused: status 404: Not Found");
    // 172
    refuse_with(
        &f,
        "GET",
        &format!("/pulls/{n}"),
        403,
        Some("Resource not accessible by integration"),
    );
    let error = refused(&f, "git.pr_state", json!({"number":n})).await;
    assert_eq!(
        error,
        "remote_refused: status 403: Resource not accessible by integration"
    );
}

#[tokio::test]
async fn remote_unavailable_and_unrecorded_refusals_read_as_before() {
    // 167: an unavailable platform carries no status, and a transport that reports no record
    // refuses with no status.
    let f = Fixture::new(true, None).await;
    f.remote.state.lock().unwrap().api_failure = true;
    let error = f
        .call(&f.actor, "git.pr_open", open_params(&f))
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("remote_unavailable") && !error.contains("status "), "{error}");
    let receipt = f.last(&f.actor).await;
    assert!(receipt.result.get("remote_refusal").is_none(), "{:?}", receipt.result);
    drop(f);
    let f = Fixture::new(true, None).await;
    f.policy(&f.actor, "git.pr_state", "allow").await;
    let error = refused(&f, "git.pr_state", json!({"number":99})).await;
    assert_eq!(error, "remote_refused");
}
