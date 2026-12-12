//! ADR-007 arm (iv): host-scoped open, import and typing record.

use super::scoped_four::{assert_outer_scope, denied_before_dispatch};
use super::*;

#[tokio::test]
async fn host_scope_bounds_open_and_gate_can_refuse_it() {
    let store = types_store().await;
    let mut params = opening();
    params["namespace"] = json!(OFFICE);
    store.scoped_requests();
    let before = store.rows().await;
    let refused = store
        .host_dispatch(
            "operation.open",
            params.clone(),
            OFFICE,
            &[OFFICE, SECOND_OFFICE],
        )
        .await
        .expect_err("hidden type must not be opened");
    assert!(refused.contains("type_not_found"), "{refused}");
    assert!(!refused.contains(TYPES), "{refused}");
    assert_outer_scope(&store, "operation.open", OFFICE, &[OFFICE, SECOND_OFFICE]);
    assert_eq!(store.rows().await, before);
    // Removing the host scope makes the same actor and request find configured TYPES.
    let visible = store
        .unscoped_dispatch("operation.open", params.clone())
        .await
        .expect("configured type is visible");
    assert_eq!(visible["type"]["namespace"], TYPES, "{visible}");
    denied_before_dispatch(
        &store,
        "operation.open",
        params,
        OFFICE,
        &[OFFICE, SECOND_OFFICE],
    )
    .await;
}

#[tokio::test]
async fn host_scope_bounds_import_and_gate_can_refuse_it() {
    let document = office_document().await;
    let store = types_store().await;
    let params = json!({"namespace": OFFICE, "document": document});
    store.scoped_requests();
    let before = store.rows().await;
    let refused = store
        .host_dispatch(
            "operation.import_records",
            params.clone(),
            OFFICE,
            &[OFFICE, SECOND_OFFICE],
        )
        .await
        .expect_err("hidden pinned definition must not be imported");
    assert!(refused.contains("definition_missing"), "{refused}");
    // The refusal may echo the pinned namespace supplied in the document.
    assert_outer_scope(
        &store,
        "operation.import_records",
        OFFICE,
        &[OFFICE, SECOND_OFFICE],
    );
    assert_eq!(store.rows().await, before);
    // Removing the host scope reveals the configured type to the identical import.
    let visible = store
        .unscoped_dispatch("operation.import_records", params.clone())
        .await
        .expect("configured type is visible");
    assert_eq!(
        visible["operations"].as_array().map(Vec::len),
        Some(1),
        "{visible}"
    );
    denied_before_dispatch(
        &store,
        "operation.import_records",
        params,
        OFFICE,
        &[OFFICE, SECOND_OFFICE],
    )
    .await;
}

#[tokio::test]
async fn host_scope_bounds_typing_record_and_gate_can_refuse_it() {
    let store = sign_off_store().await;
    let contract = sign_off_contract(&store, &office()).await;
    for part in contract["parts"].as_array().expect("contract parts") {
        store
            .call(
                &office(),
                "operation.approve",
                json!({
                    "type": SIGN_OFF, "version": 1, "type_namespace": TYPES,
                    "part": part["part"], "part_digest": part["digest"], "role": "auditor"
                }),
            )
            .await;
    }
    let opened = store.call(&office(), "operation.open", json!({})).await;
    let operation = opened["operation_id"].as_str().expect("operation id");
    let params = json!({"namespace": OFFICE, "operation": operation,
        "items": [{"kind": "typing", "key": "apply-type", "type": SIGN_OFF, "version": 1}]});
    store.scoped_requests();
    let before = store.rows().await;
    let refused = store
        .host_dispatch(
            "operation.record",
            params.clone(),
            OFFICE,
            &[OFFICE, SECOND_OFFICE],
        )
        .await
        .expect_err("hidden type cannot be recorded");
    assert!(refused.contains("type_not_found"), "{refused}");
    assert!(!refused.contains(TYPES), "{refused}");
    assert_outer_scope(&store, "operation.record", OFFICE, &[OFFICE, SECOND_OFFICE]);
    assert_eq!(store.rows().await, before);
    // The same actor and typing item succeeds when the configured type is visible.
    let visible = store
        .unscoped_dispatch("operation.record", params.clone())
        .await
        .expect("configured type is visible");
    assert_eq!(visible["recorded"][0]["replayed"], false, "{visible}");
    denied_before_dispatch(
        &store,
        "operation.record",
        params,
        OFFICE,
        &[OFFICE, SECOND_OFFICE],
    )
    .await;
}
