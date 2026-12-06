//! `TelegramChannel` — implements the `Channel` trait for the Telegram Bot API
//! (ADR-056 Amendment 2026-07-05).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use async_trait::async_trait;
use chrono::{DateTime, TimeZone, Utc};
use khive_channel::{Channel, ChannelEnvelope, ChannelError, DeliveryFailureClass};

use crate::config::TelegramChannelConfig;
use crate::connector::{LiveTelegramConnector, TelegramConnector, TelegramUpdate};
use crate::topics::{
    is_topic_slug, TopicBindings, TopicRoute, SENDER_ACTOR_METADATA, TOPIC_NAME_MAX_CHARS,
};

/// Self-identifying address used as the `to`/`from` half of an envelope that
/// represents the bot's own end of the chat. The ADR defines only the
/// maintainer's `telegram:<slug>` address; there is no separate configured
/// identity for the bot side, so a fixed marker is used (mirrors the email
/// adapter using its own configured mailbox address for the analogous slot).
const BOT_SELF_ADDRESS: &str = "telegram:bot";

type TopicCreationLocks = HashMap<(i64, String), std::sync::Weak<tokio::sync::Mutex<()>>>;

/// Telegram channel adapter implementing `Channel` via the Bot API
/// `sendMessage`/`getUpdates` methods.
///
/// Configuration is provided at construction time via `TelegramChannelConfig`.
/// The `getUpdates` offset watermark is held in memory only (ADR-056
/// Amendment 2026-07-05, "Poll offset and restart durability") — restart
/// durability relies on Telegram's own server-side offset semantics plus the
/// `idx_comm_message_external_id` dedup index, not on a persisted cursor.
pub struct TelegramChannel {
    config: TelegramChannelConfig,
    connector: Box<dyn TelegramConnector>,
    offset: Mutex<Option<i64>>,
    /// The offset [`Channel::poll`] would advance to, computed from the most
    /// recent batch of fetched updates but not yet applied to `offset`.
    /// Applied only by [`Self::commit_offset`], which callers must invoke
    /// after every authorized envelope from that batch durably ingests.
    /// Until then, the next `poll` call re-requests with the unchanged
    /// `offset`, so a failed batch is re-fetched rather than lost.
    pending_offset: Mutex<Option<i64>>,
    /// The host's store of forum topic bindings. Without it a send to
    /// `telegram:<slug>/<topic-slug>` stays pending and an inbound topic
    /// message routes as if its topic were unbound.
    topics: Option<Arc<dyn TopicBindings>>,
    /// Telegram topics this process created whose binding has not been written
    /// yet, by chat and topic slug. A send retried after a failed bind binds the
    /// topic created for it instead of creating another.
    created_unbound: Mutex<HashMap<(i64, String), i64>>,
    /// Only active creators/waiters own a strong reference. New keys discard
    /// expired entries so completed topic slugs do not accumulate here.
    topic_creation: Mutex<TopicCreationLocks>,
}

impl TelegramChannel {
    /// Build from environment variables. Fails if any required env var is absent.
    pub fn from_env() -> Result<Self, ChannelError> {
        let config = TelegramChannelConfig::from_env()?;
        let connector = LiveTelegramConnector::new(config.bot_token.clone());
        Ok(Self::with_connector(config, Box::new(connector)))
    }

    /// Build from a pre-constructed connector (for testing against a mock
    /// Bot API — never a live network call in unit tests).
    pub(crate) fn with_connector(
        config: TelegramChannelConfig,
        connector: Box<dyn TelegramConnector>,
    ) -> Self {
        Self {
            config,
            connector,
            offset: Mutex::new(None),
            pending_offset: Mutex::new(None),
            topics: None,
            created_unbound: Mutex::new(HashMap::new()),
            topic_creation: Mutex::new(HashMap::new()),
        }
    }

    /// Attach the store that binds comm topic slugs to this chat's Telegram
    /// topics (ADR-056, amendment 2026-12-01, decision 8).
    pub fn with_topic_bindings(mut self, topics: Arc<dyn TopicBindings>) -> Self {
        self.topics = Some(topics);
        self
    }

    /// The route of an inbound envelope posted in a bound Telegram topic. `None`
    /// when the envelope names no transport thread, the topic is unbound, or no
    /// binding store is attached.
    pub async fn topic_route(
        &self,
        envelope: &ChannelEnvelope,
    ) -> Result<Option<TopicRoute>, ChannelError> {
        let (Some(topics), Some(thread)) =
            (self.topics.as_ref(), envelope.transport_thread.as_deref())
        else {
            return Ok(None);
        };
        let thread = thread.parse::<i64>().map_err(|_| {
            ChannelError::InvalidEnvelope(format!(
                "telegram transport thread {thread:?} is not a message_thread_id"
            ))
        })?;
        topics
            .route_for_thread(self.config.maintainer_chat_id, thread)
            .await
    }

    /// The Telegram topic a send to `topic_slug` goes to. On the first send the
    /// topic is created, named by the comm topic's title when one of that slug
    /// exists and its title is not blank and fits Telegram's name limit, else by
    /// the slug, and bound to the note's sender actor. When a comm topic of that
    /// slug exists, only one of its current participants may cause that: any
    /// other sender is refused permanently and nothing is created or bound. A
    /// refused creation is permanent too: the note fails with Telegram's refusal
    /// and nothing is sent to the General topic. When the binding of a created
    /// topic fails transiently, the retry binds that same topic rather than
    /// creating another.
    async fn topic_thread(
        &self,
        topic_slug: &str,
        envelope: &ChannelEnvelope,
    ) -> Result<i64, ChannelError> {
        if !is_topic_slug(topic_slug) {
            return Err(ChannelError::InvalidEnvelope(format!(
                "telegram topic {topic_slug:?} does not follow the topic slug rule"
            )));
        }
        let Some(topics) = self.topics.as_ref() else {
            return Err(ChannelError::Transport(
                "telegram: no topic binding store is attached, so a topic send cannot be placed"
                    .into(),
            ));
        };
        let chat = self.config.maintainer_chat_id;
        let key = (chat, topic_slug.to_string());
        if let Some(thread) = topics.thread_for(chat, topic_slug).await? {
            self.created_unbound().remove(&key);
            return Ok(thread);
        }
        // Coordinate only creation/binding, not message delivery. Re-read the
        // durable binding after waiting: another sender may have completed it.
        // Dropping a cancelled future releases its guard and strong reference.
        let creation = self.topic_creation_lock(&key);
        let _creation = creation.lock().await;
        if let Some(thread) = topics.thread_for(chat, topic_slug).await? {
            self.created_unbound().remove(&key);
            return Ok(thread);
        }
        let Some(bound_by) = envelope
            .metadata
            .get(SENDER_ACTOR_METADATA)
            .filter(|actor| !actor.trim().is_empty())
        else {
            return Err(ChannelError::InvalidEnvelope(
                "telegram: a topic send names no sender actor to bind the topic to".into(),
            ));
        };
        let comm_topic = topics.comm_topic(topic_slug, bound_by).await?;
        if comm_topic
            .as_ref()
            .is_some_and(|topic| !topic.actor_is_participant)
        {
            return Err(ChannelError::PermanentTransport(format!(
                "telegram topic {topic_slug}: the sender is not a participant of the comm topic"
            )));
        }
        let pending = self.created_unbound().get(&key).copied();
        let created = match pending {
            Some(thread) => thread,
            None => {
                // The slug rule keeps the slug non-empty, so the name is never blank.
                let name = comm_topic
                    .map(|topic| topic.title)
                    .filter(|title| {
                        !title.trim().is_empty() && title.chars().count() <= TOPIC_NAME_MAX_CHARS
                    })
                    .unwrap_or_else(|| topic_slug.to_string());
                let thread = self
                    .connector
                    .create_forum_topic(chat, &name)
                    .await
                    .inspect_err(|error| {
                        tracing::warn!(topic_slug, error = %error, "telegram: createForumTopic failed");
                    })?;
                self.created_unbound().insert(key.clone(), thread);
                thread
            }
        };
        let bound = topics.bind(chat, topic_slug, created, bound_by).await;
        let retried = bound
            .as_ref()
            .err()
            .map(ChannelError::delivery_failure_class)
            == Some(DeliveryFailureClass::Transient);
        if !retried {
            self.created_unbound().remove(&key);
        }
        bound
    }

    fn topic_creation_lock(&self, key: &(i64, String)) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self
            .topic_creation
            .lock()
            .expect("topic_creation mutex is never poisoned");
        if let Some(lock) = locks.get(key).and_then(std::sync::Weak::upgrade) {
            return lock;
        }
        locks.retain(|_, lock| lock.strong_count() > 0);
        let lock = Arc::new(tokio::sync::Mutex::new(()));
        locks.insert(key.clone(), Arc::downgrade(&lock));
        lock
    }

    fn created_unbound(&self) -> MutexGuard<'_, HashMap<(i64, String), i64>> {
        self.created_unbound
            .lock()
            .expect("created_unbound mutex is never poisoned")
    }

    /// The slug this channel routes outbound `telegram:<slug>` sends to.
    pub fn maintainer_slug(&self) -> &str {
        &self.config.maintainer_slug
    }

    fn current_offset(&self) -> Option<i64> {
        *self.offset.lock().expect("offset mutex is never poisoned")
    }

    fn advance_offset(&self, next: i64) {
        let mut guard = self.offset.lock().expect("offset mutex is never poisoned");
        if guard.map(|o| next > o).unwrap_or(true) {
            *guard = Some(next);
        }
    }

    /// Convert one Telegram update into a `ChannelEnvelope`, or `None` when
    /// the update is not an authenticated, actionable text message (ADR-056
    /// §8: unauthorized-sender updates and non-text/non-message updates are
    /// dropped with no note written, never surfaced as an error that would
    /// abort the rest of the batch).
    fn envelope_for(&self, update: &TelegramUpdate) -> Option<ChannelEnvelope> {
        let message = update.message.as_ref()?;

        if message.chat.id != self.config.maintainer_chat_id {
            tracing::warn!(
                reason = "chat_id_mismatch",
                chat_id = message.chat.id,
                update_id = update.update_id,
                "telegram: update from unauthorized chat id, dropping"
            );
            return None;
        }

        let Some(sender) = message.from.as_ref() else {
            tracing::warn!(
                reason = "missing_sender",
                chat_id = message.chat.id,
                update_id = update.update_id,
                "telegram: update without sender, dropping"
            );
            return None;
        };
        if sender.id != self.config.authorized_sender_id {
            tracing::warn!(
                reason = "sender_id_mismatch",
                chat_id = message.chat.id,
                sender_id = sender.id,
                update_id = update.update_id,
                "telegram: update from unauthorized sender, dropping"
            );
            return None;
        }

        let text = message.text.as_ref()?;
        let external_id = format!("tg:{}:{}", message.chat.id, update.update_id);
        let from = format!("telegram:{}", self.config.maintainer_slug);
        let sent_at = Utc.timestamp_opt(message.date, 0).single();

        let mut env = ChannelEnvelope::new(from.clone(), BOT_SELF_ADDRESS, text.clone())
            .with_external_id(external_id)
            .with_quarantine_replay(text.as_bytes().to_vec(), from);
        if let Some(ts) = sent_at {
            env = env.with_sent_at(ts);
        }
        if message.is_topic_message {
            if let Some(thread) = message.message_thread_id {
                env = env.with_transport_thread(thread.to_string());
            }
        }
        Some(env)
    }
}

#[async_trait]
impl Channel for TelegramChannel {
    fn kind(&self) -> &'static str {
        "telegram"
    }

    fn slug(&self) -> String {
        if self.config.maintainer_slug.trim().is_empty() {
            self.kind().to_string()
        } else {
            self.config.maintainer_slug.clone()
        }
    }

    fn is_configured(&self) -> bool {
        !self.config.bot_token.is_empty()
    }

    /// Send a single outbound message. Only the configured maintainer slug is
    /// routable in v1 (ADR-056 "Outbound addressing"); any other
    /// `telegram:<slug>` recipient is rejected as a permanent envelope error,
    /// never silently misdelivered to the maintainer chat. An address
    /// `telegram:<slug>/<topic-slug>` is sent into that slug's forum topic
    /// (amendment 2026-12-01, decision 8).
    async fn send(&self, envelope: ChannelEnvelope) -> Result<(), ChannelError> {
        let address = strip_kind_prefix(&envelope.to, "telegram");
        let (slug, topic) = match address.split_once('/') {
            Some((slug, topic)) => (slug, Some(topic)),
            None => (address, None),
        };
        if slug != self.config.maintainer_slug {
            tracing::warn!(
                slug,
                "telegram: unroutable recipient slug (only the configured maintainer slug is \
                 routable in v1); rejecting outbound message"
            );
            return Err(ChannelError::InvalidEnvelope(format!(
                "telegram recipient {slug:?} is not routable"
            )));
        }
        let thread = match topic {
            Some(topic) => Some(self.topic_thread(topic, &envelope).await?),
            None => None,
        };
        self.connector
            .send_message(self.config.maintainer_chat_id, thread, &envelope.content)
            .await
    }

    /// Poll `getUpdates` for new inbound messages.
    ///
    /// `since` is unused: Telegram's `getUpdates` offset watermark (held in
    /// memory) is the sole progress mechanism, mirroring the ADR's explicit
    /// choice not to reuse the IMAP-style persisted checkpoint for this
    /// adapter.
    ///
    /// This does **not** advance the offset used for the next `getUpdates`
    /// call — it only records the candidate advance in `pending_offset`.
    /// Advancing the confirmed offset (so Telegram stops re-delivering this
    /// batch) requires an explicit [`Self::commit_offset`] call, which the
    /// caller must make only after every authorized envelope from this batch
    /// durably ingests. Until committed, the next `poll` reuses the same
    /// offset and re-fetches the same batch.
    async fn poll(&self, _since: DateTime<Utc>) -> Result<Vec<ChannelEnvelope>, ChannelError> {
        let updates = self.connector.get_updates(self.current_offset()).await?;

        let mut envelopes = Vec::new();
        let mut max_update_id = None;
        for update in &updates {
            max_update_id = Some(
                max_update_id
                    .unwrap_or(update.update_id)
                    .max(update.update_id),
            );
            if let Some(env) = self.envelope_for(update) {
                envelopes.push(env);
            }
        }

        if let Some(max_id) = max_update_id {
            *self
                .pending_offset
                .lock()
                .expect("pending_offset mutex is never poisoned") = Some(max_id + 1);
        }

        Ok(envelopes)
    }
}

impl TelegramChannel {
    /// Advance the confirmed offset to the value computed by the most
    /// recent [`Channel::poll`] call, so the next `getUpdates` request no
    /// longer re-delivers that batch.
    ///
    /// Callers (the daemon poll loop) must call this only after every
    /// authorized envelope from that batch has durably ingested via
    /// `comm.ingest` — never unconditionally after `poll` returns. A no-op
    /// if there is no pending advance (e.g. an empty batch, or this batch's
    /// advance was already committed).
    pub fn commit_offset(&self) {
        let next = self
            .pending_offset
            .lock()
            .expect("pending_offset mutex is never poisoned")
            .take();
        if let Some(next) = next {
            self.advance_offset(next);
        }
    }
}

/// Strip a `"kind:"` prefix from an address string.
fn strip_kind_prefix<'a>(addr: &'a str, kind: &str) -> &'a str {
    let prefix = format!("{kind}:");
    addr.strip_prefix(prefix.as_str()).unwrap_or(addr)
}

#[cfg(test)]
#[path = "channel/tests.rs"]
mod tests;

#[cfg(feature = "test-support")]
#[path = "test_support.rs"]
pub mod test_support;
