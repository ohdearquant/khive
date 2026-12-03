#[cfg(feature = "contract-faults")]
#[tokio::test]
async fn remote_push_marker_preserves_pusher_evidence_after_reply_loss() {
    let f = Fixture::new(true, Some("git.push:reply-lost-after-effect")).await;
    assert!(f.call(&f.reviewer, "git.push", f.push()).await.is_err());
    let push = f.last(&f.reviewer).await;
    assert_eq!(push.disposition, Disposition::Unknown);
    let n = f.open().await;
    assert!(f
        .review(&f.reviewer, n)
        .await
        .unwrap_err()
        .to_string()
        .contains("last_pusher"));
    assert_eq!(
        f.last(&f.reviewer).await.result["last_pusher"]["push_receipt_id"],
        push.id
    );
}

#[tokio::test]
async fn remote_push_gate_policy_and_positive_control() {
    for (gate, decision) in [(false, "allow"), (true, "deny"), (true, "allow")] {
        let f = Fixture::new(gate, None).await;
        let id = f.policy(&f.actor, "git.push", decision).await;
        let before = crate::local_handlers::policy_check_count(&f.actor);
        if !gate || decision == "deny" {
            f.refusal(
                &f.actor,
                "git.push",
                f.push(),
                if gate {
                    "policy_denied"
                } else {
                    "not_configured"
                },
            )
            .await;
            assert_eq!(f.remote.state.lock().unwrap().push_calls, 0);
            assert!(f.remote.state.lock().unwrap().calls.is_empty());
        } else {
            let result = f.call(&f.actor, "git.push", f.push()).await.unwrap();
            assert_eq!(result["sha"], f.head);
            assert_eq!(remote_head(&f.remote.bare), Some(f.head.clone()));
        }
        assert_eq!(
            crate::local_handlers::policy_check_count(&f.actor) - before,
            usize::from(gate)
        );
        let receipt = f.last(&f.actor).await;
        assert_eq!(
            receipt.gate["decision"],
            if gate { "allow" } else { "deny" }
        );
        if gate {
            assert_eq!(receipt.policy["id"], id);
            assert_eq!(receipt.policy["decision"], decision);
        } else {
            assert!(receipt.policy.is_null());
        }
    }
}

#[tokio::test]
async fn remote_push_compares_at_local_remote_and_native_effect_seams() {
    for seam in ["local", "remote", "effect"] {
        let f = Fixture::new(true, None).await;
        if seam == "local" {
            git(&f.repo, &["update-ref", "refs/heads/work", &f.middle]);
        }
        if seam == "remote" {
            git(
                &f.remote.bare,
                &["update-ref", "refs/heads/work", &f.middle],
            );
        }
        if seam == "effect" {
            f.remote.state.lock().unwrap().remote_race = Some(f.middle.clone());
        }
        let result = f.call(&f.actor, "git.push", f.push()).await;
        assert!(result.is_err(), "{seam}: rival remote was overwritten");
        assert_eq!(
            f.last(&f.actor).await.disposition,
            Disposition::NotCommitted
        );
        assert_eq!(
            remote_head(&f.remote.bare),
            Some(if seam == "local" {
                f.base.clone()
            } else {
                f.middle.clone()
            })
        );
        assert_eq!(
            git(&f.repo, &["rev-parse", "work"]),
            if seam == "local" {
                f.middle.as_str()
            } else {
                f.head.as_str()
            }
        );
    }
}

#[tokio::test]
async fn remote_push_force_true_is_unconditionally_denied_before_transport() {
    // This fixture has both the git-write Gate and an allow policy for this actor.
    let f = Fixture::new(true, None).await;
    let mut p = f.push();
    p["force"] = json!(true);
    let receipt = f.refusal(&f.actor, "git.push", p, "force_denied").await;
    assert_eq!(receipt.reason.as_deref(), Some("force_denied"));
    assert_eq!(receipt.inputs["force"], true);
    assert!(f.remote.state.lock().unwrap().calls.is_empty());
    assert_eq!(f.remote.state.lock().unwrap().push_calls, 0);
    assert!(
        !f.dir.path().join("reads").exists(),
        "force denial must happen before resolving a platform credential"
    );
}

#[tokio::test]
async fn remote_push_false_and_omitted_force_preserve_the_ordinary_push() {
    for force in [Some(false), None] {
        // Each successful push advances its bare remote, so controls need fresh fixtures.
        let f = Fixture::new(true, None).await;
        let local_refs = git(&f.repo, &["show-ref"]);
        let mut p = f.push();
        if let Some(force) = force {
            p["force"] = json!(force);
        }
        let result = f.call(&f.actor, "git.push", p).await.unwrap();
        assert_eq!(result["sha"], f.head);
        assert_eq!(remote_head(&f.remote.bare), Some(f.head.clone()));
        assert_eq!(git(&f.repo, &["show-ref"]), local_refs);
        let receipt = f.last(&f.actor).await;
        assert_eq!(receipt.disposition, Disposition::Committed);
        assert_eq!(receipt.reason, None);
        assert_eq!(
            receipt.inputs.get("force"),
            force.map(|_| json!(false)).as_ref()
        );
        let state = f.remote.state.lock().unwrap();
        assert_eq!(state.push_calls, 1);
        assert_eq!(state.writes, 1);
        assert!(state.calls.iter().any(|call| call["op"] == "remote_ref"));
        assert!(state.calls.iter().any(|call| call["op"] == "push"
            && call["sha"] == f.head
            && call["expected_remote"] == f.base));
    }
}

#[tokio::test]
async fn remote_push_rejects_non_boolean_force_before_transport() {
    let f = Fixture::new(true, None).await;
    for force in [
        Value::Null,
        json!(0),
        json!(1),
        json!(-1),
        json!(1.5),
        json!("true"),
        json!("false"),
        json!([]),
        json!({}),
    ] {
        let mut p = f.push();
        p["force"] = force;
        let receipt = f
            .refusal(&f.actor, "git.push", p, "force must be a boolean")
            .await;
        assert_eq!(receipt.reason.as_deref(), Some("invalid_params"));
        assert!(f.remote.state.lock().unwrap().calls.is_empty());
    }
    assert_eq!(f.remote.state.lock().unwrap().push_calls, 0);
    assert!(!f.dir.path().join("reads").exists());
}

#[tokio::test]
async fn remote_push_rejects_unknown_overrides_and_omission_before_network() {
    let f = Fixture::new(true, None).await;
    for extra in [
        json!({"force_with_lease":true}),
        json!({"force_with_lease":false}),
        json!({"refspec":"+HEAD:refs/heads/main"}),
        json!({"argv":["--force"]}),
        json!({"remote":"elsewhere"}),
        json!({"actor":"spoof"}),
        json!({"credential":SECRET}),
    ] {
        let mut p = f.push();
        p.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let unknown = extra.as_object().unwrap().keys().next().unwrap();
        let receipt = f
            .refusal(
                &f.actor,
                "git.push",
                p,
                &format!("unknown field `{unknown}`"),
            )
            .await;
        assert_eq!(receipt.reason.as_deref(), Some("invalid_params"));
        assert!(!receipt.to_value().to_string().contains(SECRET));
    }
    let mut p = f.push();
    p.as_object_mut().unwrap().remove("expected_remote");
    f.refusal(&f.actor, "git.push", p, "expected_remote is required")
        .await;
    assert!(f.remote.state.lock().unwrap().calls.is_empty());
}

#[tokio::test]
async fn remote_push_null_is_create_only_and_equal_sha_is_not_an_effect() {
    let f = Fixture::new(true, None).await;
    let mut p = f.push();
    p["expected_remote"] = Value::Null;
    f.refusal(&f.actor, "git.push", p.clone(), "expected_remote_mismatch")
        .await;
    git(&f.remote.bare, &["update-ref", "-d", "refs/heads/work"]);
    let refs = git(&f.repo, &["show-ref"]);
    f.call(&f.actor, "git.push", p.clone()).await.unwrap();
    assert_eq!(remote_head(&f.remote.bare), Some(f.head.clone()));
    assert_eq!(git(&f.repo, &["show-ref"]), refs);
    f.refusal(&f.actor, "git.push", p, "expected_remote_mismatch")
        .await;
    let mut p = f.push();
    p["expected_remote"] = json!(f.head);
    f.refusal(&f.actor, "git.push", p, "already_at_target")
        .await;
}

/// The receipt row as stored, every field, for absence checks.
fn stored(receipt: &Receipt) -> String {
    receipt.to_value().to_string()
}

/// The reply text of a refused push, without the error kind's display prefix.
async fn refused_push(f: &Fixture) -> String {
    match f.call(&f.actor, "git.push", f.push()).await.unwrap_err() {
        RuntimeError::InvalidInput(message) => message,
        other => panic!("{other}"),
    }
}

#[tokio::test]
async fn remote_push_rejected_at_the_destination_names_the_case_and_its_line() {
    let f = Fixture::new(true, None).await;
    let local = git(&f.repo, &["for-each-ref"]);
    // The remote moves after the preflight read, so the lease makes the push's own row `!`.
    f.remote.state.lock().unwrap().remote_race = Some(f.middle.clone());
    let error = refused_push(&f).await;
    let receipt = f.last(&f.actor).await;
    assert!(
        error.starts_with(&format!("remote_refused; receipt_id={}: ", receipt.id)),
        "{error}"
    );
    let detail: Value =
        serde_json::from_str(error.split_once(": ").unwrap().1).expect("detail is JSON");
    assert_eq!(detail["refusal_case"], "remote_rejected");
    let line = detail["remote_status_line"].as_str().unwrap();
    assert!(line.starts_with("!\t"), "{line}");
    assert!(line.contains("refs/heads/work") && line.contains("stale info"), "{line}");
    assert_eq!(receipt.disposition, Disposition::NotCommitted);
    assert_eq!(receipt.reason.as_deref(), Some("remote_refused"));
    assert_eq!(receipt.result["refusal_case"], "remote_rejected");
    let row = stored(&receipt);
    assert!(!row.contains("remote_status_line") && !row.contains("stale info"), "{row}");
    assert_eq!(remote_head(&f.remote.bare), Some(f.middle.clone()));
    // No marker: the clone's refs are as they were.
    assert_eq!(git(&f.repo, &["for-each-ref"]), local);
    assert_eq!(f.remote.writes(), 0);
}

#[tokio::test]
async fn remote_push_finding_the_candidate_already_there_names_the_case_alone() {
    let f = Fixture::new(true, None).await;
    let local = git(&f.repo, &["for-each-ref"]);
    // The remote reaches the candidate after the preflight read: the push's row is `=`.
    f.remote.state.lock().unwrap().remote_race = Some(f.head.clone());
    let error = refused_push(&f).await;
    let receipt = f.last(&f.actor).await;
    let detail: Value = serde_json::from_str(
        error
            .strip_prefix(&format!("remote_refused; receipt_id={}: ", receipt.id))
            .unwrap_or_else(|| panic!("{error}")),
    )
    .unwrap();
    assert_eq!(detail, json!({"refusal_case":"already_at_target"}));
    assert_eq!(receipt.disposition, Disposition::NotCommitted);
    assert_eq!(receipt.result["refusal_case"], "already_at_target");
    assert_eq!(remote_head(&f.remote.bare), Some(f.head.clone()));
    assert_eq!(git(&f.repo, &["for-each-ref"]), local);
}

/// Every tracing event and span emitted on this thread, each rendered with all of its fields.
struct LogCapture(Arc<Mutex<Vec<String>>>);

struct LogFields(String);

impl tracing::field::Visit for LogFields {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.0.push_str(&format!(" {}={value:?}", field.name()));
    }
}

impl LogCapture {
    fn keep(&self, mut fields: LogFields, record: impl FnOnce(&mut LogFields)) {
        record(&mut fields);
        self.0.lock().unwrap().push(fields.0);
    }
}

impl tracing::Subscriber for LogCapture {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        self.keep(LogFields(span.metadata().name().into()), |f| span.record(f));
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _: &tracing::span::Id, values: &tracing::span::Record<'_>) {
        self.keep(LogFields(String::new()), |f| values.record(f));
    }

    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        self.keep(LogFields(event.metadata().target().into()), |f| {
            event.record(f)
        });
    }

    fn enter(&self, _: &tracing::span::Id) {}

    fn exit(&self, _: &tracing::span::Id) {}
}

/// Every stored event row of the namespace, rendered whole.
async fn stored_events(f: &Fixture) -> Vec<String> {
    let token = f
        .rt
        .authorize(khive_runtime::Namespace::local())
        .expect("authorize local");
    f.rt.events(&token)
        .expect("events store")
        .query_events(
            khive_storage::event::EventFilter::default(),
            khive_storage::types::PageRequest {
                offset: 0,
                limit: 200,
            },
        )
        .await
        .expect("query events")
        .items
        .iter()
        .map(|event| format!("{event:?}"))
        .collect()
}

#[tokio::test]
async fn remote_push_rejection_line_keeps_the_reason_and_loses_both_credentials() {
    let f = Fixture::new(true, None).await;
    let local = git(&f.repo, &["for-each-ref"]);
    let reason = "refusing to update a workflow file without the workflows permission";
    f.remote.state.lock().unwrap().push_rejection = Some(format!(
        "!\trefs/heads/work:refs/heads/work\t[remote rejected] ({reason}; https://x-access-token:{SECRET}@github.com/fixture/project.git {SECRET})"
    ));
    let logs = Arc::new(Mutex::new(Vec::new()));
    let capture = tracing::subscriber::set_default(LogCapture(Arc::clone(&logs)));
    let error = refused_push(&f).await;
    drop(capture);
    let logs = logs.lock().unwrap().clone();
    // The capture saw this dispatch: the gate's own line names the verb.
    assert!(
        logs.iter()
            .any(|line| line.contains("gate.check") && line.contains("git.push")),
        "{logs:?}"
    );
    for line in &logs {
        assert!(!line.contains(reason) && !line.contains(SECRET), "{line}");
    }
    let events = stored_events(&f).await;
    assert!(
        events.iter().any(|event| event.contains("git.push")),
        "{events:?}"
    );
    for event in &events {
        assert!(!event.contains(reason) && !event.contains(SECRET), "{event}");
    }
    assert!(error.contains(reason), "{error}");
    assert!(error.contains("https://github.com/fixture/project.git"), "{error}");
    assert!(!error.contains(SECRET) && !error.contains("x-access-token"), "{error}");
    let receipt = f.last(&f.actor).await;
    assert_eq!(receipt.result["refusal_case"], "remote_rejected");
    let row = stored(&receipt);
    assert!(!row.contains(SECRET) && !row.contains(reason), "{row}");
    assert!(!row.contains("remote_status_line"), "{row}");
    assert_eq!(remote_head(&f.remote.bare), Some(f.base.clone()));
    assert_eq!(git(&f.repo, &["for-each-ref"]), local);
}

#[tokio::test]
async fn remote_push_rejection_line_is_cleaned_and_cut_with_a_mark() {
    let f = Fixture::new(true, None).await;
    let mark = " [cut at 1000 characters]";
    let reason = "x".repeat(5_000);
    f.remote.state.lock().unwrap().push_rejection = Some(format!(
        "!\trefs/heads/work:refs/heads/work\t[remote rejected] (\u{202E}\u{7}{reason})"
    ));
    let error = refused_push(&f).await;
    assert!(!error.contains(['\u{202E}', '\u{7}']), "{error:?}");
    let detail: Value =
        serde_json::from_str(error.split_once(": ").unwrap().1).expect("detail is JSON");
    assert_eq!(detail["refusal_case"], "remote_rejected");
    let line = detail["remote_status_line"].as_str().unwrap();
    assert!(
        line.starts_with("!\trefs/heads/work:refs/heads/work\t[remote rejected] (xxx"),
        "{line:?}"
    );
    assert!(line.ends_with(&format!("x{mark}")), "{line:?}");
    assert_eq!(
        line.chars().count(),
        crate::remote_transport::STATUS_LINE_LIMIT + mark.chars().count()
    );
    let receipt = f.last(&f.actor).await;
    assert_eq!(receipt.result["refusal_case"], "remote_rejected");
    assert!(!stored(&receipt).contains("xxx"));
}

#[tokio::test]
async fn remote_push_success_carries_no_refusal_case() {
    let f = Fixture::new(true, None).await;
    let result = f.call(&f.actor, "git.push", f.push()).await.unwrap();
    assert!(result.get("refusal_case").is_none(), "{result}");
    let receipt = f.last(&f.actor).await;
    assert_eq!(receipt.disposition, Disposition::Committed);
    assert!(receipt.result.get("refusal_case").is_none());
}
