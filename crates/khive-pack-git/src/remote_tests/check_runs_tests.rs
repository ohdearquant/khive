fn runs_calls(f: &Fixture) -> Vec<Value> {
    f.remote.state.lock().unwrap().calls.clone()
}

fn runs_paths(calls: &[Value]) -> Vec<String> {
    calls
        .iter()
        .map(|call| call["path"].as_str().unwrap().to_owned())
        .collect()
}

fn runs_ref(branch: &str, sha: &str) -> Value {
    json!({"ref":format!("refs/heads/{branch}"),"object":{"type":"commit","sha":sha}})
}

fn runs_branch(f: &Fixture, branch: &str, reply: Value) {
    f.remote
        .state
        .lock()
        .unwrap()
        .refs
        .insert(branch.to_owned(), reply);
}

#[tokio::test]
async fn remote_check_runs_finds_a_push_only_run_by_branch_and_its_log_reads() {
    let f = Fixture::new(true, None).await;
    log_store(&f);
    log_ready(&f, b"step 1\nerror: failed\n");
    // The platform names the pushed commit; nothing here opened a pull request for it.
    let pushed = "C".repeat(40);
    let commit = "c".repeat(40);
    runs_branch(&f, "main", runs_ref("main", &pushed));
    f.policy(&f.actor, "git.check_runs", "allow").await;
    f.policy(&f.actor, "git.check_log", "allow").await;
    let writes = f.remote.writes();
    let receipts = state_receipt_count(&f, &f.actor).await;
    let refs = git(&f.repo, &["for-each-ref"]);
    let before = runs_calls(&f).len();

    let reply = f
        .call(&f.actor, "git.check_runs", json!({"branch":"main"}))
        .await
        .unwrap();

    let mut keys: Vec<&str> = reply
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        ["branch", "checks", "commit", "gate", "repo", "slug", "text_altered"]
    );
    assert_eq!(reply["slug"], SLUG);
    assert_eq!(reply["gate"]["decision"], "allow");
    assert_eq!(reply["commit"], commit);
    assert_eq!(reply["branch"], "main");
    assert_eq!(reply["checks"]["head_sha"], commit);
    assert_eq!(reply["checks"]["total"], 1);
    assert_eq!(reply["checks"]["truncated"], false);
    assert_eq!(reply["checks"]["conclusions"], Value::Null);
    assert_eq!(reply["checks"]["counts"], json!({"failure":1}));
    assert_eq!(reply["checks"]["runs"][0]["id"], 7);
    assert_eq!(reply["checks"]["runs"][0]["name"], "CI / test (linux)");
    assert_eq!(reply["checks"]["runs"][0]["conclusion"], "failure");
    assert_eq!(reply["text_altered"], false);

    // Three reads, each a GET under the caller's own credential: the repository, the branch
    // read once by its exact name, and the runs at the commit that read returned.
    let calls = runs_calls(&f)[before..].to_vec();
    assert_eq!(
        runs_paths(&calls),
        [
            format!("repos/{SLUG}"),
            format!("repos/{SLUG}/git/ref/heads/main"),
            format!("repos/{SLUG}/commits/{commit}/check-runs?per_page=100&page=1"),
        ]
    );
    let token = blake3::hash(SECRET.as_bytes()).to_hex().to_string();
    for call in &calls {
        assert_eq!(call["method"], "GET", "{call}");
        assert_eq!(call["token_hash"], token);
    }
    // Nothing written: no platform write, no receipt, no ref.
    assert_eq!(f.remote.writes(), writes);
    assert_eq!(state_receipt_count(&f, &f.actor).await, receipts);
    assert_eq!(git(&f.repo, &["for-each-ref"]), refs);

    // The id goes to the log read unchanged.
    let log = f
        .call(
            &f.actor,
            "git.check_log",
            json!({"check_run":reply["checks"]["runs"][0]["id"]}),
        )
        .await
        .unwrap();
    assert_eq!(log["check_run"]["id"], 7);
    assert_eq!(log["complete"], true);

    // The same commit named directly, in upper case, gives the same runs and reads no branch.
    let before = runs_calls(&f).len();
    let direct = f
        .call(&f.actor, "git.check_runs", json!({"commit":pushed}))
        .await
        .unwrap();
    assert_eq!(direct["commit"], commit);
    assert_eq!(direct["branch"], Value::Null);
    assert_eq!(direct["checks"], reply["checks"]);
    assert_eq!(
        runs_paths(&runs_calls(&f)[before..]),
        [
            format!("repos/{SLUG}"),
            format!("repos/{SLUG}/commits/{commit}/check-runs?per_page=100&page=1"),
        ]
    );
}

#[tokio::test]
async fn remote_check_runs_reports_unfinished_and_failing_runs_and_filters_after_counting() {
    let f = Fixture::new(true, None).await;
    f.policy(&f.actor, "git.check_runs", "allow").await;
    f.remote.state.lock().unwrap().check_runs = vec![
        state_check_run("build", "completed", json!("success")),
        state_check_run("test", "completed", json!("failure")),
        state_check_run("coverage", "queued", Value::Null),
    ];
    let commit = "d".repeat(40);
    let all = f
        .call(&f.actor, "git.check_runs", json!({"commit":commit}))
        .await
        .unwrap();
    assert_eq!(
        all["checks"]["counts"],
        json!({"failure":1,"queued":1,"success":1})
    );
    assert_eq!(all["checks"]["runs"][1]["conclusion"], "failure");
    assert_eq!(all["checks"]["runs"][2]["status"], "queued");
    assert_eq!(all["checks"]["runs"][2]["conclusion"], Value::Null);

    let failing = f
        .call(
            &f.actor,
            "git.check_runs",
            json!({"commit":commit,"conclusions":["failure"]}),
        )
        .await
        .unwrap();
    assert_eq!(failing["checks"]["conclusions"], json!(["failure"]));
    assert_eq!(failing["checks"]["runs"].as_array().unwrap().len(), 1);
    assert_eq!(failing["checks"]["runs"][0]["name"], "test");
    // The filter drops rows after they are counted: counts and total describe every run.
    assert_eq!(failing["checks"]["counts"], all["checks"]["counts"]);
    assert_eq!(failing["checks"]["total"], 3);
}

#[tokio::test]
async fn remote_check_runs_tells_an_empty_commit_from_one_the_platform_does_not_hold() {
    let f = Fixture::new(true, None).await;
    f.policy(&f.actor, "git.check_runs", "allow").await;
    let commit = "e".repeat(40);
    let empty = f
        .call(&f.actor, "git.check_runs", json!({"commit":commit}))
        .await
        .unwrap();
    assert_eq!(empty["checks"]["runs"], json!([]));
    assert_eq!(empty["checks"]["total"], 0);
    assert_eq!(empty["checks"]["counts"], json!({}));
    assert_eq!(empty["checks"]["truncated"], false);

    set_reported_failure(
        &f,
        "GET",
        format!("repos/{SLUG}/commits/{commit}/check-runs?per_page=100&page=1"),
        ApiFailure::Refused(ApiRefusal::from_response(
            422,
            &serde_json::to_vec(&json!({"message":"No commit found for SHA"})).unwrap(),
            Some(SECRET),
        )),
    );
    let error = f
        .call(&f.actor, "git.check_runs", json!({"commit":commit}))
        .await
        .unwrap_err();
    let error = reported_refusal_message(error);
    assert!(
        error.ends_with("remote_refused: status 422: No commit found for SHA"),
        "{error}"
    );
}

#[tokio::test]
async fn remote_check_runs_pages_and_names_what_it_did_not_read() {
    let f = Fixture::new(true, None).await;
    f.policy(&f.actor, "git.check_runs", "allow").await;
    let many = |count: usize| -> Vec<Value> {
        (0..count)
            .map(|i| state_check_run(&format!("job-{i}"), "completed", json!("success")))
            .collect()
    };
    let commit = "a".repeat(40);
    f.remote.state.lock().unwrap().check_runs = many(250);
    let before = runs_calls(&f).len();
    let reply = f
        .call(&f.actor, "git.check_runs", json!({"commit":commit}))
        .await
        .unwrap();
    assert_eq!(reply["checks"]["total"], 250);
    assert_eq!(reply["checks"]["runs"].as_array().unwrap().len(), 250);
    assert_eq!(reply["checks"]["runs"][249]["name"], "job-249");
    assert_eq!(reply["checks"]["truncated"], false);
    let pages = runs_calls(&f)[before..]
        .iter()
        .filter(|call| call["path"].as_str().unwrap().contains("/check-runs?"))
        .count();
    assert_eq!(pages, 3);

    f.remote.state.lock().unwrap().check_runs = many(620);
    let before = runs_calls(&f).len();
    let reply = f
        .call(&f.actor, "git.check_runs", json!({"commit":commit}))
        .await
        .unwrap();
    assert_eq!(reply["checks"]["total"], 620);
    assert_eq!(reply["checks"]["runs"].as_array().unwrap().len(), 500);
    assert_eq!(reply["checks"]["counts"], json!({"success":500}));
    assert_eq!(reply["checks"]["truncated"], true);
    // The repository read and five pages: seven requests, the most one call makes.
    assert_eq!(runs_calls(&f).len() - before, 6);
}

#[tokio::test]
async fn remote_check_runs_refuses_invalid_arguments_before_any_platform_read() {
    let f = Fixture::new(true, None).await;
    f.policy(&f.actor, "git.check_runs", "allow").await;
    let calls = runs_calls(&f).len();
    let reads = log_reads(&f);
    let commit = "b".repeat(40);
    for (arm, params, reason) in [
        ("both", json!({"commit":commit,"branch":"main"}), "invalid_params"),
        ("neither", json!({}), "invalid_params"),
        ("short", json!({"commit":"b".repeat(39)}), "invalid_params"),
        ("long", json!({"commit":"b".repeat(41)}), "invalid_params"),
        (
            "not hexadecimal",
            json!({"commit":format!("g{}", "b".repeat(39))}),
            "invalid_params",
        ),
        ("commit null", json!({"commit":null}), "invalid_params"),
        ("branch null", json!({"branch":null}), "invalid_params"),
        ("commit number", json!({"commit":7}), "invalid_params"),
        ("branch leading dash", json!({"branch":"-main"}), "invalid_params"),
        ("branch dots", json!({"branch":"a..b"}), "invalid_params"),
        ("branch empty", json!({"branch":""}), "invalid_params"),
        (
            "conclusions null",
            json!({"commit":commit,"conclusions":null}),
            "invalid_params",
        ),
        (
            "conclusions empty",
            json!({"commit":commit,"conclusions":[]}),
            "invalid_params",
        ),
        (
            "conclusion status",
            json!({"commit":commit,"conclusions":["in_progress"]}),
            "invalid_params",
        ),
        (
            "unknown",
            json!({"commit":commit,"number":1}),
            "unknown field `number`",
        ),
    ] {
        let error = f
            .call(&f.actor, "git.check_runs", params)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains(reason), "{arm}: {error}");
        assert_eq!(runs_calls(&f).len(), calls, "{arm} reached the platform");
        assert_eq!(log_reads(&f), reads, "{arm} resolved a credential");
    }
}

#[tokio::test]
async fn remote_check_runs_reads_a_branch_only_from_a_reply_about_that_branch() {
    let f = Fixture::new(true, None).await;
    f.policy(&f.actor, "git.check_runs", "allow").await;
    let sha = "f".repeat(40);
    for (arm, reply) in [
        ("another branch", runs_ref("main-old", &sha)),
        (
            "a tag",
            json!({"ref":"refs/heads/main","object":{"type":"tag","sha":sha}}),
        ),
        (
            "short id",
            json!({"ref":"refs/heads/main","object":{"type":"commit","sha":"f".repeat(39)}}),
        ),
        ("a prefix listing", json!([runs_ref("main", &sha)])),
    ] {
        runs_branch(&f, "main", reply);
        let before = runs_calls(&f).len();
        let error = f
            .call(&f.actor, "git.check_runs", json!({"branch":"main"}))
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("remote_response"), "{arm}: {error}");
        // No runs are read after a reply about something else.
        assert_eq!(runs_calls(&f).len() - before, 2, "{arm}");
    }
    // Control: the same call answers once the reply names the branch and a commit.
    runs_branch(&f, "main", runs_ref("main", &sha));
    let reply = f
        .call(&f.actor, "git.check_runs", json!({"branch":"main"}))
        .await
        .unwrap();
    assert_eq!(reply["commit"], sha);

    // A branch the platform does not hold is its refusal, never an empty list.
    let error = f
        .call(&f.actor, "git.check_runs", json!({"branch":"gone"}))
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("remote_refused"), "{error}");

    // A branch holding `/` is asked for with its separators as they are.
    runs_branch(&f, "release/1.2", runs_ref("release/1.2", &sha));
    let before = runs_calls(&f).len();
    let reply = f
        .call(&f.actor, "git.check_runs", json!({"branch":"release/1.2"}))
        .await
        .unwrap();
    assert_eq!(reply["branch"], "release/1.2");
    assert_eq!(
        runs_calls(&f)[before + 1]["path"],
        format!("repos/{SLUG}/git/ref/heads/release/1.2")
    );
}

#[tokio::test]
async fn remote_check_runs_is_gated_like_the_other_reads() {
    let commit = "a".repeat(40);

    // A repository outside the allowlist refuses before the policy check.
    let unlisted = Fixture::new(false, None).await;
    unlisted
        .policy(&unlisted.actor, "git.check_runs", "allow")
        .await;
    let checks = crate::local_handlers::policy_check_count(&unlisted.actor);
    let error = unlisted
        .call(&unlisted.actor, "git.check_runs", json!({"commit":commit}))
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("not_configured"), "{error}");
    assert_eq!(
        crate::local_handlers::policy_check_count(&unlisted.actor),
        checks
    );
    assert!(runs_calls(&unlisted).is_empty());
    assert!(log_reads(&unlisted).is_none());
    drop(unlisted);

    let f = Fixture::new(true, None).await;
    let reads = log_reads(&f);
    // No policy row, and then a denying one: no platform request either way.
    for decision in [None, Some("deny")] {
        if let Some(decision) = decision {
            f.policy(&f.actor, "git.check_runs", decision).await;
        }
        let error = f
            .call(&f.actor, "git.check_runs", json!({"commit":commit}))
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("policy_denied"), "{decision:?}: {error}");
        assert!(runs_calls(&f).is_empty(), "{decision:?}");
        assert_eq!(log_reads(&f), reads, "{decision:?}");
    }

    // A caller with an allow decision and no actor row has no credential to read with.
    let stranger = format!("{}:stranger", f.actor);
    f.policy(&stranger, "git.check_runs", "allow").await;
    let error = f
        .call(&stranger, "git.check_runs", json!({"commit":commit}))
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("actor_unmapped"), "{error}");
    assert!(runs_calls(&f).is_empty());

    // A repository answering under another name or visibility stops after one request.
    f.policy(&f.actor, "git.check_runs", "allow").await;
    for field in ["slug", "visibility"] {
        f.remote.state.lock().unwrap().mismatch = Some(field);
        let before = runs_calls(&f).len();
        let error = f
            .call(&f.actor, "git.check_runs", json!({"branch":"main"}))
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("repository_identity_mismatch"), "{error}");
        assert_eq!(
            runs_paths(&runs_calls(&f)[before..]),
            [format!("repos/{SLUG}")],
            "{field}"
        );
    }
    f.remote.state.lock().unwrap().mismatch = None;
    f.call(&f.actor, "git.check_runs", json!({"commit":commit}))
        .await
        .unwrap();
}
