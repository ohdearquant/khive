fn listed_pull_request(number: u64, title: &str) -> Value {
    json!({
        "number": number,
        "title": title,
        "state": "open",
        "draft": false,
        "user": {"login": "pull-author"},
        "head": {"ref": format!("feature-{number}"), "sha": "a".repeat(40)},
        "base": {"ref": "main"},
        "created_at": "2026-11-20T10:00:00Z",
        "updated_at": "2026-11-21T11:00:00Z"
    })
}

fn listed_issue(number: u64, title: &str, author: Option<&str>, is_pull_request: bool) -> Value {
    let mut issue = json!({
        "number": number,
        "title": title,
        "state": "open",
        "user": author.map(|login| json!({"login": login})).unwrap_or(Value::Null),
        "labels": [{"name": "bug"}],
        "comments": 3,
        "created_at": "2026-11-20T10:00:00Z",
        "updated_at": "2026-11-21T11:00:00Z"
    });
    if is_pull_request {
        issue["pull_request"] =
            json!({"url":"https://api.github.com/repos/fixture/project/pulls/8"});
    }
    issue
}

fn list_path(resource: &str, state: &str, per_page: u64, page: u64) -> String {
    format!(
        "repos/{SLUG}/{resource}?state={state}&sort=created&direction=desc&per_page={per_page}&page={page}"
    )
}

#[tokio::test]
async fn remote_pr_list_returns_platform_rows_newest_first_after_two_requests() {
    let f = Fixture::new(true, None).await;
    {
        let mut state = f.remote.state.lock().unwrap();
        state.pull_request_list_reply = Some(json!([
            listed_pull_request(8, "First pull request"),
            listed_pull_request(3, "Second pull request")
        ]));
    }
    f.policy(&f.actor, "git.pr_list", "allow").await;
    let writes_before = f.remote.writes();
    let receipts_before = state_receipt_count(&f, &f.actor).await;
    let calls_before = state_calls(&f).len();

    let result = f.call(&f.actor, "git.pr_list", json!({})).await.unwrap();

    assert_eq!(result["repo"], f.repo.display().to_string());
    assert_eq!(result["gate"]["decision"], "allow");
    assert_eq!(result["slug"], SLUG);
    assert_eq!(result["state"], "open");
    assert_eq!(
        result["pull_requests"],
        json!([
            {
                "number":8,
                "title":"First pull request",
                "state":"open",
                "draft":false,
                "author":"pull-author",
                "head_ref":"feature-8",
                "head_sha":"a".repeat(40),
                "base_ref":"main",
                "created_at":"2026-11-20T10:00:00Z",
                "updated_at":"2026-11-21T11:00:00Z"
            },
            {
                "number":3,
                "title":"Second pull request",
                "state":"open",
                "draft":false,
                "author":"pull-author",
                "head_ref":"feature-3",
                "head_sha":"a".repeat(40),
                "base_ref":"main",
                "created_at":"2026-11-20T10:00:00Z",
                "updated_at":"2026-11-21T11:00:00Z"
            }
        ])
    );
    assert_eq!(result["truncated"], false);
    assert_eq!(result["text_altered"], false);
    assert_eq!(result["trust"], "untrusted");
    let calls = state_calls(&f)[calls_before..].to_vec();
    assert_eq!(calls.len(), 2);
    assert!(calls.iter().all(|call| call["method"] == "GET"));
    assert_eq!(calls[0]["path"], format!("repos/{SLUG}"));
    assert_eq!(calls[1]["path"], list_path("pulls", "open", 100, 1));
    assert_eq!(f.remote.writes(), writes_before);
    assert_eq!(state_receipt_count(&f, &f.actor).await, receipts_before);
}

#[tokio::test]
async fn remote_lists_accept_all_and_reject_other_states_before_reading() {
    let f = Fixture::new(true, None).await;
    for verb in ["git.pr_list", "git.issue_list"] {
        let error = f
            .call(&f.actor, verb, json!({"state":"merged"}))
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("invalid_params"), "{verb}: {error}");
    }
    assert!(state_calls(&f).is_empty());
    assert!(!f.dir.path().join("reads").exists());

    f.policy(&f.actor, "git.pr_list", "allow").await;
    f.policy(&f.actor, "git.issue_list", "allow").await;
    let calls_before = state_calls(&f).len();
    f.call(&f.actor, "git.pr_list", json!({"state":"all"}))
        .await
        .unwrap();
    f.call(&f.actor, "git.issue_list", json!({"state":"closed"}))
        .await
        .unwrap();
    let calls = state_calls(&f)[calls_before..].to_vec();
    assert_eq!(calls.len(), 4);
    assert_eq!(calls[1]["path"], list_path("pulls", "all", 100, 1));
    assert_eq!(calls[3]["path"], list_path("issues", "closed", 100, 1));
}

#[tokio::test]
async fn remote_issue_list_omits_pull_requests_and_preserves_null_author() {
    let f = Fixture::new(true, None).await;
    {
        let mut state = f.remote.state.lock().unwrap();
        state.issue_list_reply = Some(json!([
            listed_issue(4, "First issue", None, false),
            listed_issue(8, "Pull request issue entry", Some("pull-author"), true),
            listed_issue(5, "Second issue", Some("issue-author"), false)
        ]));
    }
    f.policy(&f.actor, "git.issue_list", "allow").await;
    let writes_before = f.remote.writes();
    let receipts_before = state_receipt_count(&f, &f.actor).await;
    let calls_before = state_calls(&f).len();

    let result = f.call(&f.actor, "git.issue_list", json!({})).await.unwrap();

    assert_eq!(result["state"], "open");
    assert_eq!(
        result["issues"],
        json!([
            {
                "number":4,
                "title":"First issue",
                "state":"open",
                "author":null,
                "labels":["bug"],
                "comments":3,
                "created_at":"2026-11-20T10:00:00Z",
                "updated_at":"2026-11-21T11:00:00Z"
            },
            {
                "number":5,
                "title":"Second issue",
                "state":"open",
                "author":"issue-author",
                "labels":["bug"],
                "comments":3,
                "created_at":"2026-11-20T10:00:00Z",
                "updated_at":"2026-11-21T11:00:00Z"
            }
        ])
    );
    assert_eq!(result["pull_requests_omitted"], 1);
    assert_eq!(result["truncated"], false);
    assert_eq!(result["text_altered"], false);
    assert_eq!(result["trust"], "untrusted");
    let calls = state_calls(&f)[calls_before..].to_vec();
    assert_eq!(calls.len(), 2);
    assert!(calls.iter().all(|call| call["method"] == "GET"));
    assert_eq!(calls[1]["path"], list_path("issues", "open", 100, 1));
    assert_eq!(f.remote.writes(), writes_before);
    assert_eq!(state_receipt_count(&f, &f.actor).await, receipts_before);
}

#[tokio::test]
async fn remote_lists_refuse_invalid_limits_before_reading() {
    let f = Fixture::new(true, None).await;
    for verb in ["git.pr_list", "git.issue_list"] {
        for limit in [
            Value::Null,
            json!(0),
            json!(-1),
            json!(1001),
            json!(u64::MAX),
            json!(100.5),
            json!("100"),
            json!(true),
            json!([]),
            json!({}),
        ] {
            let error = f
                .call(&f.actor, verb, json!({"limit":limit}))
                .await
                .unwrap_err()
                .to_string();
            assert!(
                error.contains("invalid_params"),
                "{verb} limit {limit}: {error}"
            );
        }
    }
    assert!(state_calls(&f).is_empty());
    assert!(!f.dir.path().join("reads").exists());
}

#[tokio::test]
async fn remote_lists_default_to_one_hundred_and_probe_exact_boundaries() {
    let f = Fixture::new(true, None).await;
    for (verb, resource, key) in [
        ("git.pr_list", "pulls", "pull_requests"),
        ("git.issue_list", "issues", "issues"),
    ] {
        f.policy(&f.actor, verb, "allow").await;
        for total in [99, 100, 101] {
            let rows: Vec<_> = (1..=total)
                .map(|number| {
                    if verb == "git.pr_list" {
                        listed_pull_request(number, "Pull request")
                    } else {
                        listed_issue(number, "Issue", Some("author"), false)
                    }
                })
                .collect();
            {
                let mut state = f.remote.state.lock().unwrap();
                if verb == "git.pr_list" {
                    state.pull_request_list_reply = Some(json!(rows));
                } else {
                    state.issue_list_reply = Some(json!(rows));
                }
            }
            // Canonical dispatch normalizes exact whole-number floats before the handler.
            for params in [json!({}), json!({"limit":100}), json!({"limit":100.0})] {
                let calls_before = state_calls(&f).len();
                let result = f.call(&f.actor, verb, params).await.unwrap();
                assert_eq!(result[key].as_array().unwrap().len() as u64, total.min(100));
                assert_eq!(result["truncated"], total > 100);
                let calls = state_calls(&f)[calls_before..].to_vec();
                assert_eq!(calls.len(), if total < 100 { 2 } else { 3 });
                assert_eq!(calls[1]["path"], list_path(resource, "open", 100, 1));
                if total >= 100 {
                    assert_eq!(calls[2]["path"], list_path(resource, "open", 1, 101));
                }
            }
        }
    }
}

#[tokio::test]
async fn remote_lists_honor_limits_between_page_boundaries() {
    let f = Fixture::new(true, None).await;
    for (verb, key) in [
        ("git.pr_list", "pull_requests"),
        ("git.issue_list", "issues"),
    ] {
        f.policy(&f.actor, verb, "allow").await;
        for limit in [1, 99, 101, 150, 1000] {
            for total in [limit - 1, limit, limit + 1] {
                let rows: Vec<_> = (1..=total)
                    .map(|number| {
                        if verb == "git.pr_list" {
                            listed_pull_request(number, "Pull request")
                        } else {
                            listed_issue(number, "Issue", Some("author"), false)
                        }
                    })
                    .collect();
                {
                    let mut state = f.remote.state.lock().unwrap();
                    if verb == "git.pr_list" {
                        state.pull_request_list_reply = Some(json!(rows));
                    } else {
                        state.issue_list_reply = Some(json!(rows));
                    }
                }
                let result = f
                    .call(&f.actor, verb, json!({"limit":limit}))
                    .await
                    .unwrap();
                let numbers: Vec<_> = result[key]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|row| row["number"].as_u64().unwrap())
                    .collect();
                assert_eq!(numbers, (1..=total.min(limit)).collect::<Vec<_>>());
                assert_eq!(result["truncated"], total > limit);
            }
        }
    }
}

#[tokio::test]
async fn remote_lists_read_every_page_up_to_ten() {
    let f = Fixture::new(true, None).await;
    {
        let mut state = f.remote.state.lock().unwrap();
        state.pull_request_list_reply = Some(json!((1..=250)
            .rev()
            .map(|number| listed_pull_request(number, "Pull request"))
            .collect::<Vec<_>>()));
        state.issue_list_reply = Some(json!((1..=1000)
            .rev()
            .map(|number| listed_issue(number, "Issue", Some("author"), false))
            .collect::<Vec<_>>()));
    }
    f.policy(&f.actor, "git.pr_list", "allow").await;
    f.policy(&f.actor, "git.issue_list", "allow").await;

    let calls_before = state_calls(&f).len();
    let pull_requests = f
        .call(&f.actor, "git.pr_list", json!({"limit":1000}))
        .await
        .unwrap();
    let rows = pull_requests["pull_requests"].as_array().unwrap();
    assert_eq!(rows.len(), 250);
    assert_eq!(rows[0]["number"], 250);
    assert_eq!(rows[249]["number"], 1);
    assert_eq!(pull_requests["truncated"], false);
    let calls = state_calls(&f)[calls_before..].to_vec();
    assert_eq!(calls.len(), 4);
    assert_eq!(calls[3]["path"], list_path("pulls", "open", 100, 3));

    // Exactly ten full pages: the request for the next single row finds none.
    let calls_before = state_calls(&f).len();
    let issues = f
        .call(&f.actor, "git.issue_list", json!({"limit":1000}))
        .await
        .unwrap();
    assert_eq!(issues["issues"].as_array().unwrap().len(), 1000);
    assert_eq!(issues["truncated"], false);
    let calls = state_calls(&f)[calls_before..].to_vec();
    assert_eq!(calls.len(), 12);
    assert_eq!(calls[10]["path"], list_path("issues", "open", 100, 10));
    assert_eq!(calls[11]["path"], list_path("issues", "open", 1, 1001));
}

#[tokio::test]
async fn remote_lists_mark_a_listing_past_ten_pages_as_truncated() {
    let f = Fixture::new(true, None).await;
    {
        let mut state = f.remote.state.lock().unwrap();
        state.pull_request_list_reply = Some(json!((1..=1001)
            .map(|number| listed_pull_request(number, "Pull request"))
            .collect::<Vec<_>>()));
        state.issue_list_reply = Some(json!((1..=1001)
            .map(|number| listed_issue(number, "Issue", Some("author"), number % 2 == 0))
            .collect::<Vec<_>>()));
    }
    f.policy(&f.actor, "git.pr_list", "allow").await;
    f.policy(&f.actor, "git.issue_list", "allow").await;

    let calls_before = state_calls(&f).len();
    let pull_requests = f
        .call(&f.actor, "git.pr_list", json!({"limit":1000}))
        .await
        .unwrap();
    let rows = pull_requests["pull_requests"].as_array().unwrap();
    assert_eq!(rows.len(), 1000);
    assert_eq!(rows[999]["number"], 1000);
    assert_eq!(pull_requests["truncated"], true);
    assert_eq!(state_calls(&f).len() - calls_before, 12);

    // Pull request entries count toward the ten pages before they are omitted.
    let issues = f
        .call(&f.actor, "git.issue_list", json!({"limit":1000}))
        .await
        .unwrap();
    assert_eq!(issues["issues"].as_array().unwrap().len(), 500);
    assert_eq!(issues["pull_requests_omitted"], 500);
    assert_eq!(issues["truncated"], true);
}

#[tokio::test]
async fn remote_lists_remove_hidden_characters_and_say_so() {
    let f = Fixture::new(true, None).await;
    {
        let mut state = f.remote.state.lock().unwrap();
        let mut pull_request = listed_pull_request(8, "Fix\u{202e}txt.exe");
        pull_request["head"]["ref"] = json!("feature\u{2066}-8");
        state.pull_request_list_reply = Some(json!([pull_request]));
        let mut issue = listed_issue(
            4,
            "Caf\u{e9} \u{6587}\u{6863}\u{feff}",
            Some("author"),
            false,
        );
        issue["labels"] = json!([{"name":"bug\u{2067}"}]);
        state.issue_list_reply = Some(json!([issue]));
    }
    f.policy(&f.actor, "git.pr_list", "allow").await;
    f.policy(&f.actor, "git.issue_list", "allow").await;

    let pull_requests = f.call(&f.actor, "git.pr_list", json!({})).await.unwrap();
    assert_eq!(pull_requests["pull_requests"][0]["title"], "Fixtxt.exe");
    assert_eq!(pull_requests["pull_requests"][0]["head_ref"], "feature-8");
    assert_eq!(pull_requests["text_altered"], true);
    assert_eq!(pull_requests["trust"], "untrusted");

    let issues = f.call(&f.actor, "git.issue_list", json!({})).await.unwrap();
    assert_eq!(issues["issues"][0]["title"], "Caf\u{e9} \u{6587}\u{6863}");
    assert_eq!(issues["issues"][0]["labels"], json!(["bug"]));
    assert_eq!(issues["text_altered"], true);
}

#[tokio::test]
async fn remote_lists_reject_extra_arguments_before_reading() {
    let f = Fixture::new(true, None).await;
    for verb in ["git.pr_list", "git.issue_list"] {
        let error = f
            .call(&f.actor, verb, json!({"state":"open","extra":true}))
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("unknown field `extra`"), "{verb}: {error}");
    }
    assert!(state_calls(&f).is_empty());
    assert!(!f.dir.path().join("reads").exists());
}

#[tokio::test]
async fn remote_lists_use_their_own_policy_decisions() {
    let f = Fixture::new(true, None).await;
    f.policy(&f.actor, "git.pr_list", "deny").await;
    f.policy(&f.actor, "git.pr_state", "allow").await;
    f.policy(&f.actor, "git.issue_list", "deny").await;
    f.policy(&f.actor, "git.issue", "allow").await;

    for verb in ["git.pr_list", "git.issue_list"] {
        let error = f
            .call(&f.actor, verb, json!({}))
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("policy_denied"), "{verb}: {error}");
    }
    assert!(state_calls(&f).is_empty());
    assert!(!f.dir.path().join("reads").exists());
}

#[tokio::test]
async fn remote_lists_refuse_malformed_platform_answers() {
    let f = Fixture::new(true, None).await;
    {
        let mut state = f.remote.state.lock().unwrap();
        state.pull_request_list_reply = Some(json!({"items":[]}));
        let mut issue = listed_issue(1, "Labels not a list", Some("author"), false);
        issue["labels"] = json!("bug");
        state.issue_list_reply = Some(json!([issue]));
    }
    f.policy(&f.actor, "git.pr_list", "allow").await;
    f.policy(&f.actor, "git.issue_list", "allow").await;

    for verb in ["git.pr_list", "git.issue_list"] {
        let error = f
            .call(&f.actor, verb, json!({}))
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("remote_response"), "{verb}: {error}");
    }
}

#[tokio::test]
async fn remote_lists_refuse_invalid_states_and_times_without_cleaning_them_into_values() {
    let f = Fixture::new(true, None).await;
    for verb in ["git.pr_list", "git.issue_list"] {
        f.policy(&f.actor, verb, "allow").await;
        for (field, value) in [
            ("state", json!("merged")),
            ("state", json!("open\u{202e}")),
            ("created_at", json!("2026-11-20")),
            ("created_at", json!("2026-02-30T10:00:00Z")),
            ("updated_at", json!("2026-11-21T11:00:00Z\u{2066}")),
            ("updated_at", Value::Null),
        ] {
            let mut row = if verb == "git.pr_list" {
                listed_pull_request(8, "Pull request")
            } else {
                listed_issue(8, "Issue", Some("author"), false)
            };
            row[field] = value;
            {
                let mut state = f.remote.state.lock().unwrap();
                if verb == "git.pr_list" {
                    state.pull_request_list_reply = Some(json!([row]));
                } else {
                    state.issue_list_reply = Some(json!([row]));
                }
            }
            let error = f
                .call(&f.actor, verb, json!({}))
                .await
                .unwrap_err()
                .to_string();
            assert!(error.contains("remote_response"), "{verb} {field}: {error}");
        }

        let mut row = if verb == "git.pr_list" {
            listed_pull_request(8, "Pull request")
        } else {
            listed_issue(8, "Issue", Some("author"), false)
        };
        row["state"] = json!("closed");
        row["created_at"] = json!("2026-11-20T10:00:00.125-05:00");
        row["updated_at"] = json!("2026-11-21T11:00:00+09:00");
        {
            let mut state = f.remote.state.lock().unwrap();
            if verb == "git.pr_list" {
                state.pull_request_list_reply = Some(json!([row]));
            } else {
                state.issue_list_reply = Some(json!([row]));
            }
        }
        let result = f
            .call(&f.actor, verb, json!({"state":"all"}))
            .await
            .unwrap();
        let key = if verb == "git.pr_list" {
            "pull_requests"
        } else {
            "issues"
        };
        assert_eq!(result[key][0]["state"], "closed");
        assert_eq!(
            result[key][0]["created_at"],
            "2026-11-20T10:00:00.125-05:00"
        );
        assert_eq!(result[key][0]["updated_at"], "2026-11-21T11:00:00+09:00");
        assert_eq!(result["text_altered"], false);
    }
}

#[tokio::test]
async fn remote_lists_keep_the_first_row_when_page_boundaries_repeat_numbers() {
    let f = Fixture::new(true, None).await;
    for verb in ["git.pr_list", "git.issue_list"] {
        f.policy(&f.actor, verb, "allow").await;
        let row = |number, title: &str| {
            if verb == "git.pr_list" {
                listed_pull_request(number, title)
            } else {
                listed_issue(number, title, Some("author"), false)
            }
        };
        let mut rows: Vec<_> = (1..=100)
            .rev()
            .map(|number| row(number, "First read"))
            .collect();
        rows.push(row(1, "Repeated on next page"));
        rows.push(row(101, "New on next page"));
        {
            let mut state = f.remote.state.lock().unwrap();
            if verb == "git.pr_list" {
                state.pull_request_list_reply = Some(json!(rows));
            } else {
                state.issue_list_reply = Some(json!(rows));
            }
        }
        let calls_before = state_calls(&f).len();
        let result = f.call(&f.actor, verb, json!({"limit":1000})).await.unwrap();
        let key = if verb == "git.pr_list" {
            "pull_requests"
        } else {
            "issues"
        };
        let rows = result[key].as_array().unwrap();
        assert_eq!(rows.len(), 101);
        assert_eq!(rows[99]["number"], 1);
        assert_eq!(rows[99]["title"], "First read");
        assert_eq!(rows[100]["number"], 101);
        assert_eq!(result["truncated"], false);
        assert_eq!(state_calls(&f).len() - calls_before, 3);

        // Repeats still count toward the platform-entry limit.
        let result = f.call(&f.actor, verb, json!({"limit":101})).await.unwrap();
        assert_eq!(result[key].as_array().unwrap().len(), 100);
        assert_eq!(result[key][99]["title"], "First read");
        assert_eq!(result["truncated"], true);
    }
}

#[tokio::test]
async fn remote_lists_refuse_a_repository_answering_under_another_name_after_one_request() {
    let f = Fixture::new(true, None).await;
    f.remote.state.lock().unwrap().mismatch = Some("slug");
    f.policy(&f.actor, "git.pr_list", "allow").await;
    f.policy(&f.actor, "git.issue_list", "allow").await;
    for verb in ["git.pr_list", "git.issue_list"] {
        let calls_before = state_calls(&f).len();
        let error = f
            .call(&f.actor, verb, json!({}))
            .await
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("repository_identity_mismatch"),
            "{verb}: {error}"
        );
        assert_eq!(state_calls(&f).len() - calls_before, 1);
    }
    // Control: the same calls read once the platform answers under the configured name.
    f.remote.state.lock().unwrap().mismatch = None;
    for verb in ["git.pr_list", "git.issue_list"] {
        f.call(&f.actor, verb, json!({})).await.unwrap();
    }
}

fn headed_pull_request(number: u64, branch: &str) -> Value {
    let mut row = listed_pull_request(number, "Selected pull request");
    row["head"]["ref"] = json!(branch);
    row["head"]["repo"] = json!({"full_name": SLUG});
    row
}

fn labelled_issue(number: u64, label: &str, is_pull_request: bool) -> Value {
    let mut row = listed_issue(number, "Selected issue", Some("author"), is_pull_request);
    row["labels"] = json!([{"name": "other"}, {"name": label}]);
    row
}

fn selected_path(resource: &str, selector: &str, per_page: u64, page: u64) -> String {
    format!(
        "repos/{SLUG}/{resource}?state=open{selector}&sort=created&direction=desc&per_page={per_page}&page={page}"
    )
}

fn one_argument(name: &str, value: Value) -> Value {
    let mut params = serde_json::Map::new();
    params.insert(name.to_owned(), value);
    Value::Object(params)
}

const TOPIC_HEAD: &str = "&head=fixture:work%2Ftopic-a";

#[tokio::test]
async fn remote_lists_select_a_head_branch_and_a_label_at_the_platform() {
    let f = Fixture::new(true, None).await;
    let label = "needs review \u{2713}";
    {
        let mut state = f.remote.state.lock().unwrap();
        state.pull_request_list_reply = Some(json!([
            headed_pull_request(9, "work/topic-a"),
            headed_pull_request(4, "work/topic-a")
        ]));
        state.issue_list_reply = Some(json!([
            labelled_issue(7, label, false),
            labelled_issue(6, label, true),
            labelled_issue(5, "Needs Review \u{2713}", false)
        ]));
    }
    f.policy(&f.actor, "git.pr_list", "allow").await;
    f.policy(&f.actor, "git.issue_list", "allow").await;
    let writes_before = f.remote.writes();
    let calls_before = state_calls(&f).len();

    let pulls = f
        .call(&f.actor, "git.pr_list", json!({"head":"work/topic-a"}))
        .await
        .unwrap();
    assert_eq!(pulls["head"], "work/topic-a");
    let rows = pulls["pull_requests"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|row| row["head_ref"] == "work/topic-a"));
    assert_eq!(pulls["truncated"], false);

    let issues = f
        .call(&f.actor, "git.issue_list", json!({"label":label}))
        .await
        .unwrap();
    assert_eq!(issues["label"], label);
    let rows = issues["issues"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["number"], 7);
    assert_eq!(rows[1]["number"], 5);
    assert_eq!(issues["pull_requests_omitted"], 1);

    let calls = state_calls(&f)[calls_before..].to_vec();
    assert_eq!(calls.len(), 4);
    assert_eq!(calls[1]["path"], selected_path("pulls", TOPIC_HEAD, 100, 1));
    assert_eq!(
        calls[3]["path"],
        selected_path("issues", "&labels=needs%20review%20%E2%9C%93", 100, 1)
    );

    // Control: without a selector the request and the reply are the old ones exactly.
    let pulls = f.call(&f.actor, "git.pr_list", json!({})).await.unwrap();
    let issues = f.call(&f.actor, "git.issue_list", json!({})).await.unwrap();
    assert!(pulls.get("head").is_none());
    assert!(issues.get("label").is_none());
    let calls = state_calls(&f)[calls_before..].to_vec();
    assert_eq!(calls.len(), 8);
    assert_eq!(calls[5]["path"], list_path("pulls", "open", 100, 1));
    assert_eq!(calls[7]["path"], list_path("issues", "open", 100, 1));
    assert_eq!(f.remote.writes(), writes_before);
}

#[tokio::test]
async fn remote_list_selectors_ride_every_page_and_the_peek() {
    let f = Fixture::new(true, None).await;
    let rows: Vec<_> = (1..=150)
        .rev()
        .map(|number| headed_pull_request(number, "work/topic-a"))
        .collect();
    f.remote.state.lock().unwrap().pull_request_list_reply = Some(json!(rows));
    f.policy(&f.actor, "git.pr_list", "allow").await;

    let calls_before = state_calls(&f).len();
    let result = f
        .call(
            &f.actor,
            "git.pr_list",
            json!({"head":"work/topic-a","limit":1000}),
        )
        .await
        .unwrap();
    assert_eq!(result["pull_requests"].as_array().unwrap().len(), 150);
    assert_eq!(result["truncated"], false);
    let calls = state_calls(&f)[calls_before..].to_vec();
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[1]["path"], selected_path("pulls", TOPIC_HEAD, 100, 1));
    assert_eq!(calls[2]["path"], selected_path("pulls", TOPIC_HEAD, 100, 2));

    let calls_before = state_calls(&f).len();
    let result = f
        .call(
            &f.actor,
            "git.pr_list",
            json!({"head":"work/topic-a","limit":100}),
        )
        .await
        .unwrap();
    assert_eq!(result["pull_requests"].as_array().unwrap().len(), 100);
    assert_eq!(result["truncated"], true);
    let calls = state_calls(&f)[calls_before..].to_vec();
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[2]["path"], selected_path("pulls", TOPIC_HEAD, 1, 101));
}

#[tokio::test]
async fn remote_list_selectors_refuse_rows_the_platform_did_not_select() {
    let f = Fixture::new(true, None).await;
    f.policy(&f.actor, "git.pr_list", "allow").await;
    f.policy(&f.actor, "git.issue_list", "allow").await;

    let mut fork = headed_pull_request(3, "work/topic-a");
    fork["head"]["repo"] = json!({"full_name": "someone/project"});
    let mut gone = headed_pull_request(2, "work/topic-a");
    gone["head"]["repo"] = Value::Null;
    for other in [headed_pull_request(5, "work/topic-b"), fork, gone] {
        let reply = json!([headed_pull_request(9, "work/topic-a"), other]);
        f.remote.state.lock().unwrap().pull_request_list_reply = Some(reply);
        let error = f
            .call(&f.actor, "git.pr_list", json!({"head":"work/topic-a"}))
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("remote_response"), "{error}");
        // Control: the same reply is a plain listing when no head is asked for.
        f.call(&f.actor, "git.pr_list", json!({})).await.unwrap();
    }

    for other in [
        labelled_issue(5, "bug", false),
        labelled_issue(4, "needs reviews", true),
    ] {
        let reply = json!([labelled_issue(9, "needs review", false), other]);
        f.remote.state.lock().unwrap().issue_list_reply = Some(reply);
        let error = f
            .call(&f.actor, "git.issue_list", json!({"label":"needs review"}))
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("remote_response"), "{error}");
        f.call(&f.actor, "git.issue_list", json!({})).await.unwrap();
    }
}

#[tokio::test]
async fn remote_list_selectors_refuse_bad_values_before_reading() {
    let f = Fixture::new(true, None).await;
    f.policy(&f.actor, "git.pr_list", "allow").await;
    f.policy(&f.actor, "git.issue_list", "allow").await;
    let calls_before = state_calls(&f).len();

    for head in [
        json!(""),
        Value::Null,
        json!(5),
        json!("fixture:work"),
        json!("https://github.com/fixture/project/tree/work"),
        json!("w\u{f6}rk"),
        json!("a".repeat(256)),
        json!("work..topic"),
        json!("-work"),
    ] {
        let error = f
            .call(&f.actor, "git.pr_list", one_argument("head", head.clone()))
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("invalid_params"), "{head}: {error}");
    }
    for label in [
        json!(""),
        Value::Null,
        json!(["bug"]),
        json!("bug,docs"),
        json!("bug\u{0}"),
        json!("\u{e9}".repeat(129)),
    ] {
        let error = f
            .call(&f.actor, "git.issue_list", one_argument("label", label.clone()))
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("invalid_params"), "{label}: {error}");
    }
    for (verb, other) in [("git.pr_list", "label"), ("git.issue_list", "head")] {
        let error = f
            .call(&f.actor, verb, one_argument(other, json!("work")))
            .await
            .unwrap_err()
            .to_string();
        assert!(
            error.contains(&format!("unknown field `{other}`")),
            "{verb}: {error}"
        );
    }
    assert_eq!(state_calls(&f).len(), calls_before);

    // Control: the bounds themselves are admitted and reach the platform.
    f.call(&f.actor, "git.pr_list", json!({"head": "a".repeat(255)}))
        .await
        .unwrap();
    f.call(
        &f.actor,
        "git.issue_list",
        json!({"label": "\u{e9}".repeat(128)}),
    )
    .await
    .unwrap();
    assert_eq!(state_calls(&f).len() - calls_before, 4);
}
