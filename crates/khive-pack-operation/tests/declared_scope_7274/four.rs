//! ADR-007 arm (iv): the host-named scope bounds the four remaining Operation reads and replay.

use super::*;

pub(super) fn assert_outer_scope(store: &Store, verb: &str, write: &str, read: &[&str]) {
    let requests = store.scoped_requests();
    let outer = requests
        .first()
        .unwrap_or_else(|| panic!("no gate request for {verb}"));
    assert_eq!(outer.0, verb, "{requests:?}");
    assert_eq!(outer.1, write, "{requests:?}");
    assert!(outer.2, "{requests:?}");
    assert_eq!(
        outer.3,
        read.iter()
            .map(|value| (*value).to_owned())
            .collect::<Vec<_>>(),
        "{requests:?}"
    );
}

pub(super) async fn denied_before_dispatch(
    store: &Store,
    verb: &str,
    params: Value,
    write: &str,
    read: &[&str],
) {
    set_policy(store, Policy::RefuseHostScope);
    let proposal_before = if verb == "operation.propose" {
        Some(proposal_ids(store, &author(TYPES)).await)
    } else {
        None
    };
    store.scoped_requests();
    let counter = || {
        store
            .runtime
            .backend()
            .pool()
            .reader_acquisition_snapshot()
            .pooled_checkouts
    };
    let initial = counter();
    let before = store.rows().await;
    let before_dispatch = counter();
    assert!(
        before_dispatch > initial,
        "fixture SQL reads must increment the checkout counter"
    );
    let refused = store
        .host_dispatch(verb, params, write, read)
        .await
        .expect_err("gate refuses declared call");
    assert_eq!(
        counter(),
        before_dispatch,
        "gate refusal must precede SQL reader checkouts"
    );
    assert!(refused.contains(HOST_SCOPE_DENIAL), "{refused}");
    let requests = store.scoped_requests();
    assert_eq!(
        requests.len(),
        1,
        "no nested dispatch follows gate refusal: {requests:?}"
    );
    assert_eq!(requests[0].0, verb, "{requests:?}");
    assert_eq!(requests[0].1, write, "{requests:?}");
    assert!(requests[0].2, "{requests:?}");
    assert_eq!(
        requests[0].3,
        read.iter()
            .map(|value| (*value).to_owned())
            .collect::<Vec<_>>(),
        "{requests:?}"
    );
    assert_eq!(store.rows().await, before, "refusal writes nothing");
    if let Some(proposals) = proposal_before {
        assert_eq!(proposal_ids(store, &author(TYPES)).await, proposals);
    }
}

#[tokio::test]
async fn gate_admits_a_different_host_set_and_reads_its_unconfigured_namespace() {
    let store = sign_off_store().await;
    store
        .call(
            &author(OTHER_TYPES),
            "operation.define",
            json!({"document": sign_off()}),
        )
        .await;
    let params = json!({"namespace": OFFICE, "type": SIGN_OFF, "version": 1,
        "type_namespace": OTHER_TYPES});
    set_policy(&store, Policy::RefuseHostScope);
    let visible = store
        .host_dispatch(
            "operation.contract",
            params.clone(),
            OFFICE,
            &[OFFICE, OTHER_TYPES],
        )
        .await
        .expect("the different host set is admitted and its type is visible");
    assert_eq!(visible["namespace"], OTHER_TYPES, "{visible}");
    assert_outer_scope(&store, "operation.contract", OFFICE, &[OFFICE, OTHER_TYPES]);
    let refused = store
        .unscoped_dispatch("operation.contract", params)
        .await
        .expect_err("the baked read set does not include the host-only type namespace");
    assert!(refused.contains("type_namespace_not_visible"), "{refused}");
}

#[tokio::test]
async fn host_scope_bounds_propose_and_gate_can_refuse_it() {
    let store = Store::new();
    let trace = office_trace(&store).await;
    let mut params = proposing(&trace);
    params["namespace"] = json!(TYPES);
    store.scoped_requests();
    let before = store.rows().await;
    let refused = store
        .host_dispatch(
            "operation.propose",
            params.clone(),
            TYPES,
            &[TYPES, OTHER_TYPES],
        )
        .await
        .expect_err("hidden office has no trace");
    assert!(refused.contains("trace_unknown"), "{refused}");
    assert!(!refused.contains(OFFICE), "{refused}");
    assert_outer_scope(&store, "operation.propose", TYPES, &[TYPES, OTHER_TYPES]);
    assert_eq!(store.rows().await, before);
    // Mutation control: drop host scope; the configured OFFICE becomes visible.
    let visible = store
        .unscoped_dispatch("operation.propose", params.clone())
        .await
        .expect("configured office is visible");
    assert_eq!(visible["namespace"], TYPES, "{visible}");
    denied_before_dispatch(
        &store,
        "operation.propose",
        params,
        TYPES,
        &[TYPES, OTHER_TYPES],
    )
    .await;
}

#[tokio::test]
async fn host_scope_bounds_approve_and_gate_can_refuse_it() {
    let store = sign_off_store().await;
    let mut params = approving(&store).await;
    params["namespace"] = json!(OFFICE);
    store.scoped_requests();
    let before = store.rows().await;
    let refused = store
        .host_dispatch(
            "operation.approve",
            params.clone(),
            OFFICE,
            &[OFFICE, SECOND_OFFICE],
        )
        .await
        .expect_err("hidden type has no version");
    assert!(refused.contains("proposal_required"), "{refused}");
    assert!(!refused.contains(TYPES), "{refused}");
    assert_outer_scope(
        &store,
        "operation.approve",
        OFFICE,
        &[OFFICE, SECOND_OFFICE],
    );
    assert_eq!(store.rows().await, before);
    // Mutation control: drop host scope; the configured TYPES becomes visible.
    store
        .unscoped_dispatch("operation.approve", params.clone())
        .await
        .expect("configured type is visible");
    denied_before_dispatch(
        &store,
        "operation.approve",
        params,
        OFFICE,
        &[OFFICE, SECOND_OFFICE],
    )
    .await;
}

#[tokio::test]
async fn host_scope_bounds_contract_and_gate_can_refuse_it() {
    let store = sign_off_store().await;
    let params = json!({"namespace":OFFICE, "type":SIGN_OFF, "version":1});
    store.scoped_requests();
    let before = store.rows().await;
    let refused = store
        .host_dispatch(
            "operation.contract",
            params.clone(),
            OFFICE,
            &[OFFICE, SECOND_OFFICE],
        )
        .await
        .expect_err("hidden type has no contract");
    assert!(refused.contains("type_not_found"), "{refused}");
    assert!(!refused.contains(TYPES), "{refused}");
    assert_outer_scope(
        &store,
        "operation.contract",
        OFFICE,
        &[OFFICE, SECOND_OFFICE],
    );
    assert_eq!(store.rows().await, before);
    let visible = store
        .unscoped_dispatch("operation.contract", params.clone())
        .await
        .expect("configured type is visible");
    assert_eq!(visible["namespace"], TYPES, "{visible}");
    denied_before_dispatch(
        &store,
        "operation.contract",
        params,
        OFFICE,
        &[OFFICE, SECOND_OFFICE],
    )
    .await;
}

#[tokio::test]
async fn host_scope_bounds_conform_and_gate_can_refuse_it() {
    let store = sign_off_store().await;
    let operation = sign_off_operation(&store).await;
    let params = json!({"namespace":OFFICE, "operation":operation, "type":SIGN_OFF, "version":1});
    store.scoped_requests();
    let before = store.rows().await;
    let refused = store
        .host_dispatch(
            "operation.conform",
            params.clone(),
            OFFICE,
            &[OFFICE, SECOND_OFFICE],
        )
        .await
        .expect_err("hidden pinned definition is not readable");
    // The operation's pinned definition is kept in TYPES, outside the host
    // scope, so conform refuses before it looks for candidate types.
    assert!(refused.contains("definition_missing"), "{refused}");
    assert!(!refused.contains(TYPES), "{refused}");
    assert_outer_scope(
        &store,
        "operation.conform",
        OFFICE,
        &[OFFICE, SECOND_OFFICE],
    );
    assert_eq!(store.rows().await, before);
    let visible = store
        .unscoped_dispatch("operation.conform", params.clone())
        .await
        .expect("configured type is visible");
    assert_eq!(visible["type"]["id"], SIGN_OFF, "{visible}");
    denied_before_dispatch(
        &store,
        "operation.conform",
        params,
        OFFICE,
        &[OFFICE, SECOND_OFFICE],
    )
    .await;
}

#[tokio::test]
async fn host_scope_bounds_replay_and_gate_can_refuse_it() {
    let (store, operation) = replay_store().await;
    let mut params = replaying(&operation);
    params["namespace"] = json!(TYPES);
    store.scoped_requests();
    let before = store.rows().await;
    let refused = store
        .host_dispatch(
            "operation.replay",
            params.clone(),
            TYPES,
            &[TYPES, OTHER_TYPES],
        )
        .await
        .expect_err("hidden office has no operation");
    assert!(refused.contains("not found"), "{refused}");
    assert!(!refused.contains(OFFICE), "{refused}");
    assert_outer_scope(&store, "operation.replay", TYPES, &[TYPES, OTHER_TYPES]);
    assert_eq!(store.rows().await, before);
    // Mutation control: drop host scope; the configured OFFICE becomes visible.
    let visible = store
        .unscoped_dispatch("operation.replay", params.clone())
        .await
        .expect("configured office is visible");
    assert_eq!(visible["scoreboard"]["namespace"], TYPES, "{visible}");
    denied_before_dispatch(
        &store,
        "operation.replay",
        params,
        TYPES,
        &[TYPES, OTHER_TYPES],
    )
    .await;
}

#[tokio::test]
async fn conform_hides_candidate_version_and_proposal_outside_host_read_set() {
    let store = sign_off_store().await;
    let trace = office_trace(&store).await;
    let proposed = store
        .call(&proposer(), "operation.propose", proposing(&trace))
        .await;
    let proposal = proposed["proposal"].as_str().expect("proposal id");
    // This operation has no pin, so candidate lookup is reached even when TYPES is hidden.
    let opened = store.call(&office(), "operation.open", json!({})).await;
    let operation = opened["operation_id"].as_str().expect("operation id");
    let before = store.rows().await;

    for (candidate, refusal, expected_type) in [
        (
            json!({"type":SIGN_OFF,"version":1}),
            "type_not_found",
            SIGN_OFF,
        ),
        (
            json!({"proposal":proposal}),
            "proposal_unknown",
            "permit-filing",
        ),
    ] {
        let mut params = candidate;
        params["namespace"] = json!(OFFICE);
        params["operation"] = json!(operation);
        store.scoped_requests();
        let hidden = store
            .host_dispatch(
                "operation.conform",
                params.clone(),
                OFFICE,
                &[OFFICE, SECOND_OFFICE],
            )
            .await
            .expect_err("candidate in TYPES is outside the host read set");
        assert!(hidden.contains(refusal), "{hidden}");
        assert!(!hidden.contains(TYPES), "{hidden}");
        assert_outer_scope(
            &store,
            "operation.conform",
            OFFICE,
            &[OFFICE, SECOND_OFFICE],
        );
        assert_eq!(store.rows().await, before);

        let visible = store
            .host_dispatch("operation.conform", params, OFFICE, &[OFFICE, TYPES])
            .await
            .expect("the same candidate is visible when TYPES is in the host read set");
        assert_eq!(visible["type"]["namespace"], TYPES, "{visible}");
        assert_eq!(visible["type"]["id"], expected_type, "{visible}");
        assert_eq!(visible["pinned"], false, "{visible}");
        assert_outer_scope(&store, "operation.conform", OFFICE, &[OFFICE, TYPES]);
        assert_eq!(store.rows().await, before);
    }
}
