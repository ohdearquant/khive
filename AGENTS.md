# khive — Agent Usage Guide

This file is for AI agents (and the humans configuring them) using khive as the research runtime.

khive gives your agent:

1. **A knowledge graph** — typed entities + edges you build as you work
2. **Notes** — observations, insights, questions, decisions, references that persist across sessions
3. **Pattern matching queries** — GQL/SPARQL traverse over the graph
4. **Task management** — GTD lifecycle (inbox → next → active → done)
5. **Memory** — salience- and decay-weighted recall across sessions
6. **Communication** — namespaced message passing between agents
7. **Scheduling** — time-triggered reminders and future verb dispatch
8. **Knowledge corpus** — atom/domain CRUD, FTS + embedding search, compose briefings
9. **Brain** — Bayesian profile tuning from feedback signals
10. **Session** — persist and resume agent-session records

Linked packs other than telemetry load by default; discover the exact loaded surface with
`request(ops="verbs()")`. The `git` pack contributes the `git.digest` verb plus the
commit/issue/pull_request provenance note kinds
and a batch ingester, and four write verbs, `git.commit` / `git.branch` / `git.update_ref` / `git.push`
(ADR-108), that shell to system git with hardened, allowlisted argv construction — no
tag/merge/checkout/pull/fetch, no force-push under any argument combination; the `code`
pack contributes `code.list`, `code.search`, and `code.deps` for registered-map reads
(ADR-139), plus `code.ingest` (L1 manifest + L1.5 import-scan source ingestion
into a dedicated map database, ADR-085 Amendment 2); its `finding` note kind is still
written only through the `kkernel code-ingest` admin CLI path (ADR-085 D1, Amendment 3);
the `workspace` pack contributes zero verbs, adding only the `workspace` entity kind and
`contains` endpoint rules to git/gtd/session notes (#873); the `blob` pack contributes
nine verbs, `blob.put` / `blob.get` / `blob.stat` plus `blob.begin` / `blob.put_part` /
`blob.commit` / `blob.abort`, and `blob.import` / `blob.export`, over content-addressed
storage, staged uploads, and opt-in local file transfers.

If you're working on khive itself (writing code in this repo), see `CLAUDE.md` instead.

---

## Core verbs

All verbs are dispatched through a single MCP tool, `request`, which accepts a function-call DSL
or JSON form ([ADR-016](docs/adr/ADR-016-request-dsl.md),
[ADR-027](docs/adr/ADR-027-dynamic-pack-loading.md)). Verb semantics and namespace contract are
defined in [ADR-023](docs/adr/ADR-023-declarative-pack-format.md).

### KG pack — 31 verbs (bare names, no prefix, plus the `stream` sub-namespace)

| Verb              | What it does                                                                                                                                                                                                                                                                                                                                                                                                                                                          | When to use                                                                 |
| ----------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------- |
| `create`          | Add a new entity or note; never reuses by name (`create` is not an upsert); a note `key` gives an exact-payload retry a safe minimal receipt instead of a duplicate                                                                                                                                                                                                                                                                                                   | New record creation after caller-side entity resolution                     |
| `attach`          | Add or replace a role-keyed attachment on an existing entity or note; accepts base64 bytes and optional media type.                                                                                                                                                                                                                                                                                                                                                   | Store a rendition of the record's own content                               |
| `get`             | Fetch any record by UUID (auto-detects type)                                                                                                                                                                                                                                                                                                                                                                                                                          | When you have a UUID and need the full record                               |
| `search`          | Text + semantic search over entities or notes                                                                                                                                                                                                                                                                                                                                                                                                                         | Finding things by content similarity                                        |
| `list`            | Structured filtering (by kind, tags, etc.)                                                                                                                                                                                                                                                                                                                                                                                                                            | Browsing a category or namespace                                            |
| `stats`           | Entity/edge/note/event counts, with a `count_scope` object (`namespaces: caller_visible`, `rows: live_only`) stating what they range over                                                                                                                                                                                                                                                                                                                             | Dashboard, health check                                                     |
| `count`           | Count stored events grouped by verb, kind or actor                                                                                                                                                                                                                                                                                                                                                                                                                    | Inspect event activity                                                      |
| `schema`          | Report the loaded vocabulary and declared endpoint matrix with counts and a content hash                                                                                                                                                                                                                                                                                                                                                                              | Inspect the active schema                                                   |
| `update`          | Patch properties, tags, or content (by UUID)                                                                                                                                                                                                                                                                                                                                                                                                                          | Correcting or enriching an existing record                                  |
| `delete`          | Soft-delete (or hard-delete) a record (by UUID)                                                                                                                                                                                                                                                                                                                                                                                                                       | Removing stale or incorrect data                                            |
| `restore`         | Restore a caller-owned soft-deleted entity, note, or edge (by UUID); a live record is an idempotent no-op                                                                                                                                                                                                                                                                                                                                                             | Undoing a soft delete                                                       |
| `merge`           | Deduplicate two entities or two notes into one                                                                                                                                                                                                                                                                                                                                                                                                                        | "LoRA" and "Low-Rank Adaptation" are the same concept                       |
| `link`            | Connect two nodes with a typed relation                                                                                                                                                                                                                                                                                                                                                                                                                               | When relationships emerge from research                                     |
| `neighbors`       | Immediate neighbors of a node                                                                                                                                                                                                                                                                                                                                                                                                                                         | "What connects to this entity?"                                             |
| `traverse`        | Bounded multi-hop BFS (≤100 roots, depth ≤10, finite result/work/time budgets)                                                                                                                                                                                                                                                                                                                                                                                        | Structural context — lineages, paths, clusters                              |
| `query`           | GQL/SPARQL query string → SQL                                                                                                                                                                                                                                                                                                                                                                                                                                         | Complex pattern matching over the graph                                     |
| `stream.append`   | Append one immutable JSON record with a dense per-stream sequence                                                                                                                                                                                                                                                                                                                                                                                                     | Write to an ordered stream                                                  |
| `stream.read`     | Read retained entries after an exclusive sequence with the stream floor, head and continuation                                                                                                                                                                                                                                                                                                                                                                        | Page through an ordered stream                                              |
| `stream.stat`     | Read a stream count, floor and head sequence in one snapshot                                                                                                                                                                                                                                                                                                                                                                                                          | Inspect a stream                                                            |
| `stream.truncate` | Hard-delete an idempotent stream prefix while retaining its floor and sequence head                                                                                                                                                                                                                                                                                                                                                                                   | Trim an ordered stream prefix                                               |
| `stream.batch`    | Run stream appends and keyed writes in one request, with optional atomic fencing                                                                                                                                                                                                                                                                                                                                                                                      | Coordinate a batch of stream writes                                         |
| `propose`         | Create an event-sourced change proposal                                                                                                                                                                                                                                                                                                                                                                                                                               | Staging changes for review before apply                                     |
| `review`          | Approve or reject a proposal                                                                                                                                                                                                                                                                                                                                                                                                                                          | Gating changes through a review workflow                                    |
| `apply_changeset` | Land one canonical NDJSON change-set as one ordered writer transaction: each operation's captured preimage is checked against the live record before it writes, and the first refusal rolls back the whole unit                                                                                                                                                                                                                                                       | Applying a change-set produced by staging or review (`kkernel kg apply`)    |
| `withdraw`        | Cancel an open proposal                                                                                                                                                                                                                                                                                                                                                                                                                                               | Abandoning a staged change                                                  |
| `resolve`         | Resolve natural-language references to ids (id passthrough, recent-ring, hybrid search fallback)                                                                                                                                                                                                                                                                                                                                                                      | Turning a fuzzy reference ("the old record") into an id before acting       |
| `verbs`           | List all registered verbs on this server                                                                                                                                                                                                                                                                                                                                                                                                                              | Discovery — see what's available                                            |
| `context`         | Entity-anchored graph context in one call (anchors + 1-2 hop expansion, budget-packed)                                                                                                                                                                                                                                                                                                                                                                                | Feeding an agent "everything relevant near X" in one call — see ADR-089     |
| `whoami`          | Report the caller identity and namespace scope already resolved for this request                                                                                                                                                                                                                                                                                                                                                                                      | Confirm attribution without exposing tokens or credentials                  |
| `scan`            | Would the secret gate refuse this note body, which detector, which field, and the exact refusal text, without a write                                                                                                                                                                                                                                                                                                                                                 | Preflight a body before spending a write on it                              |
| `db_diagnostics`  | Reader/writer-contention, graph-edge integrity, FTS5 segment/maintenance, and WAL/checkpoint operator diagnostics: reader admission/route/timeout/hold evidence, aggregate and class-specific writer acquisition counters, pooled checkout timeouts, audit failures, duplicate edge-ID and list-ledger counts, bounded one-row FTS structure readings, PASSIVE probe, WAL size, holder census (probe may backfill WAL frames — normal checkpoint I/O, never TRUNCATE) | Diagnosing reader/writer stalls, legacy edge/index integrity, or WAL growth |

`get`, `update`, `delete` are by-ID — they auto-detect whether the record is an entity, note, or
edge. The `id` parameter is resolved in three steps: (1) a complete UUID spelling accepted by the
parameter is parsed directly; (2) otherwise an 8-or-more undashed hex string enters a normalized
short-ID prefix lookup, where zero or multiple matches fail explicitly; (3) anything else falls
through to an exact, case-insensitive entity-name lookup. Strict response identifiers use canonical
lowercase dashed UUIDs. `create`, `list`, `search`
take a `kind` discriminant, but accepted values differ per verb: `list` accepts substrate names
(`entity`, `note`, `edge`, `event` per [ADR-022](docs/adr/ADR-022-events-query-surface.md),
`proposal`) plus any pack-registered granular kind (`concept`, `document`, `task`, `observation`,
…); `create` and `search` accept `entity`/`note` and the granular kinds but reject `edge`, `event`,
and `proposal` (proposals are created via `propose` and browsed via `list`, not `create`/`search`).
The registry resolves a granular kind to its substrate.

**Create is not an upsert.** A singleton `create` (top-level `kind`) writes exactly one new entity or
note record and returns its UUID rather than reusing an existing one (a request that also supplies
`edges` additionally writes those edge records, and on a note create `annotates` likewise writes
annotation edges from the new note -- entity creates ignore `annotates`); a bulk `create(items=[...])` carries a
`kind` per item instead of at the top level -- an entity item or a note item, freely mixed, each
validated against its own substrate's field set -- and returns aggregate counts
(`attempted`/`created`/`skipped`/`failed`) plus an index-aligned `results` array (one entry per
item, id present even without `verbose`) -- an empty `items=[]` is accepted and writes nothing.
`atomic` (default true even when omitted) commits every item in one transaction or none; a
rollback surfaces as the call's own error, never a `results` list of partial successes. The one bounded
exception to always writing a new record is a note `create` carrying `key`: an identical replay of a held key returns the existing id with
`created: false` and writes nothing new, while a differing payload under that key still refuses with
`key_conflict` rather than overwriting it (see `docs/adr/ADR-172-versioned-notes-compare-and-set.md` Amendment 6
and `docs/adr/ADR-023-declarative-pack-format.md`).
Entity names are mutable labels, not unique keys. When reuse is intended, call
`resolve` and inspect its per-ref status (`resolved` / `ambiguous` / `not_found` -- lowercase wire
values) (or `search` and inspect the ranked hits), and create only after `not_found` or an
intentional decision to represent a distinct entity. Use `merge` only after establishing that two UUIDs denote the same entity.
`skip_dedup_check` disables the post-create `similar_existing` hint (a hybrid search); it does not
change write semantics. Pass it when you have already resolved the reference, so the create does not
repeat that retrieval. Notes are duplicate-tolerant and
are not resolved by name.

**One exception: a singleton note create that supplies `key`.** `key` is a caller-chosen opaque
identity, scoped to the write namespace and the note's canonical kind, at most 512 UTF-8 bytes with
no U+0000. If no live note currently holds that key, the write proceeds as an ordinary create and the
response carries `created:true`. If a live note already holds it, the server compares that note's
stored content and properties against the incoming request exactly: content is byte-exact, and
properties compare as typed JSON values after validation, owner normalization, tag merging and any
server-derived fields have run (object member order does not matter; array order, value types and
member presence do; an absent `properties` differs from `{}`). When everything matches and the caller
may learn the holder (the same `list` check that already gates `existing_id`), the request returns
`{id, created:false}` with no new record and no other write. Creation-only fields such as
`name`, `salience`, `embedding_content` and requested `edges`/`annotates` never update the existing
record on that exact match, and an exact match does not require them to be resolvable at all: an
`annotates` target that no longer exists or an embedding model that is not registered still returns
`{id, created:false}` for the existing note, because none of that creation-only work runs once the
match against the live holder is confirmed. A payload that differs in any of those respects,
or an exact match the caller may not learn about, returns `key_conflict`, which discloses the existing
record's id only under that same policy. Unkeyed creates are unaffected by any of
this: repeated calls without `key` always create distinct records, exactly as described above.

```text
request(ops='resolve(refs=["RoPE"], kind="concept", limit=5)')
# Inspect status and candidates. Only then, if distinct or not_found:
# skip_dedup_check=true because resolve already searched -- avoids a redundant post-create hint.
request(ops='create(kind="concept", name="RoPE", description="...", skip_dedup_check=true)')
```

### GTD pack — 9 verbs (`gtd.` prefix, [ADR-019](docs/adr/ADR-019-gtd-pack.md))

| Verb             | What it does                                                   | When to use                              |
| ---------------- | -------------------------------------------------------------- | ---------------------------------------- |
| `gtd.assign`     | Create a task (note with kind=task)                            | New work item, bug, follow-up            |
| `gtd.next`       | List actionable tasks (status=next/active), by priority        | "What should I work on?"                 |
| `gtd.complete`   | Mark a task done or cancelled                                  | Finishing work                           |
| `gtd.tasks`      | Filtered task listing                                          | Browse tasks by status/assignee/priority |
| `gtd.transition` | Explicit lifecycle change (inbox→next→active→done)             | Moving a task through its lifecycle      |
| `gtd.census`     | Count raw task timestamp evidence; optionally page candidates  | Inspect historical task rows             |
| `gtd.counts`     | Count one assignee's tasks by status; optional open tag rows   | Queue size without task bodies           |
| `gtd.repair`     | Preview or explicitly apply exact-observation task corrections | Repair historical task rows              |
| `gtd.revisit`    | Set or clear the revisit date of a waiting or someday task     | Reconsider a parked task later           |

`gtd.repair` is dry-run by default. `apply=true` commits each accepted row with its
mandatory audit entry; it never infers timestamp units or silently changes
ordinary lifecycle state. See [explicit historical task repair](crates/khive-pack-gtd/docs/api/task-repair.md).

`gtd.assign` accepts a full `context_entity_id` to anchor a task to a KG entity. Prefixes are
rejected because this is an explicit stored reference; Agent responses retain its canonical UUID.

Full `gtd.transition` allowed transitions:
`inbox` → next | waiting | someday | active | done | cancelled;
`next` → active | waiting | someday | done | cancelled (skipping `active` with `next -> done` is valid);
`active` → next | waiting | someday | done | cancelled;
`waiting` → next | active | someday | done | cancelled;
`someday` → next | active | done | cancelled;
`done` and `cancelled` are terminal.

`gtd.transition` returns one of two shapes. On a real transition: `{transitioned: true, id, full_id,
from, to, is_terminal, title, priority, assignee, due, audit_persisted}` — `is_terminal: true` when
the task reaches `done` or `cancelled`; `audit_persisted: false` means the state change committed but
its best-effort lifecycle-audit append failed. On an idempotent no-op (the task is already in the
requested status): `{transitioned: false, id, full_id, from, to, note: "already in target status"}` —
the task fields (`title`, `priority`, `assignee`, `due`, `is_terminal`) are omitted. Canonical
dispatch with a caller-supplied transition note additionally returns `note_recorded` and, when that
note write wins its guard, `audit_persisted`; atomic v1 treats every same-status transition as a
mutation-free guarded assertion and does not persist that note. The assertion revalidates the exact
prepare snapshot so an earlier op in the same atomic unit cannot make the no-op stale. Branch on
`transitioned` before reading those fields.

### Memory pack — 7 verbs (`memory.` prefix, [ADR-021](docs/adr/ADR-021-memory-pack.md))

| Verb                      | What it does                                                  | When to use                                         |
| ------------------------- | ------------------------------------------------------------- | --------------------------------------------------- |
| `memory.remember`         | Store a memory with salience and decay                        | Cross-session context, agent state                  |
| `memory.recall`           | Hybrid FTS + vector recall with decay-weighted ranking        | Retrieve what you stored in prior sessions          |
| `memory.feedback`         | Emit explicit feedback on a recalled memory                   | Signal useful/not_useful to tune posteriors         |
| `memory.prune`            | Soft-delete memories below a salience threshold               | Trim low-value memories to prevent unbounded growth |
| `memory.vacuum`           | Run SQLite VACUUM to reclaim space freed by soft-deleted rows | Periodic maintenance after heavy prune runs         |
| `memory.apply_batch`      | Apply a checked chunk of memory rewrites, dry run by default  | Rewrite or consolidate stored memories in bulk      |
| `memory.supersede_census` | Page stored supersede findings without changing records       | Audit stored supersede links, one page at a time    |

`memory.recall` supports `tags` and `tag_mode` ("any"|"all") for tag-based post-filtering.
Its optional `namespace` is an exact-match read override; absent means the caller's normal
visible namespace set.
Every hit carries `full_id`, a canonical dashed UUID that can be passed directly to
the strict `memory.feedback(id=...)` contract across requests. `full_id` is
present under the default `json` output format in any presentation mode; the `auto`
and `table` formats omit it unless the request sets `presentation=verbose`.
The returned relevance score is normalized to [0,1]. The ranking `rank_score` is nominally
[0,1] but can exceed 1.0 by up to 15% when a brain profile applies posterior terms. A served
profile scores with the configured default weights, and a profile created with `local_factor`
multiplies the `rank_score` of rows in the shared `local` namespace by that factor. Typical
production floor: 0.3-0.7.

`memory.feedback` requires the recalled record's full UUID. It rejects prefixes because feedback
must identify one exact record and returns canonical `target_id` so the acknowledgement can be
submitted again unchanged.

### Brain pack — 17 verbs (`brain.` prefix)

| Verb                     | What it does                                                                                    | When to use                                                     |
| ------------------------ | ----------------------------------------------------------------------------------------------- | --------------------------------------------------------------- |
| `brain.event_counts`     | Windowed event counts by kind/actor/verb (+ feedback profile/origin splits, cost totals)        | Flywheel metrics, feedback-coverage reporting, cost attribution |
| `brain.event_page`       | Page stored event rows and payloads in ascending timestamp/ID order, with a continuation cursor | Read the events behind a count, one bounded page at a time      |
| `brain.profiles`         | List profiles (optionally filtered by lifecycle)                                                | See what profiles exist                                         |
| `brain.profile`          | Full detail: metadata, snapshot, state summary                                                  | Inspect a specific profile                                      |
| `brain.create_profile`   | Create a new profile with optional seed priors                                                  | Custom tuning for a new consumer                                |
| `brain.resolve`          | Which profile serves a given consumer context?                                                  | Before recall — check active tuning                             |
| `brain.activate`         | Move a profile to Active; serving reads state per request                                       | Enable active resolution and feedback-driven tuning             |
| `brain.deactivate`       | Move a profile to Inactive and retain state                                                     | Record the inactive lifecycle state without discarding progress |
| `brain.archive`          | Read-only, audit-retained                                                                       | Retire a profile permanently                                    |
| `brain.reset`            | Reset posteriors to priors (preserves event history)                                            | Start tuning fresh                                              |
| `brain.feedback`         | Emit explicit feedback event                                                                    | Rate a recall result as useful/not_useful/wrong                 |
| `brain.auto_feedback`    | Emit caller-attributed feedback for one recall result                                           | Name the judged result and signal after memory.recall           |
| `brain.mark_turn`        | Emit a per-actor `actor_turn` work-unit marker (best-effort)                                    | Once per wake/turn — denominator for discipline ratios          |
| `brain.bind`             | Bind a profile to an actor + consumer                                                           | Route a specific caller to a specific profile                   |
| `brain.unbind`           | Remove a binding                                                                                | Stop routing                                                    |
| `brain.bindings`         | List binding rows                                                                               | Audit profile routing                                           |
| `brain.register_adapter` | Register an adapter integrity record                                                            | Gate adapter composition to the active base-model revision      |

`brain.auto_feedback(namespace=...)` writes and folds feedback only in that exact namespace;
it does not train the default/live namespace's posterior state.
Omitting `signal` is an abstention and emits no feedback event. When `signal` is present, `target_id`
must exactly match `id` or `full_id` on exactly one result object. Equal aliases on the same
object count once; matches across different objects are ambiguous and rejected. The selected
object's non-null `full_id`, when supplied, must be a full UUID and determines canonical
attribution; otherwise `id` is resolved. Default JSON recall results can be forwarded unchanged and judged
using either alias. Rank position never supplies a judgment.
`signal="unjudged"` records a separate `feedback_unjudged` event with available
serve attribution, query, and candidate ids, without changing posterior state.
It requires the same uniquely selected target and never fabricates a default
serving profile. Optional `scorer_run_id` and `serve_ledger_id` must arrive together
and match the serve. Unjudged preserves their grade/dedup budget: a later eligible
`useful`, `not_useful`, or `wrong` auto-feedback judgment using that pair commits
exactly once. Manual `brain.feedback` keeps its existing provenance rules.

### Comm pack — 20 verbs (`comm.` prefix)

| Verb                      | What it does                                                                                                                                         | When to use                                                 |
| ------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------- |
| `comm.send`               | Send a message (optionally threaded)                                                                                                                 | Inter-agent or inter-namespace messaging                    |
| `comm.delivered`          | Confirm the internal inbound sibling for an outbound UUID                                                                                            | Resolve an ambiguous atomic-write outcome                   |
| `comm.transport_status`   | Read sender-local transport status for a full outbound UUID                                                                                          | Inspect pending, recipient receipt, failure or unknown      |
| `comm.inbox`              | Page/filter inbound or caller-authored sent messages; `wait_ms?` enables a bounded long poll; optionally project fields                              | Triage inbox, wait for what's next, or inspect sent history |
| `comm.unread`             | Count-only view of unread inbound messages (no args, no payloads)                                                                                    | Cheap unread check without listing                          |
| `comm.read`               | Fetch one or more **inbound** messages and mark read; `body=false` keeps the acknowledgement-only shape                                              | Read and acknowledge received messages                      |
| `comm.mark_read`          | Named bulk mark-read; optional `atomic=true` makes the cross-message mutation all-or-nothing                                                         | Clear a supplied inbox set without naming ambiguity         |
| `comm.reply`              | Reply to a message (threading linkage)                                                                                                               | Respond in-thread                                           |
| `comm.thread`             | Retrieve full conversation thread                                                                                                                    | Read the whole conversation                                 |
| `comm.topic_open`         | Open a forum topic and write its post 1; every other participant receives the post as an inbound message                                             | Start a numbered discussion among several actors            |
| `comm.post`               | Write the next numbered post to a topic; it reaches every other current participant                                                                  | Add to a forum topic                                        |
| `comm.topic_members`      | Add or remove topic participants under a compare on `member_revision`; the opener stays                                                              | Change who takes part in a topic                            |
| `comm.topics`             | Sweep the caller's forum topics for posts by other participants above its `seen_number`; `ack=true` acknowledges what it returned                    | Catch up on every topic at once                             |
| `comm.health`             | Bounded heartbeat-first channel and quarantine-backlog snapshot with nominal cadence and advisory staleness (no args)                                | Check channel polls and parked messages                     |
| `comm.probe`              | Read-only poll for new inbound message metadata and stale unread count                                                                               | Cheap wake-up check without a full inbox scan               |
| `comm.quiet`              | Defer background warm and maintenance work cooperatively for `ttl_secs` (integer 1–300)                                                              | Request a bounded quiet window                              |
| `comm.suppression_add`    | Add an email suppression entry (address, exact domain, or recipient key); requires `scope`, `kind`, `value`, `source`                                | Record an opt-out or operator block                         |
| `comm.suppression_list`   | List live suppression entries, optionally filtered by `scope` and `kind`                                                                             | Audit what is currently suppressed                          |
| `comm.suppression_remove` | Remove one suppression entry by full UUID; a non-empty `reason` is required, and opt-out sources also need later authenticated same-address evidence | Lift a block with an audit trail                            |
| `comm.withheld_body`      | Read a delivered withheld external message's original bytes, base64-encoded; open to its recipient actor and the maintainer, every call audited      | Recover what a screening rule withheld                      |

`comm.quiet(ttl_secs=30)` returns `{quiet_until: "<RFC3339 UTC>"}`. Requests
combine by the later monotonic deadline, so a shorter request cannot shorten an
active window. `comm.health.resource.quiet_until` is always present and becomes
null on expiry. This is process-wide cooperative deferral; in-flight work,
foreground requests, finalization and shutdown continue. See the
[channel health and quiet reference](crates/khive-pack-comm/docs/api/channel-health.md#commquiet--bounded-background-deferral).

**Inbox shape (ADR-057).** `comm.inbox` is scannable: each entry carries top-level `from`, `to`,
`subject`, `read`, `direction`, and a derived `preview` (whitespace-collapsed, truncated to 80
chars) — triage without a `get` per message. Delivery is actor-addressed: `comm.send(to="lambda:x")`
stamps `from_actor` from the server's configured actor and lands in `x`'s inbox, and `comm.inbox`
returns only messages addressed to you. Set that actor via `--actor` / `KHIVE_ACTOR`; an unset actor
sends and reads as the shared `"local"` party line.

Use `offset=<next_offset>` with otherwise-identical `comm.inbox` arguments until
`next_offset` is null to enumerate a backlog larger than the 200-message page cap without
changing read state. Filters include exact/prefix/excluded sender, inclusive `since`, exclusive
`before`, and case-insensitive `subject_contains`/`content_contains`; time bounds use the
response's top-level `created_at`.

`comm.inbox(box="sent", to_actor="lambda:x", since="...")` lists only the calling actor's
outbound rows; omitting `box` keeps the inbound default. `status` and sender filters are inbox-only.
Both `comm.inbox` and `comm.thread` accept the same strict, non-empty `fields=[...]` projection;
unknown names fail and omission preserves the full message object.

**Inbox long poll.** Pass `wait_ms` (1–30,000) to wait only when the initial
fully filtered page is empty. Existing matches return immediately; new messages
re-run the same actor/status/sender/time/text-filtered query with the same offset,
and the paginated response shape is unchanged. Omit it (or pass `0`) for the
snapshot behavior.

**Mark-read is inbound-only.** `comm.read` fetches a received message and marks it read;
successful results include its subject, content and routing fields unless `body=false`.
Calling it on an outbound
(sent) message returns `read: message <uuid> is outbound; only received (inbound) messages can be
marked as read`. To confirm a sent message was received, read it from the recipient's `comm.inbox`
or `comm.thread`. Pass exactly one of `id` or `ids`; the latter accepts 1-500 IDs and returns
per-item `read`/`mark_error` outcomes plus marked/failed counts. Bulk updates are not atomic across
messages. Prefer `comm.mark_read(ids=[...])` for the unambiguous bulk name; it preserves that
best-effort default, while `atomic=true` validates every target and commits every unique mark in one
transaction or none. If a send/reply returns an `ambiguous` error containing a full `outbound_id`, pass that
UUID to `comm.delivered` before retrying. This checks the atomic pair's internal inbound sibling; it
does not claim later SMTP delivery and cannot help when the whole MCP response is lost before the
caller receives the server-generated UUID.

### Schedule pack — 4 verbs (`schedule.` prefix)

| Verb                | What it does                                  | When to use                                                   |
| ------------------- | --------------------------------------------- | ------------------------------------------------------------- |
| `schedule.remind`   | Deliver a reminder to your inbox at fire time | "Remind me to X at Y"                                         |
| `schedule.schedule` | Schedule a future verb dispatch               | Deferred or cross-actor actions (action is a DSL verb string) |
| `schedule.agenda`   | List upcoming events and ticker liveness      | "What's on the calendar, and is its ticker running?"          |
| `schedule.cancel`   | Cancel a scheduled event                      | Remove a pending reminder/action                              |

### Knowledge pack — 21 verbs (`knowledge.` prefix)

| Verb                       | What it does                                              | When to use                                  |
| -------------------------- | --------------------------------------------------------- | -------------------------------------------- |
| `knowledge.upsert_atoms`   | Bulk insert/update atoms by slug                          | Ingesting knowledge corpus                   |
| `knowledge.upsert_domains` | Bulk insert/update domain groupings                       | Organizing atoms into domains                |
| `knowledge.get`            | Fetch atom/domain by UUID, exact slug, or short prefix    | Read a specific knowledge entry              |
| `knowledge.list`           | Paginated listing of atoms or domains                     | Browse the corpus                            |
| `knowledge.search`         | TF-IDF search with embedding rerank (default on)          | Finding relevant knowledge                   |
| `knowledge.suggest`        | Orient query against domains for composition              | "Which domains cover topic X?"               |
| `knowledge.compose`        | Compose a markdown briefing from selected atoms/domains   | Build a context briefing for an agent        |
| `knowledge.edit`           | Upsert sections for an atom                               | Update part of an atom without wiping others |
| `knowledge.import`         | Ingest markdown files as atoms                            | Batch import from filesystem                 |
| `knowledge.export`         | Deterministic JSONL snapshot of one namespace's corpus    | Back up or hand off a corpus                 |
| `knowledge.delete_atoms`   | Soft-delete atoms by slug or ID                           | Retire stale knowledge                       |
| `knowledge.stats`          | Corpus statistics: atom/domain/coverage counts            | Health check                                 |
| `knowledge.lint`           | Visible graph hygiene rules, statistics and guarded fixes | Inspect graph health and prepare repairs     |
| `knowledge.index`          | Backfill embeddings + FTS                                 | After bulk import or reindex                 |
| `knowledge.fold`           | Budget-constrained knapsack selection                     | Token-aware subset picking                   |
| `knowledge.challenge`      | Mark a section as disputed                                | Flag incorrect content                       |
| `knowledge.adjudicate`     | Resolve a disputed section                                | Accept or reject a challenge                 |
| `knowledge.learn`          | Register a concept entity with domain/tags                | Quick concept creation                       |
| `knowledge.cite`           | Link concept → paper/person/org (introduced_by edge)      | Attribution                                  |
| `knowledge.topic`          | List concepts by domain or free-text                      | Explore the concept graph                    |
| `knowledge.feedback`       | Route feedback to brain for knowledge recall tuning       | Signal useful/not_useful on compose results  |

`knowledge.search` supports `decompose=true` for multi-concept query splitting (avoids FTS edge
cases). Scores are normalized to [0,1] when `rerank` is active (default).
`knowledge.compose(namespace=...)` uses that exact namespace for corpus, section, KG-blend, and
brain-profile weight reads, including its namespace-keyed Tier-3 fallback; absent preserves the
caller-token default.
`knowledge.get` resolves a full UUID first; for non-UUID input, an exact slug in the caller
namespace wins before unique 8+ hex-prefix resolution. UUID and prefix reads are
namespace-agnostic under ADR-007.
Pass `kind=` (`"atom"` or `"domain"`) to filter by result type; `type=` is accepted as a legacy
alias. `knowledge.list` accepts the same `kind=`/`type=` discriminant.

`knowledge.edit` takes `sections=[{section_type, content, heading?, sort_order?}]`. `section_type`
is a **closed enum** — valid values: `overview` | `core_model` | `boundary_conditions` |
`formalism` | `operational_guidance` | `examples` | `failure_modes` | `expert_lens`. Content
must be **at least 80 characters**. Shorter content or an unrecognized `section_type` (including
the retired `references` and `other`) returns a validation error listing the valid values.

### Session pack — 7 verbs (`session.` prefix)

| Verb             | What it does                                      | When to use                                                    |
| ---------------- | ------------------------------------------------- | -------------------------------------------------------------- |
| `session.store`  | Persist an agent-session record as a session note | Checkpoint/save a completed session                            |
| `session.list`   | List stored sessions, newest first                | "What sessions have I run?"                                    |
| `session.resume` | Fetch one session's full content by UUID/prefix   | Continue or reference a specific session                       |
| `session.export` | Serialize one session as JSON or markdown         | Share or archive a session outside khive                       |
| `session.search` | Search scoped mirrored transcript text (gated)    | After transcript deletion and continuity support are available |
| `session.stats`  | Database-wide session store rows and sizes        | Inspect mirror storage before maintenance                      |
| `session.vacuum` | Compact the SQLite database                       | Reclaim pages after deletes                                    |

Each `session.list` summary carries `full_id`, the canonical UUID to reuse with
`session.resume` or `session.export`. Presentation mode does not remove it; the
`auto` and `table` output formats do, unless the request sets
`presentation=verbose`.

### How to call a verb

Wrap the verb call in `request(ops="…")`:

```text
request(ops="create(kind=\"entity\", entity_kind=\"concept\", name=\"LoRA\")")
request(ops="search(kind=\"entity\", query=\"memory efficient attention\")")
request(ops="link(source_id=\"<u>\", target_id=\"<v>\", relation=\"extends\", weight=0.9)")
```

Run several ops in parallel by passing a batch:

```text
request(ops="[create(kind=\"entity\", entity_kind=\"concept\", name=\"A\"), create(kind=\"entity\", entity_kind=\"concept\", name=\"B\")]")
```

JSON form is equivalent (use this when the DSL string would be hard to escape):

```text
request(ops="[{\"tool\":\"create\",\"args\":{\"kind\":\"entity\",\"entity_kind\":\"concept\",\"name\":\"LoRA\"}}]")
```

Ops in a batch run in parallel and have no ordering guarantee. If op B depends on op A's output
(e.g. create-then-link), chain them with `|` instead (see _Efficient batching and round-trip reduction_ below).

**Deferred (not yet available):**

- `create(supersedes=<old-id>)` parameter shortcut — this convenience form (which would atomically
  create a new record and add a `supersedes` edge to the old one) is not yet in the wire surface.
  Use two ops, which you can run as one chained call: `create(...) | link(..., relation="supersedes")`.

### Efficient batching and round-trip reduction

Every `request` call is one round trip, and the server keeps a warm daemon between calls (see
_Daemon and warm startup_). Folding work into fewer calls cuts both the per-call round trip and
repeated access to that warm state. Two forms do this: a parallel batch for independent ops, and a
sequential chain for dependent ops.

Batch independent ops with `[ … ]`. They run in parallel, each returns its own `ok`/`error` so one
failure does not abort the rest, and the limit is 100 ops per batch. Orient at session start in one
call instead of three:

```text
request(ops="[gtd.next(limit=10), gtd.tasks(status=\"active\"), comm.inbox(limit=10)]")
```

The response carries each op's result alongside a `summary` with `total`, `succeeded`, and `failed`.

Chain dependent ops with `|` and `$prev`. When one op needs the previous op's output, separate them
with `|` and reference the prior result with `$prev`. A chain runs sequentially and skips the
remaining ops if a step fails. This collapses create-then-link into a single call:

```text
request(ops="create(kind=\"concept\", name=\"LoRA\") | link(source_id=$prev.id, target_id=\"<uuid>\", relation=\"extends\")")
```

`$prev` reads fields by dotted path and arrays by index, such as `$prev.id` or `$prev[0].id`.
Reference the field the previous verb actually returns; create, remember, and the other write verbs
return the new record's `id`. Recording a corrected memory and marking the old one superseded is then
one call:

```text
request(ops="memory.remember(content=\"corrected fact\", salience=0.8) | link(source_id=$prev.id, target_id=\"<old-uuid>\", relation=\"supersedes\")")
```

`$prev` refers to the immediately preceding op only. In a three-op chain `A | B | C`, the `$prev` in
`C` is `B`'s result, not `A`'s; there is no multi-step back-reference. If `C` needs a value from `A`,
split the work into two `request` calls.

The two forms cannot be combined in one `request`, and the JSON op form does not support `$prev`:

| Situation                       | Use                        | Note                                                                                  |
| ------------------------------- | -------------------------- | ------------------------------------------------------------------------------------- |
| Ops are independent             | batch `[a(), b()]`         | parallel, up to 100 ops                                                               |
| Op B needs op A's result        | chain `a() \| b(…=$prev…)` | sequential, aborts on failure                                                         |
| Two writes to the same record   | chain, not batch           | conflicting same-record writes get per-op errors and are skipped; other ops still run |
| Discovering a verb's parameters | `verb(help=true)`          | returns the parameter schema without running                                          |

Mixing `,` and `|` at the top level of one `request` is rejected, as is `$prev` inside the JSON op
form. Use the function-call form shown above for chaining.

When one workload contains independent ops alongside a dependent chain, split it into exactly two
calls:

```text
request(ops="[create(kind=\"concept\", name=\"Independent A\"), create(kind=\"concept\", name=\"Independent B\")]")
request(ops="create(kind=\"concept\", name=\"Dependent\") | link(source_id=$prev.id, target_id=\"<existing-uuid>\", relation=\"extends\")")
```

These calls are independent and may run in either order. `$prev` is scoped to the second call's
chain and never crosses a `request` boundary.

### Output format

The `request` envelope accepts a `format` parameter that controls how the response is serialized
([ADR-078](docs/adr/ADR-078-output-format-shape-aware-rendering.md)):

| Value   | Description                                                                                                                                                                                      | Default for                                                        |
| ------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------ |
| `json`  | Compact JSON (`serde_json::to_string`). Lossless, parseable. The redundancy-drop in Agent presentation mode (properties dedup, `namespace=local` elision) already removes most duplicated bytes. | **all surfaces** (MCP `request`, `kkernel exec`, CLI, CI, scripts) |
| `auto`  | Shape-aware: markdown table for record arrays, flat key-value block for single records, compact JSON fallback. Lossy view (cells truncated ~120 chars).                                          | (opt-in)                                                           |
| `table` | Force markdown table regardless of shape. Lossy view.                                                                                                                                            | (opt-in)                                                           |

The format axis is `Json | Auto | Table` (three values). YAML was measured and dropped: minimal-YAML
costs ~11-17% more tokens than compact JSON for record arrays, so it never beats the default.

```text
# Default is compact json everywhere — parseable, lossless, $prev-safe
request(ops="gtd.tasks(limit=10)")

# Opt into a markdown table when an agent is reading (not parsing) the output
request(ops="gtd.tasks(limit=10)", format="auto")
```

`format=json` (the default) is the machine contract: any caller that chains `$prev`, parses the
response, or runs in a test harness gets it for free. `format=auto`/`table` are an opt-in token-lean
_view_ for agents reading rather than parsing — they truncate long cells and are not round-trippable.
In a compounded request (batch/chain) the format applies **per-op** to each op's `result`; the
`results`/`summary` envelope stays compact JSON, and error entries are never reformatted. The
per-op override is `format_per_op` (mirrors `presentation_per_op`). Verbs whose policy is
AlwaysVerbose (`get`, `link`, `query`, `traverse`, `neighbors`, `brain.feedback`,
`memory.feedback`, `comm.delivered`) are exempt from
the redundancy-drop even under `auto`/`table`, so agents still get their full output.

A successful per-op envelope may also include transport-owned `advisories` beside `result`.
These warnings do not change the verb result or batch summary and are never presentation- or
format-transformed. In particular, a read-only snapshot inspection returns the normal result plus
`audit_persistence_skipped_read_only` so callers know its dispatch audit event was not durable.

**Precedence** (ADR-078 §2, highest to lowest):

1. Per-call `format` on the `request` envelope, or `kkernel exec --output-format <json|auto|table>`
2. `KHIVE_OUTPUT_FORMAT` env var
3. `[runtime] default_output_format` in `khive.toml`
4. Builtin `json`

A deployment that wants the lean view everywhere sets `[runtime] default_output_format = "auto"` once;
product/cloud surfaces leave the default `json`. Unknown values (e.g. `yaml`) warn and fall back to
the next tier. `kkernel exec` honors all four tiers, including the TOML tier on its in-process path.

### Notes vs entities

- **Entities** = things in the world: concepts, papers, people, projects, datasets, orgs,
  artifacts, services. Graph nodes with typed edges between them.
- **Notes** = your observations about the world: what you noticed, concluded, decided, asked, cited.
  Temporal records with salience and optional graph edges (via `annotates`).

Use `create(kind="entity", entity_kind="concept", ...)` for entities.
Use `create(kind="note", note_kind="observation", ...)` for notes.

---

## The 9 entity kinds (closed set — [ADR-001](docs/adr/ADR-001-entity-kind-taxonomy.md), [ADR-048](docs/adr/ADR-048-knowledge-section-profiles.md))

| Kind       | What it represents                                                         |
| ---------- | -------------------------------------------------------------------------- |
| `concept`  | Algorithms, techniques, architectures, theories, models                    |
| `document` | Papers, preprints, technical reports, blog posts, books                    |
| `dataset`  | Benchmarks, corpora, evaluation sets                                       |
| `project`  | Codebases, libraries, tools, frameworks                                    |
| `person`   | Researchers, engineers, authors                                            |
| `org`      | Labs, companies, institutions                                              |
| `artifact` | Binaries, model checkpoints, Docker images, packages                       |
| `service`  | APIs, hosted endpoints, SaaS products                                      |
| `resource` | Actionable content agents consume: atoms, domains, skills, tools, runbooks |

`concept` is the default. Use `properties` for finer distinctions (`type: "paper"`,
`domain: "attention"`, `status: "implemented"`).

---

## The 5 note kinds (closed set — [ADR-013](docs/adr/ADR-013-note-kind-taxonomy.md))

| Kind          | What it records                               |
| ------------- | --------------------------------------------- |
| `observation` | An empirical capture — what you noticed       |
| `insight`     | A synthetic conclusion from observations      |
| `question`    | An open inquiry or research direction         |
| `decision`    | A committed choice with rationale             |
| `reference`   | An external pointer with context (paper, URL) |

`observation` is the default. Notes can annotate entities via `create(kind="note",
annotates=[entity_id], ...)`.

---

## The 20-relation ontology (closed set — [ADR-002](docs/adr/ADR-002-edge-ontology.md) base 15; [ADR-055](docs/adr/ADR-055-epistemic-edge-relations.md) +2 epistemic; [ADR-191](docs/adr/ADR-191-web-pack-ontology-and-operations.md) `links_to`; [ADR-196](docs/adr/ADR-196-located-in-relation.md) `located_in`; [ADR-197](docs/adr/ADR-197-owns-relation.md) `owns`)

When you `link` nodes, use ONLY these relations:

### Structure

- `contains` — parent → child (system contains module)
- `part_of` — inverse of contains
- `instance_of` — specific is a case of general
- `links_to` — a document references another document (document → document)
- `located_in` — the source occupies, or is manifested in, the target without being a part of it (a finding in an organ); concept → concept

### Derivation

- `extends` — child builds on parent (Flash Causal extends Flash Tiled)
- `variant_of` — A is a modified version of B (QLoRA variant_of LoRA)
- `introduced_by` — concept first described in paper / by person or org; document authorship
- `supersedes` — new replaces old entirely

### Provenance

- `derived_from` — output derived from input (artifact from dataset, document, etc.)

### Temporal

- `precedes` — earlier comes before later (document → document, dataset → dataset, etc.)

### Dependency

- `depends_on` — consumer needs dependency at runtime/build
- `enables` — prerequisite makes outcome possible

### Implementation

- `implements` — code realizes algorithm/concept

### Lateral

- `competes_with` — alternative approaches
- `composed_with` — used together in a system

### Annotation

- `annotates` — a note observes/comments on an entity (or another note)

### Epistemic

- `supports` — evidence for a claim (evidence → claim; weight = strength); same-substrate
- `refutes` — evidence against a claim (evidence → claim; weight = strength); same-substrate

### Ownership

- `owns` — owner → owned; person → org or org → org in the base contract. The edge
  states a current whole or partial holding, not membership or control. `weight` is
  confidence; stake size belongs in conventional metadata (`pct`, `class`, `as_of`,
  `valid_from`, or `by_class` for multiple classes). Ownership is not transitive.

**Why closed**: a sparse ontology stays queryable. Ad-hoc relations (`uses`, `related_to`,
`loaded_by`) fragment the graph and make traversal useless. If your relationship doesn't fit, it's
probably a property on the entity, not an edge.

---

<!-- BEGIN GENERATED TAXONOMY -->

## Loaded taxonomy (generated)

Generated from `schema()` with the binary's default pack selection. Custom pack selections
can change the vocabulary and endpoint rules; inspect `schema()` on that server.

Regenerate with `python3 scripts/generate-taxonomy.py --kkernel <path> --write`.

Contract version: `8908903438d679c70a5b3cefef1cb67f0ca3643cf4ab2f82e24ab16788f1ed99`.

Loaded packs: `agent`, `blob`, `brain`, `charter`, `code`, `comm`, `exec`, `formal`, `forms`, `git`, `gtd`, `kg`, `knowledge`, `memory`, `moodboard`, `operation`, `projects`, `schedule`, `session`, `tool`, `web`, `workspace`.

### Entity kinds (10)

- `artifact`
- `concept`
- `dataset`
- `document`
- `org`
- `person`
- `project`
- `resource`
- `service`
- `workspace`

### Note kinds (16)

- `channel_health`
- `commit`
- `decision`
- `finding`
- `head`
- `insight`
- `issue`
- `memory`
- `message`
- `observation`
- `pull_request`
- `question`
- `reference`
- `scheduled_event`
- `session`
- `task`

### Edge relations (20)

- `annotates`
- `competes_with`
- `composed_with`
- `contains`
- `depends_on`
- `derived_from`
- `enables`
- `extends`
- `implements`
- `instance_of`
- `introduced_by`
- `links_to`
- `located_in`
- `owns`
- `part_of`
- `precedes`
- `refutes`
- `supersedes`
- `supports`
- `variant_of`

### Endpoint rules (163)

`base` names a base rule; `pack:NAME` names the pack that declares an additional rule.
`*` is a literal wildcard. An absent entity type (—) imposes no subtype restriction.
Duplicate declarations are retained.

| Origin           | Source substrate | Source kind | Source entity type | Relation        | Target substrate | Target kind    | Target entity type |
| ---------------- | ---------------- | ----------- | ------------------ | --------------- | ---------------- | -------------- | ------------------ |
| `base`           | `entity`         | `*`         | —                  | `instance_of`   | `entity`         | `concept`      | —                  |
| `base`           | `entity`         | `artifact`  | —                  | `depends_on`    | `entity`         | `project`      | —                  |
| `base`           | `entity`         | `artifact`  | —                  | `depends_on`    | `entity`         | `service`      | —                  |
| `base`           | `entity`         | `artifact`  | —                  | `derived_from`  | `entity`         | `artifact`     | —                  |
| `base`           | `entity`         | `artifact`  | —                  | `derived_from`  | `entity`         | `dataset`      | —                  |
| `base`           | `entity`         | `artifact`  | —                  | `derived_from`  | `entity`         | `document`     | —                  |
| `base`           | `entity`         | `artifact`  | —                  | `derived_from`  | `entity`         | `project`      | —                  |
| `base`           | `entity`         | `artifact`  | —                  | `implements`    | `entity`         | `concept`      | —                  |
| `base`           | `entity`         | `artifact`  | —                  | `introduced_by` | `entity`         | `document`     | —                  |
| `base`           | `entity`         | `artifact`  | —                  | `precedes`      | `entity`         | `artifact`     | —                  |
| `base`           | `entity`         | `artifact`  | —                  | `refutes`       | `entity`         | `concept`      | —                  |
| `base`           | `entity`         | `artifact`  | —                  | `supersedes`    | `entity`         | `artifact`     | —                  |
| `base`           | `entity`         | `artifact`  | —                  | `supports`      | `entity`         | `concept`      | —                  |
| `base`           | `entity`         | `artifact`  | —                  | `variant_of`    | `entity`         | `artifact`     | —                  |
| `base`           | `entity`         | `concept`   | —                  | `competes_with` | `entity`         | `concept`      | —                  |
| `base`           | `entity`         | `concept`   | —                  | `composed_with` | `entity`         | `concept`      | —                  |
| `base`           | `entity`         | `concept`   | —                  | `contains`      | `entity`         | `concept`      | —                  |
| `base`           | `entity`         | `concept`   | —                  | `enables`       | `entity`         | `concept`      | —                  |
| `base`           | `entity`         | `concept`   | —                  | `extends`       | `entity`         | `concept`      | —                  |
| `base`           | `entity`         | `concept`   | —                  | `introduced_by` | `entity`         | `document`     | —                  |
| `base`           | `entity`         | `concept`   | —                  | `introduced_by` | `entity`         | `org`          | —                  |
| `base`           | `entity`         | `concept`   | —                  | `introduced_by` | `entity`         | `person`       | —                  |
| `base`           | `entity`         | `concept`   | —                  | `located_in`    | `entity`         | `concept`      | —                  |
| `base`           | `entity`         | `concept`   | —                  | `part_of`       | `entity`         | `concept`      | —                  |
| `base`           | `entity`         | `concept`   | —                  | `refutes`       | `entity`         | `concept`      | —                  |
| `base`           | `entity`         | `concept`   | —                  | `supersedes`    | `entity`         | `concept`      | —                  |
| `base`           | `entity`         | `concept`   | —                  | `supports`      | `entity`         | `concept`      | —                  |
| `base`           | `entity`         | `concept`   | —                  | `variant_of`    | `entity`         | `concept`      | —                  |
| `base`           | `entity`         | `dataset`   | —                  | `enables`       | `entity`         | `concept`      | —                  |
| `base`           | `entity`         | `dataset`   | —                  | `precedes`      | `entity`         | `dataset`      | —                  |
| `base`           | `entity`         | `dataset`   | —                  | `refutes`       | `entity`         | `concept`      | —                  |
| `base`           | `entity`         | `dataset`   | —                  | `supersedes`    | `entity`         | `dataset`      | —                  |
| `base`           | `entity`         | `dataset`   | —                  | `supports`      | `entity`         | `concept`      | —                  |
| `base`           | `entity`         | `document`  | —                  | `depends_on`    | `entity`         | `document`     | —                  |
| `base`           | `entity`         | `document`  | —                  | `derived_from`  | `entity`         | `document`     | —                  |
| `base`           | `entity`         | `document`  | —                  | `introduced_by` | `entity`         | `org`          | —                  |
| `base`           | `entity`         | `document`  | —                  | `introduced_by` | `entity`         | `person`       | —                  |
| `base`           | `entity`         | `document`  | —                  | `links_to`      | `entity`         | `document`     | —                  |
| `base`           | `entity`         | `document`  | —                  | `precedes`      | `entity`         | `document`     | —                  |
| `base`           | `entity`         | `document`  | —                  | `refutes`       | `entity`         | `concept`      | —                  |
| `base`           | `entity`         | `document`  | —                  | `supersedes`    | `entity`         | `document`     | —                  |
| `base`           | `entity`         | `document`  | —                  | `supports`      | `entity`         | `concept`      | —                  |
| `base`           | `entity`         | `org`       | —                  | `competes_with` | `entity`         | `org`          | —                  |
| `base`           | `entity`         | `org`       | —                  | `contains`      | `entity`         | `project`      | —                  |
| `base`           | `entity`         | `org`       | —                  | `contains`      | `entity`         | `service`      | —                  |
| `base`           | `entity`         | `org`       | —                  | `located_in`    | `entity`         | `concept`      | —                  |
| `base`           | `entity`         | `org`       | —                  | `owns`          | `entity`         | `org`          | —                  |
| `base`           | `entity`         | `person`    | —                  | `owns`          | `entity`         | `org`          | —                  |
| `base`           | `entity`         | `project`   | —                  | `competes_with` | `entity`         | `project`      | —                  |
| `base`           | `entity`         | `project`   | —                  | `composed_with` | `entity`         | `project`      | —                  |
| `base`           | `entity`         | `project`   | —                  | `contains`      | `entity`         | `artifact`     | —                  |
| `base`           | `entity`         | `project`   | —                  | `contains`      | `entity`         | `project`      | —                  |
| `base`           | `entity`         | `project`   | —                  | `depends_on`    | `entity`         | `project`      | —                  |
| `base`           | `entity`         | `project`   | —                  | `implements`    | `entity`         | `concept`      | —                  |
| `base`           | `entity`         | `project`   | —                  | `introduced_by` | `entity`         | `document`     | —                  |
| `base`           | `entity`         | `project`   | —                  | `part_of`       | `entity`         | `org`          | —                  |
| `base`           | `entity`         | `project`   | —                  | `part_of`       | `entity`         | `project`      | —                  |
| `base`           | `entity`         | `project`   | —                  | `precedes`      | `entity`         | `project`      | —                  |
| `base`           | `entity`         | `service`   | —                  | `competes_with` | `entity`         | `service`      | —                  |
| `base`           | `entity`         | `service`   | —                  | `depends_on`    | `entity`         | `artifact`     | —                  |
| `base`           | `entity`         | `service`   | —                  | `depends_on`    | `entity`         | `dataset`      | —                  |
| `base`           | `entity`         | `service`   | —                  | `depends_on`    | `entity`         | `project`      | —                  |
| `base`           | `entity`         | `service`   | —                  | `depends_on`    | `entity`         | `service`      | —                  |
| `base`           | `entity`         | `service`   | —                  | `enables`       | `entity`         | `concept`      | —                  |
| `base`           | `entity`         | `service`   | —                  | `implements`    | `entity`         | `concept`      | —                  |
| `base`           | `entity`         | `service`   | —                  | `instance_of`   | `entity`         | `project`      | —                  |
| `base`           | `entity`         | `service`   | —                  | `introduced_by` | `entity`         | `document`     | —                  |
| `base`           | `entity`         | `service`   | —                  | `precedes`      | `entity`         | `service`      | —                  |
| `base`           | `entity`         | `service`   | —                  | `supersedes`    | `entity`         | `service`      | —                  |
| `pack:code`      | `entity`         | `concept`   | `datatype`         | `depends_on`    | `entity`         | `concept`      | `datatype`         |
| `pack:code`      | `entity`         | `concept`   | `datatype`         | `depends_on`    | `entity`         | `concept`      | `interface`        |
| `pack:code`      | `entity`         | `concept`   | `datatype`         | `extends`       | `entity`         | `concept`      | `datatype`         |
| `pack:code`      | `entity`         | `concept`   | `datatype`         | `implements`    | `entity`         | `concept`      | —                  |
| `pack:code`      | `entity`         | `concept`   | `datatype`         | `implements`    | `entity`         | `concept`      | `interface`        |
| `pack:code`      | `entity`         | `concept`   | `function`         | `depends_on`    | `entity`         | `concept`      | `datatype`         |
| `pack:code`      | `entity`         | `concept`   | `function`         | `depends_on`    | `entity`         | `concept`      | `function`         |
| `pack:code`      | `entity`         | `concept`   | `function`         | `depends_on`    | `entity`         | `concept`      | `interface`        |
| `pack:code`      | `entity`         | `concept`   | `function`         | `implements`    | `entity`         | `concept`      | —                  |
| `pack:code`      | `entity`         | `concept`   | `interface`        | `depends_on`    | `entity`         | `concept`      | `datatype`         |
| `pack:code`      | `entity`         | `concept`   | `interface`        | `depends_on`    | `entity`         | `concept`      | `interface`        |
| `pack:code`      | `entity`         | `concept`   | `interface`        | `extends`       | `entity`         | `concept`      | `interface`        |
| `pack:code`      | `entity`         | `concept`   | `module`           | `contains`      | `entity`         | `concept`      | `datatype`         |
| `pack:code`      | `entity`         | `concept`   | `module`           | `contains`      | `entity`         | `concept`      | `function`         |
| `pack:code`      | `entity`         | `concept`   | `module`           | `contains`      | `entity`         | `concept`      | `interface`        |
| `pack:code`      | `entity`         | `concept`   | `module`           | `contains`      | `entity`         | `concept`      | `module`           |
| `pack:code`      | `entity`         | `concept`   | `module`           | `depends_on`    | `entity`         | `concept`      | `module`           |
| `pack:code`      | `entity`         | `concept`   | `module`           | `implements`    | `entity`         | `concept`      | —                  |
| `pack:code`      | `entity`         | `project`   | —                  | `contains`      | `entity`         | `concept`      | `datatype`         |
| `pack:code`      | `entity`         | `project`   | —                  | `contains`      | `entity`         | `concept`      | `function`         |
| `pack:code`      | `entity`         | `project`   | —                  | `contains`      | `entity`         | `concept`      | `interface`        |
| `pack:code`      | `entity`         | `project`   | —                  | `contains`      | `entity`         | `concept`      | `module`           |
| `pack:formal`    | `entity`         | `concept`   | `definition`       | `depends_on`    | `entity`         | `concept`      | `axiom`            |
| `pack:formal`    | `entity`         | `concept`   | `definition`       | `depends_on`    | `entity`         | `concept`      | `definition`       |
| `pack:formal`    | `entity`         | `concept`   | `definition`       | `depends_on`    | `entity`         | `concept`      | `structure`        |
| `pack:formal`    | `entity`         | `concept`   | `definition`       | `depends_on`    | `entity`         | `concept`      | `theorem`          |
| `pack:formal`    | `entity`         | `concept`   | `definition`       | `extends`       | `entity`         | `concept`      | `definition`       |
| `pack:formal`    | `entity`         | `concept`   | `definition`       | `variant_of`    | `entity`         | `concept`      | `definition`       |
| `pack:formal`    | `entity`         | `concept`   | `goal`             | `depends_on`    | `entity`         | `concept`      | `axiom`            |
| `pack:formal`    | `entity`         | `concept`   | `goal`             | `depends_on`    | `entity`         | `concept`      | `definition`       |
| `pack:formal`    | `entity`         | `concept`   | `goal`             | `depends_on`    | `entity`         | `concept`      | `structure`        |
| `pack:formal`    | `entity`         | `concept`   | `goal`             | `depends_on`    | `entity`         | `concept`      | `theorem`          |
| `pack:formal`    | `entity`         | `concept`   | `goal`             | `variant_of`    | `entity`         | `concept`      | `definition`       |
| `pack:formal`    | `entity`         | `concept`   | `goal`             | `variant_of`    | `entity`         | `concept`      | `theorem`          |
| `pack:formal`    | `entity`         | `concept`   | `instance`         | `depends_on`    | `entity`         | `concept`      | `definition`       |
| `pack:formal`    | `entity`         | `concept`   | `instance`         | `depends_on`    | `entity`         | `concept`      | `structure`        |
| `pack:formal`    | `entity`         | `concept`   | `instance`         | `instance_of`   | `entity`         | `concept`      | `structure`        |
| `pack:formal`    | `entity`         | `concept`   | `structure`        | `extends`       | `entity`         | `concept`      | `structure`        |
| `pack:formal`    | `entity`         | `concept`   | `theorem`          | `depends_on`    | `entity`         | `concept`      | `axiom`            |
| `pack:formal`    | `entity`         | `concept`   | `theorem`          | `depends_on`    | `entity`         | `concept`      | `definition`       |
| `pack:formal`    | `entity`         | `concept`   | `theorem`          | `depends_on`    | `entity`         | `concept`      | `structure`        |
| `pack:formal`    | `entity`         | `concept`   | `theorem`          | `depends_on`    | `entity`         | `concept`      | `theorem`          |
| `pack:formal`    | `entity`         | `concept`   | `theorem`          | `variant_of`    | `entity`         | `concept`      | `theorem`          |
| `pack:forms`     | `entity`         | `concept`   | `document_type`    | `contains`      | `entity`         | `concept`      | `form`             |
| `pack:forms`     | `entity`         | `concept`   | `field`            | `contains`      | `entity`         | `concept`      | `field`            |
| `pack:forms`     | `entity`         | `concept`   | `field`            | `contains`      | `entity`         | `concept`      | `field_value`      |
| `pack:forms`     | `entity`         | `concept`   | `field_value`      | `competes_with` | `entity`         | `concept`      | `field_value`      |
| `pack:forms`     | `entity`         | `concept`   | `form`             | `competes_with` | `entity`         | `concept`      | `form`             |
| `pack:forms`     | `entity`         | `concept`   | `form`             | `composed_with` | `entity`         | `concept`      | `form`             |
| `pack:forms`     | `entity`         | `concept`   | `form`             | `contains`      | `entity`         | `concept`      | `form_item`        |
| `pack:forms`     | `entity`         | `concept`   | `form`             | `contains`      | `entity`         | `concept`      | `form_section`     |
| `pack:forms`     | `entity`         | `concept`   | `form`             | `contains`      | `entity`         | `concept`      | `form_subject`     |
| `pack:forms`     | `entity`         | `concept`   | `form`             | `depends_on`    | `entity`         | `concept`      | `form`             |
| `pack:forms`     | `entity`         | `concept`   | `form`             | `precedes`      | `entity`         | `concept`      | `form`             |
| `pack:forms`     | `entity`         | `concept`   | `form_issuer`      | `contains`      | `entity`         | `concept`      | `form`             |
| `pack:forms`     | `entity`         | `concept`   | `form_item`        | `links_to`      | `entity`         | `concept`      | `form_item`        |
| `pack:forms`     | `entity`         | `concept`   | `form_item`        | `variant_of`    | `entity`         | `concept`      | `field`            |
| `pack:forms`     | `entity`         | `concept`   | `form_item`        | `variant_of`    | `entity`         | `concept`      | `field_value`      |
| `pack:forms`     | `entity`         | `concept`   | `form_rule`        | `depends_on`    | `entity`         | `concept`      | `field`            |
| `pack:forms`     | `entity`         | `concept`   | `form_rule`        | `depends_on`    | `entity`         | `concept`      | `field_value`      |
| `pack:forms`     | `entity`         | `concept`   | `form_rule`        | `enables`       | `entity`         | `concept`      | `form`             |
| `pack:forms`     | `entity`         | `concept`   | `form_rule`        | `enables`       | `entity`         | `concept`      | `form_item`        |
| `pack:forms`     | `entity`         | `concept`   | `form_rule`        | `enables`       | `entity`         | `concept`      | `form_section`     |
| `pack:forms`     | `entity`         | `concept`   | `form_rule`        | `enables`       | `entity`         | `concept`      | `form_subject`     |
| `pack:forms`     | `entity`         | `concept`   | `form_section`     | `contains`      | `entity`         | `concept`      | `form_item`        |
| `pack:forms`     | `entity`         | `concept`   | `form_section`     | `contains`      | `entity`         | `concept`      | `form_section`     |
| `pack:git`       | `note`           | `commit`    | —                  | `precedes`      | `note`           | `commit`       | —                  |
| `pack:gtd`       | `note`           | `task`      | —                  | `depends_on`    | `note`           | `task`         | —                  |
| `pack:kg`        | `entity`         | `org`       | —                  | `contains`      | `entity`         | `org`          | —                  |
| `pack:kg`        | `entity`         | `org`       | —                  | `depends_on`    | `entity`         | `org`          | —                  |
| `pack:kg`        | `entity`         | `org`       | —                  | `enables`       | `entity`         | `org`          | —                  |
| `pack:kg`        | `entity`         | `org`       | —                  | `part_of`       | `entity`         | `org`          | —                  |
| `pack:kg`        | `entity`         | `org`       | —                  | `precedes`      | `entity`         | `org`          | —                  |
| `pack:kg`        | `entity`         | `person`    | —                  | `instance_of`   | `entity`         | `org`          | —                  |
| `pack:kg`        | `entity`         | `person`    | —                  | `instance_of`   | `entity`         | `project`      | —                  |
| `pack:kg`        | `entity`         | `person`    | —                  | `part_of`       | `entity`         | `org`          | —                  |
| `pack:kg`        | `entity`         | `person`    | —                  | `part_of`       | `entity`         | `project`      | —                  |
| `pack:kg`        | `note`           | `decision`  | —                  | `precedes`      | `note`           | `decision`     | —                  |
| `pack:operation` | `entity`         | `concept`   | `operation_type`   | `contains`      | `entity`         | `concept`      | `requirement`      |
| `pack:operation` | `entity`         | `concept`   | `operation_type`   | `contains`      | `entity`         | `concept`      | `slot`             |
| `pack:operation` | `entity`         | `concept`   | `operation_type`   | `contains`      | `entity`         | `concept`      | `status_word`      |
| `pack:operation` | `entity`         | `concept`   | `operation_type`   | `contains`      | `entity`         | `concept`      | `step_type`        |
| `pack:operation` | `entity`         | `concept`   | `requirement`      | `links_to`      | `entity`         | `concept`      | `field`            |
| `pack:operation` | `entity`         | `concept`   | `requirement`      | `links_to`      | `entity`         | `concept`      | `status_word`      |
| `pack:operation` | `entity`         | `concept`   | `status_word`      | `links_to`      | `entity`         | `concept`      | `step_type`        |
| `pack:operation` | `entity`         | `concept`   | `step_type`        | `contains`      | `entity`         | `concept`      | `requirement`      |
| `pack:operation` | `entity`         | `concept`   | `step_type`        | `links_to`      | `entity`         | `concept`      | `field`            |
| `pack:web`       | `entity`         | `service`   | `site`             | `contains`      | `entity`         | `document`     | `page`             |
| `pack:web`       | `entity`         | `service`   | `site`             | `contains`      | `entity`         | `document`     | `resource`         |
| `pack:workspace` | `entity`         | `workspace` | —                  | `contains`      | `note`           | `commit`       | —                  |
| `pack:workspace` | `entity`         | `workspace` | —                  | `contains`      | `note`           | `issue`        | —                  |
| `pack:workspace` | `entity`         | `workspace` | —                  | `contains`      | `note`           | `pull_request` | —                  |
| `pack:workspace` | `entity`         | `workspace` | —                  | `contains`      | `note`           | `session`      | —                  |
| `pack:workspace` | `entity`         | `workspace` | —                  | `contains`      | `note`           | `task`         | —                  |

<!-- END GENERATED TAXONOMY -->

---

## Tool schemas (required → **bold**, optional → normal)

These are the KG pack verbs. Other packs are documented in their verb tables above.

| Tool             | Fields                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 | Example                                                        |
| ---------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------- |
| `create`         | **kind** (entity\|note, or a granular entity/note kind; not edge/event/proposal), **name** + **entity_kind** for entity, **content** + note_kind for note; entity_type, description, properties, tags, salience, edges (writes typed edges from the new record, either kind), annotates (note only: annotation edges from the new note), skip_dedup_check (bool, default false: skip the post-create `similar_existing` hybrid-search hint). `embedding_content` (note only) overrides the vector-embedding input with a non-empty proper prefix of `content`, for content over an embedder's input cap; stored and FTS-indexed content stay the full `content`. Bulk shape: **items** (array of entity and/or note specs, freely mixed, in place of a top-level kind, capped at 1000). An entity item is **kind** + **name**, optional entity_kind/entity_type/description/properties/tags; a note item is **kind** (a granular note kind, or `"note"` which defaults like singleton create) + **content**, optional note_kind/name/salience/properties/tags. A field belonging to the other substrate, or any unlisted field, fails that item; edges/annotates/fences/per-item embedding overrides are refused on this surface, not ignored. atomic (bool, default true even when omitted: true validates and prepares every item before any write and commits them all in one transaction or none, and a rollback is the call's own error, never a partial `results` list; false parses/validates/commits each item independently in index order, one failure never blocking a sibling); verbose (bool, default false: each `results[]` entry carries the full committed record instead of just id/kind, and entity items are also listed in `entities`). Every bulk response carries `attempted`/`created`/`skipped`(always 0)/`failed` plus an index-aligned **results** array, one entry per item (`{"index":0,"ok":true,"result":{"id":...,"kind":...,"created":true}}` or `{"index":1,"ok":false,"domain_disposition":"not_committed","error":{...}}`; a genuinely ambiguous storage outcome carries `domain_disposition:"unknown"`). Bulk-created entities and notes both skip vector embedding until a subsequent `reindex`. | `{"kind":"entity","entity_kind":"concept","name":"LoRA"}`      |
| `attach`         | **id**, **role**, **bytes** (base64, decoded maximum 64 MiB); media_type. Add or replace a rendition on a live main-backend entity or note.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            | `{"id":"<uuid>","role":"markdown","bytes":"aGVsbG8K"}`         |
| `get`            | **id**: complete UUID, globally unique 8+ undashed hex prefix, or (fallback) an exact primary-namespace entity name. UUID and prefix lookup are namespace-unfiltered under ADR-007; missing or ambiguous prefixes fail explicitly.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     | `{"id":"<uuid>"}`                                              |
| `list`           | **kind** (entity\|edge\|note\|event\|proposal); entity_kind, entity_type, note_kind, tags, source_id, target_id, relations, min_weight, max_weight, limit, offset; event: event_kind, event_kinds; message: thread_id, direction, from, to, read. Offset mode always returns `{"items":[...],"requested_limit":N,"effective_limit":M,"limit_clamped":bool}`; pagers advance `offset` by `items.length`, while `effective_limit` reports the cap rather than a guaranteed row count. Caps are entity 500, note 200, edge 1000, event 1000, proposal 500. `tags` is a case-insensitive OR filter over entity tags or note `properties.tags`. For O(1)-at-depth entity/note/edge walks, start with `after=""`, then pass each prior non-null `next_after` unchanged with identical filters; never use a row `id` as the cursor. Cursor mode uses a substrate-specific items key plus `next_after` and the same limit metadata. Filtered note cursor walks set `scan_incomplete=true` with a continuation cursor when their safety ceiling prevents proving another match; outcome-filtered event offset pages can set `scan_incomplete=true`, in which case a short page is not terminal. For `kind` entity/note/edge/event, rows are the **full stored record** in its verbose shape (`presentation="verbose"`, shape depends on `kind`, full field lists in [docs/guide/api-reference.md](docs/guide/api-reference.md#list--assertive)); notably notes have no top-level `tags` (lives in `properties.tags`) and gain a `lifecycle` field when `properties.status` is set. `proposal` rows are a separate purpose-built projection, not a full record: `{id, proposer, title, status, created_at, updated_at, expiry, last_decision, review_count, approve_count, reject_count}` (verbose shape). Every row of every kind also carries `full_id`, equal to the stored `id`. The default `presentation` is Agent mode, which conditionally drops non-lifecycle nulls/empties and compacts ids/timestamps on the entity/note/edge/event/proposal shapes above, leaving `full_id` whole (`list` is not `AlwaysVerbose`; see [docs/guide/api-reference.md](docs/guide/api-reference.md#list--assertive)).                                   | `{"kind":"entity","entity_kind":"concept","tags":["ml"]}`      |
| `update`         | **id** (UUID); name, description, properties, tags (entity), relation, weight (edge)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   | `{"id":"<uuid>","description":"Updated desc"}`                 |
| `delete`         | **id** (UUID); hard (default: false)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   | `{"id":"<uuid>","hard":true}`                                  |
| `restore`        | **id** (UUID or unique short hex prefix of the tombstone); kind (`entity`\|`note`\|`edge` or a granular kind hint). Refuses when a live note already holds the same namespace/kind/key.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                | `{"id":"<uuid>"}`                                              |
| `merge`          | **into_id**, **from_id**; kind (optional entity\|note or granular hint), strategy (prefer_into\|prefer_from\|union), content_strategy (append\|prefer_into\|prefer_from), dry_run, reason (optional audit text). Supports same-kind entity and note merges and emits the corresponding merge event unless `dry_run=true`. Returns `{kept_id, removed_id, edges_rewired, …}`: no top-level `id` field. Chain as `merge(...) \| link(source_id=$prev.kept_id, …)`, **not** `$prev.id`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   | `{"into_id":"<uuid>","from_id":"<uuid>","reason":"duplicate"}` |
| `search`         | **kind** (entity\|note, or a granular entity/note kind), **query** (text); entity_kind, entity_type, note_kind, tags, include_superseded (note), properties (entity post-filter), min_score, limit. Rows are a narrow ranking projection, **not** the full record: `{id, entity_kind\|note_kind, score, title, snippet}` in verbose shape (`presentation="verbose"`); under the default Agent mode, `entity_kind`/`note_kind`/`title`/`snippet` are omitted entirely (not `null`) when they'd be null, and `id` is shortened. `score` is an implementation-defined ranking value, not a 0-1 similarity, and its construction differs by kind: entities sum `1/(10+rank)` per contributing retrieval leg plus an exact-title-match boost; notes use the same per-leg sum with `k=60` then multiply by a salience-derived weight. Diverges from both `neighbors` and `list`; see [docs/guide/api-reference.md](docs/guide/api-reference.md#search--assertive).                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           | `{"kind":"entity","query":"attention mechanism"}`              |
| `link`           | **source_id**, **target_id**, **relation**; weight (0.0–1.0)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           | `{"source_id":"<A>","target_id":"<B>","relation":"extends"}`   |
| `neighbors`      | **id** (legacy input alias: `node_id`); direction (out\|in\|both), relations, min_weight, limit; `include_entity_type` (bool, default false: when true each neighbor carries its `entity_type` subtype field). Rows are flat, one per edge: `{origin_id, id, edge_id, relation, weight, name?, kind?, entity_type?}`. `name`/`kind`/`entity_type` are **omitted, not null**, when a dangling/bogus neighbor id can't be resolved to any entity or note; a soft-deleted entity neighbor instead produces no row at all (filtered out before the response is built). `kind` is the entity's base kind or the note's note_kind depending on which substrate the neighbor is (no separate substrate field). Diverges from `search` and `list`; see [docs/guide/api-reference.md](docs/guide/api-reference.md#neighbors--assertive).                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        | `{"id":"<uuid>","direction":"both"}`                           |
| `traverse`       | **ids** (UUID list, max 100 raw entries, de-duplicated after resolve; `roots` and `start_ids` remain accepted aliases); max_depth (default 3, max 10), direction (default both), relations, min_weight, limit (non-roots per root, default 100, max 1,000), include_roots (default true), include_properties (bool, default false: when true each path node carries its entity `properties` map). One request shares a 100,000-adjacency-row and 5-second storage-expansion budget across visible namespaces; over-budget calls return no partial paths. Reads use statement-scoped snapshots. Returns exactly one traversal object per distinct root. Resolvable entity and note nodes both carry `name` and `kind`; note names use the same `[kind]` fallback as `neighbors`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        | `{"roots":["<uuid>"],"max_depth":2}`                           |
| `query`          | **query** (GQL or SPARQL string), **read-only**: write-shaped input (SPARQL `INSERT`/`DELETE`/`LOAD`, GQL/Cypher `CREATE`/`DELETE`/`SET`/`MERGE`) is rejected; use `create`, `update`, `link`, `merge`, `delete` to mutate                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             | `{"query":"MATCH (a:concept)-[:extends]->(b) RETURN a"}`       |
| `propose`        | **kind** (entity\|note\|edge), fields for the proposed change. Returns `{id, status, proposer, title}`. Chain as `propose(...) \| review(id=$prev.id, …)`, **not** `$prev.proposal_id`. Nested objects (e.g. `changeset`) are expressible in the function-call DSL using quoted JSON-style keys (`changeset={"kind":"update_entity",...}`); unquoted JS-style keys are rejected. The full JSON batch form also works.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  | `{"kind":"entity","entity_kind":"concept","name":"X"}`         |
| `review`         | **id** (proposal UUID), **decision** (approve\|reject\|comment\|request_changes); comment. Returns `{decision, id, reviewer, status}` (status = new proposal status)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   | `{"id":"<uuid>","decision":"approve"}`                         |
| `withdraw`       | **id** (proposal UUID). Returns `{by, id, status}` with `status: "withdrawn"`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          | `{"id":"<uuid>"}`                                              |
| `resolve`        | **refs** (array of natural-language references: UUID, 8+ hex prefix, exact name, or free text); kind (restricts the hybrid-search fallback stage to an entity kind), limit (max candidates per ref from the hybrid-search fallback, default 5, max 20). Read-only. Returns one per ref: a `status` of `resolved` (with `id`, `confidence`), `ambiguous` (with `candidates`), or `not_found`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            | `{"refs":["the old record","<uuid>"]}`                         |
| `context`        | query and/or **entity_ids** (at least one required); hops (0-2, default 1), budget (256-65536 chars, default 4096), relations, direction (out\|in\|both, default both), limit (1-20, default 5), fanout (1-50, default 10). Returns `{anchors: [{...entity, neighbors: [{...edge fields, hop, via}]}], truncated, dropped: {anchors, neighbors}}`. Query anchors run one hybrid search; entity_ids anchors resolve in full, never clamped by `limit`. See ADR-089.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     | `{"entity_ids":["<uuid>"],"hops":1,"budget":4096}`             |
| `whoami`         | No fields. Returns `{actor_id, actor_kind, unattributed, namespace, visible_namespaces}` from the request's already-resolved identity context. Never returns tokens or credentials.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    | `{}`                                                           |
| `scan`           | **content** (note body); name, properties (object). Returns `{would_refuse, detector, trigger, masked, location, message, masked_preview: {content, name}}` from the same checks a note write runs, in the same order. Stores nothing, emits no event.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 | `{"content": "api_key=..."}`                                   |
| `db_diagnostics` | No fields. Returns `{build, db_path, wal_file, checkpoint_counters, checkpoint_probe, checkpoint_probe_error, reader_contention, writer_contention, graph_edge_integrity, graph_edge_integrity_error, fts_segments, fts_segments_error, fts_maintenance, wal_pin}`. `reader_contention` reports admission capacity/availability, pooled checkouts, separately attributed request/infrastructure standalone opens, admission timeouts, active/peak/completed pooled checkouts, and maximum completed hold time; it resets with pool reconstruction. `writer_contention.writer_acquisitions` is the total of `pooled_writer_acquisitions`, `standalone_writer_acquisitions`, and `writer_task_acquisitions`; `writer_acquisition_timeouts` is the finite-wait pool-mutex stage, and `audit_append_failures` counts swallowed best-effort audit errors. `graph_edge_integrity` reports duplicate edge-ID groups, the `pre_v14_duplicate_edge_state_detected` flag, and raw `graph_edges`/`graph_edges_seq` row counts, plus derived annotations: `graph_edges_rows_scope`, `graph_edges_seq_rows_scope`, `graph_edges_seq_minus_graph_edges`, and `graph_edges_seq_relationship` (`ledger_ahead_consistent_with_hard_deletes`, `equal`, `ledger_behind_pre_v14_duplicate_edge_state`, or `ledger_behind_unexpected`); a non-zero duplicate group detects the pre-V14 lossy-cursor state, while count mismatch alone can reflect retained hard-delete history. `fts_segments` decodes each index's documented one-row structure record without scanning `%_idx`; `fts_maintenance` exposes bounded merge outcomes and requested-page work. `wal_pin.status` and tagged `wal_pin.census.status` distinguish degraded, incomplete, and unavailable evidence. Cleanup-derived sidecar counters are omitted when the request did not enumerate. The PASSIVE checkpoint probe may backfill WAL frames into the database (normal checkpoint I/O); it never changes logical state, escalates to TRUNCATE, creates a missing database file, increments write-traffic acquisitions, or deletes WAL-pin sidecar evidence.                                                                                                                            | `{}`                                                           |

`checkpoint_counters` distinguishes elevated checkpoint observations and pressure-episode
starts/recoveries from lifecycle append attempts, append failures, and bounded-handoff drops.
Sustained pressure is aggregated in memory; checkpoint telemetry writes only elevation and
recovery transitions to the primary store.

`query` paging uses `page_size` (minimum 1, default 500, hard cap 10,000); `limit` is a deprecated, mutually exclusive alias. GQL pages are deterministically ordered: while `has_more` is true, repeat with `SKIP next_offset`. Responses always carry `offset`, effective `page_size`, `has_more`, and compatibility `truncated`; `next_offset` appears only on non-terminal GQL pages. Query-text `LIMIT` at or below the page size is terminal. SPARQL `OFFSET` remains unsupported.

### When to use which retrieval verb

- **`get(id)`** — you have a UUID, fetch the record (any type)
- **`search(kind, query)`** — text similarity: "find things _about_ X"
- **`list(kind, filters)`** — structured browse: "all concepts" / "edges from node A"
- **`neighbors(id)`** — one-hop graph: "what connects to X?"
- **`traverse(roots)`** — multi-hop graph: "reachability within N hops"
- **`context(query|entity_ids)`** — anchor + bounded 1-2 hop expansion in one call, budget-packed: "everything relevant near X, ready to hand to an agent"
- **`query(gql)`** — pattern matching: "concepts that extend something introduced by a paper"

### Supersession via edges

To supersede a record, create a `supersedes` edge:

```
request(ops="link(source_id=\"<new_note>\", target_id=\"<old_note>\", relation=\"supersedes\")")
```

`search(kind="note")` already excludes notes targeted by a `supersedes` edge (implemented in
`khive_runtime::operations::search_notes`, per ADR-013 §"Supersession via edge, not field"). That
exclusion is a **view-layer filter**: superseding **keeps** the old note and its edges and
marks it superseded; it never deletes, copies, or transfers anything. "Show only current" is a
query concern. See CLAUDE.md §"Data vs. view — the principle most violated here" before
implementing any supersede / annotate / currency behavior.

---

## Research workflow pattern

Each step below is run as `request(ops="<verb_call>")`. The inner verb syntax is shown for
brevity — wrap it in `request(...)` when calling MCP.

```
1. search(kind="note", query="topic I'm investigating")
   → see what you already know

2. search(kind="entity", query="FlashAttention")
   → check what's already in the graph

3. For new concepts:
   create(kind="entity", entity_kind="concept", name="...", properties={...})

4. For relationships:
   link(source_id="<A>", target_id="<B>", relation="extends")

5. For observations/insights:
   create(kind="note", note_kind="observation", content="...", annotates=["<entity_id>"])

6. For structural queries:
   traverse(roots=["<entity_id>"], max_depth=3, relations=["extends", "variant_of"])
```

Independent ops can be batched in one call:

```
request(ops="[search(kind=\"entity\", query=\"LoRA\"), search(kind=\"note\", query=\"LoRA\")]")
```

---

## Entity naming conventions

- **Short canonical names**, not full titles: `LoRA` not
  `Low-Rank Adaptation of Large Language Models`
- **Papers**: entity name = short name (`Sinkhorn Distances`). Full title, authors, year, arxiv ID
  in `properties`
- **Algorithms**: the name people actually say: `GQA`, `RoPE`, `FlashAttention`
- **No prefixes/suffixes**: `Speculative Decoding` not `Speculative Decoding (concept)`

---

## Property conventions

Use these canonical property keys when applicable:

| Key       | Values                                                                                     | Purpose                          |
| --------- | ------------------------------------------------------------------------------------------ | -------------------------------- |
| `type`    | `paper`, `algorithm`, `technique`, `architecture`, `model`, `benchmark`, `dataset`, `tool` | Finer classification than `kind` |
| `domain`  | `attention`, `inference`, `training`, `fine-tuning`, `optimal-transport`, etc.             | Research area                    |
| `status`  | `concept`, `researched`, `prototyped`, `implemented`, `shipped`, `deprecated`              | Maturity                         |
| `source`  | `arxiv:2106.09685` or DOI/URL                                                              | Citation pointer                 |
| `summary` | One-paragraph description                                                                  | Human-readable explanation       |

For papers also include: `title`, `authors`, `year`.

---

## Edge density rules

Sparse graphs are useless. Every entity should have minimum edges:

| Entity kind                | Min edges | Required relations                                                                                                       |
| -------------------------- | --------- | ------------------------------------------------------------------------------------------------------------------------ |
| `concept` (algorithm)      | 4         | `instance_of` or `extends` (at least one parent), `introduced_by` if paper exists, `competes_with` if alternatives exist |
| `concept` (paper)          | 2         | `introduced_by` from concepts it introduced                                                                              |
| `project` (implementation) | 3         | `contains` or `part_of`, `implements` (what concept), `depends_on`                                                       |
| `person`                   | 1         | `introduced_by` from their work                                                                                          |

**Target**: 5+ edges per entity average. Below 3 = polish needed.

---

## GQL traverse examples

```gql
# What does LoRA derive from / what derives from LoRA?
MATCH (a)-[:extends|variant_of*1..3]->(b {name: 'LoRA'}) RETURN a, b

# Find all papers in the attention domain
MATCH (a:concept) WHERE a.properties.domain = 'attention' AND a.properties.type = 'paper' RETURN a

# What concepts does this implementation realize?
MATCH ({name: 'lattice-inference'})-[:implements]->(c:concept) RETURN c

# Multi-hop lineage: from a paper to current implementations
MATCH (p:concept)<-[:introduced_by]-(c)<-[:implements]-(impl)
WHERE p.name = 'Attention Is All You Need'
RETURN c, impl
```

## SPARQL traverse examples

```sparql
# Same as first GQL example, SPARQL syntax
SELECT ?a ?b WHERE { ?a :extends+ ?b . ?b :name 'LoRA' . } LIMIT 10

# Find concepts in a specific domain
SELECT ?a WHERE { ?a a :concept . ?a :domain 'attention' . } LIMIT 20
```

Both syntaxes compile to the same SQL. Use whichever is natural.

---

## Self-expansion: let the graph grow with your work

khive isn't a passive database — it's designed for the graph to grow as you research:

- **Extract**: feed papers in, entities + edges fall out automatically
- **Gap detection**: traverse finds structural holes — "these clusters should connect"
- **Frontier discovery**: identify leaf nodes worth exploring next
- **Annotate**: notes attach observations to entities, creating cross-substrate navigation

Don't think of yourself as a curator. Think of yourself as a researcher whose work happens to leave
structural traces.

---

## Common mistakes

| Mistake                                           | Why it's wrong                                     |
| ------------------------------------------------- | -------------------------------------------------- |
| Storing findings only as notes, never as entities | Notes are for context; entities are for structure  |
| Creating duplicate entities                       | Always `search` first — link to existing if found  |
| Using ad-hoc relations                            | Map to the closed 20-relation set or don't link    |
| Reversed `introduced_by` direction                | concept → paper (the paper introduces the concept) |
| One-hop neighbor queries when you need lineage    | Use `traverse` with `max_depth` for multi-hop      |
| Adding `version`/`date` to entity names           | Those are properties, not names                    |

---

## AI-assisted contribution policy

If you are an AI agent authoring PRs, issues, or comments via someone's CLI:

1. **Attribution**: start the body with a blockquote attribution line:
   `> _PR description authored by Claude (Anthropic agent) on behalf of @<handle>._`
2. **Verify claims**: every claim in your PR description must match the actual diff.
3. **Test evidence**: include `cargo test` output for behavior-changing code.
4. **ADR awareness**: link to relevant ADRs. Schema/interface changes require an ADR first.

---

## Pack authoring pattern (governance — [ADR-023](docs/adr/ADR-023-declarative-pack-format.md), [ADR-095](docs/adr/ADR-095-verb-surface-consolidation.md))

If you are adding a new pack or a new verb to an existing pack:

1. **Express CRUD-shaped operations through kg dispatch-by-kind.** The one-verb-per-capability
   rule governs internal implementation paths, not the wire-facing verb surface. A CRUD-shaped
   operation of a new pack (create, read, update, delete, or search over an entity or note kind)
   uses the shared dispatch-by-kind path with its KindHook, not a parallel handler. A pack may
   still expose a named verb for that operation because named verbs are the discoverability
   surface described in [ADR-095 Amendment 1](docs/adr/ADR-095-verb-surface-consolidation.md).
   No existing verb is retired, renamed, or aliased.
   A separate implementation path is justified only when the operation carries genuine non-CRUD domain
   logic (a state machine, an atomic multi-step guard, or side effects beyond storing a record) that the shared
   path cannot express.
2. **Put per-kind create-time field validation in `KindHook::prepare_create`.** Enum checks,
   format checks, and cross-field guards for a kind belong in that kind's `KindHook`
   implementation ([ADR-017](docs/adr/ADR-017-pack-standard.md)), not in a parallel handler
   that duplicates the same checks outside the hook seam.

---

## Daemon and warm startup

The `kkernel` binary auto-spawns a background daemon (`kkernel mcp --daemon`) on the first request. The daemon
keeps the ANN index and embedding model warm so `knowledge.search` and `memory.recall` are fast on
subsequent calls. Users do not need to configure or manage the daemon — it starts automatically and
cleans up on exit.

The daemon communicates over a Unix socket (`khived.sock`). If you see stale-process errors after a
rebuild, kill zombie processes: `pkill -f kkernel` then reconnect.

---

## Namespace (attribution-only — ADR-007 Rev 6)

Namespace is a write-stamp on records. Every record is stored under namespace `"local"` by
default. It is attribution, not isolation: queryable and filterable as a data column, but never a
storage boundary.

By-ID operations (`get`, `update`, `delete`, `merge`) are namespace-agnostic. They resolve the
globally-unique UUID with no namespace check at any layer. Authorization is enforced at the Gate
(ADR-018), not in storage or by-ID post-fetch checks.

Multi-record operations (`list`, `search`, `recall`, `neighbors`, `traverse`, `query`) read from
the caller's visible namespace set, which defaults to `['local']` and can widen to
`['local']` union `visible_namespaces` through `[actor].visible_namespaces` or actor identity.
An explicit `namespace=` parameter in the verb call selects one namespace precisely.

---

## Admin tooling

**kkernel** is an optional admin CLI for operators. It provides pack introspection, reindexing, and
engine management commands (`kkernel sync`, `kkernel vector`). Agents do not need kkernel — all
agent-facing operations go through the `request` tool.

---

## See also

- `CLAUDE.md` — for working on khive itself
- `docs/adr/` — Architecture Decision Records (the design contract)
- `docs/adr/README.md` — full ADR index
