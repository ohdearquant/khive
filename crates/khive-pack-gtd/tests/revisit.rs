mod common;

use common::{assign, pack, rt, Fixture};
use khive_runtime::{KhiveRuntime, Namespace, RuntimeConfig};
use khive_storage::{SqlStatement, SqlValue};
use serde_json::{json, Value};
use std::path::PathBuf;

const DATE: &str = "2026-01-02T08:30:00.123456789Z";
const SAME_DATE: &str = "2026-01-02T14:00:00.123456789+05:30";

struct ScratchDir(PathBuf);

impl ScratchDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("gtd-revisit-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn dispatch(fixture: &Fixture, verb: &str, args: Value) -> Value {
    fixture.dispatch(verb, args).await.unwrap()
}

async fn properties(runtime: &KhiveRuntime, id: &Value) -> Value {
    let token = runtime.authorize(Namespace::local()).unwrap();
    runtime
        .notes(&token)
        .unwrap()
        .get_note(id.as_str().unwrap().parse().unwrap())
        .await
        .unwrap()
        .unwrap()
        .properties
        .unwrap()
}

#[tokio::test]
async fn assignment_replays_equal_instants_and_shared_create_checks_the_parked_invariant() {
    let fixture = pack(rt());
    let args = json!({
        "title": "revisit", "description": "same content", "status": "waiting",
        "revisit_at": SAME_DATE, "due": "2026-01-03T00:00:00Z", "idempotency_key": "parked-demo"
    });
    let task = assign(&fixture, args.clone()).await;
    assert_eq!(task["properties"]["revisit_at"], DATE);
    assert_eq!(task["due"], "2026-01-03T00:00:00+00:00");
    let mut replay = args;
    replay["revisit_at"] = json!(DATE);
    let same = assign(&fixture, replay.clone()).await;
    assert_eq!(same["full_id"], task["full_id"]);
    assert_eq!(same["replayed"], true);
    replay["revisit_at"] = Value::Null;
    let conflict = fixture.dispatch("gtd.assign", replay).await.unwrap_err();
    assert!(
        conflict.to_string().contains("idempotency_key_conflict"),
        "{conflict}"
    );

    for (status, date) in [
        ("active", json!(DATE)),
        ("waiting", json!("2026-02-30T08:30:00Z")),
        ("waiting", json!("2026-01-02T08:30:00")),
        ("waiting", json!(1767342600)),
    ] {
        assert!(fixture
            .dispatch(
                "gtd.assign",
                json!({"title":"bad","status":status,"revisit_at":date})
            )
            .await
            .is_err());
        assert!(fixture
            .dispatch(
                "create",
                json!({
                    "kind":"note", "note_kind":"task", "name":"bad shared",
                    "properties":{"status":status,"revisit_at":date}
                })
            )
            .await
            .is_err());
    }
    let generic = dispatch(
        &fixture,
        "create",
        json!({
            "kind":"note", "note_kind":"task", "name":"good shared",
            "properties":{"status":"someday","revisit_at":SAME_DATE}
        }),
    )
    .await;
    let tasks = dispatch(&fixture, "gtd.tasks", json!({"status":"someday"})).await;
    assert_eq!(tasks.as_array().unwrap().len(), 1);
    assert_eq!(tasks[0]["full_id"], generic["id"]);
    assert_eq!(tasks[0]["properties"]["revisit_at"], DATE);
}

#[tokio::test]
async fn parked_transitions_preserve_clear_and_remove_the_date_on_departure() {
    let runtime = rt();
    let fixture = pack(runtime.clone());
    let task = assign(
        &fixture,
        json!({"title":"parked", "status":"waiting","revisit_at":DATE}),
    )
    .await;
    let id = &task["full_id"];

    let refusal = fixture
        .dispatch(
            "gtd.transition",
            json!({
                "id":id, "status":"waiting", "revisit_at": null
            }),
        )
        .await
        .unwrap_err();
    assert!(refusal.to_string().contains("gtd.revisit"), "{refusal}");
    let asserted = dispatch(
        &fixture,
        "gtd.transition",
        json!({"id":id,"status":"waiting"}),
    )
    .await;
    assert_eq!(asserted["transitioned"], false);
    assert_eq!(properties(&runtime, id).await["revisit_at"], DATE);

    dispatch(
        &fixture,
        "gtd.transition",
        json!({"id":id,"status":"someday"}),
    )
    .await;
    assert_eq!(properties(&runtime, id).await["revisit_at"], DATE);
    assert!(fixture
        .dispatch(
            "gtd.transition",
            json!({"id":id,"status":"waiting","revisit_at":null}),
        )
        .await
        .is_err());
    assert_eq!(properties(&runtime, id).await["revisit_at"], DATE);
    assert!(fixture
        .dispatch(
            "gtd.transition",
            json!({"id":id,"status":"active","revisit_at":DATE})
        )
        .await
        .is_err());
    dispatch(
        &fixture,
        "gtd.transition",
        json!({"id":id,"status":"active"}),
    )
    .await;
    assert!(properties(&runtime, id).await.get("revisit_at").is_none());
    dispatch(
        &fixture,
        "gtd.transition",
        json!({"id":id,"status":"waiting","revisit_at":SAME_DATE}),
    )
    .await;
    assert_eq!(properties(&runtime, id).await["revisit_at"], DATE);
    dispatch(
        &fixture,
        "gtd.transition",
        json!({"id":id,"status":"someday","revisit_at":null}),
    )
    .await;
    assert!(properties(&runtime, id).await.get("revisit_at").is_none());

    let completed = assign(
        &fixture,
        json!({"title":"complete", "status":"waiting","revisit_at":DATE}),
    )
    .await;
    dispatch(&fixture, "gtd.complete", json!({"id":completed["full_id"]})).await;
    assert!(properties(&runtime, &completed["full_id"])
        .await
        .get("revisit_at")
        .is_none());

    let cancelled = assign(
        &fixture,
        json!({"title":"cancel", "status":"someday","revisit_at":DATE}),
    )
    .await;
    dispatch(
        &fixture,
        "gtd.transition",
        json!({"id":cancelled["full_id"],"status":"cancelled"}),
    )
    .await;
    assert!(properties(&runtime, &cancelled["full_id"])
        .await
        .get("revisit_at")
        .is_none());
}

#[tokio::test]
async fn revisit_is_guarded_date_only_and_equal_instants_do_not_advance_revision() {
    let runtime = rt();
    let fixture = pack(runtime.clone());
    let task = assign(
        &fixture,
        json!({"title":"date edit","status":"someday","assignee":"alice","due":"2026-05-01"}),
    )
    .await;
    let id = &task["full_id"];
    let token = runtime.authorize(Namespace::local()).unwrap();
    let store = runtime.notes(&token).unwrap();
    let uuid = id.as_str().unwrap().parse().unwrap();
    let initial = store.get_note(uuid).await.unwrap().unwrap();
    for args in [
        json!({"id":id,"expected_status":"someday"}),
        json!({"id":id,"expected_status":"waiting","revisit_at":SAME_DATE}),
        json!({"id":id,"expected_status":"active","revisit_at":SAME_DATE}),
    ] {
        assert!(fixture.dispatch("gtd.revisit", args).await.is_err());
    }
    let edited = dispatch(
        &fixture,
        "gtd.revisit",
        json!({
            "id":id,"expected_status":"someday","revisit_at":SAME_DATE
        }),
    )
    .await;
    assert_eq!(edited["full_id"], *id);
    assert_eq!(edited["revisit_at"], DATE);
    assert_eq!(edited["changed"], true);
    let before_retry = store.get_note(uuid).await.unwrap().unwrap();
    assert!(before_retry.updated_at > initial.updated_at);
    let mut expected = initial.properties.unwrap();
    expected["revisit_at"] = json!(DATE);
    assert_eq!(before_retry.properties.as_ref(), Some(&expected));
    let retry = dispatch(
        &fixture,
        "gtd.revisit",
        json!({
            "id":id,"expected_status":"someday","revisit_at":DATE
        }),
    )
    .await;
    assert_eq!(retry["revisit_at"], DATE);
    assert_eq!(retry["changed"], false);
    let after_retry = store.get_note(uuid).await.unwrap().unwrap();
    assert_eq!(after_retry.updated_at, before_retry.updated_at);
    assert_eq!(after_retry.version, before_retry.version);
    let clear = dispatch(
        &fixture,
        "gtd.revisit",
        json!({
            "id":id,"expected_status":"someday","revisit_at":null
        }),
    )
    .await;
    assert_eq!(clear["revisit_at"], Value::Null);
    assert_eq!(clear["changed"], true);
    assert!(properties(&runtime, id).await.get("revisit_at").is_none());
    dispatch(&fixture, "gtd.complete", json!({"id":id})).await;
    assert!(fixture
        .dispatch(
            "gtd.revisit",
            json!({
                "id":id,"expected_status":"someday","revisit_at":null
            })
        )
        .await
        .is_err());
}

async fn seed_task(
    fixture: &Fixture,
    runtime: &KhiveRuntime,
    args: Value,
    date: Option<Value>,
    created: i64,
    deleted: bool,
) -> Value {
    let row = assign(fixture, args).await;
    let mut props = row["properties"].clone();
    if let Some(date) = date {
        props["revisit_at"] = date;
    }
    runtime
        .sql()
        .writer()
        .await
        .unwrap()
        .execute(SqlStatement {
            sql: "UPDATE notes SET properties = ?1, created_at = ?2, deleted_at = ?3 WHERE id = ?4"
                .into(),
            params: vec![
                SqlValue::Text(props.to_string()),
                SqlValue::Integer(created),
                if deleted {
                    SqlValue::Integer(999)
                } else {
                    SqlValue::Null
                },
                SqlValue::Text(row["full_id"].as_str().unwrap().to_owned()),
            ],
            label: Some("test_revisit_legacy_dates".into()),
        })
        .await
        .unwrap();
    row["full_id"].clone()
}

#[tokio::test]
async fn revisit_due_and_counts_filter_legacy_rows_in_scope_before_pagination() {
    let dir = ScratchDir::new();
    let runtime = KhiveRuntime::new(RuntimeConfig {
        db_path: Some(dir.0.join("revisit.db")),
        brain_profile: None,
        ..RuntimeConfig::no_embeddings()
    })
    .unwrap();
    let fixture = pack(runtime.clone());
    let mut ids = Vec::new();
    for (title, status, assignee, tag, ns, date, created, deleted) in [
        (
            "first",
            "waiting",
            "alice",
            "round",
            "local",
            Some(json!("2001-05-02T09:00:00+09:00")),
            92,
            false,
        ),
        (
            "second",
            "someday",
            "alice",
            "round",
            "local",
            Some(json!("2001-05-01T22:59:57-01:00")),
            89,
            false,
        ),
        (
            "future",
            "waiting",
            "alice",
            "round",
            "local",
            Some(json!("2999-01-01T00:00:00Z")),
            160,
            false,
        ),
        (
            "bad date",
            "waiting",
            "alice",
            "round",
            "local",
            Some(json!("2001-02-30T00:00:00Z")),
            159,
            false,
        ),
        (
            "no offset",
            "someday",
            "alice",
            "round",
            "local",
            Some(json!("2001-01-01T00:00:00")),
            158,
            false,
        ),
        (
            "missing", "waiting", "alice", "round", "local", None, 157, false,
        ),
        (
            "null",
            "someday",
            "alice",
            "round",
            "local",
            Some(Value::Null),
            143,
            false,
        ),
        (
            "hidden",
            "someday",
            "alice",
            "round",
            "other",
            Some(json!(DATE)),
            142,
            false,
        ),
        (
            "deleted",
            "waiting",
            "alice",
            "round",
            "local",
            Some(json!(DATE)),
            141,
            true,
        ),
        (
            "untagged",
            "someday",
            "alice",
            "different",
            "local",
            Some(json!(DATE)),
            140,
            false,
        ),
        (
            "other assignee",
            "someday",
            "bob",
            "round",
            "local",
            Some(json!(DATE)),
            139,
            false,
        ),
        (
            "unparked",
            "next",
            "alice",
            "round",
            "local",
            Some(json!(DATE)),
            138,
            false,
        ),
    ] {
        ids.push(
            seed_task(
                &fixture,
                &runtime,
                json!({
                    "title":title,"status":status,"assignee":assignee,"tags":[tag],"namespace":ns
                }),
                date,
                created,
                deleted,
            )
            .await,
        );
    }
    let mut args = json!({"namespace":"local","assignee":"alice","tags":["round"],"revisit_due":true,"limit":1});
    let first = dispatch(&fixture, "gtd.tasks", args.clone()).await;
    assert_eq!(first["has_more"], true);
    assert_eq!(first["tasks"].as_array().unwrap().len(), 1);
    assert_eq!(first["tasks"][0]["full_id"], ids[0]);
    args["offset"] = json!(1);
    let second = dispatch(&fixture, "gtd.tasks", args.clone()).await;
    assert_eq!(second.as_array().unwrap().len(), 1);
    assert_eq!(second[0]["full_id"], ids[1]);
    args["status"] = json!("waiting");
    assert_eq!(dispatch(&fixture, "gtd.tasks", args).await, json!([]));
    let hidden = dispatch(
        &fixture,
        "gtd.tasks",
        json!({"namespace":"other","revisit_due":true}),
    )
    .await;
    assert_eq!(hidden.as_array().unwrap().len(), 1);
    assert_eq!(hidden[0]["full_id"], ids[7]);
    let counts = dispatch(
        &fixture,
        "gtd.counts",
        json!({
            "namespace":"local","assignee":"alice","include_revisit":true,"tag":"round"
        }),
    )
    .await;
    assert_eq!(counts["by_status"]["waiting"], 4);
    assert_eq!(counts["by_status"]["someday"], 4);
    assert_eq!(
        counts["revisit"],
        json!({
            "waiting":{"with_date":2,"without_date":2},
            "someday":{"with_date":2,"without_date":2}
        })
    );
    assert_eq!(counts["tag"]["open"], 8);
    let old_counts = dispatch(
        &fixture,
        "gtd.counts",
        json!({"namespace":"local","assignee":"alice"}),
    )
    .await;
    assert!(old_counts.get("revisit").is_none());
    assert_eq!(counts["by_status"], old_counts["by_status"]);
    assert_eq!(
        properties(&runtime, &ids[3]).await["revisit_at"],
        "2001-02-30T00:00:00Z"
    );
    assert_eq!(
        properties(&runtime, &ids[6]).await.get("revisit_at"),
        Some(&Value::Null)
    );
}
