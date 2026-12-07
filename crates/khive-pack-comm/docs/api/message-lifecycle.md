# Message lifecycle

Technical reference for the `comm` pack's message write, threading, and read path —
`comm.send` / `comm.delivered` / `comm.inbox` / `comm.read` / `comm.mark_read` / `comm.reply` /
`comm.thread` / `comm.ingest` —
spanning `message.rs`, `handlers.rs`, `handlers/inbox.rs`, `handlers/ingest.rs`,
`handlers/read_marking.rs`, `handlers/reply.rs`, `params.rs`, and the inbox/thread indexes in
`vocab.rs`.

## File attachments on local messages

`comm.send` and `comm.reply` accept optional `attachments: [content_ref, ...]`.
The list contains at most eight distinct, strict lowercase BLAKE3 references.
Every object must already exist in the runtime's installed BlobStore, and
their combined stat sizes must not exceed 64 MiB. A missing object refuses
with a bad-argument refusal naming its reference. Invalid, duplicate, oversized and
missing lists write no message notes or attachment rows.

File attachments require a local recipient and the canonical main comm
backend. Attached sends or replies to `email:`, `telegram:` or `khive1:`
addresses refuse the entire operation. Attachment-free routing is unchanged.
A comm runtime on a secondary backend refuses attached writes before any
note preparation or writer request; it does not split note and attachment
ownership across databases.

Each outbound and inbound note owns a Note-substrate row for every reference.
Roles are `message-attachment:0` through `message-attachment:7`, preserving the
caller order and staying distinct from `quarantine-original`. The complete
note/index plans and attachment statements run in the same AtomicUnit writer
transaction. On keyed writes these statements precede the final outbound key
claim, so a competing claim rolls back the attempted notes and attachments.
An exact replay returns the original pair only when both copies still have
the complete expected attachment metadata; an incomplete pair refuses with
`key_conflict` and is not repaired by the replay.

Blob stat is a metadata pre-check, not a lease. The BlobStore does not share
the comm SQL transaction, including when a blob pack is routed separately.
An object removed after the pre-check can become unavailable before the
message commits or is later exported. This API does not add blob deletion or
reclaim on message deletion.

`comm.inbox` and `comm.thread` return `attachments: [{content_ref, size,
media_type}]` on each message, using `[]` when none exist; `attachments` is
also an accepted projection field. Only the exact indexed roles above populate
that array, sorted by index. Other roles and malformed suffixes are not file
entries.
`comm.read` returns the same metadata when `body=true` (the default), while
`body=false` preserves the acknowledgement-only response. No comm response
contains file bytes. Media type is nullable because references carry no MIME
catalog metadata; size is the stored per-message stat observation.

An unreadable attachment row leaves its message and readable attachments
available. Inbox, thread and body-bearing read responses add
`attachments_error: {count, reason: "unreadable_attachment"}` to that message.
The marker is also an accepted projection field. The count includes
unreadable rows preserved by migration 047 in
`attachment_quarantine`; a clean message omits the marker. The migration
preserves every column of an invalid-role row and its blob reference while
tightening the attachment role CHECK to reject empty roles and C0, DEL and
C1 control characters. Quarantined references remain blob owners in the GC
liveness predicate,
including after deletion of their original record; this preserves the bytes
until the quarantined metadata can be repaired. GC admission still requires
the exact completed V21 epoch: migrated V47 stores remain refused until
later epoch ownership has been reviewed.

The count is owner-wide, before the positional display-role filter: an
unreadable row with a non-message role such as `quarantine-original` can
contribute even though that role is not displayed. Readable non-message
rows contribute neither displayed files nor errors. This counts metadata
rows, not missing object bytes; explicitly projecting an absent marker
returns null.

A failure of the attachment lookup itself still returns an error. Bulk
`comm.read(body=true)` reads every target's fields before marking the first
target, so that error does not change any target's read flag. Mark failures
remain per-item statuses. `body=false` does not read attachment metadata.

Use [blob.import and blob.export](../../../khive-pack-blob/docs/api/file-transfers.md)
to move files between server directories and the blob store without returning
bytes through those tools. `blob.get` keeps its existing small-object base64
behavior.

## Message id resolution

Handlers resolve a caller-supplied message id through the shared runtime
helper `KhiveRuntime::resolve_uuid_or_prefix_for_verb`, which accepts a 36-char
hyphenated UUID or an 8+ hex-char short prefix and labels its errors with the
calling verb. The prefix lookup is namespace-scoped.

## `message.rs::attach_outbound_id_to_ambiguous_write`

Preserves ordinary `create_notes_atomic` failures unchanged. A
`WriterTaskTerminated { request_state: SideEffectsUnknown }` error is different:
the request was accepted, but the caller cannot establish whether the complete
pair committed. The helper turns that case into a structured
`RuntimeError::Khive(KhiveError)` (`kind=Conflict`) carrying the pre-generated
full `outbound_id` as `details.outbound_id`, so an automated caller can read
the correlation id back out of the MCP error object instead of parsing prose,
and use it for an exact `comm.delivered` lookup before retry.

An actor-addressed `comm.send` without attachments or node routing submits
its message pair as its first and only domain writer request. Typed writer
evidence that the request never started or its transaction rolled back carries
`domain_disposition=not_committed`. The existing error classification determines
whether retry is allowed. Queue-capacity and writer-begin refusals retain their
timeout and retry delay without an `outbound_id` or a `comm.delivered` probe.

Attached `comm.send` and node routing do not gain that whole-operation proof.
Attachment preparation validates existing object metadata; it does not import
files. These excluded paths retain `domain_disposition=unknown` and suppress
automatic retry on message-pair admission refusal. Node sealing may already have
persisted data. `comm.reply` and other callers retain their existing behavior.
Uncertain commit outcomes still require the outbound confirmation above.
In a chain or parallel batch, retry only the failed per-op entry when its own
response permits it; successful siblings may already have committed.

## `message.rs::dual_write_message`

Writes an outbound copy (caller namespace) and an inbound copy (recipient
namespace) through `create_notes_atomic`. Both notes, their FTS documents, and
all registered-model vector rows commit in one writer transaction. Ordinary
prepare/plan failures leave neither copy; an ambiguous writer-reply failure can
mean either the complete pair committed or neither did, never a durable
half-pair. The recipient-namespace behavior applies to this generic
cross-namespace path; the public actor-addressed `comm.send` keeps both copies
in the caller namespace (see below).

`subject`, `thread_id` are optional. `sent_at` is the RFC3339 timestamp for
both copies. `from_actor` and `to_actor` are optional actor labels (ADR-057)
stored in properties. Both copies follow the versioned
[`message-properties` v1 contract](message-properties.md); optional
`sent_by_process` provenance is copied unchanged to both copies.

Cross-namespace thread root invariant: when a root message is sent (i.e.,
`thread_id` is `None`), both the outbound and inbound copies must share the
same canonical `thread_id` — the sender's outbound UUID. This ensures that
`comm.thread(id=outbound_id)` can find replies written in any namespace,
because all replies carry the same canonical thread_id regardless of which
copy they were replying to.

The runtime pre-generates that outbound UUID before either note is written, so
the canonical `thread_id` and `comm_schema_version = 1` are already known when
both notes are constructed. `dual_write_message` commits both fully-formed v1
notes through `khive_runtime::create_notes_atomic_with_report` in one atomic writer
transaction — a failure on either note rolls back the whole unit, so no
partial or unversioned row can ever be observed.

When `thread_id` is already supplied, the handler first parses it and serializes
the UUID in full-hyphenated form, then forwards that canonical value unchanged
to both copies.

A supplied `thread_id` must also resolve to an existing thread (issue #1673):
at least one live `message` note in the caller's namespace must carry that
`thread_id`, checked against the same spelling set `comm.thread` probes. Shape
validation alone would accept any UUID-shaped value, and a send onto a root no
note carries would succeed silently while no reader could ever reconstruct the
thread — the failure would degrade the shared artifact (a reply missing from
its conversation) rather than the caller's state. An unresolvable `thread_id`
is therefore rejected with an invalid-input error naming the id, and no
message row is persisted. Omit `thread_id` to start a new thread.

`in_reply_to_message_id` is the parent's wire Message-ID (angle-bracketed),
when this write is a reply to a message with a known one (issue #403). It is
stored verbatim on both copies as `in_reply_to_message_id`; the outbox
delivery loop reads it back to set the RFC 822 `In-Reply-To` header for native
MUA conversation grouping. `None` when there is no known parent Message-ID (a
plain send, or a reply whose parent has none).

`references_chain` is the full RFC 5322 `References` value for this reply: the
parent's existing chain (if any) followed by the parent's Message-ID, space-
separated angle-bracketed ids (issue #403 finding: References must preserve
ancestry, not truncate to the immediate parent). Stored verbatim on both
copies as `references_chain`; the outbox delivery loop reads it back to set
the `References` header, and a further reply reads it back (direction-aware,
via `parent_references_chain`) to extend the chain again. `None` when there is
no known parent Message-ID (mirrors `in_reply_to_message_id`).

## `handlers.rs::handle_send`

### Caller-keyed pairs

`idempotency_key` selects `dual_write_message_with_identity`'s keyed path.
`MessageIdentity` validates the logical key with `validate_memory_key` and
encodes `[write_namespace, sending_actor, client_key]` as compact JSON after
`comm-v1:`. The outbound copy alone holds this physical `notes.key`; both
copies carry the logical key in properties, with reciprocal pair UUIDs.

Email-addressed sends and replies consult the serving runtime's immutable
recipient policy before a fresh pair is prepared. A configured denial returns
a typed permission refusal without a pair, key claim, attachment owner,
message index publication or inbox wake. Configured entries and requested
recipients share the existing maintainer-address normalization; stored recipient
spelling and exact keyed payload identity stay unchanged. Refusals name the
normalized denied recipient, or the requested spelling when it does not parse,
without exposing the configured set. An absent
policy permits queuing without promising delivery; delivery itself requires a
configured policy. Other validation and authorization still apply.

For a keyed email request, the existing indexed live-holder lookup precedes
fresh admission. A request naming attachments for an email address is refused
before that lookup, since outbound channel addresses take none. An intact exact
replay returns its receipt even after policy revocation, preserving delivery
state and producing no new write or wake.
A denied request with no holder linearizes at its final no-holder observation:
a competing holder committed afterward can be retrieved by a later retry.
Allowed creators retain the atomic claim and winner reconciliation below.

`khive_runtime::keyed_message::create_keyed_message_pair` uses the existing
atomic-note preparation, preserving validation, secret checks, FTS and vector
writes. It appends the outbound key claim as the final statement guarded by
exactly one affected row. Losing the unique constraint rolls back both notes
and their indexes before resolving the committed holder. A missing holder
returns `key_holder_unresolved`, mapped to unknown domain disposition.

Replay compares the versioned normalized request and re-reads both notes in
one batch. It requires the live reciprocal pair, expected actors, namespace,
content, subject, tags, logical key and canonical thread. Ordinary read and
delivery metadata may change. A mismatch or incomplete pair is `key_conflict`
with the holder's `existing_id` and no domain write. Matching replay returns
the original pair receipt and skips inbox signaling and reply parent mutation.
No internal retry repairs a broken pair; deleting the outbound releases the
live claim. Unkeyed writes still use `create_notes_atomic_with_report`.

### Actor-addressed creation

Creates a message note in the caller's namespace (outbound) AND delivers an
inbound copy addressed to the actor label supplied in `to` (ADR-057).

Both copies land in the caller's namespace; no cross-namespace write occurs.
`from_actor` is set to `token.actor().id`; the caller namespace is carried separately as the routing `from`/`to` values passed to `dual_write_message`. `to_actor` is set to the
`to` argument. `comm.inbox` scopes every caller, including the anonymous
`"local"` fallback, with `to_actor = caller OR to_actor IS NULL`. Anonymous
callers therefore share messages addressed to `"local"` and can still read
legacy rows without `to_actor`, but cannot read messages explicitly addressed
to another actor.

The routing `from` and `to` passed to `dual_write_message` are both set to the
caller's namespace string so that `from == recipient_ns_str` is always true:
this naturally bypasses the cross-namespace allowlist gate in
`dual_write_message` (ADR-057 §"Interaction with ADR-040"). The actor labels
are propagated via the `from_actor`/`to_actor` arguments and stored in message
properties.

Message properties follow the versioned
[`message-properties` v1 contract](message-properties.md). When the request
origin set `KHIVE_PROCESS_REF`, its exact Unicode value is copied to
`sent_by_process` on both delivery copies as attribution-only metadata.

The response includes the canonical full `thread_id` persisted on both copies.
For a root send it is the outbound message's full UUID; for a continuation it
is the canonicalized caller-supplied root. Because `comm.send(thread_id=...)`
requires a full UUID, Agent presentation preserves this field so it can be
submitted to a later send unchanged.

### Self-send collapse guard (#820)

A resolved target that equals the sender's own actor identity is, outside the
anonymous single-tenant fallback ("local"), almost always a mis-resolution
rather than intent — most commonly a sub-agent session spawned in the same
project scope trying to reach a distinct parent orchestrator actor. Both
processes resolve `[actor] id` from the same worktree-scoped `.khive/config.toml`
(ADR-096 Fork 2's project-local `[actor]` injection tier is per-project, not
per-session), so the sub-agent's `from_actor` and the parent label it names
collapse onto the identical string with no error, no warning, and no distinct
inbox: the message silently "delivers" to the sender's own attributed identity
instead of a genuinely different principal. Rejected by default; a caller that
truly means to message its own inbox (e.g. a personal reminder) must say so
explicitly via `self_send=true` (`SendParams::self_send`, khive #820), turning
the collapse loud instead of silent. `to_actor == "local"` is exempted: that
is the anonymous single-tenant party-line default (both sender and recipient
unattributed), not a collapsed distinct-principal address.

### Unattributed-caller warning (#200)

Addressed sends from an unattributed caller stamp `from_actor="local"`, which
causes reply-threading collapse when multiple unconfigured actors interact.
Known limitation pending issue #75 (actor identity per request). A visible
warning is surfaced so operators can diagnose mis-attribution; the send
proceeds rather than hard-erroring, to preserve backward compatibility with
sessions that set `default_namespace` but not `actor_id`. Uses the shared
actor-identity policy (#567) so this warning fires under exactly the same
"unattributed" definition the gate and token minter use.

## `handlers/parameter_aliases.rs::handle_delivered`

Requires the full outbound UUID. It performs one indexed count of live inbound
`message` notes in the caller's namespace whose `properties.from_actor` is the
caller and whose `properties.outbound_ref` exactly matches that UUID. It
deliberately does not fetch or resolve the outbound row first, because an
undelivered or legacy/injected half-pair may have no outbound row available to
resolve. The response carries
`status` (`delivered` or `undelivered`), a matching boolean, and
`inbound_count`; message content is irrelevant. This is internal paired-copy
confirmation only, not external channel delivery status. If the caller loses
the complete MCP response rather than receiving the structured ambiguous
error, it also loses the server-generated outbound UUID; that case requires a
future caller-supplied idempotency/correlation contract and is out of scope.
Agent presentation keeps this response's `id` canonical, so the returned exact
correlation key can be submitted to `comm.delivered` again unchanged.

## Delegated read selection

Only `comm.inbox` and `comm.thread` accept optional `mailbox_actor`. Omission
selects the real caller; an explicit non-local self selector preserves own-view
compatibility. Another actor requires an exact reader/owner pair from the
serving host's immutable mailbox policy, composed with its existing gate. Missing
pairs return `PermissionDenied` reason `mailbox_read_not_granted` before any
count, empty page or thread-root lookup. Direct pack calls and unconfigured
`AllowAllGate` runtimes also deny cross-actor selection. Policy failures propagate.
The token and all gate/audit attribution retain the real caller.

Delegated inboxes use strict recipient equality, and unread counts omit the
legacy missing/null-recipient partition, including `limit=0`. The same selection
applies to every long-poll query. Delegated thread rows must have a valid non-local
recipient and name the owner as sender or recipient; this filter runs before
logical-message deduplication and read-state folding. Explicit `local` selection
and delegated `box="sent"` refuse. Own views retain the legacy rules below.

Both views leave owner read flags unchanged. Read-mark and reply handlers continue
to check the real caller and accept no mailbox selector. Namespace selection,
visibility and raw actor request fields do not create a grant. This is the
trusted-local, restart-bound exception in
[ADR-143 Amendment 1](../../../../docs/adr/ADR-143-store-held-caller-grants.md#amendment-1-2026-09-21-trusted-local-mailbox-views),
not an authenticated or live-revocable grant. Saving a file alone changes no active
policy; replace the server epoch and drain/stop the old process, cancelling pending
long polls, before acknowledging revocation.

## `handlers.rs::handle_inbox`

Lists inbound messages for the caller's actor label by default (ADR-057).
`box="sent"` selects outbound rows authored by that caller instead; no separate
storage format or verb is involved. An attributed caller's sent view requires
an exact `from_actor` match. The anonymous `local` single-actor fallback also
admits legacy outbound rows without `from_actor`. `to_actor` is an optional
exact recipient filter for the sent box. Read `status` and sender filters are
inbox-only and are rejected with `box="sent"`, while `to_actor` is rejected for
the default inbox, so a misplaced filter cannot silently return the wrong box.
The existing envelope fields remain stable. For the default inbox,
`unread_count` is the selected mailbox's unread count — independent of the
page window and of `status` and sender filters — and is exact below
`unread_count_cap` (1,000). `unread_count_saturated=false` means the number is
exact, including when it equals the cap; `true` means the value is the lower
bound "at least 1,000". In an own view, the addressed and legacy-recipient
partitions are counted through cap-limited subqueries in one storage snapshot, served by
`idx_notes_unread_probe_recipient_direction` (recipient AND direction are both
index key columns), so the work is bounded by the cap and the caller's own
unread inbound population — never by the recipient's own outbound send
history, which every `comm.send` durably extends but which the direction key
excludes from the scan. The sent box reports zero and
`unread_count_saturated=false` because outbound rows have no recipient read
state. Delegated counts use one exact string-recipient partition and exclude
legacy rows.

In an own-mailbox view, the caller is filtered by `to_actor = caller OR to_actor IS NULL`, expressed
as one `FilterOp::EqOrLegacyIndexed` predicate over the recipient-scoped
`ifnull(json_extract(properties, '$.to_actor'), '')` expression rather than
the two-branch `OR` form — see `FilterOp::EqOrLegacyIndexed` in
`crates/khive-storage/src/note.rs` for why a present-but-empty `to_actor`
value still excludes the row rather than matching through the legacy branch.
A configured actor therefore sees messages addressed to that actor plus
legacy rows without `to_actor`. The anonymous `"local"` fallback sees messages
addressed to `"local"` plus the same legacy rows; it does not bypass the filter
or expose messages explicitly addressed to another actor.

`from_actor`/`from_prefix` (#493) sender filters are mutually exclusive.
Direction + read-status + `to_actor` filters are pushed into SQL. For
`status="unread"`, `EqOrLegacyIndexed`'s `ifnull(...)` expression matches
`idx_notes_unread_probe_recipient_direction`'s key, so the listing seeks that
recipient-scoped partial index the same way the unread count does: work scales
with the caller's own unread inbound set, never with other actors' backlog or
the caller's own outbound send history. For `status="read"`/`"all"`, migration
V33 adds `idx_notes_message_recipient_direction`, with the same `ifnull(...)`
recipient and direction keys over all live notes (#2377, #2517). These listings
seek the caller and legacy-recipient partitions instead of scanning every
actor's inbox. The read-status predicate remains residual, so the cost of a read
listing can still depend on the caller's own unread backlog. The migration
recreates the unread partial index after the full index to preserve unread plan
selection before `ANALYZE`; normal store access does not rebuild either index.
The read filter uses `json_type` to match
the old `as_bool().unwrap_or(false)` semantics — only JSON boolean `true`
counts as read, missing/false/string/integer all count as unread. Exact
`from_actor` and inclusive `since` (`created_at >=`) also stay in SQL.
`from_prefix`, `exclude_from_actor`, exclusive `before`, and case-insensitive
`subject_contains`/`content_contains` have no corresponding `FilterOp`, so they
are applied over an unbounded paged scan in Rust.

`offset` is logical rather than a raw database offset: it skips rows only after
every SQL and Rust filter has matched. The handler collects one extra logical
match to return `has_more` and `next_offset`; following `next_offset` with the
same filters enumerates a backlog larger than the 200-message page cap without
marking anything read. The total order is `(created_at DESC, id ASC)`. `since`
is inclusive and `before` is exclusive, both RFC 3339 and both evaluated against
the top-level note `created_at` exposed in the response, not optional transport
metadata in `properties.sent_at`. Empty substring filters are rejected, and a
missing/non-string subject does not match `subject_contains`.

Each underlying filtered-note window is count-free: storage runs the limited
row query only and declines an exact page total. One lookahead row supplies
`has_more`, so a small inbox page no longer performs a full matching-set
`COUNT(*)` before reading its rows.

`fields` is the same strict, non-empty projection used by `comm.thread`.
Omitting it preserves the full message object. The accepted top-level names are
`id`, `short_id`, `full_id`, `kind`, `from`, `to`, `subject`, `read`,
`direction`, `preview`, `content`, `namespace`, `properties`, `created_at`, and
`updated_at`. Stable property aliases `comm_schema_version`, `from_actor`,
`to_actor`, `thread_id`, `sent_at`, `outbound_ref`, and `sent_by_process` are
also available without returning the full `properties` map; an absent optional
property projects as null, except `from_actor`/`to_actor`, which fall back to
the full view's `from`/`to` values, and `short_id`/`full_id`, which fall back
to the projected `id` value so the identifier aliases stay consistent with the
row's UUID. Unknown names and an empty list are hard errors. Duplicate names
are allowed and collapse to one key.
Authorization, filtering, unread counting, pagination lookahead, and thread
deduplication all operate on the complete internal view before projection.

`wait_ms` (#1499) adds bounded long-polling without changing the response
shape. Omission or `0` returns the first query immediately; values from 1
through 30,000 wait only when that query is empty. `limit=0` remains a
count-only immediate return and never waits. The deadline is established before
the initial storage query, so query time reduces the remaining signal-wait
budget. The timeout-edge final query and response serialization can add ordinary
request-processing time after that deadline.

One process-local `InboxSignal` belongs to each `CommPack` instance. It combines
`tokio::sync::Notify` with a monotonically increasing generation. The handler
captures the generation before every query, preventing a commit between the
empty query and waiter registration from becoming a lost wakeup. A wake always
re-runs the complete namespace, actor, status, and sender-filtered query; an
unrelated message therefore causes only a re-query and the caller keeps waiting
within the original deadline. A final query at deadline expiry observes any commit
visible before that query takes its storage snapshot; a commit that lands after
the snapshot is left to the caller's next request.

`comm.send` and `comm.reply` publish after their dual-write has committed.
`comm.ingest` publishes only after the trusted conditional insert commits a new
note, including a commit whose indexing then failed; the deduplicated path does
not publish. The signal carries no message or
identity data and is not a delivery or authorization boundary. It is intentionally
not cross-process pubsub: direct writes through another registry/process become
visible on the timeout-edge final query or a subsequent call, while normal daemon
dispatches share the same pack instance and wake immediately.

## `handlers.rs::handle_read`

`mark` defaults to true. The descriptions below of marking and its acknowledgements
apply to omission or `mark=true`. The single-ID opt-out
`comm.read(id=..., mark=false)` uses the same target validation and returns the
fetched message without changing its properties, `updated_at`, or unread inbox
membership. `mark=false` with `ids` is refused, including an empty array, and
non-boolean `mark` values are invalid parameters. A successful fetch returns the
existing short `id`, canonical `full_id`, `status: "success"`, the fetched
`properties`, and its actual `read` state: only stored JSON boolean true means
read. Missing or non-boolean read values report false without rewriting properties.
With the default `body=true`, the usual message and attachment metadata is added.
With `body=false`, only that compact fetched-state response is returned, without
expanded message fields or an attachment lookup. Neither response acknowledges a
mark. The response describes the fetched snapshot; concurrent changes are not
prevented. The verb remains a declaration/write operation with normal dispatch
auditing, so this does not promise zero database writes.

Fetches a message and marks it as read. Rejects `read()` on outbound messages — "read" is a
recipient action; marking an outbound (sent) message as read corrupts the
read/unread invariant and has no semantic meaning to the sender.

Exactly one of `id` or `ids` is required. `body` defaults to true. On a successful
mark, the single-ID result or each successful bulk result adds the validated
message's `subject`, `content`, `from`, `to`, `direction`, and `created_at` to the
existing acknowledgement fields. `body=false` preserves the earlier response
shape while still attempting the mark. A failed or indeterminate mark adds none
of these message fields; validation failures return errors and no body.

The bulk form accepts 1-500 IDs, resolves duplicates to one
update, validates every target before the first mutation, and returns ordered
per-target `results` with `requested_count`, `unique_count`, `marked_count`,
`unknown_count`, and `failed_count`. Each result carries
`status=success|failed|unknown`; the bulk response carries
`status=success|partial|failed|unknown` from its aggregate counts.
Validation includes the same namespace, message-kind, direction, addressee, and
legacy-message rules as the single-ID form. Updates are not a cross-message
transaction: a validation failure rejects the call before any update, while an
item-level storage failure returns `read=false` (or `read=null` for an
indeterminate outcome — see below) plus `mark_error` without rolling back an
earlier successful item.

Patches only the `read` key via `NoteStore::try_patch_note_property`, a
storage-side `json_set`, not a caller-side merge-then-overwrite of the whole
`properties` column: the write re-evaluates namespace, message kind, direction,
and addressee against the row's _current_ state in the same `UPDATE`, so a
property written by another caller between validation and this call (the bulk
form's window can span up to 500 targets) survives untouched, and an
eligibility change in that window degrades the mark instead of silently
landing on stale data. This also patches in place via a real `UPDATE`, never
`upsert_note`'s `INSERT OR REPLACE` (the latter silently deletes and
re-inserts the row on a primary-key conflict — #780). The `comm.probe` cursor
is keyed on `notes_seq.seq`, which is fixed at first insert and survives such
churn, so avoiding `upsert_note` here is defensive rather than load-bearing; a
metadata patch should never rewrite the row regardless.

`handle_reply`'s fold-in mark (see below) covers the single-original case and
uses the simpler `NoteStore::set_note_property` — an unconditional atomic
patch with no eligibility recheck — since a reply has only one target and no
validate-then-mark window to race.

The mark-read patch is best-effort: under multi-client burst traffic the
sqlite writer pool can time out (`checkout_timeout`, 5s default). A failed or
no-op write is reported in the result rather than failing the whole call; the
body is exposed only when the patch succeeds. This follows the same
high-level best-effort principle as `handle_reply`'s fold-in mark, which has
been best-effort since its introduction. Four outcomes:

- `Ok(true)` — the row was live and updated: `status: "success"`, `read: true`,
  `properties` is the patched value (including the new `read: true`).
- `Ok(false)` — no live row currently matches (soft-deleted mid-flight, or an
  eligibility property — namespace, kind, direction, addressee — changed
  since this handler's prior validation): `status: "failed"`, `read: false`,
  `mark_error: "no live row updated"`, `properties` is the note's ORIGINAL
  stored value (a stored SQL-NULL properties column round-trips as JSON `null`, never `{}`)
  — the response never claims a write that did not land.
- `Err(e)` where `e` is `StorageError::WriterTaskTerminated { request_state:
  SideEffectsUnknown }` — the write was accepted before its execution seam
  terminated, so the patch may already be committed: `status: "unknown"`,
  `read: null` (neither `true` nor `false` — a definite outcome is not yet
  known), `mark_error` is the error's `Display` string, `properties` is the
  original stored value. Re-check the message's current state through
  `comm.inbox` before deciding whether to re-issue the mark; re-issuing is
  safe because marking a message read is idempotent (the underlying
  `json_set` on `$.read` always resolves to the same `true`, regardless of
  the row's current value).
- `Err(e)` for any other error (writer timeout, pool exhaustion, a proven
  transaction rollback, etc.): logged via `tracing::warn!` with the full
  error detail, then `read: false`, `status: "failed"`, `mark_error` is the
  error's `Display` string, `properties` is the original stored value (again
  `null` if that is what was stored). This is a definite failure, distinct
  from the indeterminate case above — classification matches on the error's
  real type, never its display text.

`id`/`full_id` are returned in all four arms. There is no retry loop; a caller polling unread counts simply
sees the message still unread (or in an indeterminate state) and can
re-issue `comm.read` (self-healing).

Storage failures also carry `mark_error_details`, projected by the shared runtime
error serializer. The legacy `mark_error` string and `status`/`read` values remain
unchanged. The details retain the typed `code` and `stage` when available, plus
`sqlite_write_stage`, `sqlite_primary_code` and `sqlite_extended_code` for native
SQLite failures. A direct mark blocked by a SQLite writer lock reports
`code=stage=sqlite_statement_failure`; it is distinct from a pooled-writer checkout
timeout or queued writer admission failure. Errors without native SQLite evidence
do not invent native codes.

`mark_error_details.domain_disposition` reflects the mark failure's known outcome.
Failed marks use `not_committed`; an unknown request or native settlement retains
`unknown`, even if the compatibility `status` field cannot express that additional
uncertainty. Terminal writer evidence keeps its code precedence over an attached
native stage. Successful marks and the `Ok(false)` no-row result have no
`mark_error_details`. The same per-message shape applies to bulk `comm.read` and
best-effort `comm.mark_read`; their aggregate statuses and body-exposure rules are
unchanged.

Every validation error that runs before the patch (not found, wrong kind,
outbound, wrong addressee) is unaffected and stays a hard error.

At the enclosing MCP request boundary, `comm.read` and `comm.mark_read` remain
mutations even though their names are acknowledgement-shaped. Parallel batch
entries are independent, so a read mark may commit when a sibling `comm.send`
or `comm.reply` fails; result-array order is not execution or commit order. A
caller that requires delivery before acknowledgement must use an abort-on-failure
chain. The single-message reply path already provides the common safe ordering:
`comm.reply` commits the delivery pair first and only then attempts its
best-effort fold-in read mark.

## `handlers/parameter_aliases.rs::handle_mark_read`

`comm.mark_read` is the canonical named bulk mutation; it remains acknowledgement-only.
Message bodies can be retrieved through `comm.read`, `comm.inbox`, or `comm.thread`.
It requires `ids` (1-500) and accepts optional `atomic` (default
false). A single message id may be passed as `id`, an alias of `ids` that the handler
wraps into a one-element `ids` list; a call supplying both `id` and `ids` is refused even
when the values agree. Resolution, namespace/message-kind checks, inbound-direction enforcement, addressee
authorization, legacy-row compatibility, deduplication, response ordering, and aggregate counts
are shared with `handle_read` rather than reimplemented.

Complete UUID inputs are read in contiguous windows of at most 128 occurrences. A prefix or
other spelling is resolved serially at its original position; lookahead stops before it. Each
occurrence passes the ordinary namespace, message-kind, direction and recipient checks before
successful UUIDs are deduplicated. A healthy window observes each distinct row once, so duplicates
within that window share the same stored version. There is no cache across windows. This is a
bounded live observation, not a request snapshot. If a window read fails, its results are discarded
and those occurrences are point-read in their original order, preserving the first refusal and
its text. Only live rows are read by both paths.

The default path calls the same best-effort target loop documented above. `atomic=true` instead
passes the unique target UUIDs and the same live eligibility `NoteFilter` to
`NoteStore::patch_note_property_atomic`. The SQLite implementation executes every guarded
`json_set(..., '$.read', true)` inside one writer transaction. Every statement must affect exactly
one row; a missing, soft-deleted, non-object, or newly ineligible target aborts the transaction, so
an earlier mark cannot survive a later failure. On commit, the handler returns the ordinary bulk
summary with `read=true` for every unique target. Both the writer-task and legacy pool-mutex
executors verify that finalization restored autocommit mode. An unverified rollback, an indeterminate
commit, or any other poisoned-connection state returns `side_effects_unknown`. Any transaction-body
panic also retires its writer (reporting `transaction_rolled_back` only when rollback was verified),
rather than allowing another request to reuse a terminal connection.

After a successful atomic commit, fresh properties are also read in windows of at most 128.
Any failed window falls back to fresh point reads. A missing or unreadable row still reports the
committed mark as successful, with `read=true` merged into its validated property snapshot; good
siblings retain their fresh properties. The write transaction is never retried by this readback.

## `handlers.rs::handle_reply`

The implementation lives in `handlers/reply.rs`; `handlers.rs` retains the crate-visible facade.

Replies to a message, threading linkage.

- Issue #403: captures the parent's wire Message-ID so native mail clients
  (not khive's own X-Khive-Thread-ID/external_id correlation) can group this
  reply into the same conversation via In-Reply-To/References. `None` when
  the parent has no wire Message-ID — the reply then sends without those
  headers, exactly as before this feature. References must carry the FULL
  ancestor chain per RFC 5322, not just the immediate parent: the parent's
  existing chain (if any) followed by the parent's own Message-ID. Malformed
  tokens in the parent's stored chain are individually skipped rather than
  corrupting the header.
- UE6-H2: `thread_id` must always be a full 36-char hyphenated UUID. If the
  stored `thread_id` is a valid full UUID, use it; otherwise fall back to the
  original message's own full UUID as the thread root.
- ADR-057: prefer `from_actor`/`to_actor` fields when present (actor-addressed
  messages); fall back to `from`/`to` namespace strings for legacy messages.
- UE6-H1: routes the reply to the "other party" — not always to the original
  sender. If the reply caller is the original sender (`from_actor` or `from`),
  route to the original recipient; if the reply caller is the original
  recipient, route back to the original sender.
- ADR-057: always sets `from_actor`/`to_actor` on replies (fail-closed on
  cross-namespace write). Both copies land in the caller's namespace
  regardless of whether the original message carried actor labels. No legacy
  code path can cause `dual_write_message` to mint a token in a foreign
  namespace.
- Message properties follow the versioned
  [`message-properties` v1 contract](message-properties.md). An optional
  `KHIVE_PROCESS_REF` is copied verbatim to both reply delivery copies as
  attribution-only `sent_by_process` metadata.
- Replying folds in the addressee's read mark with the same atomic
  `set_note_property("read", true)` operation as `comm.read`; it does not
  re-fetch and replace the properties document. The delivery of the reply is
  already committed, so this mark remains best-effort and reports
  `marked_read: false` on a failed/no-op property set.

## `handlers.rs::handle_thread`

Retrieves all messages in a conversation thread, ordered chronologically:
the originating message (the one whose `id` matches the `thread_id` root)
plus all messages whose `properties.thread_id` equals the root UUID.

Cross-namespace thread resolution: when the resolved note carries a
`thread_id` in its properties that differs from its own UUID, that stored
`thread_id` IS the canonical root (e.g. this is an inbound copy of the root,
or a non-root message). `comm.thread` resolves to that canonical root so that
`thread(id=id_A)` and `thread(id=id_B)` both return the full conversation
regardless of which copy UUID the caller holds.

Legacy compact, braced, URN, and upper-hex stored roots are parsed and
normalized for the response. The indexed read queries the deduplicated set of
lower- and upper-hex formatter spellings accepted before v1, plus the selected
row's exact spelling. A mixed legacy/v1 thread therefore stays whole whether
lookup starts from its canonical root, a v1 child, or a pre-v1 child; existing
rows are not rewritten.

The root ID is validated: it must exist in the caller namespace and its
`kind` must be `"message"`.

Missing/invalid `thread_id` (issue #479b — e.g. a legacy/imported root written
before the canonical field existed) falls back to the passed note's own UUID,
matching ADR-040: a target with no `thread_id` becomes the root for its chain.
The SQL filter only matches `properties.thread_id == canonical_thread_id`,
which misses a root note lacking a `thread_id` property at all, so the
already-validated root note is explicitly appended when the query didn't
already return it. The root then passes through the same view filter as every
other row. Own views retain legacy roots; a delegated view excludes a root with
an unattributed recipient even when its id resolves successfully.

`order` (#494, `ThreadParams::order`) is a closed set: `"asc"` (default) |
`"desc"`. `after` (#494, `ThreadParams::after`) is either a message id (short
prefix or full UUID, resolved the same way `id` is) or an RFC 3339 timestamp.
An id cursor resolves to the full `(created_at, full_id)` tuple of the
referenced note so ties on equal microsecond timestamps are broken
deterministically instead of being skipped or duplicated. A timestamp cursor
is parsed to microseconds via chrono (matching the pattern in
`khive-pack-brain/src/handlers/event_counts.rs` and `khive-vcs/src/sync.rs`) rather than
compared as a raw string, so non-canonical but valid RFC 3339 forms
(whole-second `Z`, `+00:00` offsets, ...) compare correctly against khive's
canonical microsecond timestamps. An `after` value that is neither a
resolvable id nor a parseable RFC 3339 timestamp is a hard error — never
silently coerced or treated as "no cursor". Two rows sharing a microsecond
`created_at` (e.g. ADR-057 dual-write self-send copies) are ordered
deterministically by `full_id`. Sorting on the `(created_at, full_id)` tuple
(rather than timestamp alone) keeps ties stable across pages/backends.

The captured owner note carries the sort/cursor key `(created_at, full_id)`,
so the total-order sort and cursor filter compare exact `(i64, Uuid)` tuples
without rendering message JSON or parsing ISO strings. `AfterCursor::Id` carries the full tuple for
tie-breaking; `AfterCursor::Timestamp` carries only the parsed microsecond
value since there is no specific row to break ties against.

The optional `fields` projection is identical to `comm.inbox` and is applied
only after visibility filtering, dual-write deduplication, cursor filtering,
ordering, and truncation. Omitting it preserves the full thread response.

The physical scan uses 200-row keyset windows in `created_at DESC, id ASC` order, advancing
from the last physically fetched row before actor filtering or twin folding. It avoids growing
OFFSET rescans while keeping the logical response limit after the complete physical scan. Like
inbox, this is a live window walk: deletion of an already-fetched row does not skip an older row;
a new row inserted before a cursor already passed may not be observed. It does not create a
snapshot, bound total thread memory/work, or change the public chronological cursor contract.

Visibility filtering and twin folding run as each physical window arrives. The
handler retains one captured owner note and the folded display-read value per
visible logical group; hidden rows and discarded twins leave that collection
immediately. The originally selected note is folded last only if its physical
id was absent from the scan. This preserves the physical traversal order,
one-hop twin references and the fetched row image even if storage changes later.
The owner's properties remain unchanged: only the top-level display-read field
uses the folded value.

Message JSON and content previews are generated only after cursor filtering,
ordering and truncation, once per returned owner. At most the effective response
limit (500) is rendered. The full physical scan and physical-id set still scale
with the thread, retained owner notes with visible logical groups, and sorting
with eligible groups. This is a rendering and retention reduction, not a bound
on SQLite work or total request memory. Attachment enrichment and optional field
projection still run only on the final owners.

## `handlers.rs::handle_ingest`

The implementation lives in `handlers/ingest.rs`; `handlers.rs` retains the dispatch facade.

Writes a single inbound message note from a channel adapter. This is a
`Visibility::Subhandler` verb: not accessible via the MCP wire, only callable
from within the process (e.g. the polling loop in `khive-mcp`). It is the
authoritative write path for all channel-delivered messages; the polling loop
must not bypass it.

The resulting properties follow the versioned
[`message-properties` v1 contract](message-properties.md). Ingested messages
do not receive `sent_by_process`: the adapter process delivered the message but
did not author it.

Issue #479a: a present, non-empty `thread_id` that is not a valid UUID must
fail closed rather than being silently dropped and replaced with a fresh UUID,
which would split the message into the wrong conversation. A blank/absent
value is not an error — it just means "no caller-supplied thread_id". Valid
compact, braced, URN, hyphenated, and upper-hex UUID spellings are accepted and
normalized to the full-hyphenated v1 representation before storage. Roots
recovered from a correlated legacy message are normalized through the same
UUID parse.

An omitted `sent_at` defaults to the current time. A supplied value must parse
as RFC 3339 or ingest fails before writing a note; valid values are normalized
to UTC RFC 3339 before the v1 marker is stamped.

Thread resolution: when `correlation_external_id` is supplied, the handler
queries for an existing message note whose `external_id` matches that value,
reads its `thread_id`, and attaches the new note to the same thread, so
replies route back to the actor who sent the original, not to the raw email
address. Two-query fallback: `corr` may be either a Message-ID (matched via
`$.external_id`) from a human webmail In-Reply-To header, OR a thread UUID
(matched via `$.thread_id`) from a preserved X-Khive-Thread-ID header on our
own outbound emails. External_id is tried first (preserves the In-Reply-To
path); if that misses, thread_id is tried. Our own outbound mail stores its
Message-ID in wire form `<id@domain>` (angle brackets included), while
`mail_parser` strips the brackets from an inbound `In-Reply-To`, yielding
`id@domain`. The correlation key is matched as received and in its
bracket-toggled form so `<id>` and `id` correlate either way. Both passes are
restricted to outbound notes so an inbound note's own external_id can never be
matched as a threading parent. When a match is found but carries no valid
`thread_id` (issue #479b, e.g. a legacy/imported outbound row), the matched
note's own UUID becomes the canonical root per ADR-040.

`thread_id` priority: caller-supplied > resolved from correlation > new root.
`to_actor` priority: (1) `from_actor` of the correlated original (route reply
back to the sending actor), (2) caller-supplied `default_inbound_actor` (fresh
email landing actor), (3) `p.to.trim()` (back-compat: raw recipient address).

External email uses the shared verified outbound-owner lookup in
`handlers/ingest/correlation.rs`, trying `X-Khive-Thread-ID`, `In-Reply-To`, then
each `References` token in document order. A completed lookup supplies the
selected actor/thread through nonserialized channel context and does not run a
second correlation lookup at ingest. If the host lookup fails, the ordered
candidates remain attached to that selected transport message; ingest repeats
the same lookup so typed storage errors reach the existing per-message hold
ledger. Otherwise the first configured recipient alias wins, then the required
external inbound actor. Startup validates this configuration before either host
entrypoint starts its daemon callback, including clients that do not own polling.

For external mail, the callers that run this lookup (the
`pending_owner_candidates` ingest path and the email host's `lookup_thread_owner`)
require proof on the thread-UUID pass. A sender-asserted `X-Khive-Thread-ID` that
names a thread (rather than a Message-ID) selects that thread only when one of the
thread's outbound notes is an email message whose Message-ID verifies against the
configured mailbox domains, the same proof the Message-ID pass applies. The pass
pages through the thread's outbound notes instead of taking the first row, so a
copied Message-ID or a non-email row that sorts first cannot mask the verified
owner. A UUID naming any other thread yields no owner, and the route falls through
to the recipient aliases and then the external inbound actor. Maintainer mail uses
the `correlation_external_id` path, which keeps the transport-level resolution and
does not require an email Message-ID.

An authenticated delivered opt-out, or one on a quarantine whose
`quarantine_reason` is `screened` (addressed from its `quarantine_claimed_from`),
commits an `outbound/address/reply_stop` suppression before duplicate
acknowledgement or message creation. Both require the `opt_out.unsubscribe`
label; ingest refuses a claimed opt-out on any other quarantine reason. It uses the
same unique insert as mailto and operator entries. A failed insert leaves the
message unacknowledged; an identical retry adds no second entry.

Deduplication: when `external_id` is supplied, the trusted ingest insert uses a
verify-after-insert check on the durable unique index over the external ID
and exact `(channel_kind, channel_slug)` provenance. Missing channel fields
occupy the empty index partition. A confirmed duplicate returns `Ok(None)`
without error; other constraint violations surface as errors.

Committed indexing failures (ADR-056, amendment 2026-10-05): when the insert
commits but FTS or embedding work then fails, the handler returns the normal
committed acknowledgement (`deduplicated=false`) with an added
`post_commit_degradations` array of `{stage, error}` entries and publishes the
inbox wake once. The field is absent on a healthy acknowledgement and on a dedup
reply. A caller must not repeat the write to repair it: the repeat is
deduplicated and attempts no indexing. The repair is the namespace reindex
(`kkernel reindex`).
For the #3228 IMAP account-key migration, an email poll also supplies its
pre-account `legacy_external_id`. During one release window, `comm.ingest`
reads that key before writing, restricted to an existing inbound email row
with the same `channel_slug`. This prevents another account on the same host
from claiming the UID, while recognizing a replay from the original account.
The old row is not rewritten, and new rows store only the account-scoped key
`imap:{host}:{account}:{uidvalidity}:{uid}`. The compatibility window ends by
a later release change, not by a timer. Historical rows without channel-slug
provenance cannot be safely attributed to one account and are not matched by
this compatibility lookup.
The acknowledgement returns the `thread_id` read from the existing row — the
canonical 36-character hyphenated UUID for v1 rows — never the new root
proposed by the duplicate delivery. Exception: a pre-v1 row may store a
non-UUID legacy thread label; the ack echoes that stored value verbatim
(fabricating the duplicate's note UUID instead would route a caller echoing
the ack into a DIFFERENT thread) and flags it with `thread_id_canonical:
false` so a strict caller can detect the non-canonical shape without
re-parsing the string. A row with NO stored `thread_id` falls back to the
duplicate's note UUID as the thread root (#479b, ADR-040) and is flagged with
`thread_id_warning` instead. See ADR-056 §Amendment 2026-08-04.

Generic transport-layer metadata passthrough (issue #448, `IngestParams::metadata`):
merged additively so it can never clobber a key already present. Names in the
stable [`message-properties` v1 contract](message-properties.md) are reserved
even when an optional field is absent, so metadata cannot fabricate a subject,
an outbound twin, or originating-process provenance. Other metadata is generic
and channel-agnostic; the email channel happens to use it for quarantine
markers. `deny_unknown_fields` is intentionally absent on `IngestParams` (and
`HeartbeatParams`) — the
polling loop may pass extra fields (including the `namespace` routing key
consumed by the dispatch layer) that future handler versions can extend
without breaking existing deployments; the `namespace` key is consumed by
`VerbRegistry::dispatch` to mint the `NamespaceToken` before the handler is
called, and the handler uses `token` directly rather than reading `namespace`
from the struct.

Channel pollers additionally pass handler-owned `channel_kind` and
`channel_slug` provenance (#1383). Both are trimmed, nonblank transport
identifiers; a slug requires a kind. Free-form metadata cannot override or
fabricate either field. `comm.health` uses the pair to group any generic
`quarantined: true`/`"true"` disposition without depending on an email-only
sender label. Because those three fields become operational health evidence,
generic `create(kind="message", properties=...)` and `update` mutations refuse
caller-supplied `channel_kind`, `channel_slug`, or `quarantined`. The internal
`comm.ingest` subhandler remains their only supported writer; ordinary custom
message metadata is unaffected.

A quarantined message, whatever its `quarantine_reason`, is addressed to the
maintainer (the runtime's configured actor) in place of the landing actor that
ingest routing would choose (ADR-200 Amendment 1, Decision 6). The mailbox
recipient check then keeps the record and its `quarantine_content_ref` out of
every other actor's inbox, thread, read, get and search results. The rule is
applied at ingest, so it covers records ingested once it is deployed: a
quarantine record already stored keeps the `to_actor` it was written with, and a
replay of the same message does not re-address it. A runtime with no configured
actor keeps the routed landing actor.

Delivered external email carries `origin: "external"`, `trust: "untrusted"`, and
a JSON array of screening rule IDs. Inbox and thread reads retain these in
properties; their projections and successful `comm.read` body results also
expose `origin`, `trust`, and `labels`. Withheld content is a rule-ID placeholder.
Its original RFC5322 bytes are published as a blob and atomically owned by a
`quarantine-original` attachment on the delivered message, with no quarantine
disposition or quarantine expiry. The delivered message carries no
`quarantine_content_ref` or other blob reference in its properties; the attachment
alone owns the original. Retries require matching channel identity and an owner
attachment holding the replayed bytes; they never repair or extend a delivered note.
Unsupported secondary-backend atomic custody refuses withheld delivery rather than
dropping its original. Ordinary read surfaces and inbox notices contain no original
body and no reference. The message's recipient actor and the maintainer read the
original through `comm.withheld_body`, which audits every call.

Failed withheld publication follows ADR-056's 2026-10-14 Decisions 1–3: the
existing 60-retryable/5-other per-message bounds terminate in true quarantine,
preserving screening labels and disclosing when the original could not be kept.
Only failure to write that terminal quarantine continues to hold progress.

When a quarantined inbound message carries `quarantine_content_ref`, ingest
establishes a `quarantine-original` Note-substrate attachment with that same
reference on canonical main before publishing the reference in the message.
On the main comm backend, the note and attachment commit in one transaction.
On a configured secondary comm backend, the main attachment commits first and
the secondary note is published afterward. This attachment is the blob sweep's
liveness root; metadata alone does not own stored bytes. An attachment-free duplicate is acknowledged
only after matching the namespaced, channel-scoped message identity, including
the scoped legacy IMAP lookup. It attaches nothing and leaves the stored duplicate
note unchanged; that receipt does not prove possession of the original or that
changed replay content, sender, or metadata was stored. Delivered withheld retries
retain their stricter original-custody requirements described above.

This includes an attachment-free replay marked quarantined when the stored row is
an ordinary delivered message. The duplicate acknowledgement preserves that
original delivery: it does not record or disclose the replay's quarantine verdict,
replace the body, install quarantine expiry, or attach original bytes. Its
`deduplicated: true` receipt reports the existing identity and thread, not a new
screening decision. A new identity with the same quarantined input still creates
a quarantine record and reports its original-retention outcome. Delivered withheld
replays and attachment-bearing replays remain subject to their custody checks.

When a replay supplies an original attachment, a duplicate transport id repairs a
missing attachment only when its stored reference matches the replayed bytes and
the exact channel kind and slug match. The one-release legacy IMAP lookup applies
those same ownership checks before acknowledging an attachment-bearing quarantined
replay; the old-key note keeps its stored `external_id`; the lookup already matched its
`channel_slug`, and the repair backfills a missing `quarantine_content_ref` and
restores a missing matching attachment. When that old-key row has no `expires_at`, the
repair also installs one from replay time plus configured retention, so the row
that now owns the original bytes is selected by channel cleanup; an existing
deadline on an old-key row is left as it is. A matching attachment-bearing
channel-scoped replay also installs a missing expiry deadline from replay time plus configured retention
while preserving a later existing deadline. An older quarantine row without a
slug occupies the empty channel partition under ADR-056 and cannot be claimed
or repaired by a replay from a named channel. At boot, the configured backends
are scanned for live slugless quarantine originals, and a missing matching
`quarantine-original` owner attachment is restored through the main backend.
The repair preserves the stored original; it does not assign a channel slug or
make the row eligible for channel-scoped expiry and cleanup.

Quarantine notes receive `expires_at` at creation, computed from their own
`created_at` plus the comm pack's `quarantine_retention` (14 days by default;
embedders may configure it with `CommPack::with_quarantine_retention`). Before
each email or Telegram channel poll, an internal, bounded cleanup pass selects
expired quarantine messages in that channel's ingest namespace and exact
`channel_kind`/`channel_slug`, then hard-deletes each note. Main-backend note
and attachment deletion remains atomic. For a secondary comm backend, cleanup
first verifies that note deletion committed, then conditionally detaches the
canonical-main `quarantine-original` owner only if its Note substrate and content
reference still match the deleted note. A replacement with a different substrate
or content reference is not deleted.
This uses the same verified-delete and guarded-detach path as legacy slugless
cleanup; the legacy selector and main-local deletion are unchanged. Subsequent
polls continue through the backlog, including when no new messages arrive.
Detaching ownership leaves the original's blob bytes on disk; an unexpired
quarantine note and its attachment remain available. This follows
[ADR-121](../../../../docs/adr/ADR-121-attachments-first-class.md)'s rule that
a live note owns its attachment and hard deletion releases that ownership.
Cleanup failure holds the channel poll and is reported as a failure, so it
cannot produce a success heartbeat or advance transport progress.

Blob reclamation is separate from message cleanup and follows the collector's
grace and claim fence. Canonical-main attachment inserts and content-reference
updates refuse a reference held by an active blob-sweep claim. An owner committed
before the claim is visible to the sweep's ownership anti-join. Ingest never treats
an uploaded but unowned blob as retained solely because `blob.put` succeeded.

GC acceptance distinguishes two cases. On current-epoch databases, the collector
must return typed `Unsupported` and preserve both owned and unowned objects. A
separate isolated version-21 fixture exercises actual collection: an owned
original must survive and an aged unowned original must be reclaimed. The fixture
does not relax the current-epoch admission gate or establish a successful live
sweep. These are separate acceptance requirements, not interchangeable evidence.

The number of quarantine records that hold an original is bounded per channel
configuration (for email, `KHIVE_EMAIL_QUARANTINE_MAX_RETAINED`, default 256; see the
[IMAP connector notes](../../../khive-channel-email/docs/api/imap-connector.md)).
Before publishing an original, whether the adapter quarantined the message or
`comm.ingest` refused it, the poller reads `comm.health`'s
`quarantined_count` for the ingest namespace. At the cap, `comm.ingest`
receives the quarantine record without `quarantine_content_ref` and with
`quarantine_original_retained: "false"` and
`quarantine_original_not_retained_reason: "retention-limit"`, so no attachment is
created and no blob is published. The record keeps the normal retention deadline.

A future promote or release path would need to clear the expiry before the
deadline; no such path exists today. Older quarantine notes without
`channel_slug` remain outside channel-scoped cleanup even after a replay; they
require a separate audited migration or cleanup before the same retention
guarantee can cover them. A row with the matching slug but no `expires_at`
can receive its deadline on a matching trusted replay.

When the comm pack runs on a secondary backend, `comm.ingest` allocates the
message ID and conditionally inserts its canonical-main `quarantine-original`
owner before writing the secondary message. An existing owner with the same Note
substrate and reference is an idempotent replay. A different owner is neither
overwritten nor deleted: the new record omits `quarantine_content_ref`, stores
`quarantine_original_retained: "false"` and reason `owner-mismatch`. An active
blob-sweep claim similarly records the message without the reference, with reason
`blob-sweep-active`; ingest does not retry that registration within the same call.
Other storage failures remain failures rather than being reported as sweep claims.

If this attempt inserted the main owner and the secondary write is known not to
have committed, cleanup releases only that exact owner with a substrate/ref-guarded
delete. A replayed owner is not released by a losing attempt. A committed or unknown
secondary outcome retains the owner. A crash between stores can therefore leave an
owner without a secondary message; no zero-orphan guarantee is made. Bounded aged
owner enumeration and one targeted comm-backend absence probe per candidate remain
tracked by [#3178](https://github.com/ohdearquant/khive/issues/3178).

This path applies to new ingests after deployment. It does not recreate owners for
older secondary quarantine records that were stored without originals. Those
unowned uploads remain subject to the collector's ordinary grace rules. Withheld
delivery's main-local atomic custody requirement is unchanged.

The `comm.ingest` receipt discloses the retention outcome for every NEW
quarantine record (the `deduplicated=false` path): `quarantine_original_retained`
is a JSON boolean derived from the completed original-ownership outcome. A
failed registration cannot be reported as retained. When it is `false` the receipt also carries
`quarantine_original_not_retained_reason` with the record's own stored reason
(for example `retention-limit`, `original-unavailable`, `original-store-failed`,
`quarantine-write-failed`, `blob-sweep-active` or `owner-mismatch`). A secondary
runtime without a canonical BlobStore still writes `secondary-backend`; its record
text says the original was not stored and that the external ID identifies it at
the source. Historical `secondary-backend` reasons remain readable. These outcomes feed the existing
`originals_not_retained` heartbeat total and `comm.health` reason; no second counter
or interim upload gate is introduced. A
non-quarantine message carries neither key, and a deduplicated acknowledgement
(`deduplicated=true`) carries neither, because it wrote no new record.
Integrity note: a quarantined record with neither an attachment nor a stored
reason is reported as `quarantine_original_retained: false` with no reason key;
the reason is never invented.

## Message-ID / References header helpers (#403)

- `message_id_match_candidates`: outbound mail stores its Message-ID in wire
  form `<id@domain>` (angle brackets included); `mail_parser` strips those
  brackets from an inbound `In-Reply-To`, yielding `id@domain`. To correlate a
  reply back to the sending actor, both representations must be tried, so
  this returns the key as received plus its bracket-toggled variant, exact
  form first.
- `wrap_message_id`: normalizes a stored Message-ID into RFC 5322 wire form
  (angle-bracketed). Stored values may already be bracketed (an outbound
  note's self-minted `external_id`, e.g. `<uuid@domain>`) or bracket-free (an
  inbound note's `wire_message_id`, since `mail_parser` strips brackets when
  parsing). This is the single place that normalizes to the wire form the
  `In-Reply-To`/`References` headers require.
- `parent_wire_message_id`: direction-aware — an outbound parent's own
  Message-ID is self-minted into `external_id` at send time; an inbound
  parent's Message-ID lives in `wire_message_id` instead, since an inbound
  note's `external_id` is the IMAP UIDVALIDITY/UID dedup key, never a
  Message-ID. Returns `None` when the parent carries no wire Message-ID at
  all.
- `parent_references_chain`: direction-aware — an inbound parent's chain (as
  received over the wire) lives in `wire_references`; an outbound parent's
  chain is whatever was persisted on it as `references_chain` when _it_ was
  sent (an outbound note that was a fresh send, not a reply, carries no
  `references_chain`). Returns `None` when the parent has no chain to extend;
  the caller then falls back to the parent's Message-ID alone, matching RFC
  5322 (References = prior chain, if any, + parent Message-ID).
- `sanitize_reference_token`: rejects anything containing CR or LF (header
  injection guard) or without an `@` (not a plausible message id), then
  normalizes to wire form. Returns `None` for a malformed token so the caller
  can skip it rather than emit a corrupt header.
- `bare_reference_id`: strips angle brackets and surrounding whitespace, for
  use as a de-duplication comparison key only — callers keep pushing each
  token's original serialization into the emitted header, never this bare
  form.
- `build_references_header`: builds the full `References` header value for a
  reply — the parent's existing chain (each token individually sanitized;
  malformed tokens skipped) followed by the parent's own Message-ID. Tokens
  are whitespace-separated per RFC 5322. A stored chain can already contain an
  equivalent of the parent's own id (e.g. tainted or legacy data); tokens are
  de-duplicated by their bracket-stripped form, keeping first-seen order, so
  the parent id is skipped rather than appended a second time when an
  equivalent token is already present.

## `vocab.rs::COMM_SCHEMA_PLAN_STMTS`

The pack plan contains the auxiliary `comm_channel_cursor`, `comm_suppression` and
`comm_suppression_mirror` tables; the last holds one row, the time of the last successful remote
suppression mirror refresh that external admission reads (ADR-200 §6). Numbered core migration
V52 installs the six comm indexes on `notes`: `idx_comm_message_direction`,
`idx_comm_message_thread`, `idx_comm_message_to_actor`, `idx_comm_message_outbound_ref`,
`idx_comm_message_outbound_recipient`, and `idx_comm_quarantine_expiry`. They are available
without loading the comm pack; existing names and definitions are preserved.

The inbox and thread indexes use `WHERE
deleted_at IS NULL` (not `WHERE kind = 'message'`) so that SQLite's index
planner can match them when queries contain the parameterized `kind = ?N`
predicate emitted by `build_note_filter_where`. A literal-value partial index
(`WHERE kind = 'message'`) cannot be used for a parameterized comparison — the
planner sees different predicates and falls back to a table scan.
`deleted_at IS NULL` is always present in filtered queries, so the partial
condition is always satisfied and the index is eligible. `kind` is included
as an indexed column so the `kind = ?N` predicate is covered. The remaining
core index statements are idempotent (`CREATE INDEX IF NOT EXISTS`).

`idx_comm_message_outbound_ref` covers the exact `comm.delivered` lookup by
namespace, note kind, direction, sender actor, and `properties.outbound_ref`.

`idx_comm_message_outbound_recipient` serves outbox scans with arbitrary
partial recipient prefixes: a seek on direction plus a range on
`properties.to_actor` rendered by `FilterOp::TextStartsWithIndexed`, then
`created_at DESC, id ASC`. The prefix belongs in the SQL statement because
actor-to-actor outbound rows remain pending indefinitely; filtering them after
the page would starve channel rows.

`idx_comm_message_outbound_due` is installed by numbered core migration V44,
not the pack schema plan. Supported note writers store a strict RFC 3339 UTC
key and the source deadline text in the same write as `properties`. Its
builtins-only expression compares that source with the current JSON property;
if they differ, the row gets the empty BLOB key and enters the due candidates.
The read path then applies a strict parser residual, so raw property edits
cannot hide a newly due message or deliver a future one early. Raw SQLite
connections need no application function to delete notes, check integrity, or
vacuum. The index serves full colon-terminated channel prefixes.
Its first-colon recipient bucket is an equality key ahead of the stored retry
deadline, so a channel with many future retries and no due messages can seek
past the backlog. Missing or malformed deadlines use the empty BLOB key and
remain eligible. A full `name:` bucket exactly matches the corresponding
recipient prefix; arbitrary partial prefixes use the recipient index above.
The channel due page sorts by `+created_at DESC, id ASC`: `created_at` is an
INTEGER timestamp, so this preserves the answer order while preventing an
analyzed planner from walking the creation-order index through future retries
to fill a small `LIMIT`.

`idx_comm_quarantine_expiry` supports the daemon's bounded, channel-scoped
expiry page by namespace, kind, channel identity, and expiry timestamp.

`idx_notes_unread_probe_recipient_type_direction` is a base-store index serving
delegated unread counts (ADR-187); migration
`035-notes-unread-probe-recipient-type-direction.sql` installs it, with matching
fresh-store DDL. It is not a pack schema statement. Its
seek keys include `json_type(properties, '$.to_actor')`, the normalized recipient
value, and direction; its partial predicate matches the unread filter. The type
key excludes malformed object/array recipients before the cap-limited scan, even
when their JSON text equals an allowed actor label.

The `idx_comm_message_external_id` UNIQUE index is NOT listed here; V5
introduced it, and the V42 schema migration
(`042-comm-external-id-channel-scope.sql`) replaces it with exact channel
provenance in the key. Versioned migrations are the durable authority for
that index.
