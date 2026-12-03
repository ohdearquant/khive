fn issue_payload(body: Option<&str>, comments: usize) -> Value {
    let mut issue = json!({
        "title": "Repository issue",
        "state": "open",
        "user": {"login": "issue-author"},
        "created_at": "2026-11-20T10:00:00Z",
        "updated_at": "2026-11-21T11:00:00Z",
        "labels": [{"name": "bug"}, {"name": "priority"}],
        "comments": comments,
    });
    if let Some(body) = body {
        issue["body"] = json!(body);
    }
    issue
}

fn issue_comment(author: &str, created_at: &str, body: &str) -> Value {
    json!({"user":{"login":author},"created_at":created_at,"body":body})
}

#[tokio::test]
async fn remote_issue_returns_platform_fields_and_ordered_comments() {
    let f = Fixture::new(true, None).await;
    let number = 42;
    let body = "First line\nSecond line stays whole.";
    {
        let mut state = f.remote.state.lock().unwrap();
        state.issues.insert(number, issue_payload(Some(body), 2));
        state.issue_comments.insert(
            number,
            vec![
                issue_comment("first-commenter", "2026-11-20T12:00:00Z", "First reply."),
                issue_comment("second-commenter", "2026-11-21T12:00:00Z", "Second reply."),
            ],
        );
    }
    f.policy(&f.actor, "git.issue", "allow").await;
    let writes_before = f.remote.writes();
    let receipts_before = state_receipt_count(&f, &f.actor).await;
    let calls_before = state_calls(&f).len();

    let issue = f
        .call(&f.actor, "git.issue", json!({"number":number}))
        .await
        .unwrap();

    assert_eq!(issue["repo"], f.repo.display().to_string());
    assert_eq!(issue["gate"]["decision"], "allow");
    assert_eq!(issue["slug"], SLUG);
    assert_eq!(issue["number"], number);
    assert_eq!(issue["title"], "Repository issue");
    assert_eq!(issue["state"], "open");
    assert_eq!(issue["author"], "issue-author");
    assert_eq!(issue["created_at"], "2026-11-20T10:00:00Z");
    assert_eq!(issue["updated_at"], "2026-11-21T11:00:00Z");
    assert_eq!(issue["labels"], json!(["bug", "priority"]));
    assert_eq!(issue["body"], body);
    assert_eq!(issue["is_pull_request"], false);
    assert_eq!(
        issue["comments"],
        json!([
            {"author":"first-commenter","created_at":"2026-11-20T12:00:00Z","body":"First reply."},
            {"author":"second-commenter","created_at":"2026-11-21T12:00:00Z","body":"Second reply."},
        ])
    );
    assert_eq!(issue["comments_total"], 2);
    assert_eq!(issue["comments_truncated"], false);
    assert_eq!(issue["comments_from"], 0);
    assert_eq!(issue["comments_next"], Value::Null);
    assert_eq!(issue["comments_budget_bytes"], 1_048_576);
    assert_eq!(issue["text_altered"], false);
    assert_eq!(issue["trust"], "untrusted");
    assert_eq!(f.remote.writes(), writes_before);
    assert_eq!(state_receipt_count(&f, &f.actor).await, receipts_before);
    let calls = state_calls(&f)[calls_before..].to_vec();
    assert_eq!(calls.len(), 3);
    assert!(calls.iter().all(|call| call["method"] == "GET"));
    assert_eq!(calls[0]["path"], format!("repos/{SLUG}"));
    assert_eq!(calls[1]["path"], format!("repos/{SLUG}/issues/{number}"));
    assert_eq!(
        calls[2]["path"],
        format!("repos/{SLUG}/issues/{number}/comments?per_page=100&page=1")
    );
}

#[tokio::test]
async fn remote_issue_marks_a_pull_request_number() {
    let f = Fixture::new(true, None).await;
    let number = f.open().await;
    f.policy(&f.actor, "git.issue", "allow").await;

    let issue = f
        .call(&f.actor, "git.issue", json!({"number":number}))
        .await
        .unwrap();

    assert_eq!(issue["is_pull_request"], true);
}

#[tokio::test]
async fn remote_issue_refuses_an_unknown_number() {
    let f = Fixture::new(true, None).await;
    f.policy(&f.actor, "git.issue", "allow").await;

    let error = f
        .call(&f.actor, "git.issue", json!({"number":99}))
        .await
        .unwrap_err()
        .to_string();

    assert!(error.contains("remote_refused"), "{error}");
}

#[tokio::test]
async fn remote_issue_rejects_extra_missing_and_nonpositive_numbers() {
    let f = Fixture::new(true, None).await;
    f.policy(&f.actor, "git.issue", "allow").await;
    let calls_before = state_calls(&f).len();

    for (params, expected) in [
        (json!({"number":1,"extra":true}), "unknown field `extra`"),
        (json!({}), "invalid_params"),
        (json!({"number":0}), "invalid_params"),
        (json!({"number":1,"comments_from":-1}), "invalid_params"),
        (json!({"number":1,"comments_from":"3"}), "invalid_params"),
        (json!({"number":1,"comments_from":null}), "invalid_params"),
    ] {
        let error = f
            .call(&f.actor, "git.issue", params)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains(expected), "expected {expected}: {error}");
    }

    assert_eq!(state_calls(&f).len(), calls_before);
    assert!(!f.dir.path().join("reads").exists());
}

#[tokio::test]
async fn remote_issue_uses_its_own_policy_decision() {
    let f = Fixture::new(true, None).await;
    f.policy(&f.actor, "git.issue", "deny").await;
    f.policy(&f.actor, "git.pr_state", "allow").await;
    let calls_before = state_calls(&f).len();

    let error = f
        .call(&f.actor, "git.issue", json!({"number":1}))
        .await
        .unwrap_err()
        .to_string();

    assert!(error.contains("policy_denied"), "{error}");
    assert_eq!(state_calls(&f).len(), calls_before);
    assert!(!f.dir.path().join("reads").exists());
}

fn seed_comments(f: &Fixture, number: u64, count: usize) {
    let mut state = f.remote.state.lock().unwrap();
    state
        .issues
        .insert(number, issue_payload(Some("Issue body."), count));
    state.issue_comments.insert(
        number,
        (0..count)
            .map(|index| {
                issue_comment(
                    "commenter",
                    "2026-11-21T12:00:00Z",
                    &format!("Reply {index}"),
                )
            })
            .collect(),
    );
}

#[tokio::test]
async fn remote_issue_reads_every_comment_page() {
    let f = Fixture::new(true, None).await;
    let number = 43;
    seed_comments(&f, number, 125);
    f.policy(&f.actor, "git.issue", "allow").await;
    let calls_before = state_calls(&f).len();

    let issue = f
        .call(&f.actor, "git.issue", json!({"number":number}))
        .await
        .unwrap();

    assert_eq!(issue["comments"].as_array().unwrap().len(), 125);
    assert_eq!(issue["comments"][0]["body"], "Reply 0");
    assert_eq!(issue["comments"][100]["body"], "Reply 100");
    assert_eq!(issue["comments"][124]["body"], "Reply 124");
    assert_eq!(issue["comments_total"], 125);
    assert_eq!(issue["comments_truncated"], false);
    let calls = state_calls(&f)[calls_before..].to_vec();
    assert_eq!(calls.len(), 4);
    assert_eq!(
        calls[3]["path"],
        format!("repos/{SLUG}/issues/{number}/comments?per_page=100&page=2")
    );
}

#[tokio::test]
async fn remote_issue_stops_at_ten_comment_pages_and_says_so() {
    let f = Fixture::new(true, None).await;
    let number = 45;
    seed_comments(&f, number, 1001);
    f.policy(&f.actor, "git.issue", "allow").await;
    let calls_before = state_calls(&f).len();

    let issue = f
        .call(&f.actor, "git.issue", json!({"number":number}))
        .await
        .unwrap();

    assert_eq!(issue["comments"].as_array().unwrap().len(), 1000);
    assert_eq!(issue["comments"][999]["body"], "Reply 999");
    assert_eq!(issue["comments_total"], 1001);
    assert_eq!(issue["comments_truncated"], true);
    assert_eq!(issue["comments_next"], 1000);
    assert_eq!(state_calls(&f)[calls_before..].len(), 12);
}

#[tokio::test]
async fn remote_issue_removes_hidden_characters_and_escapes_and_says_so() {
    let f = Fixture::new(true, None).await;
    let number = 46;
    {
        let mut state = f.remote.state.lock().unwrap();
        let mut issue = issue_payload(
            Some("\u{1b}[31mred\u{1b}[0m\nline\u{200B} two\tend"),
            1,
        );
        issue["title"] = json!("Title\u{202E}reversed");
        issue["labels"] = json!([{"name": "bu\u{2066}g"}]);
        state.issues.insert(number, issue);
        state.issue_comments.insert(
            number,
            vec![issue_comment(
                "commenter",
                "2026-11-21T12:00:00Z",
                "keep \u{00e9}t\u{00e9} \u{6f22}\u{5b57}\u{feff}",
            )],
        );
    }
    f.policy(&f.actor, "git.issue", "allow").await;

    let issue = f
        .call(&f.actor, "git.issue", json!({"number":number}))
        .await
        .unwrap();

    assert_eq!(issue["title"], "Titlereversed");
    assert_eq!(issue["labels"], json!(["bug"]));
    assert_eq!(issue["body"], "red\nline two\tend");
    assert_eq!(
        issue["comments"][0]["body"],
        "keep \u{00e9}t\u{00e9} \u{6f22}\u{5b57}"
    );
    assert_eq!(issue["text_altered"], true);
}

#[tokio::test]
async fn remote_issue_checks_the_repository_and_the_allowance_first() {
    let f = Fixture::new(true, None).await;
    let number = 47;
    seed_comments(&f, number, 1);
    f.policy(&f.actor, "git.issue", "allow").await;
    type Arm = (fn(&mut State), &'static str);
    let arms: [Arm; 3] = [
        (|s| s.mismatch = Some("slug"), "repository_identity_mismatch"),
        (
            |s| s.mismatch = Some("visibility"),
            "repository_identity_mismatch",
        ),
        (
            |s| s.rate_limited = Some(1_795_346_246),
            "remote_rate_limited: the allowance returns at epoch second 1795346246",
        ),
    ];
    for (arm, expected) in arms {
        {
            let mut s = f.remote.state.lock().unwrap();
            s.mismatch = None;
            s.rate_limited = None;
            arm(&mut s);
        }
        let calls_before = state_calls(&f).len();
        let error = f
            .call(&f.actor, "git.issue", json!({"number":number}))
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains(expected), "expected {expected}: {error}");
        assert_eq!(state_calls(&f).len(), calls_before + 1, "{expected}");
    }
    {
        let mut s = f.remote.state.lock().unwrap();
        s.mismatch = None;
        s.rate_limited = None;
    }
    let issue = f
        .call(&f.actor, "git.issue", json!({"number":number}))
        .await
        .unwrap();
    assert_eq!(issue["comments_total"], 1);
}

#[tokio::test]
async fn remote_issue_without_a_body_returns_an_empty_string() {
    let f = Fixture::new(true, None).await;
    let number = 44;
    {
        let mut state = f.remote.state.lock().unwrap();
        state.issues.insert(number, issue_payload(None, 0));
    }
    f.policy(&f.actor, "git.issue", "allow").await;

    let issue = f
        .call(&f.actor, "git.issue", json!({"number":number}))
        .await
        .unwrap();

    assert_eq!(issue["body"], "");
}

fn seed_bodies(f: &Fixture, number: u64, bodies: &[String]) {
    let mut state = f.remote.state.lock().unwrap();
    state
        .issues
        .insert(number, issue_payload(Some("Issue body."), bodies.len()));
    state.issue_comments.insert(
        number,
        bodies
            .iter()
            .map(|body| issue_comment("commenter", "2026-11-21T12:00:00Z", body))
            .collect(),
    );
}

fn bodies_of(issue: &Value) -> Vec<String> {
    issue["comments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|comment| comment["body"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test]
async fn remote_issue_stops_at_the_comment_budget_and_resumes_without_a_gap() {
    let f = Fixture::new(true, None).await;
    let number = 48;
    let bodies: Vec<String> = (0..150)
        .map(|index| format!("{index:04}{}", "x".repeat(9_996)))
        .collect();
    seed_bodies(&f, number, &bodies);
    f.policy(&f.actor, "git.issue", "allow").await;
    let page_two = format!("repos/{SLUG}/issues/{number}/comments?per_page=100&page=2");

    let calls_before = state_calls(&f).len();
    let first = f
        .call(&f.actor, "git.issue", json!({"number":number}))
        .await
        .unwrap();
    // 104 bodies of 10,000 bytes fit in 1,048,576 bytes; a 105th would not.
    assert_eq!(first["comments_budget_bytes"], 1_048_576);
    assert_eq!(first["comments_from"], 0);
    assert_eq!(first["comments_next"], 104);
    assert_eq!(first["comments_truncated"], true);
    assert_eq!(first["comments_total"], 150);
    assert_eq!(bodies_of(&first), bodies[..104].to_vec());
    let calls = state_calls(&f)[calls_before..].to_vec();
    assert_eq!(calls.len(), 4);
    assert_eq!(calls[3]["path"], page_two);

    let calls_before = state_calls(&f).len();
    let rest = f
        .call(
            &f.actor,
            "git.issue",
            json!({"number":number,"comments_from":104}),
        )
        .await
        .unwrap();
    assert_eq!(rest["comments_from"], 104);
    assert_eq!(rest["comments_next"], Value::Null);
    assert_eq!(rest["comments_truncated"], false);
    assert_eq!(bodies_of(&rest), bodies[104..].to_vec());
    let calls = state_calls(&f)[calls_before..].to_vec();
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[2]["path"], page_two);

    let mut joined = bodies_of(&first);
    joined.extend(bodies_of(&rest));
    assert_eq!(joined, bodies);

    let past_the_end = f
        .call(
            &f.actor,
            "git.issue",
            json!({"number":number,"comments_from":150}),
        )
        .await
        .unwrap();
    assert_eq!(past_the_end["comments"], json!([]));
    assert_eq!(past_the_end["comments_next"], Value::Null);
    assert_eq!(past_the_end["comments_truncated"], false);
}

#[tokio::test]
async fn remote_issue_returns_a_comment_larger_than_the_budget_whole_and_alone() {
    let f = Fixture::new(true, None).await;
    let number = 49;
    let large = "b".repeat(2_000_000);
    let bodies = vec!["a".to_string(), large.clone(), "c".to_string()];
    seed_bodies(&f, number, &bodies);
    f.policy(&f.actor, "git.issue", "allow").await;

    let first = f
        .call(&f.actor, "git.issue", json!({"number":number}))
        .await
        .unwrap();
    assert_eq!(bodies_of(&first), vec!["a"]);
    assert_eq!(first["comments_next"], 1);

    let second = f
        .call(&f.actor, "git.issue", json!({"number":number,"comments_from":1}))
        .await
        .unwrap();
    assert_eq!(bodies_of(&second), vec![large]);
    assert_eq!(second["comments_next"], 2);
    assert_eq!(second["comments_truncated"], true);

    let third = f
        .call(&f.actor, "git.issue", json!({"number":number,"comments_from":2}))
        .await
        .unwrap();
    assert_eq!(bodies_of(&third), vec!["c"]);
    assert_eq!(third["comments_next"], Value::Null);
    assert_eq!(third["comments_truncated"], false);
}

#[tokio::test]
async fn remote_issue_says_comments_are_missing_when_the_listing_ends_short_of_the_count() {
    let f = Fixture::new(true, None).await;
    let number = 53;
    let bodies: Vec<String> = (0..3).map(|index| format!("Reply {index}")).collect();
    seed_bodies(&f, number, &bodies);
    // The platform counts five comments; its listing ends on a short page after three.
    f.remote
        .state
        .lock()
        .unwrap()
        .issues
        .insert(number, issue_payload(Some("Issue body."), 5));
    f.policy(&f.actor, "git.issue", "allow").await;

    let calls_before = state_calls(&f).len();
    let issue = f
        .call(&f.actor, "git.issue", json!({"number":number}))
        .await
        .unwrap();
    assert_eq!(bodies_of(&issue), bodies);
    assert_eq!(issue["comments_total"], 5);
    assert_eq!(issue["comments_next"], Value::Null);
    assert_eq!(issue["comments_truncated"], true);
    assert_eq!(state_calls(&f)[calls_before..].len(), 3);

    let resumed = f
        .call(&f.actor, "git.issue", json!({"number":number,"comments_from":3}))
        .await
        .unwrap();
    assert_eq!(resumed["comments"], json!([]));
    assert_eq!(resumed["comments_next"], Value::Null);
    assert_eq!(resumed["comments_truncated"], true);
}

#[tokio::test]
async fn remote_issue_fills_the_budget_exactly_and_never_splits_a_character() {
    let f = Fixture::new(true, None).await;
    let number = 51;
    // 262,144 two-byte characters: two of these comments make exactly 1,048,576 bytes.
    let half = "\u{00e9}".repeat(262_144);
    let han = "\u{6f22}\u{5b57}".to_string();
    let bodies = vec![half.clone(), half.clone(), han.clone()];
    seed_bodies(&f, number, &bodies);
    f.policy(&f.actor, "git.issue", "allow").await;

    let first = f
        .call(&f.actor, "git.issue", json!({"number":number}))
        .await
        .unwrap();
    assert_eq!(bodies_of(&first), vec![half.clone(), half]);
    assert_eq!(first["comments_next"], 2);
    assert_eq!(first["text_altered"], false);

    let second = f
        .call(&f.actor, "git.issue", json!({"number":number,"comments_from":2}))
        .await
        .unwrap();
    assert_eq!(bodies_of(&second), vec![han]);
    assert_eq!(second["comments_next"], Value::Null);
    assert_eq!(second["text_altered"], false);
}

#[tokio::test]
async fn remote_issue_resume_reads_added_comments_and_skips_one_per_earlier_deletion() {
    let f = Fixture::new(true, None).await;
    let number = 52;
    let large = "b".repeat(2_000_000);
    seed_bodies(&f, number, &["a".to_string(), large.clone()]);
    f.policy(&f.actor, "git.issue", "allow").await;

    let first = f
        .call(&f.actor, "git.issue", json!({"number":number}))
        .await
        .unwrap();
    assert_eq!(bodies_of(&first), vec!["a"]);
    assert_eq!(first["comments_next"], 1);

    // A comment added after the first call comes after the index: reading on from it
    // returns every comment once.
    seed_bodies(
        &f,
        number,
        &["a".to_string(), large.clone(), "c".to_string()],
    );
    let resumed = f
        .call(&f.actor, "git.issue", json!({"number":number,"comments_from":1}))
        .await
        .unwrap();
    assert_eq!(bodies_of(&resumed), vec![large.clone()]);
    assert_eq!(resumed["comments_next"], 2);
    let rest = f
        .call(&f.actor, "git.issue", json!({"number":number,"comments_from":2}))
        .await
        .unwrap();
    assert_eq!(bodies_of(&rest), vec!["c"]);
    assert_eq!(rest["comments_next"], Value::Null);

    // The index is a position, not a comment id: deleting a comment before it moves the
    // later ones down one place, and the same resume skips the comment now at index 0.
    seed_bodies(&f, number, &[large, "c".to_string()]);
    let shifted = f
        .call(&f.actor, "git.issue", json!({"number":number,"comments_from":1}))
        .await
        .unwrap();
    assert_eq!(bodies_of(&shifted), vec!["c"]);
    assert_eq!(shifted["comments_next"], Value::Null);
}
