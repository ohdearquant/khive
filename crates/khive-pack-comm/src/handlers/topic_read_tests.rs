//! The forum topic reads: `comm.thread` on a topic, the `comm.topics` sweep, and the mark that moves
//! a reader's `seen_number` when it marks a post's inbound copy read.

use super::*;

async fn post(party: &Party, topic_id: &str, content: &str) -> i64 {
    party
        .call("comm.post", json!({"id": topic_id, "content": content}))
        .await
        .expect("post")["number"]
        .as_i64()
        .expect("number")
}

async fn sweep(party: &Party, params: Value) -> Value {
    party.call("comm.topics", params).await.expect("topics")
}

fn numbers(posts: &Value) -> Vec<i64> {
    posts
        .as_array()
        .expect("posts")
        .iter()
        .map(|post| {
            post["properties"]["topic"]["number"]
                .as_i64()
                .expect("number")
        })
        .collect()
}

fn entry<'a>(response: &'a Value, topic_id: &str) -> Option<&'a Value> {
    response["topics"]
        .as_array()
        .expect("topics")
        .iter()
        .find(|entry| entry["id"] == topic_id)
}

/// The post numbers a sweep returned for one topic; empty when it has no entry for the topic.
fn swept(response: &Value, topic_id: &str) -> Vec<i64> {
    entry(response, topic_id)
        .map(|entry| numbers(&entry["posts"]))
        .unwrap_or_default()
}

async fn thread_numbers(party: &Party, params: Value) -> Vec<i64> {
    let thread = party.call("comm.thread", params).await.expect("thread");
    numbers(&thread["messages"])
}

/// The caller's inbound copy of post `number` in one topic.
async fn copy_of(party: &Party, topic_id: &str, number: i64) -> String {
    let inbox = inbox(party).await;
    inbox["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .find(|message| {
            message["properties"]["topic"]["id"] == topic_id
                && message["properties"]["topic"]["number"] == number
        })
        .and_then(|message| message["full_id"].as_str())
        .unwrap_or_else(|| panic!("no copy of post {number}: {inbox}"))
        .to_owned()
}

async fn seen(party: &Party, topic_id: &str, actor: &str) -> i64 {
    scalar(
        &party.runtime,
        format!(
            "SELECT seen_number FROM comm_topic_member WHERE topic_id = '{topic_id}' \
             AND actor = '{actor}' AND left_at IS NULL"
        ),
    )
    .await
}

async fn execute(runtime: &KhiveRuntime, sql: String) {
    runtime
        .sql()
        .writer()
        .await
        .unwrap()
        .execute(SqlStatement {
            sql,
            params: vec![],
            label: Some("topic-read-test".into()),
        })
        .await
        .unwrap();
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_participant_added_after_post_three_reads_every_post_in_number_order() {
    let [alice, bob, carol, _dave] = forum();
    let topic_id = id_of(&open(&alice, "release", &["actor:bob"]).await);
    assert_eq!(post(&bob, &topic_id, "two").await, 2);
    assert_eq!(post(&alice, &topic_id, "three").await, 3);
    alice
        .call(
            "comm.topic_members",
            json!({"id": topic_id, "add": ["actor:carol"]}),
        )
        .await
        .unwrap();
    assert_eq!(post(&bob, &topic_id, "four").await, 4);

    let thread = carol
        .call("comm.thread", json!({"id": topic_id}))
        .await
        .unwrap();
    assert_eq!(numbers(&thread["messages"]), vec![1, 2, 3, 4]);
    assert_eq!(thread["count"], 4);
    assert_eq!(thread["has_more"], false);
    assert_eq!(thread["thread_id"], topic_id.as_str());
    assert_eq!(thread["topic"]["slug"], "release");
    assert_eq!(thread["topic"]["last_number"], 4);
    let participants = thread["topic"]["participants"].as_array().unwrap();
    assert_eq!(participants.len(), 3);
    assert!(participants.contains(&json!("actor:carol")));
    for message in thread["messages"].as_array().unwrap() {
        assert_eq!(message["read"], false, "{message}");
    }
    // The writer's copy keeps what only the writer reads; another reader sees its own copy's shape.
    assert!(thread["messages"][1]["properties"]
        .get("inbound_refs")
        .is_none());
    let own = bob
        .call("comm.thread", json!({"id": topic_id}))
        .await
        .unwrap();
    assert!(own["messages"][1]["properties"]
        .get("inbound_refs")
        .is_some());
    assert_eq!(own["messages"][1]["read"], true);

    // Later posts reach the new participant's inbox; earlier ones are read through the thread.
    let carol_inbox = inbox(&carol).await;
    assert_eq!(carol_inbox["count"], 1);
    assert_eq!(
        carol_inbox["messages"][0]["properties"]["topic"]["number"],
        4
    );

    assert_eq!(
        thread_numbers(&carol, json!({"id": "release"})).await,
        vec![1, 2, 3, 4]
    );
    assert_eq!(
        thread_numbers(&carol, json!({"id": topic_id, "after_number": 2})).await,
        vec![3, 4]
    );
    let page = carol
        .call("comm.thread", json!({"id": topic_id, "limit": 2}))
        .await
        .unwrap();
    assert_eq!(numbers(&page["messages"]), vec![1, 2]);
    assert_eq!(page["has_more"], true);

    for (params, needle) in [
        (
            json!({"id": topic_id, "after": "2026-01-01T00:00:00Z"}),
            "not `after`",
        ),
        (json!({"id": topic_id, "order": "desc"}), "number order"),
        (json!({"id": topic_id, "after_number": -1}), "0 or more"),
    ] {
        assert_invalid(carol.call("comm.thread", params).await.unwrap_err(), needle);
    }
    let plain = alice
        .call(
            "comm.send",
            json!({"to": "actor:bob", "subject": "s", "content": "plain"}),
        )
        .await
        .unwrap();
    assert_invalid(
        alice
            .call(
                "comm.thread",
                json!({"id": plain["full_id"], "after_number": 1}),
            )
            .await
            .unwrap_err(),
        "`after_number` pages a forum topic",
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_non_participant_reads_a_topic_as_an_unknown_id() {
    let [alice, bob, _carol, dave] = forum();
    let topic_id = id_of(&open(&alice, "release", &["actor:bob"]).await);
    assert_eq!(post(&alice, &topic_id, "two").await, 2);

    let unknown = dave
        .call("comm.thread", json!({"id": Uuid::new_v4().to_string()}))
        .await
        .unwrap_err();
    assert!(matches!(unknown, RuntimeError::NotFound(_)), "{unknown}");
    for id in [topic_id.as_str(), "release"] {
        let refused = dave
            .call("comm.thread", json!({"id": id}))
            .await
            .unwrap_err();
        assert!(matches!(refused, RuntimeError::NotFound(_)), "{refused}");
        assert_eq!(refused.to_string(), unknown.to_string());
    }

    // An actor that left keeps its delivered copies and reads nothing further.
    bob.call(
        "comm.topic_members",
        json!({"id": topic_id, "remove": ["actor:bob"]}),
    )
    .await
    .unwrap();
    assert_eq!(post(&alice, &topic_id, "three").await, 3);
    assert_eq!(inbox(&bob).await["count"], 2);
    let left = bob
        .call("comm.thread", json!({"id": topic_id}))
        .await
        .unwrap_err();
    assert_eq!(left.to_string(), unknown.to_string());
    let nothing = sweep(&bob, json!({})).await;
    assert_eq!(nothing["enumerated"], 0);
    assert_eq!(nothing["with_posts"], 0);
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn the_sweep_returns_unacknowledged_posts_by_other_participants() {
    let [alice, bob, carol, dave] = forum();
    let none = json!({"enumerated": 0, "with_posts": 0, "topics": []});
    assert_eq!(sweep(&dave, json!({})).await, none);

    let topic_id = id_of(&open(&alice, "release", &["actor:bob", "actor:carol"]).await);
    carol
        .call(
            "comm.post",
            json!({"id": topic_id, "content": "two", "tag": "question"}),
        )
        .await
        .unwrap();
    assert_eq!(post(&bob, &topic_id, "three").await, 3);
    assert_eq!(post(&carol, &topic_id, "four").await, 4);
    let other_id = id_of(&open(&carol, "other", &["actor:bob"]).await);
    assert_eq!(sweep(&dave, json!({})).await, none);

    let all = sweep(&bob, json!({})).await;
    assert_eq!(all["enumerated"], 2);
    assert_eq!(all["with_posts"], 2);
    // Bob's own post 3 is not returned and does not hide post 2.
    assert_eq!(swept(&all, &topic_id), vec![1, 2, 4]);
    assert_eq!(swept(&all, &other_id), vec![1]);
    let release = entry(&all, &topic_id).unwrap();
    assert_eq!(release["slug"], "release");
    assert_eq!(release["title"], "Release plan");
    assert_eq!(release["seen_number"], 0);
    assert_eq!(release["last_number"], 4);
    assert_eq!(release["count"], 3);
    assert_eq!(release["has_more"], false);
    assert!(release.get("acknowledged_through").is_none());
    for post in release["posts"].as_array().unwrap() {
        assert_eq!(post["read"], false, "{post}");
    }

    // Control: a sweep that started above the larger of last_post_number and seen_number would
    // start above bob's own post 3 and skip posts 1 and 2.
    let control_start = scalar(
        &bob.runtime,
        format!(
            "SELECT max(last_post_number, seen_number) FROM comm_topic_member \
             WHERE topic_id = '{topic_id}' AND actor = 'actor:bob' AND left_at IS NULL"
        ),
    )
    .await;
    assert_eq!(control_start, 3);
    let control: Vec<i64> = swept(&all, &topic_id)
        .into_iter()
        .filter(|number| *number > control_start)
        .collect();
    assert_eq!(control, vec![4]);

    let limited = sweep(&bob, json!({"limit": 2})).await;
    assert_eq!(swept(&limited, &topic_id), vec![1, 2]);
    assert_eq!(entry(&limited, &topic_id).unwrap()["has_more"], true);
    let tagged = sweep(&bob, json!({"tag": "question"})).await;
    assert_eq!(tagged["enumerated"], 2);
    assert_eq!(tagged["with_posts"], 1);
    assert_eq!(swept(&tagged, &topic_id), vec![2]);

    let acked = sweep(&bob, json!({"ack": true})).await;
    assert_eq!(entry(&acked, &topic_id).unwrap()["acknowledged_through"], 4);
    assert_eq!(entry(&acked, &other_id).unwrap()["acknowledged_through"], 1);
    assert_eq!(seen(&bob, &topic_id, "actor:bob").await, 4);
    assert_eq!(
        sweep(&bob, json!({})).await,
        json!({"enumerated": 2, "with_posts": 0, "topics": []})
    );

    for (params, needle) in [
        (json!({"limit": 0}), "`limit`"),
        (json!({"limit": 201}), "`limit`"),
        (json!({"tag": "note"}), "`tag`"),
    ] {
        assert_invalid(bob.call("comm.topics", params).await.unwrap_err(), needle);
    }
    assert!(bob.call("comm.topics", json!({"since": 1})).await.is_err());
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn an_acknowledgement_covers_only_the_posts_the_sweep_returned() {
    let [alice, bob, _carol, _dave] = forum();
    let topic_id = id_of(&open(&alice, "release", &["actor:bob"]).await);
    assert_eq!(post(&alice, &topic_id, "two").await, 2);
    assert_eq!(post(&alice, &topic_id, "three").await, 3);
    assert_eq!(
        swept(&sweep(&bob, json!({})).await, &topic_id),
        vec![1, 2, 3]
    );

    let acked = sweep(&bob, json!({"ack": true, "limit": 2})).await;
    assert_eq!(swept(&acked, &topic_id), vec![1, 2]);
    assert_eq!(entry(&acked, &topic_id).unwrap()["acknowledged_through"], 2);
    assert_eq!(entry(&acked, &topic_id).unwrap()["has_more"], true);
    assert_eq!(seen(&bob, &topic_id, "actor:bob").await, 2);
    assert_eq!(swept(&sweep(&bob, json!({})).await, &topic_id), vec![3]);

    assert_eq!(post(&alice, &topic_id, "four").await, 4);
    let acked = sweep(&bob, json!({"ack": true})).await;
    assert_eq!(swept(&acked, &topic_id), vec![3, 4]);
    assert_eq!(seen(&bob, &topic_id, "actor:bob").await, 4);
    assert_eq!(sweep(&bob, json!({})).await["with_posts"], 0);
    assert_eq!(post(&alice, &topic_id, "five").await, 5);
    assert_eq!(swept(&sweep(&bob, json!({})).await, &topic_id), vec![5]);

    // Control: an acknowledgement that moved seen_number to last_number would also cover post 6,
    // which the limited sweep did not return.
    assert_eq!(post(&alice, &topic_id, "six").await, 6);
    let acked = sweep(&bob, json!({"ack": true, "limit": 1})).await;
    assert_eq!(swept(&acked, &topic_id), vec![5]);
    assert_eq!(swept(&sweep(&bob, json!({})).await, &topic_id), vec![6]);
    execute(
        &bob.runtime,
        format!(
            "UPDATE comm_topic_member SET seen_number = \
             (SELECT last_number FROM comm_topic WHERE id = '{topic_id}') \
             WHERE topic_id = '{topic_id}' AND actor = 'actor:bob' AND left_at IS NULL"
        ),
    )
    .await;
    assert_eq!(
        swept(&sweep(&bob, json!({})).await, &topic_id),
        Vec::<i64>::new()
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn marking_a_post_copy_read_moves_seen_number_and_never_lowers_it() {
    let [alice, bob, _carol, _dave] = forum();
    let topic_id = id_of(&open(&alice, "release", &["actor:bob"]).await);
    for number in 2..=6 {
        assert_eq!(post(&alice, &topic_id, "next").await, number);
    }

    bob.call(
        "comm.read",
        json!({"id": copy_of(&bob, &topic_id, 2).await}),
    )
    .await
    .unwrap();
    assert_eq!(seen(&bob, &topic_id, "actor:bob").await, 2);
    assert_eq!(
        swept(&sweep(&bob, json!({})).await, &topic_id),
        vec![3, 4, 5, 6]
    );

    bob.call(
        "comm.mark_read",
        json!({"ids": [copy_of(&bob, &topic_id, 4).await]}),
    )
    .await
    .unwrap();
    assert_eq!(seen(&bob, &topic_id, "actor:bob").await, 4);
    assert_eq!(swept(&sweep(&bob, json!({})).await, &topic_id), vec![5, 6]);

    bob.call(
        "comm.mark_read",
        json!({"ids": [copy_of(&bob, &topic_id, 5).await], "atomic": true}),
    )
    .await
    .unwrap();
    assert_eq!(seen(&bob, &topic_id, "actor:bob").await, 5);

    // Older posts marked after a newer one leave seen_number where it is.
    bob.call(
        "comm.read",
        json!({"ids": [copy_of(&bob, &topic_id, 3).await, copy_of(&bob, &topic_id, 1).await]}),
    )
    .await
    .unwrap();
    assert_eq!(seen(&bob, &topic_id, "actor:bob").await, 5);
    assert_eq!(swept(&sweep(&bob, json!({})).await, &topic_id), vec![6]);
    // Only the reader's own row moves.
    assert_eq!(seen(&bob, &topic_id, "actor:alice").await, 0);

    // A reply marks the answered copy read, but a reply to a topic copy is refused before any write.
    let copy_six = copy_of(&bob, &topic_id, 6).await;
    let refused = bob
        .call("comm.reply", json!({"id": copy_six, "content": "re"}))
        .await
        .unwrap_err();
    assert_reason(refused, "topic_post");
    assert_eq!(seen(&bob, &topic_id, "actor:bob").await, 5);

    // A plain message's mark moves no topic row.
    alice
        .call(
            "comm.send",
            json!({"to": "actor:bob", "subject": "s", "content": "plain"}),
        )
        .await
        .unwrap();
    let bob_inbox = inbox(&bob).await;
    let plain = bob_inbox["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["properties"].get("topic").is_none())
        .and_then(|message| message["full_id"].as_str())
        .expect("plain copy")
        .to_owned();
    bob.call("comm.read", json!({"id": plain})).await.unwrap();
    assert_eq!(seen(&bob, &topic_id, "actor:bob").await, 5);

    bob.call("comm.read", json!({"id": copy_six}))
        .await
        .unwrap();
    assert_eq!(seen(&bob, &topic_id, "actor:bob").await, 6);
    assert_eq!(sweep(&bob, json!({})).await["with_posts"], 0);
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_mark_by_an_actor_that_left_changes_no_membership_row() {
    let [alice, bob, _carol, _dave] = forum();
    let topic_id = id_of(&open(&alice, "release", &["actor:bob"]).await);
    assert_eq!(post(&alice, &topic_id, "two").await, 2);
    bob.call(
        "comm.topic_members",
        json!({"id": topic_id, "remove": ["actor:bob"]}),
    )
    .await
    .unwrap();
    let moved = format!(
        "SELECT count(*) FROM comm_topic_member WHERE topic_id = '{topic_id}' \
         AND seen_number <> 0"
    );
    assert_eq!(scalar(&alice.runtime, moved.clone()).await, 0);

    let copy = copy_of(&bob, &topic_id, 2).await;
    bob.call("comm.read", json!({"id": copy})).await.unwrap();
    let marked = inbox(&bob).await;
    let row = marked["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["full_id"] == copy.as_str())
        .expect("the marked copy");
    assert_eq!(row["read"], true, "{row}");
    assert_eq!(scalar(&alice.runtime, moved).await, 0);
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_read_patch_outside_the_mark_moves_no_seen_number() {
    let [alice, bob, _carol, _dave] = forum();
    let topic_id = id_of(&open(&alice, "release", &["actor:bob"]).await);
    assert_eq!(post(&alice, &topic_id, "two").await, 2);
    let copy: Uuid = copy_of(&bob, &topic_id, 2).await.parse().unwrap();

    // Control: the store's own patch of the read flag is not the mark, and nothing on `notes`
    // turns it into one, so seen_number stays and the sweep still returns the post.
    let token = bob.token();
    let patched = bob
        .runtime
        .notes(&token)
        .unwrap()
        .try_patch_note_property(
            copy,
            "local",
            &crate::handlers::read_marking::read_recheck_filter(&token),
            "$.read",
            json!(true),
            Utc::now().timestamp_micros(),
        )
        .await
        .unwrap();
    assert!(patched);
    assert_eq!(seen(&bob, &topic_id, "actor:bob").await, 0);
    assert_eq!(swept(&sweep(&bob, json!({})).await, &topic_id), vec![1, 2]);
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_mark_whose_patch_changes_no_row_keeps_seen_number() {
    let [alice, bob, _carol, _dave] = forum();
    let topic_id = id_of(&open(&alice, "release", &["actor:bob"]).await);
    assert_eq!(post(&alice, &topic_id, "two").await, 2);
    let copy: Uuid = copy_of(&bob, &topic_id, 2).await.parse().unwrap();
    let token = bob.token();
    let note = bob
        .runtime
        .notes(&token)
        .unwrap()
        .get_note(copy)
        .await
        .unwrap()
        .expect("the copy");
    let seen_statement = crate::handlers::read_marking::topic_seen_statement(&token, copy, &note)
        .expect("a post's inbound copy");

    // The seen statement would change one row here; the patch changes none, so the unit rolls
    // back and seen_number reads as before.
    let outcome = bob
        .runtime
        .patch_note_property_with_statements(
            &token,
            vec![copy],
            &NoteFilter {
                kind: Some("task".to_string()),
                ..Default::default()
            },
            "$.read",
            json!(true),
            Utc::now().timestamp_micros(),
            vec![seen_statement.clone()],
        )
        .await
        .unwrap();
    assert_eq!(
        outcome,
        khive_runtime::NotePatchOutcome::NotApplied { id: copy, rows: 0 }
    );
    assert_eq!(seen(&bob, &topic_id, "actor:bob").await, 0);
    assert_eq!(swept(&sweep(&bob, json!({})).await, &topic_id), vec![1, 2]);

    // Control: the same statement on its own changes that one row.
    let rows = bob
        .runtime
        .sql()
        .writer()
        .await
        .unwrap()
        .execute(seen_statement)
        .await
        .unwrap();
    assert_eq!(rows, 1);
    assert_eq!(seen(&bob, &topic_id, "actor:bob").await, 2);
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_copy_numbered_past_the_topic_moves_no_seen_number() {
    let [alice, bob, _carol, _dave] = forum();
    let topic_id = id_of(&open(&alice, "release", &["actor:bob"]).await);
    assert_eq!(post(&alice, &topic_id, "two").await, 2);
    let copy = copy_of(&bob, &topic_id, 2).await;
    execute(
        &bob.runtime,
        format!(
            "UPDATE notes SET properties = json_set(properties, '$.topic.number', 9) \
             WHERE id = '{copy}'"
        ),
    )
    .await;

    // The topic has reached post 2, so a copy that names post 9 is marked read and moves nothing.
    bob.call("comm.read", json!({"id": copy})).await.unwrap();
    let marked = inbox(&bob).await;
    let row = marked["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["full_id"] == copy.as_str())
        .expect("the marked copy");
    assert_eq!(row["read"], true, "{row}");
    assert_eq!(seen(&bob, &topic_id, "actor:bob").await, 0);

    // Control: a post the topic has reached still moves it.
    assert_eq!(post(&alice, &topic_id, "three").await, 3);
    let three = copy_of(&bob, &topic_id, 3).await;
    bob.call("comm.read", json!({"id": three})).await.unwrap();
    assert_eq!(seen(&bob, &topic_id, "actor:bob").await, 3);
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_store_that_never_loaded_comm_has_no_topic_tables() {
    let backend = khive_db::StorageBackend::memory().expect("in-memory backend");
    backend.pool().run_migrations().expect("migrations");
    let runtime = KhiveRuntime::from_backend(
        Arc::new(backend),
        RuntimeConfig {
            default_namespace: Namespace::local(),
            gate: Arc::new(AllowAllGate),
            packs: vec!["kg".to_string()],
            backend_id: BackendId::main(),
            actor_id: Some("actor:bob".to_string()),
            ..khive_runtime::RuntimeConfig::no_embeddings()
        },
    );
    let mut builder = VerbRegistryBuilder::new();
    builder.register(khive_pack_kg::KgPack::new(runtime.clone()));
    let registry = builder.build().expect("kg registry");
    registry.apply_schema_plans(runtime.backend());
    assert_eq!(
        scalar(
            &runtime,
            "SELECT count(*) FROM sqlite_master WHERE name IN \
             ('comm_topic', 'comm_topic_member', 'comm_topic_member_current')"
                .to_string(),
        )
        .await,
        0
    );

    // A message note shaped like a post's inbound copy is marked read as on any store.
    let token = runtime.authorize(Namespace::local()).unwrap();
    let store = runtime.notes(&token).unwrap();
    let id = Uuid::new_v4();
    let topic = id.as_hyphenated().to_string();
    let created_at = Utc::now().timestamp_micros();
    let properties = json!({
        "direction": "inbound",
        "to_actor": "actor:bob",
        "read": false,
        "thread_id": topic,
        "topic": {"id": topic, "slug": "release", "number": 2},
    });
    store
        .upsert_note(khive_storage::note::Note {
            version: 1,
            key: None,
            id,
            namespace: "local".to_string(),
            kind: "message".to_string(),
            status: "active".to_string(),
            name: None,
            content: "post".to_string(),
            salience: None,
            decay_factor: None,
            expires_at: None,
            properties: Some(properties.clone()),
            created_at,
            updated_at: created_at,
            deleted_at: None,
        })
        .await
        .expect("insert message");
    let patched = store
        .try_patch_note_property(
            id,
            "local",
            &NoteFilter {
                kind: Some("message".to_string()),
                ..Default::default()
            },
            "$.read",
            json!(true),
            created_at + 1,
        )
        .await
        .expect("patch");
    assert!(patched);
    let mut expected = properties;
    expected["read"] = json!(true);
    assert_eq!(
        store.get_note(id).await.unwrap().unwrap().properties,
        Some(expected)
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn the_comm_schema_plan_applies_twice() {
    let [alice, bob, _carol, _dave] = forum();
    ensure_topic_schema(&alice.runtime).await.expect("first");
    ensure_topic_schema(&alice.runtime).await.expect("second");
    alice.registry.apply_schema_plans(alice.runtime.backend());
    alice.registry.apply_schema_plans(alice.runtime.backend());

    let topic_id = id_of(&open(&alice, "release", &["actor:bob"]).await);
    bob.call(
        "comm.read",
        json!({"id": copy_of(&bob, &topic_id, 1).await}),
    )
    .await
    .unwrap();
    assert_eq!(seen(&bob, &topic_id, "actor:bob").await, 1);
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn ack_with_a_tag_is_refused_and_moves_no_seen_number() {
    let [alice, bob, _carol, _dave] = forum();
    let topic_id = id_of(&open(&alice, "release", &["actor:bob"]).await);
    alice
        .call(
            "comm.post",
            json!({"id": topic_id, "content": "we ship", "tag": "decision"}),
        )
        .await
        .unwrap();
    let refused = bob
        .call("comm.topics", json!({"ack": true, "tag": "decision"}))
        .await
        .unwrap_err();
    assert_reason(refused, "topic_ack_with_tag");
    assert_eq!(seen(&bob, &topic_id, "actor:bob").await, 0);
    assert_eq!(swept(&sweep(&bob, json!({})).await, &topic_id), vec![1, 2]);
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_re_added_actor_sweeps_from_post_one_and_its_marks_move_the_new_row() {
    let [alice, bob, _carol, _dave] = forum();
    let topic_id = id_of(&open(&alice, "release", &["actor:bob"]).await);
    assert_eq!(post(&alice, &topic_id, "two").await, 2);
    assert_eq!(post(&bob, &topic_id, "three").await, 3);
    assert_eq!(post(&alice, &topic_id, "four").await, 4);
    let acked = sweep(&bob, json!({"ack": true})).await;
    assert_eq!(swept(&acked, &topic_id), vec![1, 2, 4]);
    assert_eq!(seen(&bob, &topic_id, "actor:bob").await, 4);

    bob.call(
        "comm.topic_members",
        json!({"id": topic_id, "remove": ["actor:bob"]}),
    )
    .await
    .unwrap();
    assert_eq!(post(&alice, &topic_id, "five").await, 5);
    alice
        .call(
            "comm.topic_members",
            json!({"id": topic_id, "add": ["actor:bob"]}),
        )
        .await
        .unwrap();
    assert_eq!(seen(&bob, &topic_id, "actor:bob").await, 0);

    // Every post bob did not write, from post 1, posts acknowledged before it left included.
    let fresh = sweep(&bob, json!({})).await;
    assert_eq!(swept(&fresh, &topic_id), vec![1, 2, 4, 5]);

    // Control: a new row that took the earlier row's seen_number would hide the earlier span.
    let current =
        format!("WHERE topic_id = '{topic_id}' AND actor = 'actor:bob' AND left_at IS NULL");
    execute(
        &bob.runtime,
        format!("UPDATE comm_topic_member SET seen_number = 4 {current}"),
    )
    .await;
    assert_eq!(swept(&sweep(&bob, json!({})).await, &topic_id), vec![5]);
    execute(
        &bob.runtime,
        format!("UPDATE comm_topic_member SET seen_number = 0 {current}"),
    )
    .await;

    // Marking a copy delivered in the earlier span moves the new row.
    bob.call(
        "comm.read",
        json!({"id": copy_of(&bob, &topic_id, 2).await}),
    )
    .await
    .unwrap();
    assert_eq!(seen(&bob, &topic_id, "actor:bob").await, 2);
    assert_eq!(swept(&sweep(&bob, json!({})).await, &topic_id), vec![4, 5]);
    assert_eq!(
        thread_numbers(&bob, json!({"id": topic_id})).await,
        vec![1, 2, 3, 4, 5]
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn an_actor_added_after_post_three_that_marks_post_four_sweeps_nothing_up_to_it() {
    let [alice, bob, carol, _dave] = forum();
    let topic_id = id_of(&open(&alice, "release", &["actor:bob"]).await);
    assert_eq!(post(&bob, &topic_id, "two").await, 2);
    assert_eq!(post(&alice, &topic_id, "three").await, 3);
    alice
        .call(
            "comm.topic_members",
            json!({"id": topic_id, "add": ["actor:carol"]}),
        )
        .await
        .unwrap();
    assert_eq!(post(&bob, &topic_id, "four").await, 4);
    assert_eq!(
        swept(&sweep(&carol, json!({})).await, &topic_id),
        vec![1, 2, 3, 4]
    );

    carol
        .call(
            "comm.read",
            json!({"id": copy_of(&carol, &topic_id, 4).await}),
        )
        .await
        .unwrap();
    assert_eq!(seen(&carol, &topic_id, "actor:carol").await, 4);
    let after = sweep(&carol, json!({})).await;
    assert_eq!(after["enumerated"], 1);
    assert_eq!(after["with_posts"], 0);
    assert_eq!(
        thread_numbers(&carol, json!({"id": topic_id})).await,
        vec![1, 2, 3, 4]
    );
}

// ADR-040, forum topics amendment: `seen_number` is a high-water mark per participant and topic;
// marking a post's inbound copy read advances it, and a lower post left unread stays unread in the
// inbox and is not swept again.
#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn marking_a_later_post_read_drops_a_lower_unread_post_from_the_sweep_only() {
    let [alice, bob, _carol, _dave] = forum();
    let topic_id = id_of(&open(&alice, "release", &["actor:bob"]).await);
    for number in 2..=5 {
        assert_eq!(post(&alice, &topic_id, "next").await, number);
    }
    assert_eq!(
        swept(&sweep(&bob, json!({})).await, &topic_id),
        vec![1, 2, 3, 4, 5]
    );

    bob.call(
        "comm.read",
        json!({"id": copy_of(&bob, &topic_id, 5).await}),
    )
    .await
    .unwrap();

    // The cursor is a high-water mark: post 3 was never marked, and the sweep no longer returns it.
    assert_eq!(seen(&bob, &topic_id, "actor:bob").await, 5);
    assert!(swept(&sweep(&bob, json!({})).await, &topic_id).is_empty());
    // Its copy stays unread in the inbox, and the topic thread still returns it.
    let copy_three = copy_of(&bob, &topic_id, 3).await;
    let inbox = inbox(&bob).await;
    let unread = inbox["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .find(|message| message["full_id"] == copy_three.as_str())
        .unwrap_or_else(|| panic!("no copy of post 3: {inbox}"));
    assert_eq!(unread["read"], false, "{unread}");
    assert_eq!(
        thread_numbers(&bob, json!({"id": topic_id})).await,
        vec![1, 2, 3, 4, 5]
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_slug_of_hex_digits_alone_is_refused_so_a_message_prefix_reads_its_conversation() {
    let [alice, bob, _carol, _dave] = forum();
    alice
        .call(
            "comm.send",
            json!({"to": "actor:bob", "subject": "s", "content": "plain"}),
        )
        .await
        .unwrap();
    let copy = inbox(&bob).await["messages"][0]["full_id"]
        .as_str()
        .expect("full_id")
        .to_owned();
    let prefix = copy[..8].to_owned();
    let conversation = bob
        .call("comm.thread", json!({"id": prefix}))
        .await
        .expect("the prefix reads the conversation");
    let thread_id = conversation["thread_id"].clone();
    assert!(thread_id.is_string(), "{conversation}");

    // A topic named by that prefix, which bob does not take part in, would answer bob's read of the
    // prefix with not_found, and one bob takes part in would answer it with the topic.
    let before = messages(&alice.runtime).await;
    let opened = alice
        .call(
            "comm.topic_open",
            json!({"slug": prefix, "title": "Release plan", "participants": ["actor:carol"],
                   "content": "first post"}),
        )
        .await;
    let after = bob
        .call("comm.thread", json!({"id": prefix}))
        .await
        .expect("the prefix still reads the conversation");
    assert_eq!(after["thread_id"], thread_id, "{after}");
    assert_invalid(opened.unwrap_err(), "message id prefix");
    assert_eq!(messages(&alice.runtime).await, before);

    for slug in ["0123456789abcdef", "deadbeef"] {
        let refused = alice
            .call(
                "comm.topic_open",
                json!({"slug": slug, "title": "Release plan", "participants": ["actor:bob"],
                       "content": "first post"}),
            )
            .await
            .unwrap_err();
        assert_invalid(refused, "message id prefix");
    }
    // Shorter than a prefix, or not hex digits alone, is still a slug.
    for slug in ["abcdef0", "deadbeef-2", "release8"] {
        let opened = open(&alice, slug, &["actor:bob"]).await;
        assert_eq!(opened["number"], 1, "{slug}");
    }
}
