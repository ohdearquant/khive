use super::*;
use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll, Waker};
use tokio::sync::Notify;

struct PausedCreate {
    inner: TopicConnector,
    calls: AtomicUsize,
    release: Notify,
}

#[async_trait]
impl TelegramConnector for PausedCreate {
    async fn send_message(
        &self,
        chat: i64,
        thread: Option<i64>,
        text: &str,
    ) -> Result<(), ChannelError> {
        self.inner.send_message(chat, thread, text).await
    }

    async fn get_updates(&self, _: Option<i64>) -> Result<Vec<TelegramUpdate>, ChannelError> {
        Ok(Vec::new())
    }

    async fn create_forum_topic(&self, chat: i64, name: &str) -> Result<i64, ChannelError> {
        if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
            self.release.notified().await;
        }
        self.inner.create_forum_topic(chat, name).await
    }
}

#[tokio::test]
async fn racing_first_sends_create_once_without_blocking_another_slug() {
    let connector = Arc::new(PausedCreate {
        inner: TopicConnector::creating_from(Some(41)),
        calls: AtomicUsize::new(0),
        release: Notify::new(),
    });
    let bindings = Arc::new(MemoryBindings::default());
    let channel = TelegramChannel::with_connector(make_config(), Box::new(connector.clone()))
        .with_topic_bindings(bindings.clone());
    let note = || topic_note("telegram:maintainer/build-log", Some("agent:build"));
    let mut first = Box::pin(channel.send(note()));
    let mut second = Box::pin(channel.send(note()));
    let mut context = Context::from_waker(Waker::noop());

    // Both sends have been polled while the first create is deliberately held.
    assert!(first.as_mut().poll(&mut context).is_pending());
    assert_eq!(connector.calls.load(Ordering::SeqCst), 1);
    assert!(second.as_mut().poll(&mut context).is_pending());
    assert_eq!(connector.calls.load(Ordering::SeqCst), 1);
    assert!(bindings.rows().is_empty());
    let mut other = Box::pin(channel.send(topic_note(
        "telegram:maintainer/other-log",
        Some("agent:other"),
    )));
    let Poll::Ready(result) = other.as_mut().poll(&mut context) else {
        panic!("an independent slug must not wait for the blocked creation");
    };
    result.unwrap();
    assert_eq!(connector.calls.load(Ordering::SeqCst), 2);

    connector.release.notify_one();
    first.await.unwrap();
    second.await.unwrap();
    assert_eq!(connector.calls.load(Ordering::SeqCst), 2);
    assert_eq!(
        connector.inner.created(),
        [
            (555, "other-log".to_string()),
            (555, "build-log".to_string())
        ]
    );
    assert_eq!(
        connector.inner.sent(),
        [
            (555, Some(41), "build finished".to_string()),
            (555, Some(42), "build finished".to_string()),
            (555, Some(42), "build finished".to_string()),
        ]
    );
    assert_eq!(bindings.rows().len(), 2);
}

struct PausedBind {
    inner: MemoryBindings,
    calls: AtomicUsize,
}

#[async_trait]
impl TopicBindings for PausedBind {
    async fn thread_for(&self, chat: i64, slug: &str) -> Result<Option<i64>, ChannelError> {
        self.inner.thread_for(chat, slug).await
    }

    async fn comm_topic(
        &self,
        slug: &str,
        actor: &str,
    ) -> Result<Option<CommTopicView>, ChannelError> {
        self.inner.comm_topic(slug, actor).await
    }

    async fn bind(
        &self,
        chat: i64,
        slug: &str,
        thread: i64,
        actor: &str,
    ) -> Result<i64, ChannelError> {
        if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
            std::future::pending::<()>().await;
        }
        self.inner.bind(chat, slug, thread, actor).await
    }

    async fn route_for_thread(
        &self,
        chat: i64,
        thread: i64,
    ) -> Result<Option<TopicRoute>, ChannelError> {
        self.inner.route_for_thread(chat, thread).await
    }
}

#[tokio::test]
async fn cancelled_binding_and_waiter_release_creation_without_losing_the_created_topic() {
    let connector = Arc::new(TopicConnector::creating_from(Some(41)));
    let bindings = Arc::new(PausedBind {
        inner: MemoryBindings::default(),
        calls: AtomicUsize::new(0),
    });
    let channel = TelegramChannel::with_connector(make_config(), Box::new(connector.clone()))
        .with_topic_bindings(bindings.clone());
    let note = || topic_note("telegram:maintainer/build-log", Some("agent:build"));
    let mut first = Box::pin(channel.send(note()));
    let mut waiting = Box::pin(channel.send(note()));
    let mut context = Context::from_waker(Waker::noop());
    assert!(first.as_mut().poll(&mut context).is_pending());
    assert_eq!(bindings.calls.load(Ordering::SeqCst), 1);
    assert_eq!(connector.created().len(), 1);
    assert!(waiting.as_mut().poll(&mut context).is_pending());
    assert_eq!(bindings.calls.load(Ordering::SeqCst), 1);
    drop(waiting);
    drop(first);

    let mut retry = Box::pin(channel.send(note()));
    let Poll::Ready(result) = retry.as_mut().poll(&mut context) else {
        panic!("cancellation must release the creation lock for the ready retry");
    };
    result.unwrap();
    assert_eq!(bindings.calls.load(Ordering::SeqCst), 2);
    assert_eq!(connector.created(), [(555, "build-log".to_string())]);
    assert_eq!(
        bindings.inner.rows(),
        [(555, "build-log".to_string(), 41, "agent:build".to_string())]
    );
    assert_eq!(
        connector.sent(),
        [(555, Some(41), "build finished".to_string())]
    );
}

#[tokio::test]
async fn completed_topic_slugs_do_not_accumulate_creation_locks() {
    let connector = Arc::new(TopicConnector::creating_from(Some(41)));
    let bindings = Arc::new(MemoryBindings::default());
    let channel = topic_channel(&connector, &bindings);
    for index in 0..32 {
        channel
            .send(topic_note(
                &format!("telegram:maintainer/topic-{index}"),
                Some("agent:build"),
            ))
            .await
            .unwrap();
        let locks = channel.topic_creation.lock().unwrap();
        assert_eq!(locks.len(), 1);
        assert!(locks.values().all(|lock| lock.upgrade().is_none()));
    }
    assert_eq!(connector.created().len(), 32);
    assert_eq!(connector.sent().len(), 32);
    assert_eq!(bindings.rows().len(), 32);
}
