fn issue_open_params() -> Value {
    json!({"title":"Issue title", "body":"Exact body\n第二行\tend\n"})
}

fn opened_issue_reply() -> Value {
    json!({"number":1,"html_url":format!("https://github.com/{SLUG}/issues/1"),
        "state":"open", "title":"Issue title", "body":issue_open_params()["body"],
        "user":{"login":"author"}})
}

#[tokio::test]
async fn a36_issue_open_has_exact_reply_and_durable_identity_without_branch_matching() {
    let f = Fixture::with_config(
        true,
        None,
        &[],
        || None,
        |config| {
            config.git_write.allowed[0].branches = vec!["unrelated-branch".into()];
        },
    )
    .await;
    let refs = git(&f.repo, &["for-each-ref"]);
    let status = git(&f.repo, &["status", "--porcelain=v1"]);
    for body in ["", "Exact body\n第二行\tend\n"] {
        let params = json!({"title":"Issue title", "body":body, "session_id":"issue-session"});
        let result = f.call(&f.actor, "git.issue_open", params).await.unwrap();
        let receipt = f.last(&f.actor).await;
        let number = result["number"].as_u64().unwrap();
        assert_eq!(
            result,
            json!({"repo":f.repo,"slug":SLUG,"number":number,
            "url":format!("https://github.com/{SLUG}/issues/{number}"),
            "state":"open","receipt_id":receipt.id})
        );
        assert_eq!(receipt.result, result);
        assert_eq!(receipt.disposition, Disposition::Committed);
        assert_eq!(receipt.session_id.as_deref(), Some("issue-session"));
        assert_eq!(receipt.inputs, json!({"title":"Issue title","body":body}));
        assert!(!receipt.to_value().to_string().contains(SECRET));
        let s = f.remote.state.lock().unwrap();
        assert_eq!(s.issues[&number]["body"], body);
        let last = s.calls.last().unwrap();
        assert_eq!(last["method"], "POST");
        assert_eq!(last["path"], format!("repos/{SLUG}/issues"));
        assert_eq!(last["body"], json!({"title":"Issue title","body":body}));
    }
    let calls = f.remote.state.lock().unwrap().calls.clone();
    assert_eq!(calls.len(), 6);
    assert_eq!(
        calls.iter().filter(|call| call["method"] == "POST").count(),
        2
    );
    assert_eq!(git(&f.repo, &["for-each-ref"]), refs);
    assert_eq!(git(&f.repo, &["status", "--porcelain=v1"]), status);
    assert_eq!(remote_head(&f.remote.bare), Some(f.base.clone()));
    let schema = f.registry.describe_verb("git.issue_open").unwrap();
    assert_eq!(
        schema["input_schema"]["required"],
        json!(["repo", "title", "body"])
    );
    assert_eq!(schema["input_schema"]["additionalProperties"], false);
}

#[tokio::test]
async fn a36_issue_open_empty_body_accepts_platform_null_but_requires_the_field() {
    for missing in [false, true] {
        let f = Fixture::new(true, None).await;
        let mut reply = opened_issue_reply();
        if missing {
            reply.as_object_mut().unwrap().remove("body");
        } else {
            reply["body"] = Value::Null;
        }
        f.remote.state.lock().unwrap().issue_open_reply = Some(reply);
        let result = f
            .call(
                &f.actor,
                "git.issue_open",
                json!({"title":"Issue title", "body":""}),
            )
            .await;
        let receipt = f.last(&f.actor).await;
        if missing {
            assert!(result.unwrap_err().to_string().contains("remote_response"));
            assert_eq!(receipt.disposition, Disposition::Unknown);
        } else {
            let opened = result.unwrap();
            assert_eq!(opened["number"], 1);
            assert_eq!(receipt.disposition, Disposition::Committed);
            assert_eq!(receipt.result, opened);
        }
        assert_eq!(receipt.inputs["body"], "");
        let calls = state_calls(&f);
        let posts: Vec<_> = calls
            .iter()
            .filter(|call| call["method"] == "POST")
            .collect();
        assert_eq!(posts.len(), 1);
        assert_eq!(posts[0]["body"], json!({"title":"Issue title", "body":""}));
        assert_eq!(f.remote.writes(), 1);
    }
}

#[tokio::test]
async fn a36_issue_open_malformed_text_and_bound_refuse_before_policy_credential_and_network() {
    let f = Fixture::new(true, None).await;
    let mut invalid = vec![
        json!({"body":""}),
        json!({"title":"x"}),
        json!({"title":"", "body":""}),
        json!({"title":" padded", "body":""}),
        json!({"title":"padded\u{2003}", "body":""}),
        json!({"title":"line\nnext", "body":""}),
        json!({"title":"NUL\u{0000}", "body":""}),
        json!({"title":1, "body":""}),
        json!({"title":null, "body":""}),
        json!({"title":"x", "body":null}),
        json!({"title":"x", "body":false}),
        json!({"title":"x", "body":"NUL\u{0000}"}),
        json!({"title":"x", "body":"", "session_id":null}),
        json!({"title":"x", "body":"", "session_id":""}),
        json!({"title":"x", "body":"a".repeat(1024 * 1024)}),
    ];
    for key in [
        "branch",
        "labels",
        "assignees",
        "milestone",
        "remote",
        "program",
        "number",
    ] {
        let mut params = issue_open_params();
        params[key] = json!("caller supplied");
        invalid.push(params);
    }
    let checks = crate::local_handlers::policy_check_count(&f.actor);
    for params in invalid {
        f.refusal(&f.actor, "git.issue_open", params, "invalid_params")
            .await;
    }
    assert_eq!(crate::local_handlers::policy_check_count(&f.actor), checks);
    assert!(f.remote.state.lock().unwrap().calls.is_empty());
    assert!(!f.dir.path().join("reads").exists());
}

#[tokio::test]
async fn a36_issue_open_repository_admission_and_own_policy_precede_credentials() {
    for case in ["unlisted", "read-only", "policy", "allowed"] {
        let f = Fixture::with_config(
            true,
            None,
            &[],
            || None,
            |config| {
                if case == "unlisted" {
                    config.git_write.allowed[0].repo = "/tmp".into();
                } else if case == "read-only" {
                    config.git_write.allowed[0].access =
                        khive_runtime::engine_config::GitRepoAccess::Read;
                    config.git_write.allowed[0].branches.clear();
                }
            },
        )
        .await;
        if case == "policy" {
            f.policy(&f.actor, "git.issue_open", "deny").await;
        }
        let checks = crate::local_handlers::policy_check_count(&f.actor);
        if case == "allowed" {
            f.call(&f.actor, "git.issue_open", issue_open_params())
                .await
                .unwrap();
        } else {
            let reason = match case {
                "unlisted" => "repo_not_allowlisted",
                "read-only" => "repo_read_only",
                _ => "policy_denied",
            };
            f.refusal(&f.actor, "git.issue_open", issue_open_params(), reason)
                .await;
            assert!(f.remote.state.lock().unwrap().calls.is_empty());
            assert!(!f.dir.path().join("reads").exists());
        }
        assert_eq!(
            crate::local_handlers::policy_check_count(&f.actor) - checks,
            usize::from(matches!(case, "policy" | "allowed"))
        );
    }
}

#[tokio::test]
async fn a36_issue_open_local_mapping_and_identity_mismatches_never_post() {
    for case in ["local", "actor", "account", "mapping", "slug", "visibility"] {
        let f = Fixture::with_config(
            true,
            None,
            &[],
            || None,
            |config| {
                if case == "actor" {
                    config.git_write.actors.clear();
                }
                let row = config.git_write.repositories.values_mut().next().unwrap();
                if case == "local" {
                    row.slug.clear();
                    row.remote = "/tmp/local-remote.git".into();
                }
                if case == "mapping" {
                    row.remote = "https://github.com/other/repository.git".into();
                }
            },
        )
        .await;
        if matches!(case, "slug" | "visibility") {
            f.remote.state.lock().unwrap().mismatch =
                Some(if case == "slug" { "slug" } else { "visibility" });
        }
        let actor = if case == "account" {
            f.app_actor("app-other")
        } else {
            f.actor.clone()
        };
        let reason = match case {
            "local" => "remote_scheme",
            "actor" => "actor_unmapped",
            "account" => "platform_identity_mismatch",
            "mapping" => "repository_identity",
            _ => "repository_identity_mismatch",
        };
        f.refusal(&actor, "git.issue_open", issue_open_params(), reason)
            .await;
        assert!(!f
            .remote
            .state
            .lock()
            .unwrap()
            .calls
            .iter()
            .any(|call| call["method"] == "POST"));
        if matches!(case, "local" | "actor") {
            assert!(!f.dir.path().join("reads").exists());
        }
    }
}

#[tokio::test]
async fn a36_issue_open_verifies_the_installation_actor_and_keeps_pr_writes_separate() {
    let f = Fixture::new(true, None).await;
    let app = f.app_actor("app");
    let opened = f
        .call(&app, "git.issue_open", issue_open_params())
        .await
        .unwrap();
    assert_eq!(opened["number"], 1);
    assert_eq!(
        f.last(&app).await.credential["platform_identity"],
        "fleet-app[bot]"
    );
    {
        let s = f.remote.state.lock().unwrap();
        assert!(s.calls.iter().any(|call| call["op"] == "viewer"));
        assert!(!s.calls.iter().any(|call| call["path"] == "user"));
        assert!(s.prs.is_empty());
    }
    let number = f.open().await;
    assert_eq!(f.remote.pr(number)["head"]["sha"], f.head);
    assert_eq!(f.remote.state.lock().unwrap().issues.len(), 1);
}

#[tokio::test]
async fn a36_issue_open_rejects_every_unverified_response_as_unknown() {
    for (pointer, value) in [
        ("/number", json!(0)),
        ("/number", json!("1")),
        ("/html_url", json!("https://github.com/wrong/repo/issues/1")),
        (
            "/html_url",
            json!(format!("https://github.com/{SLUG}/issues/2")),
        ),
        (
            "/html_url",
            json!(format!("https://github.com/{SLUG}/pull/1")),
        ),
        ("/state", json!("closed")),
        ("/title", json!("Issue title ")),
        ("/body", json!("normalized body")),
        ("/body", Value::Null),
        ("/user/login", json!("other")),
        ("/user/login", Value::Null),
        ("/pull_request", json!({})),
        ("/pull_request", json!(false)),
        ("", Value::Null),
        ("", json!([])),
    ] {
        let f = Fixture::new(true, None).await;
        let mut reply = opened_issue_reply();
        if pointer.is_empty() {
            reply = value;
        } else if pointer == "/pull_request" {
            reply["pull_request"] = value;
        } else {
            *reply.pointer_mut(pointer).unwrap() = value;
        }
        f.remote.state.lock().unwrap().issue_open_reply = Some(reply);
        let error = f
            .call(&f.actor, "git.issue_open", issue_open_params())
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains("remote_response"),
            "{pointer}: {error}"
        );
        let receipt = f.last(&f.actor).await;
        assert_eq!(receipt.disposition, Disposition::Unknown, "{pointer}");
        assert_eq!(receipt.result["intent"], "open_issue");
        assert!(!receipt.to_value().to_string().contains(SECRET));
        assert_eq!(f.remote.writes(), 1);
    }
}

#[tokio::test]
async fn a36_lost_issue_open_response_never_retries_or_searches_by_title() {
    let f = Fixture::new(true, None).await;
    f.remote.state.lock().unwrap().lost_ack = true;
    f.call(&f.actor, "git.issue_open", issue_open_params())
        .await
        .unwrap_err();
    let receipt = f.last(&f.actor).await;
    assert_eq!(receipt.disposition, Disposition::Unknown);
    let calls = f.remote.state.lock().unwrap().calls.clone();
    let reads = std::fs::read(f.dir.path().join("reads")).unwrap();
    assert_eq!(calls.len(), 3);
    assert_eq!(
        calls.iter().filter(|call| call["method"] == "POST").count(),
        1
    );
    assert_eq!(f.remote.state.lock().unwrap().issues.len(), 1);
    let result = f
        .call(&f.actor, "git.reconcile", json!({"receipt":receipt.id}))
        .await
        .unwrap();
    assert_eq!(result["receipt"]["disposition"], "unknown");
    assert_eq!(f.remote.state.lock().unwrap().calls, calls);
    assert_eq!(std::fs::read(f.dir.path().join("reads")).unwrap(), reads);
    assert_eq!(f.remote.writes(), 1);
}

#[tokio::test]
async fn a36_issue_post_refusal_and_rate_limit_are_definite_but_uncertain_errors_are_not() {
    for (remote, disposition, reason) in [
        (
            RemoteError::Refused,
            Disposition::NotCommitted,
            "remote_refused",
        ),
        (
            RemoteError::RateLimited { reset: Some(12345) },
            Disposition::NotCommitted,
            "remote_rate_limited",
        ),
        (RemoteError::Unknown, Disposition::Unknown, "remote_unknown"),
        (
            RemoteError::InvalidResponse,
            Disposition::Unknown,
            "remote_response",
        ),
        (
            RemoteError::Unavailable,
            Disposition::Unknown,
            "remote_unavailable",
        ),
    ] {
        let f = Fixture::new(true, None).await;
        f.remote.state.lock().unwrap().issue_open_error = Some(remote);
        let error = f
            .call(&f.actor, "git.issue_open", issue_open_params())
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains(reason), "{error}");
        if matches!(remote, RemoteError::RateLimited { .. }) {
            assert!(error.contains("12345"));
        }
        assert_eq!(f.last(&f.actor).await.disposition, disposition);
        assert_eq!(f.remote.state.lock().unwrap().calls.len(), 3);
    }
}

#[tokio::test]
async fn a36_caller_write_denial_precedes_even_malformed_issue_arguments() {
    let f = Fixture::new(true, None).await;
    let mut builder = VerbRegistryBuilder::new();
    builder.with_actor_id(Some(f.actor.clone()));
    builder.with_gate(Arc::new(
        khive_runtime::CallerEnrollmentGate::with_write_denials(
            vec![f.actor.clone()],
            false,
            vec![f.actor.clone()],
        ),
    ));
    builder.register(KgPack::new(f.rt.clone()));
    builder.register(ToolPack::new(f.rt.clone()));
    builder.register(GitPack::with_remote_transport(
        f.rt.clone(),
        f.remote.clone(),
    ));
    builder.with_runtime_event_store(&f.rt).unwrap();
    let registry = builder.build().unwrap();
    let checks = crate::local_handlers::policy_check_count(&f.actor);
    let before = state_receipt_count(&f, &f.actor).await;
    let error = registry
        .dispatch("git.issue_open", json!({"wrong":"shape"}))
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("deny_writes_for"), "{error}");
    assert_eq!(state_receipt_count(&f, &f.actor).await, before);
    assert_eq!(crate::local_handlers::policy_check_count(&f.actor), checks);
    assert!(f.remote.state.lock().unwrap().calls.is_empty());
    assert!(!f.dir.path().join("reads").exists());
}
