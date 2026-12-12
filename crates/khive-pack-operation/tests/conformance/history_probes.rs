use super::*;

fn assert_before(reply: &Value, step: &str, after: &str) {
    let early = departures(reply, "before_precondition");
    assert_eq!(early.len(), 1, "{reply}");
    assert_eq!(early[0]["step"], step, "{reply}");
    assert_eq!(early[0]["after"], json!([after]), "{reply}");
}

fn skip(step: &str) -> Value {
    json!({
        "step":step, "action":"skip",
        "when":[[{"fact":{"field":"paused","equals":"yes"}}]]
    })
}

fn hold(step: &str, citation: &str, field: &str, value: &str) -> Value {
    json!({
        "step":step, "action":"hold", "owner":"review-owner", "citation":citation,
        "when":[[{"fact":{"field":field,"equals":value}}]]
    })
}

#[tokio::test]
async fn repeating_signer_act_is_measured_even_when_its_binding_was_observed_later() {
    let store = Store::new().await;
    let document = json!({"operation_types":[{
        "id":"historical-repeating", "version":1,
        "slots":[
            {"name":"office","kind":"person","role":"clerk"},
            {"name":"signer","kind":"person","role":"applicant","repeats":true}
        ],
        "steps":[
            {"name":"request","by":"office"},
            {"name":"sign","by":"signer","after":["request"]},
            {"name":"issue","by":"office","after":["sign"],"outcome":true}
        ],
        "requirements":[{
            "name":"approved","level":"hard","resolved_by":"signer","per":"signer",
            "holds":[{"fact":{"field":"approval","equals":"yes"}}]
        }],
        "rules":[{"step":"sign","action":"require","requirement":"approved",
            "citation":"signer approval required"}]
    }]});
    for binding_time in [D2, D0] {
        let operation = store.open().await;
        store
            .record(
                &operation,
                "binder",
                json!([{"kind":"binding","key":"bind-a","slot":"signer",
                    "identity":person("a"),"role":"applicant","observed_at":binding_time}]),
            )
            .await;
        let sign = store
            .record(
                &operation,
                "recorder",
                json!([{"kind":"act","key":"sign-a","act_type":"sign","by":"signer",
                    "identity":person("a"),"observed_at":D1}]),
            )
            .await;
        let reply = store.measure(&operation, &document, D3).await;
        assert_before(&reply, "sign", "request");
        let early = departures(&reply, "before_precondition");
        assert_eq!(early[0]["identity"], person("a"));
        assert_eq!(early[0]["observed_at_us"], micros(D1));
        assert_eq!(early[0]["sequence"], sign["recorded"][0]["sequence"]);
        let unmet = departures(&reply, "requirement_unmet_when_done");
        assert_eq!(unmet.len(), 1, "{reply}");
        assert_eq!(unmet[0]["requirement"]["requirement"], "approved");
        assert_eq!(unmet[0]["requirement"]["items"][0]["identity"], person("a"));
    }
}

#[tokio::test]
async fn an_act_in_a_skip_window_still_reports_its_original_precondition() {
    let store = Store::new().await;
    let mut document = candidate(
        "historical-conditional",
        json!([
            {"name":"prepare","by":"office"},
            {"name":"issue","by":"office","after":["prepare"],"outcome":true}
        ]),
    );
    document["operation_types"][0]["requirements"] = json!([{
        "name":"approved","level":"hard","resolved_by":"office",
        "holds":[{"fact":{"field":"approval","equals":"yes"}}]
    }]);
    document["operation_types"][0]["rules"] = json!([
        skip("issue"),
        hold("issue", "pause while filing", "paused", "yes"),
        {"step":"issue","action":"require","requirement":"approved","citation":"approval required"}
    ]);
    for paused in ["yes", "no"] {
        let operation = store.open().await;
        let recorded = store
            .record(
                &operation,
                "recorder",
                json!([
                    fact("pause", "paused", paused, D1),
                    act("issue", "issue", D2),
                    fact("released", "paused", "no", D3)
                ]),
            )
            .await;
        let reply = store.measure(&operation, &document, D4).await;
        assert_before(&reply, "issue", "prepare");
        let early = departures(&reply, "before_precondition");
        assert_eq!(early[0]["sequence"], recorded["recorded"][1]["sequence"]);
        assert_eq!(early[0]["observed_at_us"], micros(D2));
        let held = departures(&reply, "done_while_held");
        assert_eq!(held.len(), usize::from(paused == "yes"), "{reply}");
        let unmet = departures(&reply, "requirement_unmet_when_done");
        assert_eq!(unmet.len(), 1, "{reply}");
        assert_eq!(unmet[0]["requirement"]["requirement"], "approved");
        assert_eq!(unmet[0]["sequence"], recorded["recorded"][1]["sequence"]);
        let during_window = store.measure(&operation, &document, D2).await;
        assert_before(&during_window, "issue", "prepare");
        assert_eq!(
            departures(&during_window, "required_step_missing")
                .iter()
                .any(|row| row["step"] == "prepare"),
            paused == "yes",
            "{during_window}"
        );
    }
}

#[tokio::test]
async fn skipped_act_cannot_infer_work_but_inference_can_traverse_a_skipped_step() {
    let store = Store::new().await;
    let mut document = candidate(
        "historical-inference",
        json!([
            {"name":"prepare","by":"office"},
            {"name":"review","by":"office","after":["prepare"]},
            {"name":"issue","by":"office","after":["review"],"outcome":true}
        ]),
    );
    let operation = store.open().await;
    store
        .record(
            &operation,
            "recorder",
            json!([
                fact("pause", "paused", "yes", D1),
                act("issue", "issue", D2)
            ]),
        )
        .await;
    document["operation_types"][0]["rules"] = json!([skip("issue")]);
    let skipped_root = store.measure(&operation, &document, D2).await;
    assert_before(&skipped_root, "issue", "review");
    let missing = departures(&skipped_root, "required_step_missing");
    assert!(
        missing.iter().any(|row| row["step"] == "prepare"),
        "{skipped_root}"
    );
    assert!(
        missing.iter().any(|row| row["step"] == "review"),
        "{skipped_root}"
    );

    document["operation_types"][0]["rules"] = json!([skip("review")]);
    let skipped_intermediate = store.measure(&operation, &document, D2).await;
    assert!(
        departures(&skipped_intermediate, "required_step_missing").is_empty(),
        "{skipped_intermediate}"
    );
}

#[tokio::test]
async fn a_variant_cannot_select_using_inference_from_a_skipped_common_act() {
    let store = Store::new().await;
    let mut document = candidate(
        "historical-variant",
        json!([
            {"name":"prepare","by":"office"},
            {"name":"terminal","by":"office","after":["prepare"]},
            {"name":"town-review","act":"review-town","by":"office"},
            {"name":"county-review","act":"review-county","by":"office"},
            {"name":"issue","by":"office","after":["terminal","town-review","county-review"],"outcome":true}
        ]),
    );
    document["operation_types"][0]["rules"] = json!([skip("terminal")]);
    document["operation_types"][0]["variants"] = json!([
        {"name":"town","when":[{"step":{"name":"prepare","done":true}}],"steps":["town-review"]},
        {"name":"county","when":[],"steps":["county-review"]}
    ]);
    for paused in ["yes", "no"] {
        let operation = store.open().await;
        let recorded = store
            .record(
                &operation,
                "recorder",
                json!([
                    fact("pause", "paused", paused, D1),
                    act("terminal", "terminal", D2),
                    act("review", "review-town", D3)
                ]),
            )
            .await;
        let reply = store.measure(&operation, &document, D4).await;
        let unplaced = departures(&reply, "unplaced_act");
        if paused == "yes" {
            assert_eq!(unplaced.len(), 1, "{reply}");
            assert_eq!(unplaced[0]["sequence"], recorded["recorded"][2]["sequence"]);
            assert!(
                departures(&reply, "required_step_missing")
                    .iter()
                    .any(|row| row["step"] == "county-review"),
                "{reply}"
            );
        } else {
            assert!(unplaced.is_empty(), "{reply}");
            assert!(
                departures(&reply, "required_step_missing")
                    .iter()
                    .all(|row| row["step"] != "prepare" && row["step"] != "town-review"),
                "{reply}"
            );
        }
    }
}

#[tokio::test]
async fn conformance_reports_one_departure_for_every_firing_hold() {
    let store = Store::new().await;
    let mut document = candidate(
        "historical-multiple-holds",
        json!([{"name":"issue","by":"office","outcome":true}]),
    );
    document["operation_types"][0]["rules"] = json!([
        hold("issue", "first hold", "paused", "yes"),
        hold("issue", "second hold", "evidence", "x")
    ]);
    for (evidence, expected) in [
        ("x", &["first hold", "second hold"][..]),
        ("no", &["first hold"][..]),
    ] {
        let operation = store.open().await;
        let recorded = store
            .record(
                &operation,
                "recorder",
                json!([
                    fact("pause", "paused", "yes", D1),
                    fact("evidence", "evidence", evidence, D1),
                    act("issue", "issue", D2)
                ]),
            )
            .await;
        let reply = store.measure(&operation, &document, D3).await;
        let held = departures(&reply, "done_while_held");
        assert_eq!(held.len(), expected.len(), "{reply}");
        let mut citations: Vec<_> = held
            .iter()
            .map(|row| row["rule"]["rule"].as_str().unwrap())
            .collect();
        citations.sort_unstable();
        assert_eq!(citations, expected);
        assert!(held.iter().all(|row| {
            row["sequence"] == recorded["recorded"][2]["sequence"]
                && row["step"] == "issue"
                && row["rule"]["owner"] == "review-owner"
        }));
    }
}

#[tokio::test]
async fn a_late_act_does_not_move_a_step_already_inferred_before_a_hold() {
    let store = Store::new().await;
    let mut document = candidate(
        "historical-inferred-before-hold",
        json!([
            {"name":"prepare","by":"office"},
            {"name":"issue","by":"office","after":["prepare"],"outcome":true}
        ]),
    );
    document["operation_types"][0]["rules"] =
        json!([hold("prepare", "late hold", "paused", "yes")]);
    for issue_time in [D1, D4] {
        let operation = store.open().await;
        store
            .record(
                &operation,
                "recorder",
                json!([
                    act("issue", "issue", issue_time),
                    fact("pause", "paused", "yes", D2),
                    act("prepare", "prepare", D3)
                ]),
            )
            .await;
        let reply = store.measure(&operation, &document, D4).await;
        let held = departures(&reply, "done_while_held");
        if issue_time == D1 {
            assert_before(&reply, "issue", "prepare");
            assert!(held.is_empty(), "{reply}");
        } else {
            assert_eq!(held.len(), 1, "{reply}");
            assert_eq!(held[0]["step"], "prepare");
            assert_eq!(held[0]["rule"]["rule"], "late hold");
        }
    }
}
