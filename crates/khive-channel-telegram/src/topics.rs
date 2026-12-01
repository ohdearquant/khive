//! Forum topics (ADR-056, amendment 2026-12-01, decision 8): the store that binds
//! comm topic slugs to the Telegram topics of the chat, which the host supplies,
//! and the topic slug rule for `telegram:<slug>/<topic-slug>` addresses.

use async_trait::async_trait;
use khive_channel::ChannelError;

/// Envelope metadata key under which the outbox names an outbound note's sender
/// actor. A send that creates a Telegram topic binds the topic to this actor.
pub const SENDER_ACTOR_METADATA: &str = "from_actor";

/// Telegram's limit on a forum topic name, in characters. A comm topic title
/// longer than this is not used as the name; the slug is.
pub(crate) const TOPIC_NAME_MAX_CHARS: usize = 128;

/// Where an inbound message posted in a bound Telegram topic is delivered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TopicRoute {
    /// The actor that bound the topic; the message goes to it.
    pub bound_by: String,
    /// The id of the comm topic with the bound slug, when one exists; the
    /// message joins that thread.
    pub thread_id: Option<String>,
}

/// The comm topic of a slug, as a send from one actor sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommTopicView {
    /// The comm topic's title.
    pub title: String,
    /// Whether the sending actor is one of its current participants. Only a participant's send
    /// may create and bind the Telegram topic of that slug.
    pub actor_is_participant: bool,
}

/// Bindings between comm topic slugs and the `message_thread_id`s of one chat,
/// unique both ways, kept by the host in comm storage.
#[async_trait]
pub trait TopicBindings: Send + Sync {
    /// The Telegram topic bound to `topic_slug` in the chat, if any.
    async fn thread_for(&self, chat_id: i64, topic_slug: &str)
        -> Result<Option<i64>, ChannelError>;

    /// The comm topic with this slug, when one exists: its title and whether `actor` is a
    /// current participant of it.
    async fn comm_topic(
        &self,
        topic_slug: &str,
        actor: &str,
    ) -> Result<Option<CommTopicView>, ChannelError>;

    /// Bind `topic_slug` to `message_thread_id` for `bound_by` and return the
    /// thread the binding holds afterwards: an earlier binding of the slug wins,
    /// so a send that lost a race goes to the recorded thread.
    async fn bind(
        &self,
        chat_id: i64,
        topic_slug: &str,
        message_thread_id: i64,
        bound_by: &str,
    ) -> Result<i64, ChannelError>;

    /// The route of a message posted in the Telegram topic `message_thread_id`,
    /// when that topic is bound. `None` as well when a comm topic of the bound
    /// slug exists and the binding actor is not one of its current participants.
    async fn route_for_thread(
        &self,
        chat_id: i64,
        message_thread_id: i64,
    ) -> Result<Option<TopicRoute>, ChannelError>;
}

/// Whether `slug` follows the ADR-040 topic slug rule: `^[a-z0-9][a-z0-9-]{0,63}$`
/// and not a value that parses as a UUID.
pub(crate) fn is_topic_slug(slug: &str) -> bool {
    let bytes = slug.as_bytes();
    (1..=64).contains(&bytes.len())
        && bytes.iter().enumerate().all(|(index, byte)| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || (index > 0 && *byte == b'-')
        })
        && !parses_as_uuid(slug)
}

/// The UUID spellings the slug alphabet can form that `uuid::Uuid` parses: 32
/// hex digits, or 36 characters with hyphens at 8, 13, 18 and 23 and hex
/// digits elsewhere.
fn parses_as_uuid(value: &str) -> bool {
    let hex = |byte: &u8| byte.is_ascii_hexdigit();
    let bytes = value.as_bytes();
    match bytes.len() {
        32 => bytes.iter().all(hex),
        36 => bytes.iter().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                *byte == b'-'
            } else {
                hex(byte)
            }
        }),
        _ => false,
    }
}
