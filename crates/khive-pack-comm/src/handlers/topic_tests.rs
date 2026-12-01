use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use khive_runtime::{
    AllowAllGate, BackendId, Namespace, RuntimeConfig, VerbRegistry, VerbRegistryBuilder,
};

use super::*;
use crate::CommPack;

struct Party {
    registry: VerbRegistry,
    runtime: KhiveRuntime,
}

impl Party {
    async fn call(&self, verb: &str, params: Value) -> Result<Value, RuntimeError> {
        self.registry.dispatch(verb, params).await
    }

    fn token(&self) -> NamespaceToken {
        self.runtime.authorize(Namespace::local()).unwrap()
    }
}

fn party(backend: &Arc<khive_db::StorageBackend>, actor: &str) -> Party {
    let runtime = KhiveRuntime::from_backend(
        Arc::clone(backend),
        RuntimeConfig {
            default_namespace: Namespace::local(),
            gate: Arc::new(AllowAllGate),
            packs: vec!["kg".to_string(), "comm".to_string()],
            backend_id: BackendId::main(),
            actor_id: Some(actor.to_string()),
            ..khive_runtime::RuntimeConfig::no_embeddings()
        },
    );
    let mut builder = VerbRegistryBuilder::new();
    builder.register(khive_pack_kg::KgPack::new(runtime.clone()));
    builder.register(CommPack::new(runtime.clone()));
    builder.with_actor_id(Some(actor.to_string()));
    builder.with_default_namespace("local");
    Party {
        registry: builder.build().expect("actor registry"),
        runtime,
    }
}

/// Four actors on one store: `alice` opens topics, `bob` and `carol` take part, `dave` is outside.
fn forum() -> [Party; 4] {
    let backend = khive_db::StorageBackend::memory().expect("in-memory backend");
    backend.pool().run_migrations().expect("migrations");
    let backend = Arc::new(backend);
    ["actor:alice", "actor:bob", "actor:carol", "actor:dave"].map(|actor| party(&backend, actor))
}

async fn scalar(runtime: &KhiveRuntime, sql: String) -> i64 {
    let value = runtime
        .sql()
        .reader()
        .await
        .unwrap()
        .query_scalar(SqlStatement {
            sql,
            params: vec![],
            label: Some("topic-test-count".into()),
        })
        .await
        .unwrap();
    match value {
        Some(SqlValue::Integer(n)) => n,
        other => panic!("unexpected count: {other:?}"),
    }
}

/// Live message notes that carry this topic.
async fn copies(runtime: &KhiveRuntime, topic_id: &str) -> i64 {
    scalar(
        runtime,
        format!(
            "SELECT count(*) FROM notes WHERE kind = 'message' AND deleted_at IS NULL \
             AND json_extract(properties, '$.topic.id') = '{topic_id}'"
        ),
    )
    .await
}

async fn member_rows(runtime: &KhiveRuntime, topic_id: &str) -> i64 {
    scalar(
        runtime,
        format!("SELECT count(*) FROM comm_topic_member WHERE topic_id = '{topic_id}'"),
    )
    .await
}

/// Live message notes. A refusal before the first open leaves the topic tables uncreated, so a
/// test that expects nothing written counts messages instead of topic rows.
async fn messages(runtime: &KhiveRuntime) -> i64 {
    scalar(
        runtime,
        "SELECT count(*) FROM notes WHERE kind = 'message' AND deleted_at IS NULL".to_string(),
    )
    .await
}

async fn topic_rows(runtime: &KhiveRuntime) -> i64 {
    scalar(runtime, "SELECT count(*) FROM comm_topic".to_string()).await
}

fn reason(error: &RuntimeError) -> Option<String> {
    match error {
        RuntimeError::Khive(error) => error
            .details()
            .and_then(|details| details.get("reason"))
            .map(str::to_owned),
        _ => None,
    }
}

fn assert_reason(error: RuntimeError, expected: &str) {
    assert_eq!(
        reason(&error).as_deref(),
        Some(expected),
        "expected reason {expected}: {error}"
    );
}

fn assert_invalid(error: RuntimeError, needle: &str) {
    let text = error.to_string();
    assert!(
        text.contains(needle),
        "expected an error naming {needle:?}: {text}"
    );
}

async fn open(opener: &Party, slug: &str, participants: &[&str]) -> Value {
    opener
        .call(
            "comm.topic_open",
            json!({"slug": slug, "title": "Release plan", "participants": participants,
                   "content": "first post"}),
        )
        .await
        .expect("topic_open")
}

fn id_of(response: &Value) -> String {
    response["topic_id"].as_str().expect("topic_id").to_owned()
}

async fn inbox(party: &Party) -> Value {
    party
        .call("comm.inbox", json!({"status": "all"}))
        .await
        .expect("inbox")
}

fn post_params(topic_id: &str, content: &str) -> PostParams {
    deser(json!({"id": topic_id, "content": content})).unwrap()
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn topic_open_writes_post_one_and_the_member_rows_in_one_unit() {
    let [alice, _bob, _carol, _dave] = forum();
    let opened = open(
        &alice,
        "release",
        &["actor:bob", "actor:carol", "actor:bob"],
    )
    .await;
    let topic_id = id_of(&opened);
    assert_eq!(opened["number"], 1);
    assert_eq!(
        opened["full_id"], opened["topic_id"],
        "the topic id is the opening post's note id"
    );
    assert_eq!(opened["subject"], "release #1");
    assert_eq!(opened["thread_id"], topic_id.as_str());
    assert_eq!(
        opened["participants"],
        json!(["actor:alice", "actor:bob", "actor:carol"])
    );
    assert_eq!(opened["delivered_to"], json!(["actor:bob", "actor:carol"]));
    assert_eq!(copies(&alice.runtime, &topic_id).await, 3);
    assert_eq!(member_rows(&alice.runtime, &topic_id).await, 3);
    assert_eq!(topic_rows(&alice.runtime).await, 1);

    let taken = alice
        .call(
            "comm.topic_open",
            json!({"slug": "release", "title": "Other", "participants": ["actor:carol"],
                   "content": "second"}),
        )
        .await
        .unwrap_err();
    assert_reason(taken, "topic_slug_taken");
    assert_eq!(topic_rows(&alice.runtime).await, 1);
    assert_eq!(copies(&alice.runtime, &topic_id).await, 3);
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn posts_are_numbered_and_reach_every_other_participant() {
    let [alice, bob, carol, dave] = forum();
    let topic_id = id_of(&open(&alice, "release", &["actor:bob", "actor:carol"]).await);

    let second = bob
        .call(
            "comm.post",
            json!({"id": topic_id, "content": "bob speaks"}),
        )
        .await
        .unwrap();
    assert_eq!(second["number"], 2);
    assert_eq!(second["subject"], "release #2");
    assert_eq!(
        second["delivered_to"],
        json!(["actor:alice", "actor:carol"])
    );

    let third = alice
        .call(
            "comm.post",
            json!({"id": "release", "content": "we ship", "tag": "decision", "cites": [2]}),
        )
        .await
        .unwrap();
    assert_eq!(third["number"], 3);
    assert_eq!(third["subject"], "release #3 (decision)");

    assert_eq!(inbox(&alice).await["count"], 1);
    assert_eq!(inbox(&bob).await["count"], 2);
    assert_eq!(inbox(&carol).await["count"], 3);
    assert_eq!(inbox(&dave).await["count"], 0);
    let carol_inbox = inbox(&carol).await;
    for row in carol_inbox["messages"].as_array().unwrap() {
        assert_eq!(row["properties"]["topic"]["id"], topic_id.as_str());
        assert_eq!(row["properties"]["thread_id"], topic_id.as_str());
    }
    assert_eq!(copies(&alice.runtime, &topic_id).await, 9);

    let outsider = dave
        .call("comm.post", json!({"id": topic_id, "content": "let me in"}))
        .await
        .unwrap_err();
    assert!(matches!(outsider, RuntimeError::NotFound(_)), "{outsider}");
    assert!(bob
        .call(
            "comm.post",
            json!({"id": topic_id, "content": "x", "subject": "mine"})
        )
        .await
        .is_err());
    assert_eq!(copies(&alice.runtime, &topic_id).await, 9);
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn post_validation_refuses_bad_tags_and_cites() {
    let [alice, _bob, _carol, _dave] = forum();
    let topic_id = id_of(&open(&alice, "release", &["actor:bob"]).await);
    for (params, needle) in [
        (json!({"content": "x", "tag": "note"}), "`tag`"),
        (json!({"content": "x", "cites": []}), "`cites`"),
        (json!({"content": "x", "cites": [0]}), "start at 1"),
        (json!({"content": "x", "cites": [2]}), "not lower than"),
        (json!({"content": "x", "cites": vec![1; 17]}), "`cites`"),
        (json!({"content": "  "}), "`content`"),
    ] {
        let mut params = params;
        params["id"] = json!(topic_id);
        let error = alice.call("comm.post", params).await.unwrap_err();
        assert_invalid(error, needle);
    }
    assert_eq!(copies(&alice.runtime, &topic_id).await, 2);
    let cited = alice
        .call(
            "comm.post",
            json!({"id": topic_id, "content": "x", "cites": [1]}),
        )
        .await
        .unwrap();
    assert_eq!(cited["number"], 2);
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_post_read_before_another_post_commits_writes_nothing() {
    let [alice, bob, _carol, _dave] = forum();
    let topic_id = id_of(&open(&alice, "release", &["actor:bob"]).await);
    let token = alice.token();
    let (stale, members) = participant_view(&alice.runtime, &token, "post", &topic_id)
        .await
        .unwrap();
    bob.call("comm.post", json!({"id": topic_id, "content": "bob first"}))
        .await
        .unwrap();
    let before = copies(&alice.runtime, &topic_id).await;

    let attempt = post_once(
        &alice.runtime,
        &InboxSignal::new(),
        &token,
        &post_params(&topic_id, "alice late"),
        &[],
        None,
        stale,
        members,
    )
    .await
    .unwrap();
    assert!(matches!(attempt, PostAttempt::Moved));
    assert_eq!(copies(&alice.runtime, &topic_id).await, before);

    let retried = alice
        .call(
            "comm.post",
            json!({"id": topic_id, "content": "alice late"}),
        )
        .await
        .unwrap();
    assert_eq!(retried["number"], 3);
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_post_read_before_a_membership_change_writes_nothing() {
    let [alice, _bob, _carol, _dave] = forum();
    let topic_id = id_of(&open(&alice, "release", &["actor:bob"]).await);
    let token = alice.token();
    let (stale, members) = participant_view(&alice.runtime, &token, "post", &topic_id)
        .await
        .unwrap();
    alice
        .call(
            "comm.topic_members",
            json!({"id": topic_id, "add": ["actor:dave"]}),
        )
        .await
        .unwrap();
    let before = copies(&alice.runtime, &topic_id).await;

    let attempt = post_once(
        &alice.runtime,
        &InboxSignal::new(),
        &token,
        &post_params(&topic_id, "to the old list"),
        &[],
        None,
        stale,
        members,
    )
    .await
    .unwrap();
    assert!(matches!(attempt, PostAttempt::Moved));
    assert_eq!(copies(&alice.runtime, &topic_id).await, before);

    let next = alice
        .call(
            "comm.post",
            json!({"id": topic_id, "content": "to everyone"}),
        )
        .await
        .unwrap();
    assert_eq!(next["number"], 2);
    assert_eq!(next["delivered_to"], json!(["actor:bob", "actor:dave"]));
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn concurrent_posts_take_distinct_numbers() {
    let [alice, bob, carol, _dave] = forum();
    let topic_id = id_of(&open(&alice, "release", &["actor:bob", "actor:carol"]).await);
    let (a, b, c) = tokio::join!(
        alice.call("comm.post", json!({"id": topic_id, "content": "a"})),
        bob.call("comm.post", json!({"id": topic_id, "content": "b"})),
        carol.call("comm.post", json!({"id": topic_id, "content": "c"})),
    );
    let mut numbers: Vec<i64> = [a, b, c]
        .into_iter()
        .map(|result| result.unwrap()["number"].as_i64().unwrap())
        .collect();
    numbers.sort_unstable();
    assert_eq!(numbers, vec![2, 3, 4]);
    assert_eq!(copies(&alice.runtime, &topic_id).await, 12);
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn generic_create_and_update_cannot_forge_or_change_a_post() {
    let [alice, bob, _carol, _dave] = forum();
    let opened = open(&alice, "release", &["actor:bob"]).await;
    let topic_id = id_of(&opened);

    let forged = alice
        .call(
            "create",
            json!({"kind": "message", "content": "forged",
                   "properties": {"topic": {"id": topic_id, "slug": "release", "number": 2}}}),
        )
        .await
        .unwrap_err();
    assert_reason(forged, "topic_post");

    let changed = alice
        .call(
            "update",
            json!({"id": opened["full_id"], "properties": {"blocked_on": "review"}}),
        )
        .await
        .unwrap_err();
    assert_reason(changed, "topic_post");
    assert_eq!(copies(&alice.runtime, &topic_id).await, 2);

    // A content or a name patch carries no properties and is refused the same way, on the
    // opener's copy and on a recipient's.
    let received = inbox(&bob).await["messages"][0]["full_id"].clone();
    for (holder, copy) in [(&alice, opened["full_id"].clone()), (&bob, received)] {
        for patch in [json!({"content": "rewritten"}), json!({"name": "renamed"})] {
            let mut params = patch;
            params["id"] = copy.clone();
            let refused = holder.call("update", params).await.unwrap_err();
            assert_reason(refused, "topic_post");
        }
    }
    assert_eq!(
        scalar(
            &alice.runtime,
            format!(
                "SELECT count(*) FROM notes WHERE json_extract(properties, '$.topic.id') = \
                 '{topic_id}' AND content = 'first post' AND coalesce(name, '') <> 'renamed'"
            ),
        )
        .await,
        2
    );

    let plain = alice
        .call(
            "comm.send",
            json!({"to": "actor:bob", "subject": "s", "content": "plain mail"}),
        )
        .await
        .unwrap();
    let promoted = alice
        .call(
            "update",
            json!({"id": plain["full_id"],
                   "properties": {"topic": {"id": topic_id, "slug": "release", "number": 2}}}),
        )
        .await
        .unwrap_err();
    assert_reason(promoted, "topic_post");
    let control = alice
        .call(
            "update",
            json!({"id": plain["full_id"], "properties": {"blocked_on": "review"}}),
        )
        .await
        .expect("a plain message still takes an unrelated property");
    assert_eq!(control["properties"]["blocked_on"], "review");
    assert!(control["properties"].get("topic").is_none());
    assert_eq!(inbox(&bob).await["count"], 2);
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn generic_delete_cannot_remove_a_post() {
    let [alice, bob, _carol, _dave] = forum();
    let opened = open(&alice, "release", &["actor:bob"]).await;
    let topic_id = id_of(&opened);
    let received = inbox(&bob).await["messages"][0]["full_id"].clone();

    // Neither copy goes, soft or hard, whoever holds it.
    for (holder, copy) in [(&alice, opened["full_id"].clone()), (&bob, received)] {
        for hard in [false, true] {
            let refused = holder
                .call("delete", json!({"id": copy, "hard": hard}))
                .await
                .unwrap_err();
            assert_reason(refused, "topic_post");
        }
    }
    assert_eq!(copies(&alice.runtime, &topic_id).await, 2);
    assert_eq!(
        scalar(
            &alice.runtime,
            format!(
                "SELECT count(*) FROM notes WHERE json_extract(properties, '$.topic.id') = '{topic_id}'"
            ),
        )
        .await,
        2
    );

    let plain = alice
        .call(
            "comm.send",
            json!({"to": "actor:bob", "subject": "s", "content": "plain mail"}),
        )
        .await
        .unwrap();
    let deleted = alice
        .call("delete", json!({"id": plain["full_id"]}))
        .await
        .expect("a plain message still deletes");
    assert_eq!(deleted["deleted"], true);
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn reply_and_send_refuse_a_topic_thread() {
    let [alice, bob, _carol, _dave] = forum();
    let topic_id = id_of(&open(&alice, "release", &["actor:bob"]).await);
    let bob_copy = inbox(&bob).await["messages"][0]["full_id"].clone();

    let replied = bob
        .call("comm.reply", json!({"id": bob_copy, "content": "pairwise"}))
        .await
        .unwrap_err();
    assert_reason(replied, "topic_post");
    let sent = alice
        .call(
            "comm.send",
            json!({"to": "actor:bob", "subject": "s", "content": "side note",
                   "thread_id": topic_id}),
        )
        .await
        .unwrap_err();
    assert_reason(sent, "topic_post");
    assert_eq!(copies(&alice.runtime, &topic_id).await, 2);
    assert_eq!(inbox(&bob).await["count"], 1);
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_message_filed_in_a_topic_thread_is_not_a_post_and_takes_no_reply() {
    let [alice, bob, _carol, _dave] = forum();
    let topic_id = id_of(&open(&alice, "release", &["actor:bob"]).await);
    let filed = |thread_id: &str| {
        json!({"kind": "message", "content": "filed",
               "properties": {"thread_id": thread_id, "direction": "outbound",
                              "from_actor": "actor:alice", "to_actor": "actor:bob"}})
    };

    // Generic create may name the topic's thread; the note is no post and takes no number.
    let forged = alice.call("create", filed(&topic_id)).await.unwrap();
    assert_eq!(copies(&alice.runtime, &topic_id).await, 2);
    let replied = alice
        .call(
            "comm.reply",
            json!({"id": forged["id"], "content": "pairwise"}),
        )
        .await
        .unwrap_err();
    assert_reason(replied, "topic_post");
    assert_eq!(inbox(&bob).await["count"], 1);
    let next = bob
        .call("comm.post", json!({"id": topic_id, "content": "second"}))
        .await
        .unwrap();
    assert_eq!(next["number"], 2);

    // The same note in an ordinary thread takes a reply.
    let ordinary = alice
        .call("create", filed(&Uuid::new_v4().to_string()))
        .await
        .unwrap();
    alice
        .call(
            "comm.reply",
            json!({"id": ordinary["id"], "content": "pairwise"}),
        )
        .await
        .expect("a message in an ordinary thread takes a reply");
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn ensuring_the_topic_tables_takes_no_writer_once_they_exist() {
    let [alice, _bob, _carol, _dave] = forum();
    let counted = CountWriters {
        inner: alice.runtime.sql(),
        writers: AtomicUsize::new(0),
    };
    ensure_topic_tables(&counted).await.unwrap();
    assert_eq!(
        counted.writers.load(Ordering::SeqCst),
        1,
        "a store without the topic tables creates them"
    );
    ensure_topic_tables(&counted).await.unwrap();
    assert_eq!(
        counted.writers.load(Ordering::SeqCst),
        1,
        "a store that has the topic tables takes no writer"
    );
    assert_eq!(topic_rows(&alice.runtime).await, 0);
}

/// Counts writer checkouts and passes every call through.
struct CountWriters {
    inner: Arc<dyn SqlAccess>,
    writers: AtomicUsize,
}

#[async_trait::async_trait]
impl SqlAccess for CountWriters {
    async fn reader(&self) -> khive_storage::StorageResult<Box<dyn khive_storage::SqlReader>> {
        self.inner.reader().await
    }

    async fn writer(&self) -> khive_storage::StorageResult<Box<dyn khive_storage::SqlWriter>> {
        self.writers.fetch_add(1, Ordering::SeqCst);
        self.inner.writer().await
    }

    async fn atomic_unit(
        &self,
        op: khive_storage::AtomicUnitOp,
    ) -> khive_storage::StorageResult<Box<dyn Any + Send>> {
        self.inner.atomic_unit(op).await
    }
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn keyed_open_and_post_replay_and_conflict() {
    let [alice, bob, _carol, _dave] = forum();
    let open_args = json!({"slug": "release", "title": "Release plan",
                           "participants": ["actor:bob"], "content": "first",
                           "idempotency_key": "open-one"});
    let opened = alice
        .call("comm.topic_open", open_args.clone())
        .await
        .unwrap();
    assert_eq!(opened["replayed"], false);
    let topic_id = id_of(&opened);
    let replayed = alice
        .call("comm.topic_open", open_args.clone())
        .await
        .unwrap();
    assert_eq!(replayed["replayed"], true);
    for field in [
        "full_id", "topic_id", "slug", "number", "subject", "sent_at", "title",
    ] {
        assert_eq!(replayed[field], opened[field], "open replay field {field}");
    }
    assert_eq!(
        replayed["participants"],
        json!(["actor:alice", "actor:bob"])
    );
    let mut other_slug = open_args.clone();
    other_slug["slug"] = json!("other");
    assert_reason(
        alice.call("comm.topic_open", other_slug).await.unwrap_err(),
        "key_conflict",
    );
    assert_eq!(topic_rows(&alice.runtime).await, 1);

    let post_args = json!({"id": topic_id, "content": "second", "idempotency_key": "post-one"});
    let posted = alice.call("comm.post", post_args.clone()).await.unwrap();
    let again = alice.call("comm.post", post_args.clone()).await.unwrap();
    assert_eq!(again["replayed"], true);
    assert_eq!(again["full_id"], posted["full_id"]);
    assert_eq!(again["number"], 2);
    assert_eq!(again["delivered_to"], json!(["actor:bob"]));
    let mut changed = post_args.clone();
    changed["content"] = json!("different");
    assert_reason(
        alice.call("comm.post", changed).await.unwrap_err(),
        "key_conflict",
    );
    assert_eq!(copies(&alice.runtime, &topic_id).await, 4);

    let bobs = bob.call("comm.post", post_args).await.unwrap();
    assert_eq!(bobs["replayed"], false);
    assert_eq!(bobs["number"], 3);
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_lone_opener_posts_with_no_recipients() {
    let [alice, _bob, _carol, _dave] = forum();
    let topic_id = id_of(&open(&alice, "notes", &["actor:bob"]).await);
    alice
        .call(
            "comm.topic_members",
            json!({"id": topic_id, "remove": ["actor:bob"]}),
        )
        .await
        .unwrap();
    let args = json!({"id": topic_id, "content": "to myself", "idempotency_key": "lone"});
    let posted = alice.call("comm.post", args.clone()).await.unwrap();
    assert_eq!(posted["number"], 2);
    assert_eq!(posted["delivered_to"], json!([]));
    let replayed = alice.call("comm.post", args).await.unwrap();
    assert_eq!(replayed["replayed"], true);
    assert_eq!(replayed["full_id"], posted["full_id"]);
    assert_eq!(copies(&alice.runtime, &topic_id).await, 3);
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn participants_are_local_actors_and_ids_resolve_strictly() {
    let [alice, _bob, _carol, _dave] = forum();
    for label in [
        "email:someone@example.com",
        "khive1:node-actor",
        "bob@example.com",
    ] {
        let error = alice
            .call(
                "comm.topic_open",
                json!({"slug": "release", "title": "t", "participants": ["actor:bob", label],
                       "content": "x"}),
            )
            .await
            .unwrap_err();
        assert_reason(error, "topic_participant_not_local");
    }
    let error = alice
        .call(
            "comm.topic_open",
            json!({"slug": "release", "title": "t", "participants": ["topic:other"],
                   "content": "x"}),
        )
        .await
        .unwrap_err();
    assert_invalid(error, "names a topic");
    assert_eq!(messages(&alice.runtime).await, 0);

    let topic_id = id_of(&open(&alice, "release", &["actor:bob"]).await);
    let prefix = &topic_id[..8];
    let error = alice
        .call("comm.post", json!({"id": prefix, "content": "x"}))
        .await
        .unwrap_err();
    assert!(matches!(error, RuntimeError::NotFound(_)), "{error}");
    let upper = alice
        .call(
            "comm.post",
            json!({"id": topic_id.to_uppercase(), "content": "x"}),
        )
        .await
        .unwrap();
    assert_eq!(upper["topic_id"], topic_id.as_str());
    let by_slug = alice
        .call("comm.post", json!({"id": " release ", "content": "x"}))
        .await
        .unwrap();
    assert_eq!(by_slug["number"], 3);
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn slug_and_title_shapes() {
    let [alice, _bob, _carol, _dave] = forum();
    let open_with = |slug: String, title: String| {
        alice.call(
            "comm.topic_open",
            json!({"slug": slug, "title": title, "participants": ["actor:bob"],
                   "content": "x"}),
        )
    };
    for slug in [
        String::new(),
        "-lead".to_string(),
        "Upper".to_string(),
        "under_score".to_string(),
        "a".repeat(65),
        "0123456789abcdef0123456789abcdef".to_string(),
        "01234567-89ab-cdef-0123-456789abcdef".to_string(),
    ] {
        let error = open_with(slug.clone(), "t".to_string()).await.unwrap_err();
        assert_invalid(error, "`slug`");
    }
    for title in [
        String::new(),
        "   ".to_string(),
        "t".repeat(201),
        "bell\u{7}".to_string(),
        "zero\u{200B}width".to_string(),
        "line\u{2028}sep".to_string(),
        "para\u{2029}sep".to_string(),
    ] {
        let error = open_with("ok".to_string(), title.clone())
            .await
            .unwrap_err();
        assert_invalid(error, "`title`");
    }
    assert_eq!(messages(&alice.runtime).await, 0);
    open_with("a".to_string(), "t".repeat(200)).await.unwrap();
    // `g` is not a hex digit, so a 64-character slug of it is accepted; an all-hex slug of 8 or more
    // characters is refused as a message id prefix.
    open_with("g".repeat(64), "\u{4e2d}\u{6587} e\u{301}".to_string())
        .await
        .unwrap();
    assert_eq!(topic_rows(&alice.runtime).await, 2);
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn membership_changes_report_no_ops_and_keep_one_current_row() {
    let [alice, bob, carol, dave] = forum();
    let topic_id = id_of(&open(&alice, "release", &["actor:bob", "actor:carol"]).await);
    let rows = member_rows(&alice.runtime, &topic_id).await;

    let no_op = alice
        .call(
            "comm.topic_members",
            json!({"id": topic_id, "add": ["actor:bob"], "remove": ["actor:nobody"]}),
        )
        .await
        .unwrap();
    assert_eq!(no_op["added"], json!([]));
    assert_eq!(no_op["removed"], json!([]));
    assert_eq!(no_op["unchanged"], json!(["actor:bob", "actor:nobody"]));
    assert_eq!(no_op["member_revision"], 1);
    assert_eq!(member_rows(&alice.runtime, &topic_id).await, rows);

    let duplicate = alice
        .runtime
        .sql()
        .writer()
        .await
        .unwrap()
        .execute(SqlStatement {
            sql: format!(
                "INSERT INTO comm_topic_member (topic_id, actor, joined_at, joined_by) \
                 VALUES ('{topic_id}', 'actor:bob', 0, 'actor:alice')"
            ),
            params: vec![],
            label: Some("topic-test-duplicate-member".into()),
        })
        .await;
    assert!(duplicate.is_err(), "a second current row must be refused");

    let denied = carol
        .call(
            "comm.topic_members",
            json!({"id": topic_id, "remove": ["actor:bob"]}),
        )
        .await
        .unwrap_err();
    assert_invalid(denied, "only the opener");

    // A non-participant gets the not_found of an unknown id, adding or removing, and writes
    // nothing.
    for params in [
        json!({"id": topic_id, "add": ["actor:dave"]}),
        json!({"id": topic_id, "remove": ["actor:bob"]}),
    ] {
        let outsider = dave.call("comm.topic_members", params).await.unwrap_err();
        assert!(matches!(outsider, RuntimeError::NotFound(_)), "{outsider}");
    }
    assert_eq!(member_rows(&alice.runtime, &topic_id).await, rows);

    let left = bob
        .call(
            "comm.topic_members",
            json!({"id": topic_id, "remove": ["actor:bob"]}),
        )
        .await
        .unwrap();
    assert_eq!(left["removed"], json!(["actor:bob"]));
    assert_eq!(left["member_revision"], 2);
    assert!(matches!(
        bob.call("comm.post", json!({"id": topic_id, "content": "x"}))
            .await
            .unwrap_err(),
        RuntimeError::NotFound(_)
    ));
    let rejoined = carol
        .call(
            "comm.topic_members",
            json!({"id": topic_id, "add": ["actor:bob", "actor:dave"]}),
        )
        .await
        .unwrap();
    assert_eq!(rejoined["added"], json!(["actor:bob", "actor:dave"]));
    assert_eq!(member_rows(&alice.runtime, &topic_id).await, rows + 2);
    let posted = dave
        .call("comm.post", json!({"id": topic_id, "content": "hello"}))
        .await
        .unwrap();
    assert_eq!(
        posted["delivered_to"],
        json!(["actor:alice", "actor:carol", "actor:bob"])
    );

    // Both lists empty, one label in both lists, and a topic label are each refused with their own
    // message, and none of them writes a member row.
    for (params, needle) in [
        (json!({"id": topic_id}), "name at least one actor"),
        (
            json!({"id": topic_id, "add": [], "remove": []}),
            "name at least one actor",
        ),
        (
            json!({"id": topic_id, "add": ["actor:x"], "remove": ["actor:x"]}),
            "listed in both `add` and `remove`",
        ),
        (
            json!({"id": topic_id, "add": ["topic:other"]}),
            "names a topic, not an actor",
        ),
    ] {
        let error = alice.call("comm.topic_members", params).await.unwrap_err();
        assert_invalid(error, needle);
    }
    assert_eq!(member_rows(&alice.runtime, &topic_id).await, rows + 2);
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_re_added_actor_starts_a_new_row_at_zero() {
    let [alice, bob, _carol, _dave] = forum();
    let topic_id = id_of(&open(&alice, "release", &["actor:bob"]).await);
    let row = |column: &str, current: bool| {
        let span = if current { "IS NULL" } else { "IS NOT NULL" };
        format!(
            "SELECT {column} FROM comm_topic_member WHERE topic_id = '{topic_id}' \
             AND actor = 'actor:bob' AND left_at {span}"
        )
    };
    bob.call("comm.post", json!({"id": topic_id, "content": "first"}))
        .await
        .unwrap();
    assert_eq!(
        scalar(&alice.runtime, row("last_post_number", true)).await,
        2
    );
    // The earlier span's acknowledgement is written directly, so this test reads the member rows
    // alone.
    alice
        .runtime
        .sql()
        .writer()
        .await
        .unwrap()
        .execute(SqlStatement {
            sql: format!(
                "UPDATE comm_topic_member SET seen_number = 2 \
                 WHERE topic_id = '{topic_id}' AND actor = 'actor:bob' AND left_at IS NULL"
            ),
            params: vec![],
            label: Some("topic-test-acknowledge".into()),
        })
        .await
        .unwrap();
    bob.call(
        "comm.topic_members",
        json!({"id": topic_id, "remove": ["actor:bob"]}),
    )
    .await
    .unwrap();
    alice
        .call(
            "comm.topic_members",
            json!({"id": topic_id, "add": ["actor:bob"]}),
        )
        .await
        .unwrap();

    // The new row sweeps from post 1; the earlier row keeps what was acknowledged in its span.
    assert_eq!(scalar(&alice.runtime, row("seen_number", true)).await, 0);
    assert_eq!(
        scalar(&alice.runtime, row("last_post_number", true)).await,
        0
    );
    assert_eq!(scalar(&alice.runtime, row("seen_number", false)).await, 2);
    assert_eq!(
        scalar(
            &alice.runtime,
            format!(
                "SELECT last_post_number FROM comm_topic_member WHERE topic_id = '{topic_id}' \
                 AND actor = 'actor:alice' AND left_at IS NULL"
            ),
        )
        .await,
        1
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn the_opener_stays_and_the_participant_cap_holds() {
    let [alice, bob, _carol, _dave] = forum();
    let topic_id = id_of(&open(&alice, "release", &["actor:bob"]).await);
    for remover in [&alice, &bob] {
        let error = remover
            .call(
                "comm.topic_members",
                json!({"id": topic_id, "remove": ["actor:alice"]}),
            )
            .await
            .unwrap_err();
        assert_reason(error, "topic_opener_stays");
    }

    let labels = |n: usize| (0..n).map(|i| format!("actor:p{i:02}")).collect::<Vec<_>>();
    let open_many = |participants: Vec<String>, slug: &'static str| {
        alice.call(
            "comm.topic_open",
            json!({"slug": slug, "title": "t", "participants": participants, "content": "x"}),
        )
    };
    // 64 other labels plus the caller is 65 current participants.
    assert_invalid(
        open_many(labels(64), "wide").await.unwrap_err(),
        "at most 64 current participants",
    );
    let mut with_caller = labels(64);
    with_caller.push("actor:alice".to_string());
    assert_invalid(
        open_many(with_caller, "wide").await.unwrap_err(),
        "64 distinct labels",
    );
    let mut repeated = labels(63);
    repeated.extend(labels(63));
    let full = open_many(repeated, "wide").await.unwrap();
    assert_eq!(full["participants"].as_array().unwrap().len(), 64);
    let wide_id = id_of(&full);
    assert_eq!(copies(&alice.runtime, &wide_id).await, 64);

    assert_invalid(
        alice
            .call(
                "comm.topic_members",
                json!({"id": wide_id, "add": ["actor:one-more"]}),
            )
            .await
            .unwrap_err(),
        "at most 64 current participants",
    );
    let swap = alice
        .call(
            "comm.topic_members",
            json!({"id": wide_id, "add": ["actor:one-more"], "remove": ["actor:p00"]}),
        )
        .await
        .unwrap();
    assert_eq!(swap["participants"].as_array().unwrap().len(), 64);
    assert_invalid(
        alice
            .call(
                "comm.topic_members",
                json!({"id": wide_id, "add": labels(65)}),
            )
            .await
            .unwrap_err(),
        "64 distinct labels",
    );
    assert_invalid(
        alice
            .call(
                "comm.topic_members",
                json!({"id": wide_id, "remove": labels(65)}),
            )
            .await
            .unwrap_err(),
        "`remove` takes at most 64 distinct labels",
    );
}

#[path = "topic_read_tests.rs"]
mod read_tests;
