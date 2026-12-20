//! ADR-182 Amendment 41. Read the actual durable rows as well as final replies.
use super::pr_comment_tests::execute;
use super::*;
use khive_runtime::engine_config::{
    GitPublicWriteField::{Body, Title},
    GitPublicWriteRule,
};

const VERBS: [&str; 4] = [
    "git.pr_open",
    "git.pr_edit",
    "git.issue_open",
    "git.issue_comment",
];
const KEY: &str = "Marker Á";
const BLOCKED: &str = "record source mARKER Á field end";

fn rules() -> Vec<GitPublicWriteRule> {
    let first = GitPublicWriteRule {
        id: "first_body".into(),
        fields: vec![Body],
        contains: KEY.into(),
        ascii_case_insensitive: true,
    };
    vec![
        first.clone(),
        GitPublicWriteRule {
            id: "title_rule".into(),
            fields: vec![Title],
            ..first.clone()
        },
        GitPublicWriteRule {
            id: "later_body".into(),
            ..first
        },
    ]
}

async fn build(visibility: &str, observe: bool, rules: Vec<GitPublicWriteRule>) -> Fixture {
    let f = Fixture::with_config(
        true,
        None,
        &[],
        || None,
        |config| {
            let write = &mut config.git_write;
            write.repositories.values_mut().next().unwrap().visibility = visibility.into();
            write.public_write_rules = rules;
        },
    )
    .await;
    f.remote.state.lock().unwrap().observe_publication = observe;
    f
}

/// A test that observes writes must have observed at least one, or it checked nothing.
fn assert_observed(f: &Fixture) {
    let observed = f.remote.state.lock().unwrap().observed_publications;
    assert!(
        observed > 0,
        "no write was observed before the platform acted"
    );
}

fn params(f: &Fixture, verb: &str, text: &str) -> Value {
    match verb {
        "git.pr_open" => {
            json!({"head":"work","base":"main","title":text,"body":text,"expected_head":f.head})
        }
        "git.pr_edit" => json!({"number":1,"title":text,"body":text,"expected_head":f.head}),
        "git.issue_open" => json!({"title":text,"body":text}),
        "git.issue_comment" => json!({"number":42,"body":text}),
        _ => unreachable!(),
    }
}

async fn seed(f: &Fixture) {
    assert_eq!(f.open().await, 1);
    seeded_issue(f, 42, "author", "open");
}

async fn watch(f: &Fixture) {
    execute(
        &f.rt,
        "CREATE TABLE observed_text (inputs TEXT, result TEXT)",
    )
    .await;
    for event in ["INSERT", "UPDATE"] {
        execute(
            &f.rt,
            &format!(
                "CREATE TRIGGER observe_text_{event} AFTER {event} ON git_receipts \
            BEGIN INSERT INTO observed_text VALUES (NEW.inputs,NEW.result); END"
            ),
        )
        .await;
    }
}

pub(super) async fn check_intent(rt: &KhiveRuntime, request: &ApiRequest) {
    let body = request.body.as_ref().unwrap();
    let verb = if request.path.ends_with("/comments") {
        "git.issue_comment"
    } else if request.path.ends_with("/issues") {
        "git.issue_open"
    } else if request.method == "PATCH" {
        "git.pr_edit"
    } else {
        "git.pr_open"
    };
    let rows = rt
        .sql()
        .reader()
        .await
        .unwrap()
        .query_all(SqlStatement {
            sql: "SELECT inputs FROM git_receipts WHERE verb=?1 AND disposition='unknown' \
        AND finished_at IS NULL AND json_extract(result,'$.intent') IS NOT NULL"
                .into(),
            params: vec![SqlValue::Text(verb.into())],
            label: Some("public_intent".into()),
        })
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    let Some(SqlValue::Text(raw)) = rows[0].get("inputs") else {
        panic!("missing text inputs")
    };
    let inputs: Value = serde_json::from_str(raw).unwrap();
    for key in ["title", "body"] {
        assert_eq!(inputs.get(key), body.get(key));
    }
}

#[tokio::test]
async fn a41_215_public_refusals() {
    let f = build("public", false, rules()).await;
    seed(&f).await;
    watch(&f).await;
    let logs = Arc::new(Mutex::new(Vec::new()));
    let capture = tracing::subscriber::set_default(LogCapture(Arc::clone(&logs)));
    for verb in VERBS {
        for field in ["title", "body"] {
            let mut input = params(&f, verb, BLOCKED);
            if field == "title" && input.get("title").is_none() {
                continue;
            }
            if field == "body" && input.get("title").is_some() {
                input["title"] = json!("Unmatched companion");
            }
            execute(&f.rt, "DELETE FROM observed_text").await;
            let before = f.remote.writes();
            let output = f.call(&f.actor, verb, input).await;
            assert_eq!(f.remote.writes(), before, "public mutation for {verb}");
            let rows =
                f.rt.sql()
                    .reader()
                    .await
                    .unwrap()
                    .query_all(SqlStatement {
                        sql: "SELECT inputs,result FROM observed_text ORDER BY rowid".into(),
                        params: vec![],
                        label: Some("all_public_attempts".into()),
                    })
                    .await
                    .unwrap();
            assert!(rows.len() >= 3);
            for (i, row) in rows.iter().enumerate() {
                let Some(SqlValue::Text(raw)) = row.get("inputs") else {
                    panic!("missing receipt")
                };
                let inputs: Value = serde_json::from_str(raw).unwrap();
                assert!(
                    inputs.get("title").is_none() && inputs.get("body").is_none(),
                    "{verb} receipt write {i}"
                );
            }
            let receipt = f.last(&f.actor).await;
            let error = output.unwrap_err().to_string();
            assert_eq!(receipt.reason.as_deref(), Some("public_text_refused"));
            assert_eq!(receipt.disposition, Disposition::NotCommitted);
            let id = if field == "title" {
                "title_rule"
            } else {
                "first_body"
            };
            assert_eq!(
                receipt.result["refusal"],
                json!({"field":field,"rule_id":id})
            );
            assert!(
                receipt.result.get("intent").is_none()
                    && receipt.result.get("remote_refusal").is_none()
            );
            assert!(error.contains("public_text_refused") && error.contains(&receipt.id));
            assert!(error.contains(&receipt.result["refusal"].to_string()));
            for evidence in [error, receipt.to_value().to_string(), format!("{rows:?}")] {
                clean(&evidence);
            }
        }
    }
    drop(capture);
    let logs = logs.lock().unwrap().join("\n");
    let events = stored_events(&f).await.join("\n");
    for verb in VERBS {
        assert!(logs.contains(verb) && events.contains(verb));
    }
    clean(&logs);
    clean(&events);
}

fn clean(evidence: &str) {
    for fragment in [
        KEY,
        "record source",
        "field end",
        "Unmatched companion",
        SECRET,
    ] {
        assert!(!evidence
            .to_ascii_lowercase()
            .contains(&fragment.to_ascii_lowercase()));
    }
}

#[tokio::test]
async fn a41_216_preserves_publication() {
    for (visibility, text) in [
        ("public", "Exact title café"),
        ("private", BLOCKED),
        ("internal", BLOCKED),
    ] {
        let f = build(visibility, true, rules()).await;
        seed(&f).await;
        for verb in VERBS {
            let mut cases = vec![params(&f, verb, text)];
            if verb != "git.issue_comment" {
                let mut empty = cases[0].clone();
                empty["body"] = json!("");
                cases.push(empty);
            }
            if verb == "git.pr_edit" {
                for omitted in ["title", "body"] {
                    let mut one = cases[0].clone();
                    one.as_object_mut().unwrap().remove(omitted);
                    cases.push(one);
                }
            }
            for mut input in cases {
                if input.get("body").is_some_and(|body| body != "") {
                    input["body"] = json!(format!("\t{text}\n"));
                }
                let reply = f.call(&f.actor, verb, input.clone()).await.unwrap();
                let receipt = f.last(&f.actor).await;
                assert_eq!(receipt.disposition, Disposition::Committed);
                assert_eq!(receipt.result, reply);
                let calls = &f.remote.state.lock().unwrap().calls;
                let sent = &calls.last().unwrap()["body"];
                for key in ["title", "body"] {
                    assert_eq!(sent.get(key), input.get(key));
                    assert_eq!(receipt.inputs.get(key), input.get(key));
                }
            }
        }
        assert_observed(&f);
    }
}

#[tokio::test]
async fn a41_217_order() {
    let f = build("public", false, rules()).await;
    seed(&f).await;
    let before = f.remote.writes();
    for verb in VERBS {
        let blocked = params(&f, verb, BLOCKED);
        f.policy(&f.actor, verb, "deny").await;
        f.refusal(&f.actor, verb, blocked.clone(), "policy_denied")
            .await;
        f.policy(&f.actor, verb, "allow").await;
        for mismatch in ["slug", "visibility"] {
            f.remote.state.lock().unwrap().mismatch = Some(mismatch);
            let receipt = f
                .refusal(
                    &f.actor,
                    verb,
                    blocked.clone(),
                    "repository_identity_mismatch",
                )
                .await;
            assert!(receipt.result.get("refusal").is_none());
        }
        f.remote.state.lock().unwrap().mismatch = None;
        f.refusal(
            &f.app_actor("app-other"),
            verb,
            blocked.clone(),
            "platform_identity_mismatch",
        )
        .await;
        let mut input = blocked;
        match verb {
            "git.pr_open" | "git.pr_edit" => {
                if verb == "git.pr_edit" {
                    f.refusal(&f.reviewer, verb, input.clone(), "not_opener")
                        .await;
                }
                input["expected_head"] = json!(f.base);
                f.refusal(&f.actor, verb, input, "expected_head_mismatch")
                    .await;
            }
            "git.issue_comment" => {
                input["number"] = json!(1);
                f.refusal(&f.actor, verb, input, "target_is_pull_request")
                    .await;
            }
            _ => {}
        }
    }
    assert_eq!(f.remote.writes(), before);
}

#[tokio::test]
async fn a41_218_selection() {
    for (fold, text, blocked) in [
        (false, BLOCKED, false),
        (false, KEY, true),
        (true, BLOCKED, true),
        (true, "marker á", false),
    ] {
        let mut policy = rules();
        policy[0].ascii_case_insensitive = fold;
        policy.truncate(1);
        let f = build("public", false, policy).await;
        seeded_issue(&f, 42, "author", "open");
        let verb = "git.issue_comment";
        let mut args = params(&f, verb, text);
        args["public_write_rules"] = json!([]);
        f.refusal(&f.actor, verb, args, "invalid_params").await;
        let args = params(&f, verb, text);
        if blocked {
            f.refusal(&f.actor, verb, args, "public_text_refused").await;
        } else {
            f.call(&f.actor, verb, args).await.unwrap();
        }
    }
    let f = build("public", true, Vec::new()).await;
    seed(&f).await;
    for verb in VERBS {
        f.call(&f.actor, verb, params(&f, verb, BLOCKED))
            .await
            .unwrap();
    }
    assert_observed(&f);
}

#[tokio::test]
async fn a41_220_intent() {
    let f = build("public", true, rules()).await;
    seed(&f).await;
    execute(
        &f.rt,
        "CREATE TRIGGER stop_publication BEFORE UPDATE OF inputs ON git_receipts \
        WHEN NEW.inputs<>OLD.inputs BEGIN SELECT RAISE(ABORT,'blocked'); END",
    )
    .await;
    let before = f.remote.writes();
    for verb in VERBS {
        let error = f
            .call(&f.actor, verb, params(&f, verb, "Allowed"))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("receipt_storage"));
        let receipt = f.last(&f.actor).await;
        assert!(receipt.inputs.get("body").is_none() && receipt.inputs.get("title").is_none());
        assert_eq!(f.remote.writes(), before);
    }
    execute(&f.rt, "DROP TRIGGER stop_publication").await;
    for (verb, method, path) in [
        ("git.pr_open", "POST", "pulls"),
        ("git.pr_edit", "PATCH", "pulls/1"),
        ("git.issue_open", "POST", "issues"),
        ("git.issue_comment", "POST", "issues/42/comments"),
    ] {
        let endpoint = format!("repos/{SLUG}/{path}");
        set_reported_failure(
            &f,
            method,
            endpoint.clone(),
            ApiFailure::Refused(ApiRefusal::from_response(403, b"", None)),
        );
        let refused = f
            .refusal(
                &f.actor,
                verb,
                params(&f, verb, "Allowed"),
                "remote_refused",
            )
            .await;
        assert_eq!(refused.result["remote_refusal"]["status"], 403);
        set_reported_failure(
            &f,
            method,
            endpoint,
            ApiFailure::Remote(RemoteError::Unknown),
        );
        let error = f
            .call(&f.actor, verb, params(&f, verb, "Allowed"))
            .await
            .unwrap_err();
        let receipt = f.last(&f.actor).await;
        assert_eq!(receipt.disposition, Disposition::Unknown);
        assert!(error.to_string().contains(&receipt.id));
        assert_eq!(receipt.inputs["body"], "Allowed");
    }
    assert_observed(&f);
}
