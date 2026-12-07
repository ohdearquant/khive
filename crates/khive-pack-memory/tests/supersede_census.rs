#[path = "supersede_census/fixture.rs"]
mod fixture;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use fixture::*;
use khive_runtime::{Gate, GateDecision, GateError, GateRequest, RuntimeError};
use khive_storage::{SqlStatement, SqlValue};
use serde_json::{json, Value};
use uuid::Uuid;

#[tokio::test]
async fn public_census_projects_exact_findings_without_domain_writes() {
    let carrier = Uuid::from_u128(10);
    let hidden_source = Uuid::from_u128(1);
    let fixture = fixture(vec![
        note(carrier, "work", Some("12345678"), false),
        note(hidden_source, "private-source", None, true),
        note(target(1), "local", None, true),
        note(target(2), "owned", None, true),
        note(target(3), "private-target", None, true),
        note(
            Uuid::from_u128(2),
            "private-carrier",
            Some("12345678"),
            false,
        ),
        note(Uuid::from_u128(3), "work", Some("12345678"), true),
        edge(11, "work", hidden_source, target(3), None),
        edge(12, "work", Uuid::from_u128(99), target(3), None),
        edge(13, "work", hidden_source, target(99), None),
        edge(
            14,
            "work",
            carrier,
            target(3),
            Some("remote-private-backend"),
        ),
        edge(15, "work", hidden_source, target(1), None),
        edge(4, "private-edge", hidden_source, target(3), None),
    ])
    .await;
    let before = snapshot(&fixture.runtime).await;
    let result = fixture.registry.dispatch(VERB, json!({})).await.unwrap();
    assert_eq!(result["notice"], NOTICE);
    assert!(result["next_cursor"].is_null());
    assert!(result["examined"].as_u64().unwrap() <= 1000);
    assert_eq!(
        result["findings"],
        json!([
            {"kind":"property","carrier_id":carrier,"carrier_namespace":"work","stored_value":"12345678","target_namespace":"owned"},
            {"kind":"property","carrier_id":carrier,"carrier_namespace":"work","stored_value":"12345678","target_namespace":"unreadable"},
            {"kind":"edge","edge_id":Uuid::from_u128(11),"edge_namespace":"work","source_namespace":"unreadable","target_namespace":"unreadable"},
            {"kind":"edge","edge_id":Uuid::from_u128(12),"edge_namespace":"work","source_namespace":"unreadable","target_namespace":"unreadable"},
            {"kind":"local_dangling","edge_id":Uuid::from_u128(13),"edge_namespace":"work"},
            {"kind":"remote_target","edge_id":Uuid::from_u128(14),"edge_namespace":"work"},
        ])
    );
    assert_eq!(
        result["findings"][2]["source_namespace"],
        result["findings"][3]["source_namespace"]
    );
    let wire = serde_json::to_string(&result).unwrap();
    for hidden in [
        "private-source".into(),
        "private-target".into(),
        "private-carrier".into(),
        "private-edge".into(),
        "remote-private-backend".into(),
        target(3).to_string(),
        target(99).to_string(),
    ] {
        assert!(
            !wire.contains(&hidden),
            "hidden endpoint evidence escaped: {hidden}"
        );
    }
    // Explicit namespace narrows the default read set even though the caller
    // still owns the target namespace. Ownership does not exempt that finding.
    let narrowed = fixture
        .registry
        .dispatch(VERB, json!({"namespace":"work"}))
        .await
        .unwrap();
    assert_eq!(narrowed["findings"][0]["target_namespace"], "unreadable");
    assert_eq!(narrowed["findings"].as_array().unwrap().len(), 6);
    assert_eq!(snapshot(&fixture.runtime).await, before);
}

#[tokio::test]
async fn public_empty_fixed_budget_page_advances_its_opaque_prefix_cursor() {
    let (fixture, cursor) = pending_prefix().await;
    let before = snapshot(&fixture.runtime).await;
    assert!(!cursor.contains(&target(997).to_string()));
    let next = fixture
        .registry
        .dispatch(VERB, json!({"namespace":"work","cursor":cursor}))
        .await
        .unwrap();
    assert!(next["examined"].as_u64().unwrap() <= 1000);
    assert!(next["next_cursor"].is_null());
    assert_eq!(next["notice"], NOTICE);
    assert_eq!(
        next["findings"],
        json!([{
            "kind":"property","carrier_id":Uuid::from_u128(1),"carrier_namespace":"work",
            "stored_value":"12345678","target_namespace":"unreadable",
        }])
    );
    assert_eq!(snapshot(&fixture.runtime).await, before);
}

fn cursor_refusal(error: RuntimeError, fragment: &str) {
    assert!(
        matches!(error, RuntimeError::InvalidInput(ref message)
        if message.starts_with("memory.supersede_census: ") && message.contains(fragment)),
        "{error:?}"
    );
}

#[tokio::test]
async fn public_cursor_refuses_changed_actor_scope_and_current_carrier() {
    let (fixture, cursor) = pending_prefix().await;
    let other = registry(&fixture.runtime, "another-census-reader", None);
    let before = reads(&fixture.runtime);
    cursor_refusal(
        other
            .dispatch(VERB, json!({"namespace":"work","cursor":cursor}))
            .await
            .unwrap_err(),
        "cursor unavailable",
    );
    cursor_refusal(
        fixture
            .registry
            .dispatch(VERB, json!({"namespace":"owned","cursor":cursor}))
            .await
            .unwrap_err(),
        "cursor unavailable",
    );
    assert_eq!(reads(&fixture.runtime), before);
    assert!(fixture
        .registry
        .dispatch(VERB, json!({"namespace":"work","cursor":cursor}))
        .await
        .is_ok());
    write(
        &fixture.runtime,
        vec![SqlStatement::new(
            "UPDATE notes SET content='changed revision' WHERE id=?1",
            vec![SqlValue::Text(Uuid::from_u128(1).to_string())],
        )],
    )
    .await;
    cursor_refusal(
        fixture
            .registry
            .dispatch(VERB, json!({"namespace":"work","cursor":cursor}))
            .await
            .unwrap_err(),
        "carrier changed",
    );
}

#[tokio::test]
async fn reopened_file_rejects_old_process_scope_and_can_restart_the_census() {
    let (fixture, cursor) = pending_prefix().await;
    let Fixture {
        directory,
        runtime,
        registry: original_registry,
    } = fixture;
    let before = snapshot(&runtime).await;
    let join = runtime.backend().pool().take_writer_task_join();
    drop(original_registry);
    drop(runtime);
    if let Some(join) = join {
        tokio::time::timeout(Duration::from_secs(10), join)
            .await
            .expect("private writer drain")
            .unwrap();
    }
    let reopened = open(&directory.path().join("census.db"));
    let registry = registry(&reopened, ACTOR, None);
    let reads_before = reads(&reopened);
    cursor_refusal(
        registry
            .dispatch(VERB, json!({"namespace":"work","cursor":cursor}))
            .await
            .unwrap_err(),
        "cursor unavailable",
    );
    assert_eq!(reads(&reopened), reads_before);
    let restarted = registry
        .dispatch(VERB, json!({"namespace":"work"}))
        .await
        .unwrap();
    assert_eq!(restarted["findings"], json!([]));
    assert!(restarted["next_cursor"].is_string());
    assert_eq!(snapshot(&reopened).await, before);
}

#[derive(Debug)]
struct TestGate {
    mode: u8,
    seen: Mutex<Vec<(String, String)>>,
}
impl Gate for TestGate {
    fn check(&self, request: &GateRequest) -> Result<GateDecision, GateError> {
        self.seen
            .lock()
            .unwrap()
            .push((request.verb.clone(), request.namespace.to_string()));
        match self.mode {
            1 => Ok(GateDecision::deny("census fixture denied")),
            2 => Err(GateError::Internal("private policy outage evidence".into())),
            _ => Ok(GateDecision::allow()),
        }
    }
}

#[tokio::test]
async fn gate_denial_and_error_precede_source_reads_with_identical_allowed_control() {
    let fixture = fixture(vec![
        note(Uuid::from_u128(1), "work", Some("12345678"), false),
        note(target(1), "hidden", None, true),
    ])
    .await;
    let before = snapshot(&fixture.runtime).await;
    for mode in [1, 2, 0] {
        let gate = Arc::new(TestGate {
            mode,
            seen: Mutex::new(Vec::new()),
        });
        let registry = registry(&fixture.runtime, ACTOR, Some(gate.clone()));
        let count = reads(&fixture.runtime);
        let result = registry.dispatch(VERB, json!({"namespace":"work"})).await;
        match mode {
            1 => assert!(
                matches!(result,Err(RuntimeError::PermissionDenied { ref verb,ref reason,.. }) if verb==VERB && reason=="census fixture denied")
            ),
            2 => assert!(
                matches!(result,Err(RuntimeError::GateUnavailable { ref verb,ref reason }) if verb==VERB && reason=="gate backend unavailable")
            ),
            _ => assert_eq!(result.unwrap()["findings"].as_array().unwrap().len(), 1),
        }
        if mode == 0 {
            assert!(reads(&fixture.runtime) > count);
        } else {
            assert_eq!(reads(&fixture.runtime), count);
        }
        assert_eq!(
            *gate.seen.lock().unwrap(),
            vec![(VERB.into(), "work".into())]
        );
    }
    assert_eq!(snapshot(&fixture.runtime).await, before);
}

#[tokio::test]
async fn public_census_rejects_unknown_and_nonstring_cursor_params_before_reads() {
    let fixture = fixture(vec![]).await;
    for params in [
        json!({"namespace":"work","limit":1}),
        json!({"namespace":"work","cursor":7}),
        json!({"namespace":"work","cursor":[]}),
    ] {
        let before = reads(&fixture.runtime);
        let error = fixture.registry.dispatch(VERB, params).await.unwrap_err();
        assert!(
            matches!(error,RuntimeError::InvalidInput(ref message) if message.starts_with("memory.supersede_census: invalid params:")),
            "{error:?}"
        );
        assert_eq!(reads(&fixture.runtime), before);
    }
    let result = fixture
        .registry
        .dispatch(VERB, json!({"namespace":"work"}))
        .await
        .unwrap();
    assert_eq!(result["findings"], Value::Array(vec![]));
    assert!(result["next_cursor"].is_null());
}
