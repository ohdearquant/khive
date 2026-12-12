//! Tests for GTD lifecycle: transitions, terminal states, complete behavior.

mod common;

use common::{assign, pack, rt};
use khive_runtime::Namespace;
use khive_storage::types::{SqlStatement, SqlValue};
use serde_json::json;

#[tokio::test]
async fn lifecycle_writes_refuse_a_carried_reserved_property() {
    for (verb, args) in [
        ("gtd.transition", json!({"status": "next"})),
        ("gtd.complete", json!({"result": "done"})),
    ] {
        let runtime = rt();
        let fixture = pack(runtime.clone());
        let assigned = assign(&fixture, json!({"title": format!("reserved {verb}")})).await;
        let id: uuid::Uuid = assigned["full_id"].as_str().unwrap().parse().unwrap();
        let token = runtime.authorize(Namespace::local()).unwrap();
        let store = runtime.notes(&token).unwrap();
        let before = store.get_note(id).await.unwrap().unwrap();
        let mut stored_properties = before.properties.clone().unwrap();
        stored_properties["khive:secret_gate"] = json!({"legacy": true});

        let mut writer = runtime.sql().writer().await.unwrap();
        writer
            .execute(SqlStatement {
                sql: "UPDATE notes SET properties = ?1 WHERE id = ?2".into(),
                params: vec![
                    SqlValue::Text(stored_properties.to_string()),
                    SqlValue::Text(id.to_string()),
                ],
                label: None,
            })
            .await
            .unwrap();
        drop(writer);

        let mut args = args;
        args["id"] = json!(id.to_string());
        let error = fixture.dispatch(verb, args).await.expect_err(verb);
        assert!(
            matches!(&error, khive_runtime::RuntimeError::InvalidInput(_)),
            "{verb}: expected typed reservation refusal, got {error}"
        );
        assert!(
            error.to_string().contains("khive:secret_gate"),
            "{verb}: {error}"
        );
        let after = store.get_note(id).await.unwrap().unwrap();
        assert_eq!(
            after.properties,
            Some(stored_properties),
            "{verb}: row changed"
        );
        assert_eq!(
            after.updated_at, before.updated_at,
            "{verb}: revision changed"
        );
    }
}

#[tokio::test]
async fn complete_marks_task_done_and_is_idempotent_via_load_check() {
    let pack = pack(rt());
    let resp = assign(&pack, json!({"title": "do thing"})).await;
    let id = resp["full_id"].as_str().unwrap().to_string();

    pack.dispatch("gtd.transition", json!({"id": id, "status": "next"}))
        .await
        .expect("transition to next must succeed");

    let done = pack
        .dispatch("gtd.complete", json!({"id": id, "result": "shipped"}))
        .await
        .unwrap();
    assert_eq!(done["completed"], true);
    assert_eq!(done["from"], "next");
    assert_eq!(done["to"], "done");

    let err = pack
        .dispatch("gtd.complete", json!({"id": id}))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("terminal state"));
}

#[tokio::test]
async fn complete_via_short_id_resolves_prefix() {
    let pack = pack(rt());
    let resp = assign(&pack, json!({"title": "via short id"})).await;
    let full_id = resp["full_id"].as_str().unwrap().to_string();
    let short = resp["id"].as_str().unwrap().to_string();
    assert_eq!(short.len(), 8);

    pack.dispatch("gtd.transition", json!({"id": full_id, "status": "next"}))
        .await
        .expect("transition to next must succeed");

    let done = pack
        .dispatch("gtd.complete", json!({"id": short}))
        .await
        .unwrap();
    assert_eq!(done["to"], "done");
}

#[tokio::test]
async fn complete_rejects_non_task_notes() {
    let runtime = rt();
    let note = runtime
        .create_note(
            &runtime.authorize(Namespace::local()).unwrap(),
            "observation",
            None,
            "hello",
            Some(0.5),
            None,
            vec![],
        )
        .await
        .unwrap();
    let pack = pack(runtime);
    let err = pack
        .dispatch(
            "gtd.complete",
            json!({"id": note.id.as_hyphenated().to_string()}),
        )
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("expected kind=\"task\""),
        "msg: {err}"
    );
}

#[tokio::test]
async fn transition_enforces_lifecycle_rules() {
    let pack = pack(rt());
    let resp = assign(&pack, json!({"title": "ship"})).await;
    let id = resp["full_id"].as_str().unwrap().to_string();

    let r = pack
        .dispatch("gtd.transition", json!({"id": id, "status": "active"}))
        .await
        .unwrap();
    assert_eq!(r["to"], "active");

    let err = pack
        .dispatch("gtd.transition", json!({"id": id, "status": "inbox"}))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("cannot transition"));
}

#[tokio::test]
async fn transition_to_same_status_is_idempotent_noop() {
    let pack = pack(rt());
    let resp = assign(&pack, json!({"title": "noop", "status": "next"})).await;
    let id = resp["full_id"].as_str().unwrap().to_string();

    let r = pack
        .dispatch("gtd.transition", json!({"id": id, "status": "next"}))
        .await
        .unwrap();
    assert_eq!(r["transitioned"], false);
    assert_eq!(r["note_recorded"], false);
    assert_eq!(r["reason"], "already in target status");
    assert!(
        r.get("note").is_none(),
        "the explanation belongs under `reason`; `note` is the caller's key: {r:?}"
    );
}

#[tokio::test]
async fn test_transition_from_done_rejected() {
    let pack = pack(rt());
    let resp = assign(&pack, json!({"title": "terminal done test"})).await;
    let id = resp["full_id"].as_str().unwrap().to_string();

    pack.dispatch("gtd.transition", json!({"id": id, "status": "done"}))
        .await
        .expect("transition to done must succeed");

    for target in &["next", "active", "inbox", "waiting", "someday", "cancelled"] {
        let err = pack
            .dispatch("gtd.transition", json!({"id": id, "status": target}))
            .await
            .unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("terminal state"),
            "transition from done to {target:?} must mention terminal state; got: {msg}"
        );
        assert!(
            msg.contains("done"),
            "error must include current state 'done'; got: {msg}"
        );
    }
}

#[tokio::test]
async fn test_transition_from_cancelled_rejected() {
    let pack = pack(rt());
    let resp = assign(&pack, json!({"title": "terminal cancelled test"})).await;
    let id = resp["full_id"].as_str().unwrap().to_string();

    pack.dispatch("gtd.transition", json!({"id": id, "status": "cancelled"}))
        .await
        .expect("transition to cancelled must succeed");

    for target in &["next", "active", "inbox", "waiting", "someday", "done"] {
        let err = pack
            .dispatch("gtd.transition", json!({"id": id, "status": target}))
            .await
            .unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("terminal state"),
            "transition from cancelled to {target:?} must mention terminal state; got: {msg}"
        );
        assert!(
            msg.contains("cancelled"),
            "error must include current state 'cancelled'; got: {msg}"
        );
    }
}

#[tokio::test]
async fn test_complete_on_already_done_returns_clear_error() {
    let pack = pack(rt());
    let resp = assign(&pack, json!({"title": "double complete test"})).await;
    let id = resp["full_id"].as_str().unwrap().to_string();

    pack.dispatch("gtd.transition", json!({"id": id, "status": "next"}))
        .await
        .expect("transition to next must succeed");

    let done = pack
        .dispatch("gtd.complete", json!({"id": id, "result": "shipped"}))
        .await
        .expect("first complete must succeed");
    assert_eq!(done["to"], "done");

    let err = pack
        .dispatch("gtd.complete", json!({"id": id}))
        .await
        .unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("terminal state"),
        "complete on already-done must mention terminal state; got: {msg}"
    );
    assert!(
        msg.contains("done"),
        "error must name the current terminal state; got: {msg}"
    );
}

#[tokio::test]
async fn complete_from_inbox_succeeds_per_lifecycle_table() {
    let pack = pack(rt());
    let resp = assign(&pack, json!({"title": "inbox task"})).await;
    let id = resp["full_id"].as_str().unwrap().to_string();
    assert_eq!(resp["status"], "inbox");

    let done = pack
        .dispatch("gtd.complete", json!({"id": id}))
        .await
        .expect("ADR-019 permits inbox -> done");
    assert_eq!(done["from"], "inbox");
    assert_eq!(done["to"], "done");
}

#[tokio::test]
async fn legacy_tasks_missing_status_can_transition_and_complete_from_semantic_inbox() {
    let runtime = rt();
    let token = runtime.authorize(Namespace::local()).unwrap();

    let mut transition_task = khive_storage::Note::new("local", "task", "legacy transition body");
    transition_task.name = Some("legacy transition body".to_string());
    transition_task.properties = Some(json!({
        "priority": "p2",
        "description": "legacy transition body",
    }));
    let transition_id = transition_task.id;
    let transition_revision = transition_task.updated_at;

    let mut complete_task = khive_storage::Note::new("local", "task", "legacy complete body");
    complete_task.name = Some("legacy complete body".to_string());
    complete_task.properties = Some(json!({
        "priority": "p2",
        "description": "legacy complete body",
    }));
    let complete_id = complete_task.id;
    let complete_revision = complete_task.updated_at;

    let store = runtime.notes(&token).expect("note store");
    store
        .upsert_note(transition_task)
        .await
        .expect("seed legacy transition task");
    store
        .upsert_note(complete_task)
        .await
        .expect("seed legacy complete task");

    let pack = pack(runtime.clone());
    let transitioned = pack
        .dispatch(
            "gtd.transition",
            json!({"id": transition_id.to_string(), "status": "next"}),
        )
        .await
        .expect("missing status must transition from semantic inbox");
    assert_eq!(transitioned["from"], "inbox");
    assert_eq!(transitioned["to"], "next");
    assert_eq!(transitioned["transitioned"], true);
    assert!(transitioned["audit_persisted"].is_boolean());

    let completed = pack
        .dispatch(
            "gtd.complete",
            json!({"id": complete_id.to_string(), "result": "legacy shipped"}),
        )
        .await
        .expect("missing status must complete from semantic inbox");
    assert_eq!(completed["from"], "inbox");
    assert_eq!(completed["to"], "done");
    assert_eq!(completed["completed"], true);
    assert!(completed["audit_persisted"].is_boolean());

    let transitioned_note = runtime
        .notes(&token)
        .expect("note store")
        .get_note(transition_id)
        .await
        .expect("read transitioned task")
        .expect("transitioned task exists");
    assert!(transitioned_note.updated_at > transition_revision);
    assert_eq!(
        transitioned_note
            .properties
            .as_ref()
            .and_then(|properties| properties.get("status"))
            .and_then(|status| status.as_str()),
        Some("next")
    );
    assert_eq!(
        transitioned_note
            .properties
            .as_ref()
            .and_then(|properties| properties.get("description"))
            .and_then(|description| description.as_str()),
        Some(transitioned_note.content.as_str())
    );

    let completed_note = runtime
        .notes(&token)
        .expect("note store")
        .get_note(complete_id)
        .await
        .expect("read completed task")
        .expect("completed task exists");
    assert!(completed_note.updated_at > complete_revision);
    assert_eq!(
        completed_note
            .properties
            .as_ref()
            .and_then(|properties| properties.get("status"))
            .and_then(|status| status.as_str()),
        Some("done")
    );
    assert_eq!(
        completed_note
            .properties
            .as_ref()
            .and_then(|properties| properties.get("description"))
            .and_then(|description| description.as_str()),
        Some(completed_note.content.as_str())
    );
}

#[tokio::test]
async fn complete_from_waiting_succeeds_per_lifecycle_table() {
    let pack = pack(rt());
    let resp = assign(&pack, json!({"title": "waiting task", "status": "waiting"})).await;
    let id = resp["full_id"].as_str().unwrap().to_string();

    let done = pack
        .dispatch("gtd.complete", json!({"id": id}))
        .await
        .expect("ADR-019 permits waiting -> done");
    assert_eq!(done["from"], "waiting");
    assert_eq!(done["to"], "done");
}

#[tokio::test]
async fn complete_from_someday_succeeds_per_lifecycle_table() {
    let pack = pack(rt());
    let resp = assign(&pack, json!({"title": "someday task", "status": "someday"})).await;
    let id = resp["full_id"].as_str().unwrap().to_string();

    let done = pack
        .dispatch("gtd.complete", json!({"id": id}))
        .await
        .expect("ADR-019 permits someday -> done");
    assert_eq!(done["from"], "someday");
    assert_eq!(done["to"], "done");
}

#[tokio::test]
async fn complete_from_next_succeeds() {
    let pack = pack(rt());
    let resp = assign(&pack, json!({"title": "next task", "status": "next"})).await;
    let id = resp["full_id"].as_str().unwrap().to_string();

    let done = pack
        .dispatch("gtd.complete", json!({"id": id}))
        .await
        .expect("complete from next must succeed");
    assert_eq!(done["from"], "next");
    assert_eq!(done["to"], "done");
}

#[tokio::test]
async fn complete_from_active_succeeds() {
    let pack = pack(rt());
    let resp = assign(&pack, json!({"title": "active task", "status": "active"})).await;
    let id = resp["full_id"].as_str().unwrap().to_string();

    let done = pack
        .dispatch("gtd.complete", json!({"id": id}))
        .await
        .expect("complete from active must succeed");
    assert_eq!(done["from"], "active");
    assert_eq!(done["to"], "done");
}

#[tokio::test]
async fn cc1_complete_with_status_cancelled_reaches_cancelled() {
    let pack = pack(rt());
    let resp = assign(&pack, json!({"title": "cc1-cancel-test", "status": "next"})).await;
    let id = resp["full_id"].as_str().unwrap().to_string();

    let result = pack
        .dispatch("gtd.complete", json!({"id": id, "status": "cancelled"}))
        .await
        .expect("complete(status=cancelled) must succeed");

    assert_eq!(
        result["to"], "cancelled",
        "complete(status=cancelled) must transition to 'cancelled', not 'done'; got: {result}"
    );
    assert_eq!(result["completed"], true);
    assert!(
        result["is_terminal"].as_bool().unwrap_or(false),
        "cancelled must be a terminal state; got: {result}"
    );
}

#[tokio::test]
async fn cc1_complete_with_status_done_still_works() {
    let pack = pack(rt());
    let resp = assign(&pack, json!({"title": "cc1-done-test", "status": "next"})).await;
    let id = resp["full_id"].as_str().unwrap().to_string();

    let result = pack
        .dispatch("gtd.complete", json!({"id": id, "status": "done"}))
        .await
        .expect("complete(status=done) must succeed");

    assert_eq!(result["to"], "done", "explicit status=done must work");
}

#[tokio::test]
async fn cc1_complete_default_is_done() {
    let pack = pack(rt());
    let resp = assign(
        &pack,
        json!({"title": "cc1-default-test", "status": "next"}),
    )
    .await;
    let id = resp["full_id"].as_str().unwrap().to_string();

    let result = pack
        .dispatch("gtd.complete", json!({"id": id}))
        .await
        .expect("complete() with no status must default to done");

    assert_eq!(result["to"], "done", "default status must be 'done'");
}

#[tokio::test]
async fn cc1_complete_invalid_status_is_rejected() {
    let pack = pack(rt());
    let resp = assign(&pack, json!({"title": "cc1-bogus-test", "status": "next"})).await;
    let id = resp["full_id"].as_str().unwrap().to_string();

    let err = pack
        .dispatch("gtd.complete", json!({"id": id, "status": "bogus"}))
        .await
        .unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("\"done\" or \"cancelled\""),
        "invalid status must be rejected with helpful message; got: {msg}"
    );
}

#[tokio::test]
async fn complete_response_includes_completed_at() {
    let pack = pack(rt());
    let resp = assign(&pack, json!({"title": "track completion time"})).await;
    let id = resp["full_id"].as_str().unwrap().to_string();

    pack.dispatch("gtd.transition", json!({"id": id, "status": "active"}))
        .await
        .expect("transition to active must succeed");

    let done = pack
        .dispatch("gtd.complete", json!({"id": id, "result": "shipped"}))
        .await
        .expect("complete must succeed");

    let completed_at = done["completed_at"]
        .as_str()
        .expect("completed_at must be in response");
    chrono::DateTime::parse_from_rfc3339(completed_at)
        .unwrap_or_else(|e| panic!("completed_at not RFC 3339: {completed_at} — {e}"));
}

#[tokio::test]
async fn complete_sets_properties_status_to_done() {
    let rt = rt();
    let fixture = pack(rt.clone());

    let resp = assign(&fixture, json!({"title": "check status after complete"})).await;
    let id = resp["full_id"].as_str().unwrap().to_string();
    let uuid = uuid::Uuid::parse_str(&id).unwrap();

    fixture
        .dispatch("gtd.transition", json!({"id": id, "status": "next"}))
        .await
        .expect("transition to next must succeed");

    fixture
        .dispatch("gtd.complete", json!({"id": id}))
        .await
        .expect("complete must succeed");

    let token = rt.authorize(Namespace::local()).unwrap();
    let note = rt
        .notes(&token)
        .expect("note store")
        .get_note(uuid)
        .await
        .expect("get_note")
        .expect("note must exist");

    let gtd_status = note
        .properties
        .as_ref()
        .and_then(|p| p.get("status"))
        .and_then(|v| v.as_str())
        .expect("properties.status must be set");
    assert_eq!(
        gtd_status, "done",
        "properties.status must be 'done' after complete"
    );

    let has_completed_at = note
        .properties
        .as_ref()
        .and_then(|p| p.get("completed_at"))
        .is_some();
    assert!(
        has_completed_at,
        "properties.completed_at must be set after complete"
    );
}

#[tokio::test]
async fn complete_after_transition_to_active_succeeds() {
    let pack = pack(rt());
    let resp = assign(&pack, json!({"title": "transition then complete"})).await;
    let id = resp["full_id"].as_str().unwrap().to_string();

    pack.dispatch("gtd.transition", json!({"id": id, "status": "active"}))
        .await
        .expect("transition to active must succeed");

    let done = pack
        .dispatch("gtd.complete", json!({"id": id}))
        .await
        .expect("complete from active after transition must succeed");

    assert_eq!(done["completed"].as_bool(), Some(true));
    assert_eq!(done["from"].as_str(), Some("active"));
    assert_eq!(done["to"].as_str(), Some("done"));
    assert_eq!(done["is_terminal"].as_bool(), Some(true));
    let completed_at = done["completed_at"]
        .as_str()
        .expect("completed_at must be present");
    chrono::DateTime::parse_from_rfc3339(completed_at)
        .unwrap_or_else(|e| panic!("completed_at not RFC 3339: {completed_at} - {e}"));
}

#[tokio::test]
async fn dsl_parallel_c2_double_complete_second_must_fail() {
    let pack = pack(rt());
    let resp = assign(&pack, json!({"title": "race-test", "status": "next"})).await;
    let id = resp["full_id"].as_str().unwrap().to_string();

    let first = pack
        .dispatch("gtd.complete", json!({"id": id, "result": "op-A"}))
        .await
        .expect("first complete must succeed");
    assert_eq!(first["to"], "done");

    let err = pack
        .dispatch("gtd.complete", json!({"id": id, "result": "op-B"}))
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("terminal state"),
        "dsl-parallel C2: second complete must fail with terminal-state error; got: {err}"
    );
}

#[tokio::test]
async fn noop_transition_without_note_reports_note_recorded_false() {
    let pack = pack(rt());
    let resp = assign(
        &pack,
        json!({"title": "noop no-note field test", "status": "next"}),
    )
    .await;
    let id = resp["full_id"].as_str().unwrap().to_string();

    let r = pack
        .dispatch("gtd.transition", json!({"id": id, "status": "next"}))
        .await
        .unwrap();
    assert_eq!(r["transitioned"], false);
    assert_eq!(r["reason"], "already in target status");
    assert_eq!(
        r["note_recorded"], false,
        "note_recorded is unconditional: issue #15 made it conditional so that `false` could not \
         be read as `your note was dropped`, and that reading is now impossible because a note \
         with content is refused before this response is built"
    );
}

#[tokio::test]
async fn same_status_note_changes_only_the_annotation_and_row_revision() {
    let runtime = rt();
    let fixture = pack(runtime.clone());
    let task = assign(&fixture, json!({"title":"annotation", "status":"next"})).await;
    let id: uuid::Uuid = task["full_id"].as_str().unwrap().parse().unwrap();
    let token = runtime.authorize(Namespace::local()).unwrap();
    let store = runtime.notes(&token).unwrap();
    for (status, extra) in [
        ("waiting", json!({"revisit_at":"2026-01-02T08:30:00Z"})),
        ("done", json!({})),
    ] {
        let mut args = extra;
        args["id"] = json!(id);
        args["status"] = json!(status);
        fixture.dispatch("gtd.transition", args).await.unwrap();
        let before = store.get_note(id).await.unwrap().unwrap();
        let reply = fixture.dispatch("gtd.transition", json!({
            "id": id, "status": status, "expected_version": before.version, "note":"  dated update  ",
        })).await.expect("persist the annotation");
        let after = store.get_note(id).await.unwrap().unwrap();
        assert_eq!(reply["transitioned"], false);
        assert_eq!(reply["note_recorded"], true);
        assert_eq!(reply["reason"], "already in target status");
        assert!(reply.get("note").is_none());
        assert_eq!(reply["from"], status);
        assert_eq!(reply["to"], status);
        assert_eq!(reply["version"], after.version);
        assert_eq!(after.version, before.version + 1);
        assert!(after.updated_at > before.updated_at);
        let mut expected = before.properties.unwrap();
        expected["transition_note"] = json!("  dated update  ");
        assert_eq!(after.properties, Some(expected));
    }
}

#[tokio::test]
async fn repeated_annotations_replace_only_the_last_note_and_refuse_stale_versions() {
    let runtime = rt();
    let fixture = pack(runtime.clone());
    let assigned = assign(&fixture, json!({"title":"follow up", "status":"next"})).await;
    let id: uuid::Uuid = assigned["full_id"].as_str().unwrap().parse().unwrap();
    let token = runtime.authorize(Namespace::local()).unwrap();
    let store = runtime.notes(&token).unwrap();
    for text in ["first update", "second update"] {
        let before = store.get_note(id).await.unwrap().unwrap();
        let args =
            json!({"id": id, "status":"next", "note":text, "expected_version":before.version});
        let result = fixture
            .dispatch("gtd.transition", args.clone())
            .await
            .unwrap();
        assert_eq!(result["note_recorded"], true);
        let after = store.get_note(id).await.unwrap().unwrap();
        assert_eq!(after.properties.as_ref().unwrap()["transition_note"], text);
        fixture
            .dispatch("gtd.transition", args)
            .await
            .expect_err("stale note revision");
        let unchanged = store.get_note(id).await.unwrap().unwrap();
        assert_eq!(
            serde_json::to_value(unchanged).unwrap(),
            serde_json::to_value(after).unwrap()
        );
    }
    let secret = format!("sk-proj-{}", "A".repeat(80));
    let refusal = fixture
        .dispatch(
            "gtd.transition",
            json!({"id":id, "status":"next", "note":secret}),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        refusal,
        khive_runtime::RuntimeError::SecretDetected(_)
    ));
    assert_eq!(
        store
            .get_note(id)
            .await
            .unwrap()
            .unwrap()
            .properties
            .unwrap()["transition_note"],
        "second update"
    );
}

#[tokio::test]
async fn bare_same_status_call_is_still_idempotent_and_writes_nothing() {
    use khive_storage::{SqlStatement, SqlValue};

    let rt = rt();
    let pack = pack(rt.clone());
    let resp = assign(
        &pack,
        json!({"title": "bare same-status assertion", "status": "next"}),
    )
    .await;
    let id = resp["full_id"].as_str().unwrap().to_string();

    let read_revision = |rt: khive_runtime::KhiveRuntime, id: String| async move {
        let sql = rt.sql();
        let mut reader = sql.reader().await.expect("sql reader");
        let rows = reader
            .query_all(SqlStatement {
                sql: "SELECT version, updated_at FROM notes WHERE id = ?1".into(),
                params: vec![SqlValue::Text(id)],
                label: None,
            })
            .await
            .expect("revision query");
        assert_eq!(rows.len(), 1, "task row must exist");
        format!(
            "{:?}|{:?}",
            rows[0].get("version"),
            rows[0].get("updated_at")
        )
    };

    let before = read_revision(rt.clone(), id.clone()).await;

    let r = pack
        .dispatch("gtd.transition", json!({"id": id, "status": "next"}))
        .await
        .expect("a bare same-status call still succeeds");
    assert_eq!(r["transitioned"], false);
    assert_eq!(r["note_recorded"], false);
    assert_eq!(r["reason"], "already in target status");
    assert!(r.get("audit_persisted").is_none());

    let after = read_revision(rt.clone(), id.clone()).await;
    assert_eq!(
        before, after,
        "the assertion must not advance the version or the update timestamp"
    );
}

#[tokio::test]
async fn empty_string_noop_note_is_ignored() {
    use khive_storage::{SqlStatement, SqlValue};

    let rt = rt();
    let pack = pack(rt.clone());
    let resp = assign(
        &pack,
        json!({"title": "noop empty note test", "status": "next"}),
    )
    .await;
    let id = resp["full_id"].as_str().unwrap().to_string();

    for note in [json!(""), json!(" \t "), json!(null)] {
        let r = pack
            .dispatch(
                "gtd.transition",
                json!({"id": id, "status": "next", "note": note}),
            )
            .await
            .expect("noop transition with empty note should succeed");
        assert_eq!(r["transitioned"], false);
        assert_eq!(r["note_recorded"], false);
        assert!(r.get("audit_persisted").is_none());
    }

    let sql = rt.sql();
    let mut reader = sql.reader().await.expect("sql reader");
    let rows = reader
        .query_all(SqlStatement {
            sql: "SELECT json_extract(properties, '$.transition_note') as tn \
                  FROM notes WHERE id = ?1"
                .into(),
            params: vec![SqlValue::Text(id.clone())],
            label: None,
        })
        .await
        .expect("properties query");
    assert_eq!(
        rows[0].get("tn").and_then(|v| {
            if let SqlValue::Text(s) = v {
                Some(s.as_str())
            } else {
                None
            }
        }),
        None,
        "an explicitly supplied empty note is not persisted on a no-op"
    );
}

/// A task id that resolves to no note renders its refusal prefix once (#2864).
/// `NotFound` renders as `not found: {payload}`, so an assertion on the variant
/// alone passes whether or not the payload repeats the prefix.
#[tokio::test]
async fn completing_a_missing_task_renders_not_found_once() {
    let pack = pack(rt());
    let missing = "00000000-0000-4000-8000-000000002864";
    let err = pack
        .dispatch("gtd.complete", json!({"id": missing, "result": "shipped"}))
        .await
        .unwrap_err();
    assert_eq!(err.to_string(), format!("not found: {missing}"));
}

#[tokio::test]
async fn active_and_waiting_tasks_park_directly_in_someday() {
    let pack = pack(rt());

    for from in ["active", "waiting"] {
        let resp = assign(&pack, json!({"title": format!("park from {from}")})).await;
        let id = resp["full_id"].as_str().unwrap().to_string();
        pack.dispatch("gtd.transition", json!({"id": id, "status": from}))
            .await
            .unwrap_or_else(|err| panic!("inbox -> {from} must succeed: {err}"));

        let parked = pack
            .dispatch(
                "gtd.transition",
                json!({"id": id, "status": "someday", "note": "deferred"}),
            )
            .await
            .unwrap_or_else(|err| panic!("{from} -> someday must succeed: {err}"));
        assert_eq!(parked["transitioned"], true);
        assert_eq!(parked["from"], from);
        assert_eq!(parked["to"], "someday");
    }
}
