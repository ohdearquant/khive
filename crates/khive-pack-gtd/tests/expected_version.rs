//! `gtd.transition(expected_version)`: a transition fenced on the task version the caller read.

mod common;

use common::{assign, rt, Fixture};
use khive_pack_gtd::handlers::{duplicate, DependencyOptions, TransitionDecision};
use khive_runtime::{
    run_atomic_unit, AffectedRowGuard, AtomicOpPlan, AtomicRunOutcome, GtdTransitionPlan,
    KhiveRuntime, Namespace, PlanStatement, PostCommitEffect, RuntimeError,
};
use khive_storage::{Note, SqlStatement, SqlValue};
use khive_types::ErrorKind;
use serde_json::{json, Value};
use uuid::Uuid;

fn pack(runtime: KhiveRuntime) -> Fixture {
    let fixture = common::pack(runtime.clone());
    fixture
        .registry
        .apply_schema_plans_with_map(&Default::default(), runtime.backend())
        .unwrap();
    fixture
}

async fn task(fixture: &Fixture, title: &str) -> Uuid {
    let assigned = assign(fixture, json!({"title": title})).await;
    assigned["full_id"].as_str().unwrap().parse().unwrap()
}

async fn note(runtime: &KhiveRuntime, id: Uuid) -> Note {
    let token = runtime.authorize(Namespace::local()).unwrap();
    runtime
        .notes(&token)
        .unwrap()
        .get_note(id)
        .await
        .unwrap()
        .unwrap()
}

fn revision(note: &Note) -> (Option<Value>, i64, i64) {
    (note.properties.clone(), note.version, note.updated_at)
}

fn conflict_details(error: RuntimeError) -> Value {
    let RuntimeError::Khive(error) = error else {
        panic!("typed conflict expected, got {error:?}");
    };
    assert_eq!(error.kind(), ErrorKind::Conflict);
    let details = serde_json::to_value(error.details().expect("conflict details"))
        .expect("serialize conflict details");
    assert_eq!(details["reason"], "version_conflict");
    details
}

fn statement_plan(id: Uuid, statement: SqlStatement) -> AtomicOpPlan {
    AtomicOpPlan::GtdTransition(GtdTransitionPlan::new(
        id,
        vec![PlanStatement {
            statement,
            guard: Some(AffectedRowGuard::exactly(1)),
        }],
        false,
        PostCommitEffect::None,
    ))
}

#[tokio::test]
async fn transition_at_the_current_version_returns_the_version_it_wrote() {
    let runtime = rt();
    let fixture = pack(runtime.clone());
    let id = task(&fixture, "fenced transition").await;
    let before = note(&runtime, id).await;

    let moved = fixture
        .dispatch(
            "gtd.transition",
            json!({"id": id.to_string(), "status": "next", "expected_version": before.version}),
        )
        .await
        .expect("a transition at the current version succeeds");
    assert_eq!(moved["transitioned"], true);
    let after = note(&runtime, id).await;
    assert_eq!(after.version, before.version + 1);
    assert_eq!(moved["version"], json!(after.version), "{moved}");

    let same = fixture
        .dispatch(
            "gtd.transition",
            json!({"id": id.to_string(), "status": "next", "expected_version": after.version}),
        )
        .await
        .expect("a same-status assertion at the current version succeeds");
    assert_eq!(same["transitioned"], false);
    assert_eq!(same["version"], json!(after.version), "{same}");
    assert_eq!(revision(&note(&runtime, id).await), revision(&after));
}

#[tokio::test]
async fn transition_at_a_stale_version_is_refused_and_keeps_the_other_edit() {
    // "next" would write; "inbox" is the task's own status, a same-status assertion.
    for status in ["next", "inbox"] {
        let runtime = rt();
        let fixture = pack(runtime.clone());
        let id = task(&fixture, "stale transition").await;
        let read = note(&runtime, id).await;

        // Another client's edit: it advances the version and leaves updated_at alone.
        runtime
            .sql()
            .writer()
            .await
            .unwrap()
            .execute(SqlStatement {
                sql: "UPDATE notes SET properties = json_set(properties, '$.lane', 'other') \
                      WHERE id = ?1"
                    .into(),
                params: vec![SqlValue::Text(id.to_string())],
                label: None,
            })
            .await
            .unwrap();
        let edited = note(&runtime, id).await;
        assert_eq!(
            edited.version,
            read.version + 1,
            "the other edit advances the version"
        );

        let error = fixture
            .dispatch(
                "gtd.transition",
                json!({"id": id.to_string(), "status": status, "expected_version": read.version}),
            )
            .await
            .expect_err("a stale version is refused");
        let details = conflict_details(error);
        assert_eq!(
            details["expected_version"],
            read.version.to_string(),
            "{details}"
        );
        assert_eq!(
            details["current_version"],
            edited.version.to_string(),
            "{details}"
        );

        let after = note(&runtime, id).await;
        assert_eq!(
            revision(&after),
            revision(&edited),
            "{status}: nothing is written"
        );
        assert_eq!(after.properties.unwrap()["lane"], "other");
    }
}

#[tokio::test]
async fn transition_without_expected_version_moves_and_reports_its_version() {
    let runtime = rt();
    let fixture = pack(runtime.clone());
    let id = task(&fixture, "unfenced transition").await;
    let moved = fixture
        .dispatch(
            "gtd.transition",
            json!({"id": id.to_string(), "status": "next"}),
        )
        .await
        .expect("an unfenced transition succeeds");
    assert_eq!(moved["transitioned"], true);
    assert_eq!(moved["version"], json!(note(&runtime, id).await.version));
}

#[tokio::test]
async fn prepared_transition_write_is_fenced_on_the_version_it_read() {
    let runtime = rt();
    let fixture = pack(runtime.clone());
    let id = task(&fixture, "prepared transition").await;
    let token = runtime.authorize(Namespace::local()).unwrap();
    let (decision, duplicate_of) = duplicate::prepare_transition(
        &runtime,
        &token,
        &id.to_string(),
        "next",
        khive_pack_gtd::handlers::TransitionEdit::default(),
        DependencyOptions::default(),
        None,
        None,
    )
    .await
    .unwrap();
    let TransitionDecision::Write {
        note: snapshot,
        current,
        target,
        props,
        updated_at,
        ..
    } = decision
    else {
        panic!("inbox -> next must be a write decision");
    };
    let write = duplicate::transition_statement(
        &snapshot,
        &current,
        &target,
        &props,
        updated_at,
        duplicate_of,
    )
    .unwrap();
    // A change between preparation and the write that moves the version but not updated_at.
    let bump = SqlStatement {
        sql: "UPDATE notes SET version = version + 1 WHERE id = ?1".into(),
        params: vec![SqlValue::Text(id.to_string())],
        label: None,
    };
    let before = note(&runtime, id).await;
    let outcome = run_atomic_unit(
        runtime.sql().as_ref(),
        vec![statement_plan(id, bump), statement_plan(id, write)],
    )
    .await
    .unwrap();
    assert!(
        matches!(
            outcome,
            AtomicRunOutcome::RolledBack {
                failed_op_index: 1,
                ..
            }
        ),
        "a write prepared at an older version must lose: {outcome:?}"
    );
    assert_eq!(revision(&note(&runtime, id).await), revision(&before));
}
