//! Forum topics through the real Telegram adapter, the daemon's outbox pass and poll loop, and
//! the comm pack's storage: a first send creates and binds the topic, later sends reuse it, and a
//! message posted in a bound topic reaches the actor that bound it.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::Poll;
use std::time::{Duration, Instant};

use khive_channel::ChannelRegistry;
use khive_channel_telegram::test_support::{TelegramPollStep, TelegramScriptedFixture};
use khive_channel_telegram::{TopicBindings, TopicRoute};
use khive_runtime::{KhiveRuntime, Namespace, VerbRegistry};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use super::channel_registration::isolated_test_registry;
use super::outbox::{outbox_once, OutboxChannels, OutboxPolicy};
use super::telegram_poll_loop_registered;
use super::telegram_topics::CommTopicBindings;

const CHAT: i64 = 555;

fn registry(actor: &str) -> (KhiveRuntime, VerbRegistry) {
    let runtime = KhiveRuntime::memory().unwrap();
    let registry = registry_on(&runtime, actor);
    (runtime, registry)
}

/// A registry for `actor` over an existing runtime, so a second actor writes to the same store.
fn registry_on(runtime: &KhiveRuntime, actor: &str) -> VerbRegistry {
    let mut builder = khive_runtime::VerbRegistryBuilder::new();
    builder.with_actor_id(Some(actor.to_string()));
    khive_runtime::PackRegistry::register_packs(
        &["kg".into(), "comm".into()],
        runtime.clone(),
        &mut builder,
    )
    .unwrap();
    builder.build().unwrap()
}

fn bindings(runtime: &KhiveRuntime) -> CommTopicBindings {
    CommTopicBindings::new(runtime.clone(), "local".into())
}

async fn open_topic(registry: &VerbRegistry) {
    registry
        .dispatch(
            "comm.topic_open",
            json!({"slug": "release", "title": "Release 0.25",
                "participants": ["lambda:b"], "content": "opening the release topic"}),
        )
        .await
        .expect("topic opens");
}

async fn topic_id(runtime: &KhiveRuntime) -> String {
    khive_pack_comm::channel_topic::comm_topic_by_slug(runtime, "local", "release")
        .await
        .unwrap()
        .expect("the release topic exists")
        .id
}

async fn send(registry: &VerbRegistry, content: &str) -> String {
    let sent = registry
        .dispatch(
            "comm.send",
            json!({"to": "telegram:maintainer/release", "content": content}),
        )
        .await
        .expect("a send to a topic address is accepted");
    sent["full_id"].as_str().unwrap().to_string()
}

async fn deliver(fixture: &TelegramScriptedFixture, runtime: &KhiveRuntime) {
    let mut channels = ChannelRegistry::new();
    channels.register(fixture.channel());
    let mut pause_until = None;
    outbox_once(
        OutboxChannels::Registered {
            registry: &channels,
            slug: "maintainer",
        },
        OutboxPolicy::Telegram(std::marker::PhantomData),
        runtime,
        &Namespace::parse("local").unwrap(),
        &CancellationToken::new(),
        &mut pause_until,
    )
    .await
    .unwrap();
}

async fn notes(runtime: &KhiveRuntime) -> Vec<Value> {
    let token = runtime
        .authorize(Namespace::parse("local").unwrap())
        .unwrap();
    let page = runtime
        .notes(&token)
        .unwrap()
        .query_notes(
            "local",
            None,
            khive_storage::types::PageRequest {
                limit: 1000,
                offset: 0,
            },
        )
        .await
        .unwrap();
    match serde_json::to_value(page.items).unwrap() {
        Value::Array(rows) => rows,
        other => panic!("notes page is an array: {other}"),
    }
}

fn note<'a>(rows: &'a [Value], id: &str) -> &'a Value {
    rows.iter()
        .find(|row| row["id"] == id)
        .unwrap_or_else(|| panic!("note {id} is stored"))
}

fn by_external_id<'a>(rows: &'a [Value], external_id: &str) -> &'a Value {
    rows.iter()
        .find(|row| row["properties"]["external_id"] == external_id)
        .unwrap_or_else(|| panic!("inbound {external_id} is stored"))
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_first_topic_send_creates_and_binds_the_topic_and_later_sends_reuse_it() {
    let (runtime, registry) = registry("lambda:a");
    open_topic(&registry).await;
    let first = send(&registry, "first").await;
    let fixture =
        TelegramScriptedFixture::with_topics("maintainer", vec![], Arc::new(bindings(&runtime)));
    fixture.allow_outbound();
    fixture.create_topics_from(41);

    deliver(&fixture, &runtime).await;
    let second = send(&registry, "second").await;
    deliver(&fixture, &runtime).await;

    assert_eq!(
        fixture.created_topics(),
        vec![(CHAT, "Release 0.25".to_string())],
        "one topic, named by the comm topic's title"
    );
    assert_eq!(
        fixture.sent_in_threads(),
        vec![
            (CHAT, Some(41), "first".to_string()),
            (CHAT, Some(41), "second".to_string()),
        ]
    );
    let store = bindings(&runtime);
    assert_eq!(store.thread_for(CHAT, "release").await.unwrap(), Some(41));
    let route = store.route_for_thread(CHAT, 41).await.unwrap().unwrap();
    assert_eq!(
        route.bound_by, "lambda:a",
        "the sender of the first note binds the topic"
    );
    assert_eq!(route.thread_id, Some(topic_id(&runtime).await));
    let rows = notes(&runtime).await;
    for id in [&first, &second] {
        assert_eq!(note(&rows, id)["properties"]["delivery"], "delivered");
    }
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_refused_topic_creation_sends_nothing_and_fails_the_note() {
    let (runtime, registry) = registry("lambda:a");
    let id = send(&registry, "held back").await;
    let fixture =
        TelegramScriptedFixture::with_topics("maintainer", vec![], Arc::new(bindings(&runtime)));
    fixture.allow_outbound();

    deliver(&fixture, &runtime).await;

    assert!(
        fixture.sent_in_threads().is_empty(),
        "nothing goes to the General topic"
    );
    assert!(fixture.created_topics().is_empty());
    assert_eq!(
        bindings(&runtime)
            .thread_for(CHAT, "release")
            .await
            .unwrap(),
        None
    );
    let rows = notes(&runtime).await;
    let properties = &note(&rows, &id)["properties"];
    assert_eq!(properties["delivery"], "failed", "{properties}");
    assert!(
        properties["last_error"]
            .as_str()
            .is_some_and(|error| error.contains("not enough rights to create a topic")),
        "{properties}"
    );

    // A failed note is not scanned again, so the refusal is not retried on every pass.
    deliver(&fixture, &runtime).await;
    assert!(fixture.sent_in_threads().is_empty());
    assert!(fixture.created_topics().is_empty());
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_topic_bound_by_an_actor_outside_its_comm_topic_routes_as_unbound() {
    let (runtime, registry) = registry("lambda:a");
    let store = bindings(&runtime);
    // Bound while no comm topic of the slug existed, by an actor that is not among those who
    // later open one.
    assert_eq!(
        store.bind(CHAT, "release", 41, "lambda:c").await.unwrap(),
        41
    );
    assert_eq!(
        store.route_for_thread(CHAT, 41).await.unwrap(),
        Some(TopicRoute {
            bound_by: "lambda:c".into(),
            thread_id: None,
        })
    );

    open_topic(&registry).await;

    assert_eq!(store.route_for_thread(CHAT, 41).await.unwrap(), None);
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_first_send_from_outside_the_comm_topic_fails_and_creates_no_topic() {
    let (runtime, registry) = registry("lambda:a");
    open_topic(&registry).await;
    let outsider = registry_on(&runtime, "lambda:c");
    let id = send(&outsider, "not a participant").await;
    let fixture =
        TelegramScriptedFixture::with_topics("maintainer", vec![], Arc::new(bindings(&runtime)));
    fixture.allow_outbound();
    fixture.create_topics_from(41);

    deliver(&fixture, &runtime).await;

    assert!(fixture.created_topics().is_empty(), "no Telegram topic");
    assert!(fixture.sent_in_threads().is_empty(), "nothing is sent");
    assert_eq!(
        bindings(&runtime)
            .thread_for(CHAT, "release")
            .await
            .unwrap(),
        None,
        "no binding"
    );
    let rows = notes(&runtime).await;
    let properties = &note(&rows, &id)["properties"];
    assert_eq!(properties["delivery"], "failed", "{properties}");
    assert!(
        properties["last_error"].as_str().is_some_and(
            |error| error.contains("telegram topic release: the sender is not a participant")
        ),
        "{properties}"
    );
}

fn update(id: i64, text: &str, thread: Option<i64>) -> Value {
    let mut message = json!({
        "message_id": id, "date": 1_700_000_000,
        "chat": {"id": CHAT}, "from": {"id": CHAT}, "text": text
    });
    if let Some(thread) = thread {
        message["message_thread_id"] = json!(thread);
        message["is_topic_message"] = json!(true);
    }
    json!({"update_id": id, "message": message})
}

// Self-waking polls let the in-memory store settle under the paused clock; the wall bound is a
// safety guard only.
async fn ready<T>(future: impl Future<Output = T>) -> T {
    let mut future = Box::pin(future);
    let deadline = Instant::now() + Duration::from_secs(20);
    std::future::poll_fn(|cx| {
        assert!(
            Instant::now() < deadline,
            "fixture operation did not settle"
        );
        match future.as_mut().poll(cx) {
            Poll::Ready(value) => Poll::Ready(value),
            Poll::Pending => {
                cx.waker().wake_by_ref();
                Poll::Pending
            }
        }
    })
    .await
}

async fn drive(mut future: Pin<&mut impl Future<Output = ()>>, done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    std::future::poll_fn(|cx| {
        assert!(Instant::now() < deadline, "poll loop missed its boundary");
        if done() {
            return Poll::Ready(());
        }
        assert!(
            future.as_mut().poll(cx).is_pending(),
            "loop exited before cancellation"
        );
        if done() {
            Poll::Ready(())
        } else {
            cx.waker().wake_by_ref();
            Poll::Pending
        }
    })
    .await
}

#[tokio::test(start_paused = true)]
#[serial_test::serial(config_ledger)]
async fn a_message_in_a_bound_topic_reaches_the_binding_actor_in_the_topic_thread() {
    let (runtime, registry) = registry("lambda:a");
    ready(open_topic(&registry)).await;
    let store = bindings(&runtime);
    assert_eq!(
        ready(store.bind(CHAT, "release", 41, "lambda:a"))
            .await
            .unwrap(),
        41
    );
    let fixture = TelegramScriptedFixture::with_topics(
        "maintainer",
        vec![TelegramPollStep::updates(vec![
            update(20, "in the bound topic", Some(41)),
            update(21, "in an unbound topic", Some(77)),
            update(22, "in the General topic", None),
        ])],
        Arc::new(bindings(&runtime)),
    );
    let shutdown = CancellationToken::new();
    let adapter = fixture.channel();
    let channels = isolated_test_registry(adapter.clone());
    let mut task = Box::pin(telegram_poll_loop_registered(
        adapter,
        channels,
        registry.clone(),
        "local".into(),
        "telegram:bot".into(),
        shutdown.clone(),
    ));

    drive(task.as_mut(), || fixture.requested_offsets().len() == 1).await;
    fixture.release_next();
    drive(task.as_mut(), || fixture.offsets() == (Some(23), None)).await;
    shutdown.cancel();
    ready(task).await;

    let rows = ready(notes(&runtime)).await;
    let topic = ready(topic_id(&runtime)).await;
    let bound = &by_external_id(&rows, "tg:555:20")["properties"];
    assert_eq!(bound["to_actor"], "lambda:a");
    assert_eq!(bound["thread_id"], topic.as_str());
    assert_eq!(bound["transport_thread"], "41");
    let unbound = &by_external_id(&rows, "tg:555:21")["properties"];
    assert_eq!(unbound["to_actor"], "telegram:bot");
    assert_eq!(unbound["transport_thread"], "77");
    assert_ne!(unbound["thread_id"], topic.as_str());
    let general = &by_external_id(&rows, "tg:555:22")["properties"];
    assert_eq!(general["to_actor"], "telegram:bot");
    assert!(general.get("transport_thread").is_none());
}
