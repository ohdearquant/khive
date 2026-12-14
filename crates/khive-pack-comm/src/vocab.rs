//! Static vocabulary: handler definitions and auxiliary schema for the comm pack.

use khive_types::{HandlerDef, IdResolutionMode, PackPostgresMigration, ParamDef, Visibility};

/// The cursor is pack-owned; indexes on notes belong to core migration V52.
pub(crate) static COMM_SCHEMA_PLAN_STMTS: [&str; 8] = [
    COMM_CHANNEL_CURSOR_SCHEMA_STMT,
    COMM_MAINTENANCE_SCHEMA_STMT,
    COMM_CHANNEL_TOPIC_SCHEMA_STMT,
    COMM_SUPPRESSION_SCHEMA_STMT,
    COMM_SUPPRESSION_MIRROR_SCHEMA_STMT,
    COMM_TOPIC_SCHEMA_STMT,
    COMM_TOPIC_MEMBER_SCHEMA_STMT,
    COMM_TOPIC_MEMBER_CURRENT_INDEX_STMT,
];

/// Forward-only Postgres migrations for the comm pack's auxiliary tables.
pub(crate) static COMM_POSTGRES_MIGRATIONS: [PackPostgresMigration; 5] = [
    PackPostgresMigration {
        version: 1,
        name: "channel_cursor",
        text: include_str!("../sql/postgres/001-channel-cursor.pgsql"),
    },
    PackPostgresMigration {
        version: 2,
        name: "channel_topic",
        text: include_str!("../sql/postgres/002-channel-topic.pgsql"),
    },
    PackPostgresMigration {
        version: 3,
        name: "suppression",
        text: include_str!("../sql/postgres/003-suppression.pgsql"),
    },
    PackPostgresMigration {
        version: 4,
        name: "topics",
        text: include_str!("../sql/postgres/004-topics.pgsql"),
    },
    PackPostgresMigration {
        version: 5,
        name: "maintenance",
        text: include_str!("../sql/postgres/005-maintenance.pgsql"),
    },
];

/// One row per forum topic: its slug, title, opener, the number of its latest post and the
/// revision of its member list (ADR-040, forum topics amendment).
pub(crate) const COMM_TOPIC_SCHEMA_STMT: &str = khive_runtime::sql!("topic_create");

/// One row per membership of an actor in a topic; a row whose `left_at` is null is current.
pub(crate) const COMM_TOPIC_MEMBER_SCHEMA_STMT: &str = khive_runtime::sql!("topic_member_create");

/// At most one current membership row per actor and topic.
pub(crate) const COMM_TOPIC_MEMBER_CURRENT_INDEX_STMT: &str =
    khive_runtime::sql!("topic_member_current_index");

/// Pack-owned auxiliary cursor table for durable channel poll progress (issue
/// #449), idempotent (`CREATE TABLE IF NOT EXISTS`). See
/// crates/khive-pack-comm/docs/api/probe-cursor.md#vocabrscomm_channel_cursor_schema_stmt
pub(crate) const COMM_CHANNEL_CURSOR_SCHEMA_STMT: &str =
    khive_runtime::sql!("channel_cursor_create");

/// One row per one-time maintenance step this store has completed in one namespace: the step, the
/// namespace, the actor it ran for, and when. A step with a row never runs again in that
/// namespace. The table holds one step
/// today, `quarantine_readdress`, and its CHECK admits only that one; the migration that adds the
/// next step widens the constraint.
pub(crate) const COMM_MAINTENANCE_SCHEMA_STMT: &str =
    khive_runtime::sql!("comm_maintenance_create");

/// One row per binding of a comm topic slug to a transport's own thread in one chat (ADR-056,
/// forum topics): unique by slug and by thread within the chat.
pub(crate) const COMM_CHANNEL_TOPIC_SCHEMA_STMT: &str = khive_runtime::sql!("channel_topic_create");

pub(crate) const COMM_SUPPRESSION_SCHEMA_STMT: &str =
    khive_runtime::sql!("comm_suppression_create");

/// One row: the time of the last successful remote suppression mirror refresh (ADR-200 §6),
/// which external admission reads without network I/O.
pub(crate) const COMM_SUPPRESSION_MIRROR_SCHEMA_STMT: &str =
    khive_runtime::sql!("comm_suppression_mirror_create");

const ATTACHMENTS_PARAM: ParamDef = ParamDef {
    name: "attachments", param_type: "array", required: false,
    description: "Up to 8 distinct existing blob content references, at most 64 MiB total. Local recipients and canonical main comm backend only; each message copy owns ordered metadata rows.",
    resolution_mode: IdResolutionMode::NotApplicable,
};

const IDEMPOTENCY_KEY_PARAM: ParamDef = ParamDef {
    name: "idempotency_key",
    param_type: "string",
    required: false,
    description: "Optional caller key, at most 512 UTF-8 bytes and no U+0000. In the same namespace and sending actor, an identical request replays the original intact pair; a different request or incomplete pair returns key_conflict. Deleting the outbound releases the key.",
    resolution_mode: IdResolutionMode::NotApplicable,
};

const SUBJECT_PARAM: ParamDef = ParamDef {
    name: "subject",
    param_type: "string",
    required: false,
    description: "Optional subject line.",
    resolution_mode: IdResolutionMode::NotApplicable,
};

const CHANNEL_KIND_PARAM: ParamDef = ParamDef {
    name: "channel_kind",
    param_type: "string",
    required: true,
    description: "Channel kind identifier (e.g. `email`).",
    resolution_mode: IdResolutionMode::NotApplicable,
};

const CHANNEL_SLUG_PARAM: ParamDef = ParamDef {
    name: "channel_slug",
    param_type: "string",
    required: true,
    description: "Stable per-credential identifier distinguishing accounts of the same kind.",
    resolution_mode: IdResolutionMode::NotApplicable,
};

const TOPIC_ID_PARAM: ParamDef = ParamDef {
    name: "id",
    param_type: "string",
    required: true,
    description: "The topic's full UUID or its slug. A value that parses as a UUID is read as a topic id only; a short hexadecimal prefix is not accepted.",
    resolution_mode: IdResolutionMode::NotApplicable,
};

const TOPIC_TAG_PARAM: ParamDef = ParamDef {
    name: "tag",
    param_type: "string",
    required: false,
    description: "One of decision, question or ask, stored on every copy of the post and shown in its subject.",
    resolution_mode: IdResolutionMode::NotApplicable,
};

const TOPIC_IDEMPOTENCY_KEY_PARAM: ParamDef = ParamDef {
    name: "idempotency_key",
    param_type: "string",
    required: false,
    description: "Optional caller key, at most 512 UTF-8 bytes and no U+0000, scoped to the calling actor. A replay of the same request returns the original post and its number and writes nothing; a different request under the key returns key_conflict.",
    resolution_mode: IdResolutionMode::NotApplicable,
};

const POST_CONTENT_PARAM: ParamDef = ParamDef {
    name: "content",
    param_type: "string",
    required: true,
    description: "Post body. Must not be empty; the size limit is comm.send's.",
    resolution_mode: IdResolutionMode::NotApplicable,
};

pub(crate) static COMM_HANDLERS: [HandlerDef; 25] = [
    HandlerDef {
        name: "comm.suppression_add",
        description: "Add a suppression entry for an email address, exact domain, or recipient key. Address values are normalized with the shared email recipient normalizer; domain values are ASCII-lowercased and match that domain only.",
        visibility: Visibility::Verb,
        category: khive_types::VerbCategory::Commissive,
        params: &[
            ParamDef {
                name: "scope",
                param_type: "string",
                required: true,
                description: "Suppression direction: `outbound` or `inbound`.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "kind",
                param_type: "string",
                required: true,
                description: "Value type: `address`, `domain`, or `recipient_key`.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "value",
                param_type: "string",
                required: true,
                description: "Address, exact domain, or opaque recipient key to suppress.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "source",
                param_type: "string",
                required: true,
                description: "Entry source: `operator`, `mailto_token`, `one_click`, or `reply_stop`.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "reason",
                param_type: "string",
                required: false,
                description: "Optional free-text reason recorded with the entry.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
        ],
    },
    HandlerDef {
        name: "comm.suppression_list",
        description: "List live email suppression entries, optionally filtered by scope and kind.",
        visibility: Visibility::Verb,
        category: khive_types::VerbCategory::Assertive,
        params: &[
            ParamDef {
                name: "scope",
                param_type: "string",
                required: false,
                description: "Optional scope filter: `outbound` or `inbound`.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "kind",
                param_type: "string",
                required: false,
                description: "Optional kind filter: `address`, `domain`, or `recipient_key`.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "limit",
                param_type: "integer",
                required: false,
                description: "Page size, default 100, maximum 500.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "offset",
                param_type: "integer",
                required: false,
                description: "Number of matching entries to skip, default 0.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
        ],
    },
    HandlerDef {
        name: "comm.suppression_remove",
        description: "Remove one suppression entry. A non-empty reason is required; opt-out entries also require a later authenticated inbound message from the same address as evidence.",
        visibility: Visibility::Verb,
        category: khive_types::VerbCategory::Commissive,
        params: &[
            ParamDef {
                name: "id",
                param_type: "uuid",
                required: true,
                description: "Full UUID of the suppression entry.",
                resolution_mode: IdResolutionMode::FullUuidOnlyScopedToPrimary,
            },
            ParamDef {
                name: "reason",
                param_type: "string",
                required: true,
                description: "Non-empty reason for removing this entry; included in the audit event.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "evidence_inbound_message_id",
                param_type: "uuid",
                required: false,
                description: "Full UUID of an authenticated later inbound email from the suppressed address; required for opt-out sources.",
                resolution_mode: IdResolutionMode::FullUuidOnlyScopedToPrimary,
            },
        ],
    },
    HandlerDef {
        name: "comm.withheld_body",
        description: "Read the original RFC 5322 bytes of a delivered withheld message, base64-encoded with their size. Open to the message's recipient actor and to the configured maintainer; every other caller is refused before the original is read. Never returns a content reference, and every call is audited.",
        visibility: Visibility::Verb,
        category: khive_types::VerbCategory::Assertive,
        params: &[
            ParamDef {
                name: "id",
                param_type: "string",
                required: true,
                description: "Short 8-char prefix or full UUID of the delivered withheld message.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
        ],
    },
    HandlerDef {
        name: "comm.send",
        description: "Send a message, optionally threaded. Returns the outbound message ID; the recipient receives a different inbound ID whose properties.outbound_ref links to the outbound ID. comm.read takes the inbound ID.",
        visibility: Visibility::Verb,
        category: khive_types::VerbCategory::Commissive,
        params: &[
            ATTACHMENTS_PARAM,
            IDEMPOTENCY_KEY_PARAM,
            ParamDef {
                name: "to",
                param_type: "string",
                required: true,
                description: "Actor label to send to (e.g. \"lambda:casey\"). Both copies land in the caller's namespace; no cross-namespace write occurs.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "content",
                param_type: "string",
                required: true,
                description: "Message body. Must not be empty.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            SUBJECT_PARAM,
            ParamDef {
                name: "thread_id",
                param_type: "uuid",
                required: false,
                description: "Optional full UUID to group messages into a thread. A short prefix would require scoped resolution and is rejected because the thread root is an explicit stable reference.",
                resolution_mode: IdResolutionMode::FullUuidOnlyScopedToPrimary,
            },
            ParamDef {
                name: "tags",
                param_type: "array of string",
                required: false,
                description: "Structured provenance tags (e.g. run id, job id, traffic class), persisted verbatim to `properties[\"tags\"]` on both the outbound and inbound copies.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "self_send",
                param_type: "boolean",
                required: false,
                description: "Explicitly allow delivery when `to` matches the configured sender actor. Defaults to false: such self-addressed sends are rejected unless this is true. The anonymous `local` fallback is exempt.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
        ],
    },
    HandlerDef {
        name: "comm.delivered",
        description: "Confirm whether the caller's internal inbound sibling exists for an \
                      outbound comm.send/comm.reply UUID. This is a read-only sender-scoped \
                      dual-write confirmation, not external transport (for example SMTP) \
                      delivery status.",
        visibility: Visibility::Verb,
        category: khive_types::VerbCategory::Assertive,
        params: &[ParamDef {
            name: "id",
            param_type: "uuid",
            required: true,
            description: "Full UUID returned as full_id by comm.send or comm.reply, or surfaced \
                          as outbound_id in an ambiguous atomic-write error. A full UUID is \
                          required because it is the exact correlation key.",
            resolution_mode: IdResolutionMode::FullUuidOnlyScopedToPrimary,
        }],
    },
    HandlerDef {
        name: "comm.transport_status",
        description: "Read sender-local transport status for an outbound UUID: pending, \
                      recipient_stored, recipient_quarantined, failed or unknown. Holds \
                      remain pending; absence in the caller's namespace is unknown.",
        visibility: Visibility::Verb,
        category: khive_types::VerbCategory::Assertive,
        params: &[ParamDef {
            name: "id",
            param_type: "uuid",
            required: true,
            description: "Full outbound UUID returned as full_id by comm.send or comm.reply, \
                          or as outbound_id in an ambiguous atomic-write error. Prefixes \
                          require scoped resolution and are refused.",
            resolution_mode: IdResolutionMode::FullUuidOnlyScopedToPrimary,
        }],
    },
    HandlerDef {
        name: "comm.inbox",
        description: "Fetch and page through the caller's filtered inbound or sent messages without marking them read, optionally waiting for a new matching message. Defaults to the inbound inbox. comm.send returns the outbound message ID; the recipient row has a different inbound ID and properties.outbound_ref links back to the outbound ID. comm.read takes the inbound ID.",
        visibility: Visibility::Verb,
        category: khive_types::VerbCategory::Assertive,
        params: &[
            ParamDef {
                name: "mailbox_actor",
                param_type: "string",
                required: false,
                description: "Exact actor mailbox to read. Omit for the caller's own view. A different actor requires an explicit mailbox-read grant and supports only box=\"inbox\"; unattributed messages are excluded. Explicit \"local\" is refused.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "tags",
                param_type: "array of string",
                required: false,
                description: "All-of exact, case-sensitive matches on properties.tags, in either box before offset and limit. An empty array adds no restriction.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "kind",
                param_type: "string",
                required: false,
                description: "Exact native record kind in either box before offset and limit. Comm sends and replies both have kind=message; application tags are separate.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "thread_id",
                param_type: "uuid",
                required: false,
                description: "Full thread UUID matched against properties.thread_id in either box before offset and limit. Alternate UUID spellings are canonicalized; short prefixes are rejected.",
                resolution_mode: IdResolutionMode::UnscopedFullUuidOnly,
            },
            ParamDef {
                name: "limit",
                param_type: "integer",
                required: false,
                description: "Max messages to return. Default 20, max 200.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "box",
                param_type: "string",
                required: false,
                description: "Message box: \"inbox\" (default, actor-addressed inbound rows) | \"sent\" (outbound rows authored by the caller).",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "offset",
                param_type: "integer",
                required: false,
                description: "Zero-based offset in the fully-filtered newest-first result set. Default 0. Follow `next_offset` until it is null to enumerate every match without changing read state.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "status",
                param_type: "string",
                required: false,
                description: "Inbox-only read-status filter: \"unread\" (default) | \"read\" | \"all\". Rejected for box=\"sent\".",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "wait_ms",
                param_type: "integer",
                required: false,
                description: "Long-poll budget in milliseconds. Returns immediately when the initial query matches; otherwise waits for a new matching message, up to 30000 ms. Default 0 (no wait).",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "from_actor",
                param_type: "string",
                required: false,
                description: "Inbox-only exact match on the sender's actor label (`properties.from_actor`). Mutually exclusive with `from_prefix`.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "from_prefix",
                param_type: "string",
                required: false,
                description: "Inbox-only prefix match on the sender's actor label (e.g. `\"agent:khive:\"` selects all agents under one namespace). Mutually exclusive with `from_actor`.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "exclude_from_actor",
                param_type: "string",
                required: false,
                description: "Inbox-only exclusion of an exact sender actor label.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "to_actor",
                param_type: "string",
                required: false,
                description: "Exact recipient actor filter for box=\"sent\". Rejected for the default inbox box.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "since",
                param_type: "string",
                required: false,
                description: "Inclusive RFC 3339 lower bound on message `created_at`.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "before",
                param_type: "string",
                required: false,
                description: "Exclusive RFC 3339 upper bound on message `created_at`.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "subject_contains",
                param_type: "string",
                required: false,
                description: "Case-insensitive non-empty substring match on subject. Messages with no subject do not match.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "content_contains",
                param_type: "string",
                required: false,
                description: "Case-insensitive non-empty substring match on message content.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "fields",
                param_type: "array of string",
                required: false,
                description: "Non-empty message-field projection shared with comm.thread. `tags` returns the sender's tags, null on a message sent without them. Unknown fields are rejected. Omit for the full message view.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
        ],
    },
    HandlerDef {
        name: "comm.read",
        description: "Fetch one or up to 500 inbound messages and mark them read by default. With a single id, mark=false fetches without marking and reports the stored read state; ids with mark=false is refused even when empty. Successful results include subject, content, and routing fields by default; body=false omits those fields without changing the requested marking behavior. Mark writes are best-effort: each result carries status=success|failed|unknown (failed and unknown results add no message body; unknown means the write's execution seam terminated after the request was accepted, so it may already have applied — re-check with comm.inbox before deciding whether to re-issue; re-issuing is safe, marking read is idempotent), and bulk responses carry status=success|partial|failed|unknown.",
        visibility: Visibility::Verb,
        category: khive_types::VerbCategory::Declaration,
        params: &[
            ParamDef {
                name: "id",
                param_type: "string",
                required: false,
                description: "Short 8-char prefix or full UUID of one inbound message to fetch, marking it unless mark=false. Mutually exclusive with `ids`.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "ids",
                param_type: "array of string",
                required: false,
                description: "One to 500 inbound message ids to mark read in one operation. Mutually exclusive with `id`; mark=false is not supported, even for an empty array. All targets are validated before mutation and duplicate resolved ids are updated once.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "mark",
                param_type: "boolean",
                required: false,
                description: "Defaults to true. Set false with a single id to fetch without marking read; the stored read state, properties, updated_at, and unread membership are unchanged. Not supported with ids, even when empty.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "body",
                param_type: "boolean",
                required: false,
                description: "Defaults to true. Set false to omit expanded message fields and attachment lookup. With mark=true the read mark is still attempted; with mark=false the compact response reports the fetched state without acknowledging a mark.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
        ],
    },
    HandlerDef {
        name: "comm.mark_read",
        description: "Mark up to 500 inbound messages as read without returning message content; use comm.inbox or comm.thread to retrieve content. Best-effort responses carry status=success|partial|failed; atomic=true provides all-or-nothing mutation.",
        visibility: Visibility::Verb,
        category: khive_types::VerbCategory::Declaration,
        params: &[
            ParamDef {
                name: "ids",
                param_type: "array of string",
                required: true,
                description: "One to 500 inbound message ids. `id` is accepted as an alias for `ids` for one message. Supply only one spelling, even when the values agree. Every target is validated before mutation and duplicate resolved ids are updated once.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "atomic",
                param_type: "boolean",
                required: false,
                description: "All-or-nothing cross-message mutation. Defaults to false (best-effort per-target storage updates after complete validation).",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
        ],
    },
    HandlerDef {
        name: "comm.unread",
        description: "Bounded count-only view of the caller's unread inbound messages (same filter as inbox(status=\"unread\"), no message payloads). Exact below count_cap=1000; count_saturated=true means at least that many.",
        visibility: Visibility::Verb,
        category: khive_types::VerbCategory::Assertive,
        params: &[],
    },
    HandlerDef {
        name: "comm.reply",
        description: "Reply to a message, threading linkage.",
        visibility: Visibility::Verb,
        category: khive_types::VerbCategory::Commissive,
        params: &[
            ATTACHMENTS_PARAM,
            IDEMPOTENCY_KEY_PARAM,
            ParamDef {
                name: "id",
                param_type: "string",
                required: true,
                description: "Short 8-char prefix or full UUID of the message being replied to.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "content",
                param_type: "string",
                required: true,
                description: "Reply body. Must not be empty.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "tags",
                param_type: "array of string",
                required: false,
                description: "Structured provenance tags, persisted verbatim to `properties[\"tags\"]` on both the outbound and inbound copies of the reply.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
        ],
    },
    HandlerDef {
        name: "comm.topic_open",
        description: "Open a forum topic in the caller's namespace and write its post 1. The caller is a participant whether or not it is listed. Every other participant receives the post as an inbound message whose subject is `<slug> #1`. Returns the post's outbound id, the topic id, the participants and the actors the post was delivered to.",
        visibility: Visibility::Verb,
        category: khive_types::VerbCategory::Commissive,
        params: &[
            ParamDef {
                name: "slug",
                param_type: "string",
                required: true,
                description: "Name of the topic, unique in the namespace: ^[a-z0-9][a-z0-9-]{0,63}$, not a value that parses as a UUID, and not 8 or more hex digits alone, which comm.thread reads as a message id prefix. A used slug is refused with topic_slug_taken.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "title",
                param_type: "string",
                required: true,
                description: "1 to 200 characters, none of Unicode general category Cc, Cf, Zl or Zp.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "participants",
                param_type: "array of string",
                required: true,
                description: "Local actor labels, at most 64 distinct; a label listed twice, or the caller's own, counts once. At least one other actor is required, and a topic holds at most 64 current participants with the caller. A transport address is refused with topic_participant_not_local.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            POST_CONTENT_PARAM,
            TOPIC_TAG_PARAM,
            ATTACHMENTS_PARAM,
            TOPIC_IDEMPOTENCY_KEY_PARAM,
        ],
    },
    HandlerDef {
        name: "comm.post",
        description: "Write the next numbered post to a forum topic. The post reaches every current participant other than the caller as an inbound message whose subject is `<slug> #<number>`. Numbers are gapless from 1; a post that loses a race to another post or a membership change is retried, then refused with topic_busy. Returns the post's outbound id, the topic id, its number and the actors it was delivered to.",
        visibility: Visibility::Verb,
        category: khive_types::VerbCategory::Commissive,
        params: &[
            TOPIC_ID_PARAM,
            POST_CONTENT_PARAM,
            TOPIC_TAG_PARAM,
            ParamDef {
                name: "cites",
                param_type: "array of integer",
                required: false,
                description: "1 to 16 numbers of earlier posts in the topic, each at least 1 and lower than the new post's number.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ATTACHMENTS_PARAM,
            TOPIC_IDEMPOTENCY_KEY_PARAM,
        ],
    },
    HandlerDef {
        name: "comm.topic_members",
        description: "Change a forum topic's participants. Any participant may add; a participant may remove itself, and only the opener may remove another. The opener cannot be removed (topic_opener_stays). Adding a current participant or removing an actor that is not one writes nothing for it and lists it under `unchanged`. Returns the current participants, added, removed, unchanged and member_revision.",
        visibility: Visibility::Verb,
        category: khive_types::VerbCategory::Declaration,
        params: &[
            TOPIC_ID_PARAM,
            ParamDef {
                name: "add",
                param_type: "array of string",
                required: false,
                description: "Local actor labels to add, at most 64 distinct.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "remove",
                param_type: "array of string",
                required: false,
                description: "Actor labels to remove, at most 64 distinct.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
        ],
    },
    HandlerDef {
        name: "comm.topics",
        description: "Sweep the caller's forum topics: for each topic where the caller is a current participant, the posts by other participants numbered above the caller's `seen_number`, oldest first, with has_more. Always reports `enumerated` (topics where the caller is a participant) and `with_posts`. With ack=true, each topic's `seen_number` moves to the highest number the call returned for it; marking a post's inbound copy read also moves it. The cursor is a high-water mark: once a later post is marked read, a lower post left unread stays unread in the inbox and is no longer swept.",
        visibility: Visibility::Verb,
        category: khive_types::VerbCategory::Declaration,
        params: &[
            ParamDef {
                name: "limit",
                param_type: "integer",
                required: false,
                description: "Posts per topic, 1 to 200. Default 20. A post beyond the limit is returned by the next sweep.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "tag",
                param_type: "string",
                required: false,
                description: "Return only posts carrying this tag: decision, question or ask. Not accepted with ack=true (topic_ack_with_tag).",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "ack",
                param_type: "boolean",
                required: false,
                description: "Acknowledge what this call returns: each topic's `seen_number` moves to the highest post number returned for it, and never backwards. Default false.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
        ],
    },
    HandlerDef {
        name: "comm.thread",
        description: "Fetch all messages in a conversation thread without marking them read, ordered chronologically.",
        visibility: Visibility::Verb,
        category: khive_types::VerbCategory::Assertive,
        params: &[
            ParamDef {
                name: "mailbox_actor",
                param_type: "string",
                required: false,
                description: "Exact actor whose conversation view to read. Omit for the caller's own view. A different actor requires an explicit mailbox-read grant; rows with missing, invalid or local recipients are excluded. Explicit \"local\" is refused.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "id",
                param_type: "string",
                required: true,
                description: "Thread root: short 8-char prefix or full UUID of the originating message. A forum topic's full UUID or slug reads the topic: every post's outbound copy in number order, for a current participant only, with the topic's slug, title, participants and last_number.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "after_number",
                param_type: "integer",
                required: false,
                description: "Forum topics only: return posts numbered above this value (0 or more). A conversation thread refuses it; a topic refuses `after` and order=\"desc\".",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "limit",
                param_type: "integer",
                required: false,
                description: "Max messages to return. Default 100, max 500. Truncation applies after ordering, so order=\"desc\" + limit returns the newest `limit` messages.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "order",
                param_type: "string",
                required: false,
                description: "Ordering of returned messages: \"asc\" (default, chronological) | \"desc\" (newest first).",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "after",
                param_type: "string",
                required: false,
                description: "Cursor: a message id (short prefix or full UUID) or an RFC 3339 timestamp (any valid form, e.g. whole-second `Z` or `+00:00` offset). An id cursor ties-break on (created_at, full_id) so equal-timestamp messages are never skipped or duplicated. Only messages strictly after that point in the chosen `order` are returned; an unparseable value is a hard error.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "fields",
                param_type: "array of string",
                required: false,
                description: "Non-empty message-field projection shared with comm.inbox. `tags` returns the sender's tags, null on a message sent without them. Unknown fields are rejected. Omit for the full message view.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
        ],
    },
    HandlerDef {
        name: "comm.ingest",
        description: "Ingest an inbound message from a channel adapter. Subhandler — not callable on the MCP wire.",
        visibility: Visibility::Subhandler,
        category: khive_types::VerbCategory::Declaration,
        params: &[
            ParamDef {
                name: "namespace",
                param_type: "string",
                required: true,
                description: "Target namespace for the ingested message note.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "from",
                param_type: "string",
                required: true,
                description: "Sender address in `channel-kind:addr` form (e.g. `email:alice@example.com`).",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "to",
                param_type: "string",
                required: true,
                description: "Recipient address in `channel-kind:addr` form.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "content",
                param_type: "string",
                required: true,
                description: "Message body text.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            SUBJECT_PARAM,
            ParamDef {
                name: "thread_id",
                param_type: "uuid",
                required: false,
                description: "Optional full internal thread UUID. A short prefix would require scoped resolution and is rejected because the thread root is an explicit stable reference. The value is validated syntactically only — ingest performs no existence or namespace lookup on it. When absent, a new thread root is created.",
                resolution_mode: IdResolutionMode::UnscopedFullUuidOnly,
            },
            ParamDef {
                name: "channel_kind",
                param_type: "string",
                required: false,
                description: "Channel kind identifier (e.g. `email`).",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "channel_slug",
                param_type: "string",
                required: false,
                description: "Stable channel credential/account identity returned by `Channel::slug`. Channel pollers supply it with `channel_kind` so quarantine health can be grouped without trusting free-form metadata (khive #1383).",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "external_id",
                param_type: "string",
                required: false,
                description: "Stable transport dedup key. For email: `imap:{host}:{account}:{uidvalidity}:{uid}`. Duplicate messages are silently ignored.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "legacy_external_id",
                param_type: "string",
                required: false,
                description: "Pre-account IMAP key for a one-release read-only duplicate lookup, scoped to the supplied email channel slug. Never stored on new rows.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "sent_at",
                param_type: "string",
                required: false,
                description: "RFC 3339 timestamp of the original message.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "correlation_external_id",
                param_type: "string",
                required: false,
                description: "External correlation key used to resolve the thread (e.g. X-Khive-Thread-ID or In-Reply-To header value).",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "wire_message_id",
                param_type: "string",
                required: false,
                description: "This message's own RFC 822 Message-ID (including angle brackets), distinct from `external_id` (the transport dedup key). Persisted so a later reply can set In-Reply-To/References.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "wire_references",
                param_type: "string",
                required: false,
                description: "This message's own RFC 822 References header value, verbatim. Persisted so a later reply can extend the full ancestor chain instead of truncating it to the immediate parent.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "metadata",
                param_type: "object",
                required: false,
                description: "Optional transport-layer metadata passthrough, merged additively into the stored note's properties (never overrides an already-set field). Generic and channel-agnostic; the email channel uses it for quarantine markers (quarantined, quarantine_reason, quarantine_claimed_from — ADR-056 Amendment 2026-07-02).",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
        ],
    },
    HandlerDef {
        name: "comm.cleanup_expired_quarantine",
        description: "Remove one bounded page of expired quarantine notes for a channel credential. Internal daemon subhandler; not callable on the MCP wire.",
        visibility: Visibility::Subhandler,
        category: khive_types::VerbCategory::Declaration,
        params: &[
            ParamDef {
                name: "channel_kind",
                param_type: "string",
                required: true,
                description: "Exact channel kind owning the quarantine notes.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "channel_slug",
                param_type: "string",
                required: true,
                description: "Exact channel credential slug, or an empty string only in legacy_slugless mode.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "mode",
                param_type: "string",
                required: false,
                description: "Internal cleanup selector: channel (default) or legacy_slugless for one kind's historical blank-slug partition.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "as_of_micros",
                param_type: "integer",
                required: false,
                description: "Internal test cutoff in UTC microseconds; omitted by production pollers.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
        ],
    },
    HandlerDef {
        name: "comm.heartbeat",
        description: "Persist a per-channel-credential heartbeat row after a poll attempt. \
                       Subhandler — not callable on the MCP wire; only trusted internal Rust \
                       callers holding a `VerbRegistry` handle can dispatch this (khive #606). \
                       The row persists under the caller's dispatch-authorized namespace \
                       (`token.namespace()`, khive #917) — the same explicit `namespace=` \
                       escape / `\"local\"` default every other comm verb resolves. The local \
                       single-tenant channel poll loop always dispatches with \
                       `khive_pack_comm::CHANNEL_HEALTH_NAMESPACE` (\"local\") as its explicit \
                       `namespace`, so its heartbeat rows are unaffected and never follow \
                       `KHIVE_EMAIL_INGEST_NAMESPACE`. An authorized per-tenant writer instead \
                       dispatches via `VerbRegistry::dispatch_as` with a `VerifiedActor` (an \
                       out-of-band authenticated tenant principal) and passes its own tenant \
                       namespace in this same `namespace` field, producing heartbeat rows under \
                       that tenant's own namespace.",
        visibility: Visibility::Subhandler,
        category: khive_types::VerbCategory::Declaration,
        params: &[
            ParamDef {
                name: "namespace",
                param_type: "string",
                required: true,
                description: "Dispatch routing key (ADR-007 Rule 3 explicit escape) consumed \
                              by `VerbRegistry::dispatch` to mint the call's `NamespaceToken` \
                              — the namespace the persisted row lands under. The local \
                              single-tenant poll loop always passes \
                              `khive_pack_comm::CHANNEL_HEALTH_NAMESPACE`. An authorized \
                              per-tenant writer passes its own tenant namespace here via \
                              `VerbRegistry::dispatch_as` with a `VerifiedActor`, since this \
                              verb has no wire path for an untrusted caller to reach.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            CHANNEL_KIND_PARAM,
            ParamDef {
                name: "channel_slug",
                param_type: "string",
                required: true,
                description: "Stable per-credential identifier distinguishing accounts of the same kind (e.g. the mailbox address). Never `channel_kind` alone — two accounts of the same kind must not collapse into one row.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "poll_interval_secs",
                param_type: "integer",
                required: false,
                description: "Positive nominal poll cadence for this channel. New pollers supply it on every heartbeat; omission remains accepted for mixed-version internal writers.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "outcome",
                param_type: "string",
                required: true,
                description: "Poll outcome for this attempt: \"success\" or \"failure\".",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "error_class",
                param_type: "string",
                required: false,
                description: "Error class, required when outcome is \"failure\". Open string enum; v1 values: auth | transport | config. Callers must tolerate unknown classes.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "error_message",
                param_type: "string",
                required: false,
                description: "Human-readable error detail when outcome is \"failure\". Must carry a message class, never raw secrets or wire headers.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "at",
                param_type: "string",
                required: false,
                description: "RFC 3339 timestamp of this poll attempt. Defaults to now.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "held_messages",
                param_type: "integer",
                required: false,
                description: "Messages that held the page this poll. Success outcome only; accepted by a writer that bounds its holds.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "quarantined_after_hold",
                param_type: "integer",
                required: false,
                description: "Messages given a terminal disposition this poll because their failed polls reached the writer's bound. Success outcome only.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "originals_not_retained",
                param_type: "integer",
                required: false,
                description: "Records written this poll without their original, across every reason including the retention limit. Success outcome only; added to the row's running total.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "original_not_retained_reason",
                param_type: "string",
                required: false,
                description: "The last reason a record was written without its original this poll: retention-limit | original-unavailable | retention-count-unreadable | original-store-failed | quarantine-write-failed | secondary-backend. Required exactly when originals_not_retained is above zero, refused otherwise.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "original_retention_state",
                param_type: "string",
                required: false,
                description: "Whether the writer kept its originals this poll: retained | failing. Replaced by each success that reports it.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "notices_failed",
                param_type: "integer",
                required: false,
                description: "Notice sends that failed this poll. Success outcome only; added to the row's running total.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "notice_config_error",
                param_type: "string",
                required: false,
                description: "Short description of a notice configuration problem, at most 255 bytes with no control characters. Success outcome only; cleared by a later success that omits it.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
        ],
    },
    HandlerDef {
        name: "comm.quiet",
        description: "Defer opted-in background warm and maintenance work in this process. \
                      Requires integer ttl_secs in 1..=300. In shared mode, only the process \
                      operator may request quiet, subject to ordinary Gate policy. Renewals \
                      retain the later deadline up to a monotonic 15-minute continuous limit, \
                      followed by a 60-second interval for background work before quiet can \
                      resume. Returns quiet_until, the effective UTC deadline. comm.health \
                      reports quiet_retry_at and quiet_refusal_reason when the limit blocks \
                      renewal. This explicit, cooperative control is process-wide and \
                      non-durable. It does not interrupt in-flight work or delay foreground \
                      dispatch, finalization, shutdown, channel polling, or freshness watchers.",
        visibility: Visibility::Verb,
        category: khive_types::VerbCategory::Directive,
        params: &[ParamDef {
            name: "ttl_secs",
            param_type: "integer",
            required: true,
            description: "Quiet duration in seconds, from 1 through 300 inclusive. Renewals retain the later deadline within the continuous limit.",
            resolution_mode: IdResolutionMode::NotApplicable,
        }],
    },
    HandlerDef {
        name: "comm.health",
        // MAINTENANCE, deliberately kept out of the description: the surface and its
        // namespace resolution are specified in khive #606, #877, #917, #1383 and #1472,
        // and the namespace escape hatch is ADR-007 Rev 6 Rule 3.
        description: "Read-only per-channel health snapshot. Returns \
                       daemon-persisted heartbeat rows plus exact channel identities found on \
                       live quarantine notes. Every channel entry includes `quarantined_count`; \
                       the response also includes namespace-wide `quarantined_count` and \
                       `unattributed_quarantined_count`. Quarantine-only entries do not fabricate \
                       daemon ownership: their heartbeat facts include \
                       `consecutive_failures: null`. Returns at most 200 channels. Heartbeat rows \
                       take precedence and retain persisted order; quarantine-only identities \
                       fill remaining capacity in lexical channel-identity order, while top-level \
                       counts remain namespace-wide. Heartbeat entries include their \
                       nominal `poll_interval_secs` and a nullable advisory `stalled` schedule \
                       fact. `stalled` becomes true after three missed nominal intervals; it is \
                       null for legacy/malformed rows and known failure/backoff state. \
                       `consecutive_held_polls` counts successive polls on which at least one \
                       message held the channel's page (0 after a poll with no hold), with \
                       `held_messages` from the latest poll, `last_held_at` and \
                       `last_quarantined_after_hold_at`; all four are null when the writer does \
                       not report holds. `originals_not_retained` and `notices_failed` are \
                       running totals with `last_original_not_retained_at`, \
                       `last_original_not_retained_reason`, `original_retention_state`, \
                       `last_notice_failed_at` and `notice_config_error`; all seven are null \
                       when the writer does not report them. This is \
                       not a computed healthy bool; overall \
                       health judgment belongs to the caller. Reads from the caller's injected \
                       namespace — `token.namespace()`, the same explicit \
                       `namespace=` escape / \"local\" default every other comm verb \
                       resolves. An unscoped call defaults to \"local\", matching \
                       the namespace heartbeat rows are persisted under; a call with an \
                       explicit non-local `namespace=` sees only that namespace's rows, never \
                       \"local\"'s. The response carries a `namespace` field naming the \
                       namespace actually read, so `role: \"client\"` means no heartbeat rows \
                       exist under THAT namespace (even if quarantine-only channels exist), not \
                       necessarily that no daemon exists anywhere. `comm.heartbeat` \
                       persists under the caller's dispatch-authorized namespace, so a \
                       non-local `namespace=` scope returns that namespace's rows once an \
                       authorized per-tenant writer has run. Without a heartbeat it may still \
                       return quarantine-only channel evidence while the local poll loop is \
                       actively heartbeating under \"local\". The process-level resource object \
                       reports quiet_until, the active comm.quiet UTC deadline, or null when \
                       quiet is inactive. When the continuous limit blocks renewal, \
                       quiet_retry_at gives the next eligible UTC time and quiet_refusal_reason \
                       is continuous_quiet_limit. Both fields are null otherwise.",
        visibility: Visibility::Verb,
        category: khive_types::VerbCategory::Assertive,
        params: &[],
    },
    // MAINTENANCE, deliberately kept out of the description: the explicit-actor
    // requirement is khive #93 and the cursor_reset signal is khive #2400.
    HandlerDef {
        name: "comm.probe",
        description: "Read-only poll for new inbound message metadata and stale unread count. \
                      Probing your own mailbox needs no read grant; any other mailbox requires \
                      the same mailbox read grant as comm.inbox(mailbox_actor=...). \
                      Selects the earliest 100 unseen messages by commit sequence, then displays \
                      that page by created_at ascending. cursor_us advances only through rows \
                      actually returned and never below the honored caller cursor; an empty page \
                      does not advance it. Round-trip the cursor to drain larger bursts. The page \
                      and count share one SQL statement's snapshot, scoped to live inbound messages \
                      with the exact actor and namespace. stale_unread_count is capped at 1000: \
                      smaller values are exact, and 1000 means at least 1000. It counts unread rows \
                      strictly older than the cutoff independently of the arrival cursor. Only \
                      JSON boolean true in properties.read marks a message read. \
                      Unlike comm.inbox, the actor is not inferred from the caller — pass it \
                      explicitly via the required `actor` param. A `since_us` the \
                      store cannot have issued is discarded and the page comes from the \
                      baseline; the response then carries `cursor_reset: true`.",
        visibility: Visibility::Verb,
        category: khive_types::VerbCategory::Assertive,
        params: &[
            ParamDef {
                name: "actor",
                param_type: "string",
                required: true,
                description: "Actor label whose inbound queue is probed, e.g. \"lambda:casey\".",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "since_us",
                param_type: "integer",
                required: false,
                description: "Opaque cursor round-tripped from a previous comm.probe response's cursor_us; only messages committed after it are returned. Omit for a baseline-first probe. Not a computable timestamp: a microsecond clock reading exceeds any cursor this store has issued, so it is discarded and the response carries cursor_reset: true.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "stale_minutes",
                param_type: "integer",
                required: false,
                description: "Unread age threshold in minutes. Default 20.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
        ],
    },
    HandlerDef {
        name: "comm.cursor_get",
        description: "Read the persisted channel poll checkpoint for (channel_kind, channel_slug), \
                       or null if none exists. Subhandler — not callable on the MCP wire; only the \
                       daemon's channel poll loop (khive #449) calls this.",
        visibility: Visibility::Subhandler,
        category: khive_types::VerbCategory::Assertive,
        params: &[
            CHANNEL_KIND_PARAM,
            CHANNEL_SLUG_PARAM,
        ],
    },
    HandlerDef {
        name: "comm.cursor_commit",
        description: "Persist a channel poll checkpoint for (channel_kind, channel_slug), replacing \
                       any prior row for that identity. Subhandler — not callable on the MCP wire; \
                       only the daemon's channel poll loop calls this, and only after every envelope \
                       in the page has been durably accepted by comm.ingest (khive #449).",
        visibility: Visibility::Subhandler,
        category: khive_types::VerbCategory::Declaration,
        params: &[
            CHANNEL_KIND_PARAM,
            CHANNEL_SLUG_PARAM,
            ParamDef {
                name: "source",
                param_type: "string",
                required: true,
                description: "Stable, non-secret identity of the remote source/configuration (e.g. \
                               `imap+tls:{host}:{port}:{mailbox}:INBOX`). A mismatch against the \
                               stored row's source is how the caller detects a configuration change.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "generation",
                param_type: "integer",
                required: true,
                description: "Remote identity epoch (e.g. IMAP UIDVALIDITY). Must be a positive integer.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "high_water",
                param_type: "integer",
                required: false,
                description: "Greatest durably handled remote sequence value (e.g. IMAP UID). Omit \
                               or null to reset progress within the generation (e.g. right after a \
                               UIDVALIDITY change with no messages selected yet).",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
        ],
    },
];
