use super::*;
use crate::curation::kind_owned_properties;
use crate::RuntimeError;
use khive_storage::{Note, SqlValue};
use serde_json::json;

async fn seed(runtime: &KhiveRuntime, properties: Value) -> Note {
    let note = Note::new("local", "observation", "patch target").with_properties(properties);
    runtime
        .raw_notes(&NamespaceToken::local())
        .unwrap()
        .upsert_note(note.clone())
        .await
        .unwrap();
    note
}

async fn stored(runtime: &KhiveRuntime, id: Uuid) -> Note {
    runtime
        .raw_notes(&NamespaceToken::local())
        .unwrap()
        .get_note_including_deleted(id)
        .await
        .unwrap()
        .unwrap()
}

/// A one-row table the caller statement counts up, so a test can read whether it committed.
async fn counter(runtime: &KhiveRuntime) {
    runtime
        .sql()
        .writer()
        .await
        .unwrap()
        .execute_script(
            "CREATE TABLE patch_unit_counter (n INTEGER NOT NULL); \
             INSERT INTO patch_unit_counter (n) VALUES (0);"
                .to_string(),
        )
        .await
        .unwrap();
}

fn count_up() -> SqlStatement {
    SqlStatement::new("UPDATE patch_unit_counter SET n = n + 1", vec![])
}

async fn count(runtime: &KhiveRuntime) -> i64 {
    let value = runtime
        .sql()
        .reader()
        .await
        .unwrap()
        .query_scalar(SqlStatement::new(
            "SELECT n FROM patch_unit_counter",
            vec![],
        ))
        .await
        .unwrap();
    match value {
        Some(SqlValue::Integer(n)) => n,
        other => panic!("counter read {other:?}"),
    }
}

async fn patch(
    runtime: &KhiveRuntime,
    ids: Vec<Uuid>,
    filter: &NoteFilter,
    json_path: &str,
) -> RuntimeResult<NotePatchOutcome> {
    runtime
        .patch_note_property_with_statements(
            &NamespaceToken::local(),
            ids,
            filter,
            json_path,
            json!(true),
            chrono::Utc::now().timestamp_micros(),
            vec![count_up()],
        )
        .await
}

#[tokio::test]
async fn the_statements_commit_with_the_patch() {
    let runtime = KhiveRuntime::memory().unwrap();
    counter(&runtime).await;
    let first = seed(&runtime, json!({"read": false, "keep": 1})).await;
    let second = seed(&runtime, json!({"read": false})).await;

    let outcome = patch(
        &runtime,
        vec![first.id, second.id, first.id],
        &NoteFilter::default(),
        "$.read",
    )
    .await
    .unwrap();

    assert_eq!(outcome, NotePatchOutcome::Applied);
    assert_eq!(count(&runtime).await, 1);
    let first = stored(&runtime, first.id).await.properties.unwrap();
    assert_eq!(first, json!({"read": true, "keep": 1}));
    assert_eq!(
        stored(&runtime, second.id).await.properties.unwrap()["read"],
        true
    );
}

#[tokio::test]
async fn a_patch_that_changes_no_row_rolls_back_the_statements() {
    let runtime = KhiveRuntime::memory().unwrap();
    counter(&runtime).await;
    let note = seed(&runtime, json!({"read": false})).await;
    let other_kind = NoteFilter {
        kind: Some("message".to_string()),
        ..Default::default()
    };

    let outcome = patch(&runtime, vec![note.id], &other_kind, "$.read")
        .await
        .unwrap();

    assert_eq!(
        outcome,
        NotePatchOutcome::NotApplied {
            id: note.id,
            rows: 0
        }
    );
    assert_eq!(count(&runtime).await, 0);
    assert_eq!(
        stored(&runtime, note.id).await.properties.unwrap()["read"],
        false
    );

    // Control: the statement the unit ran changes one row when it runs on its own.
    let rows = runtime
        .sql()
        .writer()
        .await
        .unwrap()
        .execute(count_up())
        .await
        .unwrap();
    assert_eq!(rows, 1);
    assert_eq!(count(&runtime).await, 1);
}

#[tokio::test]
async fn one_target_without_a_row_leaves_every_target_unpatched() {
    let runtime = KhiveRuntime::memory().unwrap();
    counter(&runtime).await;
    let note = seed(&runtime, json!({"read": false})).await;
    let missing = Uuid::new_v4();

    let outcome = patch(
        &runtime,
        vec![note.id, missing],
        &NoteFilter::default(),
        "$.read",
    )
    .await
    .unwrap();

    assert_eq!(
        outcome,
        NotePatchOutcome::NotApplied {
            id: missing,
            rows: 0
        }
    );
    assert_eq!(count(&runtime).await, 0);
    assert_eq!(
        stored(&runtime, note.id).await.properties.unwrap()["read"],
        false
    );
}

fn assert_refused(error: RuntimeError, needle: &str) {
    assert!(
        matches!(&error, RuntimeError::Storage(StorageError::InvalidInput { message, .. })
            if message.contains(needle)),
        "{error}"
    );
}

#[tokio::test]
async fn the_public_patch_checks_refuse_before_any_statement_runs() {
    let runtime = KhiveRuntime::memory().unwrap();
    counter(&runtime).await;
    let ordinary = seed(&runtime, json!({"read": false})).await;
    let receipt = seed(&runtime, json!({"khive:web_receipt": "v1", "read": false})).await;
    let reserved = seed(
        &runtime,
        json!({"khive:secret_gate": "legacy", "read": false}),
    )
    .await;
    let before = [
        stored(&runtime, ordinary.id).await,
        stored(&runtime, receipt.id).await,
        stored(&runtime, reserved.id).await,
    ];

    // A reserved path, and a spelling the public store cannot prove distinct from one.
    for key in kind_owned_properties("message") {
        for path in [format!("$.{key}"), format!("$.{key}.x")] {
            let error = patch(&runtime, vec![ordinary.id], &NoteFilter::default(), &path)
                .await
                .expect_err("a reserved path is refused");
            assert_refused(error, "transport-owned");
        }
    }
    for path in ["$", r#"$."channel_slug""#] {
        let error = patch(&runtime, vec![ordinary.id], &NoteFilter::default(), path)
            .await
            .expect_err("an unprovable spelling is refused");
        assert_refused(error, "property target");
    }

    // A note that carries web receipt provenance, alone and beside an ordinary note.
    for ids in [vec![receipt.id], vec![ordinary.id, receipt.id]] {
        let error = patch(&runtime, ids, &NoteFilter::default(), "$.read")
            .await
            .expect_err("a web receipt note is refused");
        assert_refused(error, "web receipt provenance");
    }

    // A note that carries the secret-gate property; a web receipt refusal outranks it.
    let error = patch(
        &runtime,
        vec![reserved.id],
        &NoteFilter::default(),
        "$.read",
    )
    .await
    .expect_err("a secret-gate note is refused");
    assert_refused(error, "khive:secret_gate");
    let error = patch(
        &runtime,
        vec![reserved.id, receipt.id],
        &NoteFilter::default(),
        "$.read",
    )
    .await
    .expect_err("both refusals");
    assert_refused(error, "web receipt provenance");

    assert_eq!(count(&runtime).await, 0);
    for note in before {
        assert_eq!(stored(&runtime, note.id).await, note);
    }
}
