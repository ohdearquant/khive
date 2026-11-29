// A pull request verb proves the credential's account by the read the actor's row names:
// `GET /user` by default, the GraphQL viewer for an app installation credential.

fn open_params(f: &Fixture) -> Value {
    json!({"head":"work","base":"main","title":"Fixture","body":"","expected_head":f.head})
}

fn installation_hash() -> String {
    blake3::hash(INSTALLATION_SECRET.as_bytes())
        .to_hex()
        .to_string()
}

#[tokio::test]
async fn installation_identity_proof_reads_the_viewer_and_never_the_user_endpoint() {
    let f = Fixture::new(true, None).await;
    let app = f.app_actor("app");
    let opened = f.call(&app, "git.pr_open", open_params(&f)).await.unwrap();
    assert_eq!(opened["number"], 1);
    assert_eq!(opened["head_sha"], f.head);
    let receipt = f.last(&app).await;
    assert_eq!(receipt.disposition, Disposition::Committed);
    assert_eq!(receipt.credential["platform_identity"], "fleet-app[bot]");
    let s = f.remote.state.lock().unwrap();
    let viewer_reads: Vec<&Value> = s.calls.iter().filter(|c| c["op"] == "viewer").collect();
    assert_eq!(viewer_reads.len(), 1, "{:?}", s.calls);
    assert_eq!(viewer_reads[0]["token_hash"], installation_hash());
    assert!(
        !s.calls.iter().any(|c| c["path"] == "user"),
        "{:?}",
        s.calls
    );
    assert_eq!(s.prs.len(), 1);
}

#[tokio::test]
async fn user_identity_proof_refuses_an_installation_credential_before_any_write() {
    let f = Fixture::new(true, None).await;
    let actor = f.app_actor("app-as-user");
    f.refusal(&actor, "git.pr_open", open_params(&f), "remote_refused")
        .await;
    let s = f.remote.state.lock().unwrap();
    assert!(s
        .calls
        .iter()
        .any(|c| c["path"] == "user" && c["token_hash"] == installation_hash()));
    assert!(!s.calls.iter().any(|c| c["op"] == "viewer"));
    assert!(s.prs.is_empty());
}

#[tokio::test]
async fn installation_identity_proof_refuses_a_viewer_that_is_another_account() {
    let f = Fixture::new(true, None).await;
    let actor = f.app_actor("app-other");
    f.refusal(
        &actor,
        "git.pr_open",
        open_params(&f),
        "platform_identity_mismatch",
    )
    .await;
    let s = f.remote.state.lock().unwrap();
    assert!(s.calls.iter().any(|c| c["op"] == "viewer"));
    assert!(s.prs.is_empty());
}

#[tokio::test]
async fn installation_identity_proof_refuses_when_the_viewer_read_fails() {
    let f = Fixture::new(true, None).await;
    let app = f.app_actor("app");
    f.remote.state.lock().unwrap().api_failure = true;
    f.refusal(&app, "git.pr_open", open_params(&f), "remote_unavailable")
        .await;
    assert!(f.remote.state.lock().unwrap().prs.is_empty());
}
