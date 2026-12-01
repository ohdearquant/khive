//! Parameter structs and deserializer for comm pack verb handlers.

use serde::Deserialize;
use serde_json::Value;

pub(crate) use khive_runtime::deser_params as deser;

// deny_unknown_fields so typo kwargs are rejected at deserialization rather than silently dropped.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SendParams {
    pub to: String,
    pub content: String,
    #[serde(default)]
    pub attachments: Vec<String>,
    #[serde(default)]
    pub idempotency_key: Option<String>,
    #[serde(default)]
    pub subject: Option<String>,
    #[serde(default)]
    pub thread_id: Option<String>,
    /// Structured provenance tags, persisted verbatim on both copies (issue #495).
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    /// Opt-in to send to one's own actor identity (khive #820). See
    /// crates/khive-pack-comm/docs/api/message-lifecycle.md#handlersrshandle_send
    #[serde(default)]
    pub self_send: bool,
}

/// Parameters for `comm.delivered` — confirm the inbound sibling of one
/// outbound dual-write by its stable correlation UUID.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DeliveredParams {
    pub id: String,
}

/// Exact outbound UUID for the sender-local transport status read.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TransportStatusParams {
    pub id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct InboxParams {
    #[serde(default)]
    pub mailbox_actor: Option<String>,
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub thread_id: Option<String>,
    #[serde(default)]
    pub limit: Option<u32>,
    /// `"inbox"` (default) or `"sent"`.
    #[serde(default, rename = "box")]
    pub mailbox: Option<String>,
    /// Offset in the fully-filtered, newest-first result set.
    #[serde(default)]
    pub offset: Option<u64>,
    #[serde(default)]
    pub status: Option<String>,
    /// Long-poll budget. Zero or omission preserves the immediate-return path.
    #[serde(default)]
    pub wait_ms: Option<u64>,
    /// Exact match on `properties.from_actor`. Mutually exclusive with `from_prefix`.
    #[serde(default)]
    pub from_actor: Option<String>,
    /// Prefix match on `properties.from_actor` (e.g. `"agent:khive:"` selects all
    /// agents under one namespace). Mutually exclusive with `from_actor`.
    #[serde(default)]
    pub from_prefix: Option<String>,
    /// Exclude messages whose `properties.from_actor` exactly matches this label.
    #[serde(default)]
    pub exclude_from_actor: Option<String>,
    /// Exact recipient match for `box="sent"`.
    #[serde(default)]
    pub to_actor: Option<String>,
    /// Inclusive lower `created_at` bound, expressed as RFC 3339.
    #[serde(default)]
    pub since: Option<String>,
    /// Exclusive upper `created_at` bound, expressed as RFC 3339.
    #[serde(default)]
    pub before: Option<String>,
    /// Case-insensitive substring match on `properties.subject`.
    #[serde(default)]
    pub subject_contains: Option<String>,
    /// Case-insensitive substring match on the message body.
    #[serde(default)]
    pub content_contains: Option<String>,
    /// Optional projection applied to every returned message record.
    #[serde(default)]
    pub fields: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReadParams {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub ids: Option<Vec<String>>,
    #[serde(default = "read_body_by_default")]
    pub body: bool,
    #[serde(default = "read_mark_by_default")]
    pub mark: bool,
}

fn read_body_by_default() -> bool {
    true
}

fn read_mark_by_default() -> bool {
    true
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MarkReadParams {
    pub ids: Vec<String>,
    #[serde(default)]
    pub atomic: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct UnreadParams {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReplyParams {
    pub id: String,
    pub content: String,
    #[serde(default)]
    pub attachments: Vec<String>,
    #[serde(default)]
    pub idempotency_key: Option<String>,
    /// Structured provenance tags, persisted verbatim to `properties["tags"]` on
    /// both the outbound and inbound copies of the reply (issue #495).
    #[serde(default)]
    pub tags: Option<Vec<String>>,
}

/// Parameters for `comm.topic_open`. A post's subject is derived, so none is accepted.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TopicOpenParams {
    pub slug: String,
    pub title: String,
    pub participants: Vec<String>,
    pub content: String,
    #[serde(default)]
    pub tag: Option<String>,
    #[serde(default)]
    pub attachments: Vec<String>,
    #[serde(default)]
    pub idempotency_key: Option<String>,
}

/// Parameters for `comm.post`. `id` is the topic's full UUID or its slug.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PostParams {
    pub id: String,
    pub content: String,
    #[serde(default)]
    pub tag: Option<String>,
    #[serde(default)]
    pub cites: Option<Vec<i64>>,
    #[serde(default)]
    pub attachments: Vec<String>,
    #[serde(default)]
    pub idempotency_key: Option<String>,
}

/// Parameters for `comm.topic_members`. `id` is the topic's full UUID or its slug.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TopicMembersParams {
    pub id: String,
    #[serde(default)]
    pub add: Vec<String>,
    #[serde(default)]
    pub remove: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ThreadParams {
    #[serde(default)]
    pub mailbox_actor: Option<String>,
    /// Thread root ID: accepts either an 8-char short prefix or a full UUID.
    /// Returns all messages whose `properties.thread_id` matches this value,
    /// plus the originating message itself, in chronological order.
    pub id: String,
    #[serde(default)]
    pub limit: Option<u32>,
    /// `"asc"` (default) | `"desc"`. Truncation to `limit` applies after
    /// ordering (issue #494 — long threads previously lost the tail).
    #[serde(default)]
    pub order: Option<String>,
    /// Message id or RFC 3339 timestamp cursor. See
    /// crates/khive-pack-comm/docs/api/message-lifecycle.md#handlersrshandle_thread
    #[serde(default)]
    pub after: Option<String>,
    /// Forum topics only: posts numbered above this value.
    #[serde(default)]
    pub after_number: Option<i64>,
    /// Optional projection applied to every returned message record.
    #[serde(default)]
    pub fields: Option<Vec<String>>,
}

/// Parameters for `comm.topics`, the sweep over the caller's forum topics.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TopicsParams {
    #[serde(default)]
    pub limit: Option<u32>,
    #[serde(default)]
    pub tag: Option<String>,
    #[serde(default)]
    pub ack: Option<bool>,
}

/// Parameters for `comm.ingest` — ingests a single inbound message from a
/// channel adapter. `deny_unknown_fields` is intentionally absent (forward-
/// compat with future handler fields); `namespace` is consumed by
/// `VerbRegistry::dispatch`, not read from this struct. See
/// crates/khive-pack-comm/docs/api/message-lifecycle.md#handlersrshandle_ingest
#[derive(Deserialize)]
pub(crate) struct IngestParams {
    /// Sender address in `channel-kind:addr` form.
    pub from: String,
    /// Recipient address in `channel-kind:addr` form.
    pub to: String,
    /// Message body text.
    pub content: String,
    #[serde(default)]
    pub subject: Option<String>,
    /// Internal thread UUID. When absent, a new thread root is created.
    #[serde(default)]
    pub thread_id: Option<String>,
    #[serde(default)]
    pub channel_kind: Option<String>,
    /// Stable credential/account identity returned by `Channel::slug`. Kept
    /// separate from transport metadata so an adapter cannot spoof which
    /// `comm.health` channel entry owns a quarantined message.
    #[serde(default)]
    pub channel_slug: Option<String>,
    /// Stable transport dedup key. For email: `imap:{host}:{account}:{uidvalidity}:{uid}`.
    /// Duplicate messages are silently ignored.
    #[serde(default)]
    pub external_id: Option<String>,
    /// Pre-account IMAP key for a one-release read-only compatibility lookup.
    /// Never written onto new notes; the lookup is scoped to this channel slug.
    #[serde(default)]
    pub legacy_external_id: Option<String>,
    /// RFC 3339 timestamp of the original message.
    #[serde(default)]
    pub sent_at: Option<String>,
    /// External correlation key for thread resolution (e.g. X-Khive-Thread-ID or In-Reply-To value).
    #[serde(default)]
    pub correlation_external_id: Option<String>,
    /// Actor to route to when no correlation resolves a prior sender. Falls
    /// back to `p.to.trim()` when absent and no correlation match is found.
    #[serde(default)]
    pub default_inbound_actor: Option<String>,
    /// Authenticated deterministic reply-stop result from the internal channel consumer.
    #[serde(default)]
    pub reply_opt_out: bool,
    /// Ordered candidates whose host lookup failed before a route was verified.
    #[serde(default)]
    pub pending_owner_candidates: Option<Vec<String>>,
    /// This message's own RFC 822 Message-ID (angle brackets included), distinct
    /// from `external_id` (the transport dedup key). Persisted for In-Reply-To/
    /// References on a later reply.
    #[serde(default)]
    pub wire_message_id: Option<String>,
    /// This message's own RFC 822 References header value, verbatim. Persisted
    /// so a later reply can extend the full ancestor chain (issue #403).
    #[serde(default)]
    pub wire_references: Option<String>,
    /// Transport-layer metadata passthrough, merged into the stored note's
    /// properties without overriding reserved stable message fields. Generic
    /// and channel-agnostic — see
    /// docs/api/message-lifecycle.md#handlersrshandle_ingest.
    #[serde(default)]
    pub metadata: Option<serde_json::Map<String, Value>>,
}

/// Internal daemon maintenance, scoped to one channel kind and the namespace
/// in the registry token. `as_of_micros` permits deterministic retention tests
/// without advancing a process-wide clock.
#[derive(Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum QuarantineCleanupMode {
    #[default]
    Channel,
    LegacySlugless,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CleanupExpiredQuarantineParams {
    pub channel_kind: String,
    pub channel_slug: String,
    #[serde(default)]
    pub mode: QuarantineCleanupMode,
    #[serde(default)]
    pub as_of_micros: Option<i64>,
}

/// Parameters for `comm.heartbeat` — persists a per-channel-credential heartbeat row.
/// `deny_unknown_fields` is intentionally absent, matching `IngestParams`.
#[derive(Deserialize)]
pub(crate) struct HeartbeatParams {
    pub channel_kind: String,
    pub channel_slug: String,
    pub outcome: String,
    /// The writer's nominal cadence for this channel. Optional so a newer
    /// comm pack remains compatible with older/internal heartbeat writers.
    #[serde(default)]
    pub poll_interval_secs: Option<u64>,
    #[serde(default)]
    pub error_class: Option<String>,
    #[serde(default)]
    pub error_message: Option<String>,
    #[serde(default)]
    pub at: Option<String>,
    /// Messages that held the page on this poll, reported with a success
    /// outcome by a writer that bounds its holds. Absent from older writers.
    #[serde(default)]
    pub held_messages: Option<u64>,
    /// Messages given a terminal disposition on this poll because their
    /// failed polls reached the writer's bound. Absent from older writers.
    #[serde(default)]
    pub quarantined_after_hold: Option<u64>,
    /// Records written this poll without their original, across every reason
    /// (including the retention limit). A success-only report.
    #[serde(default)]
    pub originals_not_retained: Option<u64>,
    /// The last reason a record was written without its original this poll.
    /// Required exactly when `originals_not_retained` is above zero.
    #[serde(default)]
    pub original_not_retained_reason: Option<String>,
    /// `retained` or `failing`: the retention state after the last counted
    /// record this poll. A success-only report.
    #[serde(default)]
    pub original_retention_state: Option<String>,
    /// Notice sends that failed this poll.
    #[serde(default)]
    pub notices_failed: Option<u64>,
    /// A short description of the notice configuration problem, if any.
    #[serde(default)]
    pub notice_config_error: Option<String>,
}

/// Parameters for `comm.probe` — read-only poll for new inbound message
/// metadata and stale unread count. Public polling contract (khive #667
/// daemon hardening slice): shape is frozen, see the comm pack README.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProbeParams {
    pub actor: String,
    #[serde(default)]
    pub since_us: Option<i64>,
    #[serde(default = "default_stale_minutes")]
    pub stale_minutes: i64,
}

fn default_stale_minutes() -> i64 {
    20
}

/// Parameters for `comm.cursor_get` — reads the persisted channel poll
/// checkpoint for `(channel_kind, channel_slug)`, or `null` if none exists.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CursorGetParams {
    pub channel_kind: String,
    pub channel_slug: String,
}

/// Parameters for `comm.cursor_commit` — persists a channel poll checkpoint
/// for `(channel_kind, channel_slug)`, replacing any prior row for that
/// identity. Only the daemon's channel poll loop calls this, after every
/// envelope in the page has been durably accepted by `comm.ingest`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CursorCommitParams {
    pub channel_kind: String,
    pub channel_slug: String,
    pub source: String,
    pub generation: u64,
    #[serde(default)]
    pub high_water: Option<u64>,
}
