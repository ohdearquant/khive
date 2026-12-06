use super::*;
use crate::topics::{CommTopicView, TopicBindings, TopicRoute, SENDER_ACTOR_METADATA};

#[path = "topic_race_tests.rs"]
mod race_tests;

/// A comm topic's title and its current participants.
type CommTopic = (String, Vec<String>);

/// An in-memory binding store with the uniqueness the comm table enforces: one
/// thread per slug, and the first binding written wins.
#[derive(Default)]
struct MemoryBindings {
    /// `(chat_id, topic_slug, message_thread_id, bound_by)`.
    rows: StdMutex<Vec<(i64, String, i64, String)>>,
    topics: StdMutex<std::collections::HashMap<String, CommTopic>>,
    /// A thread a concurrent send binds just before this one writes its own.
    race_winner: StdMutex<Option<i64>>,
    /// The next bind fails as a store that cannot answer fails.
    fail_next_bind: StdMutex<bool>,
}

impl MemoryBindings {
    fn with_topic(self, slug: &str, title: &str, participants: &[&str]) -> Self {
        self.topics.lock().unwrap().insert(
            slug.to_string(),
            (
                title.to_string(),
                participants.iter().map(|actor| actor.to_string()).collect(),
            ),
        );
        self
    }

    fn rows(&self) -> Vec<(i64, String, i64, String)> {
        self.rows.lock().unwrap().clone()
    }
}

#[async_trait]
impl TopicBindings for MemoryBindings {
    async fn thread_for(
        &self,
        chat_id: i64,
        topic_slug: &str,
    ) -> Result<Option<i64>, ChannelError> {
        Ok(self
            .rows
            .lock()
            .unwrap()
            .iter()
            .find(|(chat, slug, _, _)| *chat == chat_id && slug == topic_slug)
            .map(|row| row.2))
    }

    async fn comm_topic(
        &self,
        topic_slug: &str,
        actor: &str,
    ) -> Result<Option<CommTopicView>, ChannelError> {
        Ok(self
            .topics
            .lock()
            .unwrap()
            .get(topic_slug)
            .map(|(title, participants)| CommTopicView {
                title: title.clone(),
                actor_is_participant: participants.iter().any(|member| member == actor),
            }))
    }

    async fn bind(
        &self,
        chat_id: i64,
        topic_slug: &str,
        message_thread_id: i64,
        bound_by: &str,
    ) -> Result<i64, ChannelError> {
        if std::mem::take(&mut *self.fail_next_bind.lock().unwrap()) {
            return Err(ChannelError::Transport(
                "telegram topic bindings: store unavailable".into(),
            ));
        }
        let mut rows = self.rows.lock().unwrap();
        if let Some(winner) = self.race_winner.lock().unwrap().take() {
            rows.push((
                chat_id,
                topic_slug.to_string(),
                winner,
                "agent:racer".into(),
            ));
        }
        if let Some(row) = rows
            .iter()
            .find(|(chat, slug, _, _)| *chat == chat_id && slug == topic_slug)
        {
            return Ok(row.2);
        }
        rows.push((
            chat_id,
            topic_slug.to_string(),
            message_thread_id,
            bound_by.to_string(),
        ));
        Ok(message_thread_id)
    }

    async fn route_for_thread(
        &self,
        chat_id: i64,
        message_thread_id: i64,
    ) -> Result<Option<TopicRoute>, ChannelError> {
        Ok(self
            .rows
            .lock()
            .unwrap()
            .iter()
            .find(|(chat, _, thread, _)| *chat == chat_id && *thread == message_thread_id)
            .map(|(_, slug, _, bound_by)| TopicRoute {
                bound_by: bound_by.clone(),
                thread_id: Some(format!("topic-{slug}")),
            }))
    }
}

/// Records every send with its thread and creates topics while it has a thread
/// to hand out; with none left it refuses the call, as Telegram refuses a bot
/// that lacks the right to manage topics.
struct TopicConnector {
    sent: StdMutex<Vec<(i64, Option<i64>, String)>>,
    created: StdMutex<Vec<(i64, String)>>,
    next_thread: StdMutex<Option<i64>>,
}

impl TopicConnector {
    fn creating_from(first: Option<i64>) -> Self {
        Self {
            sent: StdMutex::new(Vec::new()),
            created: StdMutex::new(Vec::new()),
            next_thread: StdMutex::new(first),
        }
    }

    fn sent(&self) -> Vec<(i64, Option<i64>, String)> {
        self.sent.lock().unwrap().clone()
    }

    fn created(&self) -> Vec<(i64, String)> {
        self.created.lock().unwrap().clone()
    }
}

#[async_trait]
impl TelegramConnector for TopicConnector {
    async fn send_message(
        &self,
        chat_id: i64,
        message_thread_id: Option<i64>,
        text: &str,
    ) -> Result<(), ChannelError> {
        self.sent
            .lock()
            .unwrap()
            .push((chat_id, message_thread_id, text.to_string()));
        Ok(())
    }

    async fn get_updates(&self, _: Option<i64>) -> Result<Vec<TelegramUpdate>, ChannelError> {
        Ok(Vec::new())
    }

    async fn create_forum_topic(&self, chat_id: i64, name: &str) -> Result<i64, ChannelError> {
        let mut next = self.next_thread.lock().unwrap();
        let Some(thread) = *next else {
            return Err(ChannelError::PermanentTransport(
                "createForumTopic failed: Bad Request: not enough rights to create a topic".into(),
            ));
        };
        *next = Some(thread + 1);
        self.created
            .lock()
            .unwrap()
            .push((chat_id, name.to_string()));
        Ok(thread)
    }
}

fn topic_channel(
    connector: &std::sync::Arc<TopicConnector>,
    bindings: &std::sync::Arc<MemoryBindings>,
) -> TelegramChannel {
    TelegramChannel::with_connector(make_config(), Box::new(connector.clone()))
        .with_topic_bindings(bindings.clone())
}

fn topic_note(to: &str, from_actor: Option<&str>) -> ChannelEnvelope {
    let mut envelope = ChannelEnvelope::new(BOT_SELF_ADDRESS, to, "build finished");
    if let Some(actor) = from_actor {
        envelope
            .metadata
            .insert(SENDER_ACTOR_METADATA.to_string(), actor.to_string());
    }
    envelope
}

#[tokio::test]
async fn a_connector_without_topic_support_refuses_without_binding_or_sending() {
    let connector = Arc::new(MockConnector::new(Vec::new()));
    let bindings = Arc::new(MemoryBindings::default());
    let channel = TelegramChannel::with_connector(make_config(), Box::new(connector.clone()))
        .with_topic_bindings(bindings.clone());

    let error = channel
        .send(topic_note(
            "telegram:maintainer/build-log",
            Some("agent:build"),
        ))
        .await
        .unwrap_err();

    assert!(matches!(
        error,
        ChannelError::PermanentTransport(ref message)
            if message == "createForumTopic is not supported by this connector"
    ));
    assert!(bindings.rows().is_empty());
    assert!(connector.sent.lock().unwrap().is_empty());
}

#[tokio::test]
async fn first_topic_send_creates_and_binds_one_topic_and_the_next_send_reuses_it() {
    let connector = std::sync::Arc::new(TopicConnector::creating_from(Some(41)));
    let bindings = std::sync::Arc::new(MemoryBindings::default().with_topic(
        "build-log",
        "Build log",
        &["agent:build"],
    ));
    let channel = topic_channel(&connector, &bindings);

    for _ in 0..2 {
        channel
            .send(topic_note(
                "telegram:maintainer/build-log",
                Some("agent:build"),
            ))
            .await
            .unwrap();
    }

    assert_eq!(connector.created(), vec![(555, "Build log".to_string())]);
    assert_eq!(
        bindings.rows(),
        vec![(555, "build-log".to_string(), 41, "agent:build".to_string())]
    );
    assert_eq!(
        connector.sent(),
        vec![
            (555, Some(41), "build finished".to_string()),
            (555, Some(41), "build finished".to_string()),
        ]
    );
}

#[tokio::test]
async fn only_a_participant_of_the_comm_topic_causes_the_binding() {
    let connector = std::sync::Arc::new(TopicConnector::creating_from(Some(41)));
    let bindings = std::sync::Arc::new(MemoryBindings::default().with_topic(
        "build-log",
        "Build log",
        &["agent:build"],
    ));
    let channel = topic_channel(&connector, &bindings);

    let refused = channel
        .send(topic_note(
            "telegram:maintainer/build-log",
            Some("agent:other"),
        ))
        .await
        .unwrap_err();
    match refused {
        ChannelError::PermanentTransport(message) => assert_eq!(
            message,
            "telegram topic build-log: the sender is not a participant of the comm topic"
        ),
        other => panic!("expected a permanent refusal, got {other:?}"),
    }
    assert!(connector.created().is_empty());
    assert!(connector.sent().is_empty());
    assert!(bindings.rows().is_empty());

    // A participant's send creates and binds the topic; once it is bound, the rule has done its
    // work and any sender's note goes to the bound thread.
    for sender in ["agent:build", "agent:other"] {
        channel
            .send(topic_note("telegram:maintainer/build-log", Some(sender)))
            .await
            .unwrap();
    }
    assert_eq!(connector.created(), vec![(555, "Build log".to_string())]);
    assert_eq!(
        bindings.rows(),
        vec![(555, "build-log".to_string(), 41, "agent:build".to_string())]
    );
    assert_eq!(
        connector.sent(),
        vec![
            (555, Some(41), "build finished".to_string()),
            (555, Some(41), "build finished".to_string()),
        ]
    );
}

#[tokio::test]
async fn topic_is_named_by_the_slug_without_a_comm_topic_or_with_a_blank_or_overlong_title() {
    let at_limit = "t".repeat(128);
    let over_limit = "t".repeat(129);
    let connector = std::sync::Arc::new(TopicConnector::creating_from(Some(10)));
    let bindings = std::sync::Arc::new(
        MemoryBindings::default()
            .with_topic("fits", &at_limit, &["agent:build"])
            .with_topic("too-long", &over_limit, &["agent:build"])
            .with_topic("empty", "", &["agent:build"])
            .with_topic("blank", " \t ", &["agent:build"]),
    );
    let channel = topic_channel(&connector, &bindings);

    for slug in ["release", "fits", "too-long", "empty", "blank"] {
        channel
            .send(topic_note(
                &format!("telegram:maintainer/{slug}"),
                Some("agent:build"),
            ))
            .await
            .unwrap();
    }

    assert_eq!(
        connector.created(),
        vec![
            (555, "release".to_string()),
            (555, at_limit),
            (555, "too-long".to_string()),
            (555, "empty".to_string()),
            (555, "blank".to_string()),
        ]
    );
}

#[tokio::test]
async fn refused_topic_creation_fails_the_note_permanently_and_sends_nothing() {
    let connector = std::sync::Arc::new(TopicConnector::creating_from(None));
    let bindings = std::sync::Arc::new(MemoryBindings::default());
    let channel = topic_channel(&connector, &bindings);

    let error = channel
        .send(topic_note(
            "telegram:maintainer/build-log",
            Some("agent:build"),
        ))
        .await
        .expect_err("a refused creation fails the delivery");

    match &error {
        ChannelError::PermanentTransport(message) => {
            assert!(message.contains("not enough rights"), "{message}")
        }
        other => panic!("expected a permanent refusal, got {other:?}"),
    }
    assert_eq!(
        error.delivery_failure_class(),
        khive_channel::DeliveryFailureClass::Permanent
    );
    assert!(connector.sent().is_empty(), "nothing goes to General");
    assert!(bindings.rows().is_empty());
}

#[tokio::test]
async fn a_topic_whose_binding_failed_is_bound_on_the_retry_and_not_created_again() {
    let connector = std::sync::Arc::new(TopicConnector::creating_from(Some(41)));
    let bindings = std::sync::Arc::new(MemoryBindings::default());
    *bindings.fail_next_bind.lock().unwrap() = true;
    let channel = topic_channel(&connector, &bindings);

    let error = channel
        .send(topic_note(
            "telegram:maintainer/build-log",
            Some("agent:build"),
        ))
        .await
        .expect_err("the binding store did not answer");
    assert_eq!(
        error.delivery_failure_class(),
        khive_channel::DeliveryFailureClass::Transient
    );
    assert!(connector.sent().is_empty());
    assert!(bindings.rows().is_empty());

    channel
        .send(topic_note(
            "telegram:maintainer/build-log",
            Some("agent:build"),
        ))
        .await
        .unwrap();

    assert_eq!(connector.created(), vec![(555, "build-log".to_string())]);
    assert_eq!(
        bindings.rows(),
        vec![(555, "build-log".to_string(), 41, "agent:build".to_string())]
    );
    assert_eq!(
        connector.sent(),
        vec![(555, Some(41), "build finished".to_string())]
    );
}

#[tokio::test]
async fn a_send_that_loses_the_binding_race_goes_to_the_recorded_thread() {
    let connector = std::sync::Arc::new(TopicConnector::creating_from(Some(41)));
    let bindings = std::sync::Arc::new(MemoryBindings::default());
    *bindings.race_winner.lock().unwrap() = Some(7);
    let channel = topic_channel(&connector, &bindings);

    channel
        .send(topic_note(
            "telegram:maintainer/build-log",
            Some("agent:build"),
        ))
        .await
        .unwrap();

    assert_eq!(connector.created().len(), 1);
    assert_eq!(
        connector.sent(),
        vec![(555, Some(7), "build finished".to_string())]
    );
    assert_eq!(
        bindings.rows(),
        vec![(555, "build-log".to_string(), 7, "agent:racer".to_string())]
    );
}

#[tokio::test]
async fn topic_send_refuses_an_address_outside_the_slug_rule_and_accepts_the_rule() {
    let connector = std::sync::Arc::new(TopicConnector::creating_from(Some(1)));
    let bindings = std::sync::Arc::new(MemoryBindings::default());
    let channel = topic_channel(&connector, &bindings);

    let refused = [
        "telegram:maintainer/Build".to_string(),
        "telegram:maintainer/-build".to_string(),
        "telegram:maintainer/".to_string(),
        "telegram:maintainer/a/b".to_string(),
        "telegram:maintainer/build_log".to_string(),
        format!("telegram:maintainer/{}", "a".repeat(65)),
        "telegram:maintainer/123e4567-e89b-12d3-a456-426614174000".to_string(),
        "telegram:maintainer/123e4567e89b12d3a456426614174000".to_string(),
        "telegram:someone-else/build-log".to_string(),
    ];
    for to in &refused {
        let error = channel
            .send(topic_note(to, Some("agent:build")))
            .await
            .expect_err(to);
        assert!(
            matches!(error, ChannelError::InvalidEnvelope(_)),
            "{to}: {error:?}"
        );
    }
    assert!(connector.created().is_empty());
    assert!(connector.sent().is_empty());

    let accepted = [
        format!("telegram:maintainer/{}", "a".repeat(64)),
        "telegram:maintainer/123e4567-e89b-12d3-a456-42661417400".to_string(),
        "telegram:maintainer/0-release".to_string(),
    ];
    for to in &accepted {
        channel
            .send(topic_note(to, Some("agent:build")))
            .await
            .unwrap_or_else(|error| panic!("{to}: {error:?}"));
    }
    assert_eq!(connector.sent().len(), accepted.len());
}

#[tokio::test]
async fn topic_send_without_a_binding_store_stays_pending() {
    let connector = std::sync::Arc::new(TopicConnector::creating_from(Some(1)));
    let channel = TelegramChannel::with_connector(make_config(), Box::new(connector.clone()));

    let error = channel
        .send(topic_note(
            "telegram:maintainer/build-log",
            Some("agent:build"),
        ))
        .await
        .expect_err("no binding store");

    assert!(matches!(error, ChannelError::Transport(_)), "{error:?}");
    assert!(connector.created().is_empty());
    assert!(connector.sent().is_empty());

    channel
        .send(topic_note("telegram:maintainer", None))
        .await
        .unwrap();
    assert_eq!(
        connector.sent(),
        vec![(555, None, "build finished".to_string())]
    );
}

#[tokio::test]
async fn an_unbound_topic_send_without_a_sender_actor_is_refused() {
    let connector = std::sync::Arc::new(TopicConnector::creating_from(Some(1)));
    let bindings = std::sync::Arc::new(MemoryBindings::default());
    let channel = topic_channel(&connector, &bindings);

    for actor in [None, Some("  ")] {
        let error = channel
            .send(topic_note("telegram:maintainer/build-log", actor))
            .await
            .expect_err("no actor to bind the topic to");
        assert!(
            matches!(error, ChannelError::InvalidEnvelope(_)),
            "{error:?}"
        );
    }
    assert!(connector.created().is_empty());
    assert!(connector.sent().is_empty());
}

#[tokio::test]
async fn inbound_topic_messages_carry_their_thread_and_route_by_binding() {
    let mut bound = text_update(30, 555, "in the bound topic", 1_700_000_000);
    bound.message.as_mut().unwrap().message_thread_id = Some(41);
    bound.message.as_mut().unwrap().is_topic_message = true;
    let mut unbound = text_update(31, 555, "in an unbound topic", 1_700_000_001);
    unbound.message.as_mut().unwrap().message_thread_id = Some(52);
    unbound.message.as_mut().unwrap().is_topic_message = true;
    let mut reply_outside = text_update(32, 555, "a reply outside topics", 1_700_000_002);
    reply_outside.message.as_mut().unwrap().message_thread_id = Some(41);
    let general = text_update(33, 555, "in General", 1_700_000_003);

    let bindings = std::sync::Arc::new(MemoryBindings::default());
    bindings
        .bind(555, "build-log", 41, "agent:build")
        .await
        .unwrap();
    let channel = TelegramChannel::with_connector(
        make_config(),
        Box::new(MockConnector::new(vec![vec![
            bound,
            unbound,
            reply_outside,
            general,
        ]])),
    )
    .with_topic_bindings(bindings.clone());

    let envelopes = channel.poll(Utc::now()).await.unwrap();
    let threads: Vec<Option<&str>> = envelopes
        .iter()
        .map(|envelope| envelope.transport_thread.as_deref())
        .collect();
    assert_eq!(threads, vec![Some("41"), Some("52"), None, None]);

    let mut routes = Vec::new();
    for envelope in &envelopes {
        routes.push(channel.topic_route(envelope).await.unwrap());
    }
    assert_eq!(
        routes,
        vec![
            Some(TopicRoute {
                bound_by: "agent:build".into(),
                thread_id: Some("topic-build-log".into()),
            }),
            None,
            None,
            None,
        ]
    );
}
