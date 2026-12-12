# Channel health

Technical reference for the `comm` pack's channel-heartbeat write path
(`comm.ingest`'s companion operational surface) and the read-only `comm.health`
verb — how poll-loop outcomes are persisted and reported, spanning `lib.rs`,
`handlers.rs`, `handlers/health.rs` and `handlers/quarantine_heartbeat.rs`.

## `lib.rs::CHANNEL_HEALTH_NAMESPACE` — rationale

Channel heartbeat rows are an OPERATIONAL surface, not message data. `#606`
introduced this constant as the fixed namespace every heartbeat write landed
under; `#917` narrowed its role. `handle_heartbeat` no longer pins its write
to this constant: it persists under `token.namespace()`, the same
dispatch-authorized namespace every other comm verb uses (khive #917). This
constant is now the namespace the local single-tenant poll loop (`khive-mcp`'s
`record_channel_heartbeat`) passes explicitly as its own `namespace` dispatch
param, so that loop's writes still land under `"local"` and must not follow
`KHIVE_EMAIL_INGEST_NAMESPACE` (or any other caller-chosen namespace) even
though that env var configures the same daemon's message-ingestion namespace
(khive #606, 2026-07-04).

`comm.health` reads via the dispatch token (`token.namespace()`) too (khive
#877): the same explicit `namespace=` escape / `"local"` default every other
comm verb uses. An unscoped `comm.health()` call still defaults to `"local"`
and so still observes the rows the local poll loop wrote under this constant —
but a call with an explicit non-local `namespace=` reads that namespace
instead, observing the heartbeat rows an authorized per-tenant writer (khive
#917) produced there, and must not fall back to this constant.

<a id="handlersrsheartbeat_note_id"></a>

## `handlers/quarantine_heartbeat.rs::heartbeat_note_id`

Deterministic UUID identifying the `channel_health` row for one `(namespace,
channel_kind, channel_slug)` triple (khive #606). Deterministic (not
`Uuid::new_v4`) so `handle_heartbeat` can compute the same id on every poll
tick and `upsert_note`'s `INSERT OR REPLACE` updates the same row instead of
accumulating a new one per tick. Keying by slug in addition to kind is the
point of #606's amendment 2: two accounts of the same kind (e.g. two
mailboxes, both `kind() == "email"`) must not collapse into a single row.

The three components are hashed as a JSON array of strings, NOT joined with a
`:` delimiter. Namespaces may themselves contain `:` (hierarchical namespace
strings are explicitly allowed), so a delimiter-joined
`format!("...:{a}:{b}:{c}")` is not an injective encoding:
`(namespace="a:b", channel_kind="c", channel_slug="d")` and
`(namespace="a", channel_kind="b:c", channel_slug="d")` both produced the
identical string `"khive:channel_health:a:b:c:d"` under the old scheme.
`serde_json::to_vec` of an array of strings is unambiguous — each element is
quoted and internal quotes/backslashes are escaped — so distinct triples
always serialize to distinct byte sequences.

### Telegram poll observations

The Telegram daemon loop dispatches `comm.heartbeat` through the same registry
and uses `khive_pack_comm::CHANNEL_HEALTH_NAMESPACE` explicitly. Its rows land on
the backend assigned to comm, independently of `KHIVE_TELEGRAM_INGEST_NAMESPACE`.
The kind and configured slug keep channel observations separate.

A completed `Ok` poll reports success even when its page is empty, all updates
are filtered, or ingestion holds an envelope. The writer supplies the captured
poll-completion `at` plus actual `held_messages` and `quarantined_after_hold`
counts after handling the batch. These observations do not change the rule for
acknowledging the Telegram offset. A transport error reports a safe error class
and fixed message, retains the last success and hold facts, and keeps the
existing five-second retry. A canceled pending poll produces no observation.
Heartbeat persistence is best effort and does not hold a released batch.

Telegram omits `poll_interval_secs`; an error retry or long-poll timeout is not
a nominal success cadence. Newly written Telegram rows have no cadence, so
`stalled` stays null by design and `no_success_age_secs` is the elapsed-time
signal. As for other writers, an omitted field preserves a previously explicit
cadence on an existing row. Missing success remains null rather than being
replaced with process start time. The reader stays read-only. This writer adds
no notices or channel lifecycle events and leaves email behavior unchanged.

<a id="handlersrshandle_heartbeat"></a>

### Configured identity and historical quarantine rows

The real Telegram adapter uses its configured `maintainer_slug` consistently for
inbound deduplication, quarantine, heartbeat and registered outbox routing.
`from_env` defaults a missing, empty, whitespace-only or non-Unicode slug to
`maintainer`. A manually constructed empty or whitespace-only slug instead falls
back to the channel kind, `telegram`; nonblank configured values are preserved.
An existing outbound message without a `channel_slug` still routes through the
sole configured Telegram adapter. Normal comm producers do not stamp the old
kind-only `telegram` slug; manually written backend rows are outside that
producer guarantee.

Normal polling also ages out expired quarantine rows explicitly named
`telegram` from before the configured-slug upgrade. In the original ingest
namespace, each poll retains the configured-slug and historical slugless cleanup
passes, then selects the exact old kind-only slug when it differs from the
configured slug. Each selector keeps the existing maximum of 128 rows and its
expiry rules; the additional named selector removes only expired live rows.
Unexpired rows, named rows without an expiry, other namespaced rows and unrelated
slugs are untouched. A cleanup error holds the poll with the existing retry and
records no completed-poll heartbeat. No manual maintenance step is required.

## `handlers/quarantine_heartbeat.rs::handle_heartbeat`

Persists one poll attempt's outcome into the channel's heartbeat row (khive
#606). Internal subhandler with no MCP wire path: its production local caller
is the daemon's channel poll loop
(`crates/khive-mcp/src/serve.rs::channel_poll_loop`); khive #917 also lets
authorized per-tenant writers reach it via `dispatch_as` (see the persistence
note below).

Read-modify-write against the existing row (if any) so that:

- `created_at` is preserved across updates (first-seen time), not reset every
  tick.
- `last_error` is RETAINED across a subsequent success (design review
  amendment 3): callers compare `last_error.at` against
  `last_success_at`/`last_failure_at` to tell a resolved issue from a live
  one, so a success must never clear it.
- `consecutive_failures` resets to 0 on success and increments on failure,
  read from the prior row rather than any in-process counter, so it is
  correct even across a daemon restart.
- `poll_interval_secs`, when supplied, records the writer's positive nominal
  cadence. The shipped email loop supplies `5` on every heartbeat. Omission
  remains accepted for a mixed-version internal writer and preserves any
  previously recorded cadence on that row.
- `held_messages` and `quarantined_after_hold` are accepted only with a
  success outcome; a failed poll read no page, so it carries neither. A
  success that reports `held_messages` records it on the row and maintains
  `consecutive_held_polls`: incremented, with `last_held_at` set, when at
  least one message held the page; reset to 0 by a poll with no hold. A
  failure leaves both untouched, so a hold that is interrupted by a transport
  outage still reads as unresolved. `quarantined_after_hold` greater than 0
  sets `last_quarantined_after_hold_at`. The shipped email loop reports both
  on every success; a writer that omits them leaves the row's hold facts as
  they were.
- `originals_not_retained`, `original_not_retained_reason`,
  `original_retention_state`, `notices_failed` and `notice_config_error` are
  accepted only with a success outcome; a failed poll wrote no records and
  sent no notices. `originals_not_retained` (records written this poll without
  their original, every reason including the retention limit) and
  `notices_failed` (failed notice sends) are running totals: each success that
  reports them ADDS to the row's value rather than replacing it.
  `original_not_retained_reason` is required exactly when
  `originals_not_retained` is above zero and refused otherwise; it must be one
  of `retention-limit`, `original-unavailable`, `retention-count-unreadable`,
  `original-store-failed`, `quarantine-write-failed` or `secondary-backend`,
  and when present (with a count above zero) it sets
  `last_original_not_retained_reason` alongside `last_original_not_retained_at`.
  `original_retention_state` is exactly `retained` or `failing` and replaces
  the row's value. `notices_failed` above zero sets `last_notice_failed_at`.
  `notice_config_error` is a short current-problem string (non-blank, at most
  255 bytes, no control characters); a success that carries it sets the row's
  value and a success that omits it CLEARS the row, so a resolved
  configuration problem stops being reported. A failure leaves every one of
  these facts unchanged.

Heartbeat rows are an OPERATIONAL surface, not message data (#606). Persists
under `token.namespace()` (khive #917) — the dispatch-authorized namespace
every other comm verb uses — not the fixed `crate::CHANNEL_HEALTH_NAMESPACE`
constant #606 originally pinned it to. `comm.heartbeat` is a `Subhandler`
(never reachable from the MCP wire); the gate check
`VerbRegistry::dispatch_with_identity`, which runs for every dispatch
(subhandlers included), is the sole authorization boundary (ADR-018), so this
handler must not layer a second, handler-local namespace check on top of it.

The local single-tenant poll loop (`khive-mcp`'s `record_channel_heartbeat`)
is unaffected: it always passes `crate::CHANNEL_HEALTH_NAMESPACE` explicitly as
its `namespace` dispatch param, so it keeps writing under `"local"` exactly as
before. An authorized per-tenant writer (#917) instead dispatches via
`VerbRegistry::dispatch_as` with a `VerifiedActor` (an out-of-band
authenticated tenant principal, never a wire-supplied field — this verb has no
wire path at all) and passes that tenant's own namespace, so its heartbeat
rows land under that namespace.

`handle_health` (khive #877) reads from `token.namespace()` the same way, so a
tenant-scoped `comm.health` now observes that tenant's writer state instead of
an empty set by construction. An unscoped read still resolves to `"local"` and
sees the poll loop's rows.

<a id="handlersrschannel_health_to_json"></a>

## `handlers/health.rs::channel_health_to_json`

Projects a persisted `channel_health` note into the `comm.health()` channel
entry shape. Missing fields on an actual heartbeat row (a row written before a
given property existed) default to `null`/`0` rather than panicking —
forward-compatible with rows written by an older heartbeat writer. Invalid or
missing cadence/timestamp facts produce `poll_interval_secs: null` and/or
`stalled: null`. Quarantine-only entries are distinct: all heartbeat facts,
including `consecutive_failures`, are explicitly `null` because no heartbeat
was observed.

`consecutive_held_polls`, `held_messages`, `last_held_at` and
`last_quarantined_after_hold_at` are `null` on a row whose writer never
reported holds, and on quarantine-only entries. A channel holds its page while
a message in it cannot be recorded yet; the email loop bounds each message's
failed polls (ADR-056), so a `consecutive_held_polls` that keeps growing means
the store itself cannot record even the bounded quarantine row.

`originals_not_retained`, `last_original_not_retained_at`,
`last_original_not_retained_reason`, `original_retention_state`,
`notices_failed`, `last_notice_failed_at` and `notice_config_error` are `null`
on a row whose writer never reported them, and on quarantine-only entries,
the same rule as the hold fields. A writer that only reports some of them
leaves the others `null` on its row.

`quarantined_count` is independent of those liveness facts. It is the number
of live `message` rows in the authorized namespace whose generic
`properties.quarantined` marker is JSON `true` or string `"true"` and whose
exact `(channel_kind, channel_slug)` matches this entry.

## `handlers.rs::handle_health`

Read-only per-channel health snapshot (khive #606). The implementation lives in
`handlers/health.rs`; `handlers.rs` retains the dispatch facade.

Reads the daemon-persisted `channel_health` rows from `token.namespace()`
(khive #877) — the same injected-namespace resolution every other comm verb
uses (ADR-007 Rev 6 Rule 3: `namespace=` is the caller's explicit escape;
absent that, the token pins to `"local"`). Unscoped callers (single-tenant
local daemon, the common case) see exactly what they saw before this fix,
since the local poll loop's heartbeat rows still land under
`crate::CHANNEL_HEALTH_NAMESPACE` (`"local"`) and an unscoped token also
resolves to `"local"`. A caller that passes an explicit non-local `namespace=`
now reads that namespace's rows only — never `"local"`'s — observing the
heartbeat rows an authorized per-tenant writer (khive #917) produced there, and
closing the cross-namespace operational-surface leak that held this verb off
the cloud data plane (#877).

`role` answers "who owns the loops", not "whose memory answered": any
persisted row means some daemon owns the channel loops, so `role` is reported
as `"daemon"` with `source: "daemon-heartbeat"` regardless of whether THIS
process is that daemon. `role: "client"` with an empty `channels` array is
correct when no daemon heartbeat state and no attributed quarantine rows exist
in scope (fresh install, or a daemon that has never completed a poll tick).
When only parked message evidence exists, `role` remains `"client"` but
quarantine-only channel entries are present; the comm pack still does not
fabricate configured-channel state from anything else.

The `channels` array also includes quarantine-only identities that have parked
messages in this namespace but no heartbeat row here. Their cadence and
timestamp fields, `last_error`, `stalled`, and `consecutive_failures` are null,
and their presence does not change `role: "client"`/`source: null`; no daemon
heartbeat is fabricated. Agent presentation preserves these meaningful nulls.
This matters when a deployment keeps operational heartbeats in `local` while
routing message notes to a tenant namespace.

The union is capped at 200 channel entries. Heartbeat rows consume the response
budget first and retain their persisted order. Quarantine-only identities fill
only the remaining capacity in lexical `(channel_kind, channel_slug)` order.
If the heartbeat page is full, no quarantine-only identity is emitted, so a
real heartbeat beyond the bounded page cannot be misrepresented as a synthetic
unknown-liveness row. Top-level quarantine totals still cover the whole
namespace and are not truncated with the channel array.

Top-level `quarantined_count` covers every live parked row in scope.
`unattributed_quarantined_count` is the subset with a missing/blank channel
kind or slug; it stays visible but is never guessed onto an account. Soft- or
hard-deleting a parked note removes it from the next snapshot.

### Inspect and purge parked messages

An authorized recipient can page `comm.inbox(status="all")` and inspect the
full `properties` object for `quarantined: true`/`"true"`; use `get(id=...)`
for the full record. `delete(id=...)` soft-deletes the parked note and removes
it from health counts. `delete(id=..., hard=true)` permanently purges it. No
"release as trusted" operation exists: quarantine explicitly means sender
attribution was not established, so automatic delivery would cross the
ADR-056 trust boundary.
Generic message `create` and `update` cannot establish, clear, or rewrite the
`quarantined`, `channel_kind`, or `channel_slug` evidence; only `comm.ingest`
writes those transport-owned fields.

`namespace` in the response (khive #877) is the namespace actually read,
echoed back so the shape is self-describing for both the unscoped and the
explicitly-scoped case: `role: "client"` / empty `channels` is now ambiguous on
its own, since it is also the correct, expected shape for a `namespace=`-scoped
call whose namespace has no heartbeat rows yet: `comm.heartbeat` now persists
under `token.namespace()` (khive #917), so an authorized per-tenant writer's
rows are what a scoped read observes, and an empty `channels` array for a
scoped read means no writer has been authorized for that namespace yet, not
that the feature is unreachable. A caller reading `namespace: "tenant-a"`
alongside `role: "client"` can tell "no daemon anywhere" (unscoped call,
`namespace: "local"`) apart from "no heartbeat rows written under my scope
yet" (scoped call, `namespace: "tenant-a"`) without khive silently falling
back to `"local"` to paper over the difference. Quarantine-only entries may
still appear in the scoped response.

Never returns a computed `healthy: bool`; overall health and alerting judgment
still belong to the caller. Issue #1472 adds two narrower channel fields:

- `poll_interval_secs` is the positive nominal/minimum poll cadence persisted
  by the heartbeat writer. It is `null` for legacy or malformed rows.
- `stalled` is an advisory schedule-staleness fact. For a row with zero
  consecutive failures and valid cadence/timestamp facts, it is `true` only
  when the shared response `as_of` is strictly more than three nominal
  intervals after `last_poll_attempt_at`; otherwise it is `false`.
  It is `null` for legacy/malformed rows and while a known failure is in
  exponential backoff, because nominal cadence cannot classify that state.

The three-interval grace avoids ordinary tick jitter, but `stalled` is not an
authoritative task-liveness or supervisor verdict. Polls are sequential and
transport operations can be slow, so `true` can also mean a long in-flight or
delayed sweep. ADR-119's component supervisor remains authoritative for hung
task detection and restart. All channel projections use the same captured
`as_of`, so a multi-channel response has one consistent comparison instant.

`no_success_age_secs` reports whole seconds since a valid `last_success_at`,
even while failures put the channel in backoff. A channel with 79 consecutive
failures and a success ten hours before `as_of` reports 36000. Missing,
malformed or future success timestamps produce null, including channels that
have never reported success, outbox-only rows and quarantine-only entries.
The reader does not substitute its own process start time or send notices.

### Outbox scan observations

Issue #5213 adds `outbox` beside the inbound poll fields. It is `null` when
no outbox scan has been recorded, including legacy and quarantine-only rows.
An outbox-only channel has null inbound poll facts; an outbox report never
establishes an inbound poll or resets its failures.

The email and Telegram delivery paths record the result immediately after the
due-page and backlog queries complete, before attempting any delivery. Empty successful
scans still update `last_scan_completed_at` and `last_success_at`. The nested
object contains:

- `last_scan_completed_at` and `last_scan_succeeded`: time and result of the
  latest completed query attempt, including failed queries.
- `last_success_at`, `last_failure_at`, `consecutive_failures` and `last_error`:
  independent outbox scan evidence. Failure preserves the success timestamp
  and last successful page observations; success resets the failure count and
  retains the prior error with its timestamp.
- `scan_interval_secs`: the positive nominal scan cadence, currently five
  seconds. `stalled` is true when `as_of` is strictly more than three nominal
  intervals after `last_scan_completed_at`. Invalid, missing, overflowing or
  future clock facts produce null. Scan failure remains visible independently
  of this schedule fact.
- `pending_rows_seen` and `pending_rows_limit`: the row count in the last
  successful channel-scoped page and its bound, currently 200. Only due,
  undelivered, non-held rows eligible for this channel enter the page. These are
  page observations, not a total queue count.
- `oldest_pending_created_at` and `oldest_pending_age_secs`: the earliest
  creation time among those observed rows, and its whole-second age at the
  response `as_of`. Both are null for an empty page; invalid/future timestamps
  have unknown age. The queue may change after the scan, and an older row may
  lie beyond the newest-first page, so this is not the oldest row of the whole
  queue. `last_success_at` dates the observation, including after a scan error.
- `undelivered_rows`: all eligible due and future-retry rows, without the
  delivery page's bound. `backoff_rows` counts the subset whose valid retry
  timestamp is in the future. Missing or malformed retry timestamps remain
  due, matching delivery's strict RFC 3339 rules and microsecond boundary.
- `earliest_backoff_next_attempt_at`, `oldest_backoff_created_at` and
  `max_backoff_delivery_attempts`: the earliest retry instant, earliest
  creation time and greatest unsigned retry count among the backoff rows.
  These are null when that subset is empty; absent or invalid attempt
  counters contribute zero.
- `oldest_undelivered_created_at` and `oldest_undelivered_age_secs`: the
  earliest creation time across the entire eligible backlog and its age at
  `as_of`, covering both due and backoff rows. Empty backlogs have null
  timestamps and ages; malformed or future creation timestamps have unknown age.
- `backlog_observed_at`: the backlog query's observation time. The due page
  and backlog are separate reads, so concurrent queue changes can make their
  counts differ. Both observations retain their dates and values after a
  failed query; they are not a live count at the health response's `as_of`.
- `held_external_id_unverifiable_rows` and `held_delivery_unknown_rows`: counts
  of the two outbound hold kinds from the same successful snapshot as the
  backlog. These rows are excluded from `undelivered_rows` and `backoff_rows`.
  Observed empty counts are numeric zero. Historical rows and successful scans
  that did not measure holds report null; a failed scan retains the previous
  counts and their `backlog_observed_at` timestamp.
- `unrecorded_delivery_unknown_results`: sends with an unknown result whose
  delivery-unknown hold could not be written, as the running outbox loop counts
  them at the start of the scan. Such a row still reads as pending in the
  store, so the loop skips it for the rest of the process instead of sending
  it again. The count and the skip live in memory only: a restart clears both,
  and the first pass after a restart can send such a message again. It is null
  whenever the hold counts are null.

The aggregate reads metadata on the same comm backend and namespace as delivery.
It excludes terminal and delivered rows, unrelated recipients and other
channel slugs. Held rows contribute only to their separate hold counters.
Missing slugs are eligible only with one configured adapter of
that kind; null and blank slugs are not missing. It returns scalar observations
without loading message bodies, but still reads the matching backlog metadata.
Older heartbeat rows have null aggregate fields until a successful new scan.
No age threshold, outage notification or retry-policy change is implied.

Agent presentation, the MCP default, keeps a null `outbox` and every null field
inside it, so a channel with no recorded scan, a scan that has not yet
succeeded and an empty page stay distinct from observed values.

A skipped rate-limit pause does not advance scan evidence. A long deliberate
pause, slow query or slow delivery can therefore produce `stalled: true`;
this remains an advisory cadence fact, not a supervisor or overall health verdict.
Send outcomes do not change scan success. Health writes are best-effort: a
failure is logged without changing delivery or retry behavior.

The Rust-only `record_outbox_scan` helper shares the heartbeat row's guarded
insert/replace and preserves inbound properties. Its `NamespaceToken` is
authorized by the same comm-backend runtime that scanned the message rows;
there is no new wire verb or caller-controlled JSON namespace. Outbox evidence
is stored and read in that scanned message namespace. Inbound polls retain
their existing namespace convention, so deployments with separate operational
and message namespaces must read each scope explicitly. No fallback to `local`
is performed.

`record_outbox_scan_with_holds` accepts the same scan and optional
`OutboundHoldCounts` from the runtime's `outbound_channel_health` snapshot.
The existing helper remains available and supplies no hold observation. On a
new successful scan without counts, both hold fields become null rather than
carrying an earlier measurement under a newer backlog timestamp. Failure
ignores supplied counts and preserves the last successful snapshot. Neither
helper releases a hold, changes delivery policy, or clears prior scan errors.

`resource` (ADR-103 Stage 1, issue #723 ask 2): a process-level self-report of
this process's own cumulative CPU time, current RSS, and lifetime peak RSS plus the names of any background
phases (e.g. `ann_warm`) currently in flight in this process
(`khive_runtime::active_phase_names`). "This process" is, in the common case,
the daemon itself: a client-role stdio session without an in-memory poll loop
of its own still forwards `dispatch` calls to the daemon over its socket, so
this handler body executes inside the daemon process, not the thin client.
`cpu_us` is cumulative microseconds from `getrusage`; `rss_bytes` is current
resident bytes (macOS task info or Linux `/proc/self/statm`), and
`max_rss_bytes` is the lifetime `getrusage` peak normalized to bytes. Each
field is `null` when its reading is unavailable; a failed current RSS sample
does not discard a successful CPU or peak reading. If `getrusage` fails, CPU
and peak are `null`, while the independently sampled current RSS may remain
available. These readings cover only the executing process, not its descendants; `active_phases` is always present and empty
when nothing is in flight. Raw observations only, per the same "no computed
healthy bool" rule as the rest of this verb — attributing severity to a given
CPU/RSS number is the caller's judgment, not this verb's.

## `comm.quiet` — bounded background deferral

`comm.quiet(ttl_secs=30)` requests a cooperative quiet window in the executing
process and returns `{quiet_until: "<RFC3339 UTC deadline>"}`. The required
`ttl_secs` parameter must be an integer from 1 through 300. Canonical dispatch
normalizes whole-valued JSON numbers such as `1.0` to integers before validation;
fractional values such as `1.5` are refused. Missing, null,
non-integer, zero, negative, excessive and unknown parameters refuse before
changing quiet state. In shared mode, the caller must be the configured process
operator. Ordinary Gate policy still applies. The request is classified as
`Write` and retains normal dispatch audit behavior.

Concurrent or repeated requests keep the later of the current monotonic deadline
and `now + ttl_secs` up to 15 minutes of continuous quiet. At the cap, quiet
expires and background work has a 60-second interval before a new quiet window
can start. An earlier expiry resets the 15-minute allowance after 60 seconds
without quiet. Both intervals use a monotonic clock.

The full `comm.health` response reports these process-wide fields under `resource`.

| Field                  | Value                                                                                  |
| ---------------------- | -------------------------------------------------------------------------------------- |
| `quiet_until`          | The active window's RFC 3339 UTC deadline, or `null` when quiet is inactive.           |
| `quiet_retry_at`       | The next eligible RFC 3339 UTC time when the continuous cap blocks renewal, or `null`. |
| `quiet_refusal_reason` | `continuous_quiet_limit` when the continuous cap blocks renewal, or `null`.            |

An explicit request controls the executing process across its runtime instances
and namespaces. Namespace selection does not grant control of the quiet window.
Normal forwarding applies it in the daemon; an in-process composition applies
it in that process. It is not persisted and does not coordinate other daemons.
The handler does not acquire a background-work permit or a database writer for
the deadline itself. Configured ordinary audit may write, and an audit failure
after handler execution does not roll back the deadline; an error response alone
is therefore not proof that the request had no effect.

Warm and maintenance supervisors wait before entering a new producer. KG and
Knowledge background embedding also wait immediately before inference, and
Knowledge snapshot warming waits before its warm attempt while retaining its
single-flight claim. Waits respond to cancellation or daemon shutdown and
recheck renewals. An already-running memory attempt may finish while retaining
its existing model guard. Foreground requests, finalization, channel delivery,
session ingestion and mmap freshness watchers continue. In-flight SQL,
inference and blocking ANN builds are not suspended; quiet is not a guarantee
of zero CPU activity or a host-wide contention lock.
