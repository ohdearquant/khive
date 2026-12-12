# ADR-081: Recall Retune Driver — Governed Ingestion of Implicit Feedback

**Status**: Accepted\
**Date**: 2026-07-02\
**Authors**: khive maintainers
**Measurement evidence**: hook scorer v0 dry run over 19 serve ledgers, 7 sessions (2026-07-02)\
**Depends on**: [ADR-021](ADR-021-memory-pack.md) (Memory Pack), [ADR-033](ADR-033-recall-pipeline.md) (Recall Pipeline), [ADR-032](ADR-032-brain-profile-orchestration.md) (Brain Profile Orchestration), [ADR-035](ADR-035-cli-config-and-auto-embed.md) (Feedback Profile Resolution Order), [ADR-055](ADR-055-epistemic-edge-relations.md) (Epistemic Relations)\
**Amends**: the brain feedback weight table (`FeedbackEventKind::update_weight()`, khive-brain-core, issue #268) and the `brain.feedback` / `brain.auto_feedback` parameter surface (additive optional scorer-provenance fields, section 6)\
**Amended**: 2026-08-01, issue #1505 adds an optional exact `namespace` to
`brain.auto_feedback`; the selected namespace owns both the event and posterior fold;
2026-08-01, issues #1587/#1588 make automatic feedback abstention- and target-safe and
record its originating verb.\
**GitHub**: #517 (auto_feedback), #394 (recall latency), #391/#393 (resolver legs)

---

## Context

### What ships today

The brain pack maintains per-profile Beta posteriors updated by feedback events. Two
verbs feed them: `brain.feedback` (explicit, caller-judged signals) and
`brain.auto_feedback` (#517), a convenience verb agents call after `memory.recall` to
emit implicit signals without constructing a `brain.feedback` call.

Event weighting is brain-owned. `FeedbackEventKind::update_weight()` in
`khive-brain-core` (`src/signal.rs`) is the single authority: `correction` folds at 2.0,
`explicit_positive`/`explicit_negative` at 1.5, `implicit_positive`/`implicit_negative`
at 0.5.

Profile attribution is resolved at feedback time, not serve time, by two cooperating
records: ADR-032 governs `brain.resolve`, the binding table, and longest-match
resolution; ADR-035 ("Feedback and recall-boost profile resolution order") governs the
memory pack's three-tier discipline — explicit profile from config, then a
namespace-bound `brain.resolve(consumer_kind="recall")` result **only on a real binding
match** (`matched_binding = true`), then the pack-local global tuning prior. The
`matched_binding` distinction is load-bearing: a system-default resolve result must fall
through to tier 3, and only ADR-035 specifies that fallback. `memory.recall` itself does
not consult the brain pack; its response carries no profile identifier.

An out-of-band scorer now exists: it grades each served memory in a completed session as
`used`, `ignored`, or `contradicted`, from serve markers
(`[prefetch-served ids=<8hex,csv> q="<query>"]`) plus transcript evidence. Its v0 dry run
was read-only and validated against manually spot-checked sessions.

### The measured problem

The feedback store is positive-saturated: explicit negative signals are rare and
implicit negatives are never emitted. The v0 dry run made the cost concrete. Across 7
sessions and 14 serves, every serve returned the same two memories on the same static
query. Both were topically unrelated to the active work (fused scores around 0.65, the
junk-relevance tier), and every serve was graded `ignored`. Nothing in the current
pipeline trains those re-serves away:

1. **No governed implicit pathway.** The 0.5 implicit weight predates any real implicit
   emitter; with batch scoring, a single 200-event pass at 0.5 would carry the weight of
   66 explicit judgments. No cap semantics or per-target bound exists.
2. **No cross-session re-serve suppression.** Per-session query dedup exists
   (`recent_queries`), but nothing spans sessions. A memory served and ignored fourteen
   times ranks exactly as it did the first time.
3. **Attribution drift exposure.** Because no profile is stamped at serve time, batch
   scoring must re-resolve attribution at score time and is exposed to binding changes
   between serve and score.

## Decision

### 1. Event weighting: amend the brain weight table

Weighting stays brain-owned. This ADR amends `FeedbackEventKind::update_weight()`:

| Event kind                               | Weight  | Change    |
| ---------------------------------------- | ------- | --------- |
| `correction`                             | 2.0     | unchanged |
| `explicit_positive`, `explicit_negative` | 1.5     | unchanged |
| `implicit_positive`, `implicit_negative` | **0.1** | was 0.5   |

The implicit weight drops before the first high-volume implicit emitter goes live, not
after. 0.5 was set when implicit events were hypothetical; a batch scorer makes them the
dominant event class by count, and the reduction is pinned now because measurement
cannot precede emission (posterior-movement comparison data cannot exist until a lid
emits). Once emission has produced comparison data across profiles, the constant is
re-evaluated. Mis-tuning at 0.1 under-trains rather than corrupts, which is the safe
failure direction.

**The explicit comparator** used by the clamp below is one `explicit_positive` or
`explicit_negative` event: **C = 1.5**.

### 2. The governing invariant and its enforcement

**Invariant (exact scope): at any instant, the decayed implicit feedback mass folded
into a posterior for a given accounting key never exceeds C, the weight of one explicit
event.** The lifetime raw sum of implicit pseudo-counts is intentionally unbounded — ten
non-overlapping decay windows of capped implicit events may in raw total exceed one
explicit judgment — but the rate is bounded: per key, implicit events can move the
posterior by at most C per decay scale, while a single explicit event moves it by C or
more immediately. Explicit feedback therefore always dominates on any horizon where it
is present at all.

Enforcement is structural, at fold time, brain-side:

- **Accounting key**: `(profile_id, namespace, target_id)`, across **all** query
  classes. (Rejected alternative: keying by `(target, query_class)` would let N distinct
  query classes deliver N·C of implicit mass to one target.)
- **Decayed implicit mass**: `M(k) = Σ w_i · 2^(−Δt_i / T)` over prior folded implicit
  events for key `k`, with `T` = 7 days (shared with the serve-ledger half-life).
- **Fold gate**: an incoming implicit event folds at its full weight only if
  `M(k) + w ≤ C`. Otherwise it is recorded in the event log (audit preserved) and folded
  at zero weight. The mass check and the fold execute in one SQLite transaction opened
  with `BEGIN IMMEDIATE`: the write lock is acquired at transaction start, so SQLite's
  database-level single-writer semantics serialize every check-and-fold against all
  concurrent writers. This holds under the current daemon's concurrent task dispatch and
  does not depend on the proposed single write-owner lane (ADR-067); if ADR-067 is
  accepted, its lane subsumes this mechanism without changing the contract.

Because the clamp is enforced at the fold rather than by the emitter, no property of the
emission surface (batching, partial failure, concurrent scorer passes) can breach it.

- **Per-pass budget** (operational, scorer-side, best-effort): a scorer pass emits at
  most 200 events; cap hits are logged, never silently truncated. This bounds cost and
  noise, not correctness — correctness is the fold gate's job.
- **Idempotency**: every scorer event carries a `scorer_run_id` and the id of the serve
  ledger row it grades (`serve_ledger_id`, section 4). The dedup key is
  `(scorer_run_id, serve_ledger_id)`: one run may legitimately grade multiple serve rows
  for the same target — the repeated-serve failure mode this ADR targets — and each row's
  grade folds as its own event. The fold rejects duplicates, so replaying a
  partially-failed batch is the recovery path.

### 3. Signal mapping

| Scorer grade   | Emitted signal      | Weight |
| -------------- | ------------------- | ------ |
| `used`         | `implicit_positive` | 0.1    |
| `ignored`      | `implicit_negative` | 0.1    |
| `contradicted` | none (see below)    | —      |

`contradicted` emits nothing automatically. The `wrong` and `correction` signals remain
caller-judged: they carry strong posterior weight and `correction` pairs with a
`supersedes` write, so both stay coupled to a deliberate curation decision (ADR-014),
never to transcript inference.

### 4. Cross-session serve ledger

A brain-owned ledger records serves and their grades. Serve rows are appended by the
recall path asynchronously off the response path; grades are backfilled by scorer
emission. The recall path consults the ledger with one read at serve time.

**Schema** (normative minimum):

| Column                  | Notes                                                            |
| ----------------------- | ---------------------------------------------------------------- |
| `id`                    | row id                                                           |
| `namespace`             | write-stamp per ADR-007                                          |
| `consumer_kind`         | e.g. `recall`                                                    |
| `served_by_profile_id`  | nullable until the section 5 stamp ships                         |
| `resolved_profile_id`   | score-time resolution result (pre-stamp phase)                   |
| `resolved_at`           | when score-time resolution ran (bounds binding drift, auditable) |
| `accounting_profile_id` | derived: `COALESCE(served_by_profile_id, resolved_profile_id)`   |
| `target_id`             | served memory                                                    |
| `query_class`           | deterministic key, defined below                                 |
| `query_raw`             | the literal query, for audit                                     |
| `served_at`             | serve timestamp                                                  |
| `grade`                 | nullable until graded (`used` / `ignored` / `contradicted`)      |
| `graded_at`             | grade timestamp                                                  |
| `scorer_run_id`         | idempotency and provenance                                       |

Uniqueness `(namespace, target_id, query_class, served_at)` for serve rows; grade
updates are idempotent by `(scorer_run_id, id)`. Indexes on `(target_id, query_class,
served_at)` for suppression reads and on
`(accounting_profile_id, namespace, target_id)` — the section 2 accounting key — for
mass queries.

**Profile attribution rule.** `accounting_profile_id` is the single profile column the
accounting key reads, normatively
`COALESCE(served_by_profile_id, resolved_profile_id)` (a generated column or the
equivalent maintained expression). When both source columns are set,
`served_by_profile_id` wins: the serve-time stamp is authoritative and
`resolved_profile_id` / `resolved_at` are retained as the drift audit trail. Before a
scorer emits for a row, it must resolve attribution and write `resolved_profile_id` +
`resolved_at` (unless the stamp already populated `served_by_profile_id`), so
`accounting_profile_id` is non-null for every ordinarily attributable row. Scorer
emission passes the row's `accounting_profile_id` as `served_by_profile_id` on the
feedback call, so the profile the fold's accounting key reads is exactly the profile the
ledger attributes. An implicit event whose serve row has no resolvable profile is
recorded at zero weight — the same fail-safe path as a clamp excess — never folded under
a guessed profile. Such a row is a valid auditable exception: feedback carries
`serve_attribution="unattributed"`, persists a null `served_by_profile_id`, and performs
no profile-posterior mutation.

**Query class** is a deterministic normalization of the query string: lowercase, strip
punctuation, collapse whitespace, sort unique tokens, join, take the first 16 hex chars
of the SHA-256. Two serves count as the same failure mode exactly when their normalized
token sets match; embedding-cluster or template-family keys were rejected as
non-deterministic and non-auditable.

**Suppression** is keyed `(target_id, query_class)` — per class, so recovery for one
query class is not held hostage by unrelated queries — and is a **score penalty, not a
hard filter**. The ledger records what was served; the ranker decides visibility (the
data-versus-view principle). A target repeatedly served without a `used` grade decays
toward suppression for that query class with the shared 7-day half-life and recovers as
the window decays.

### 5. Serve-time attribution stamp

`memory.recall` responses gain a `served_by_profile_id` field, resolved at serve time
via the ADR-035 three-tier discipline. This is a completion of ADR-032's own declared
surface, not new shape: ADR-032 already specifies `served_by_profile_id:
Option<String>` on profile-served event payloads and requires stage-scoped feedback to
credit exactly the profile that served (ADR-032, "Profile-served events carry
`served_by_profile_id`").

The additive `serve_attribution` marker from ADR-032 Amendment 2 makes a null id
unambiguous. `unattributed` means a selected profile record was unreadable and prevents
feedback-time binding/default re-resolution; `unspecified` means no profile resolved and
retains legacy fallback behavior. The recall response, serve ledger, `RecallExecuted`
telemetry, and automatic feedback must derive from the same state.

The stamp is specified here but ships as a **separate implementation PR gated on a
latency measurement**: resolution adds a cross-pack dispatch on the hot recall path
(#394). The gate is fed by the section 7 instrumentation plus caller-side failure
records (timestamp, wall-clock, error class per invocation failure) already collected by
the hook integration. Until the stamp ships, batch scoring resolves at score time and
writes `resolved_profile_id` + `resolved_at` into the ledger row, so drift is bounded
and auditable in place.

### 6. Emission surface

Scorer batches emit through the existing surface: DSL batches of `brain.auto_feedback`
(100 ops per request; the 200-event budget is two requests). A bare-array
`memory.recall` result is addressable through `$prev[N].field`, so a judged item can be
chained directly into `brain.auto_feedback`. Scorer batches that select or compare many
items may still use a two-step flow with ids inlined.

**Parameter surface amendment.** The handlers reject unknown fields
(`deny_unknown_fields`). This ADR amends `brain.feedback` and `brain.auto_feedback` with
two additive scorer-provenance parameters, and the 2026-08-01 amendment adds the exact
namespace escape to `brain.auto_feedback`:

| Parameter         | Type   | Required | Semantics                                     |
| ----------------- | ------ | -------- | --------------------------------------------- |
| `scorer_run_id`   | string | optional | scorer pass identifier, half of the dedup key |
| `serve_ledger_id` | string | optional | serve row being graded, half of the dedup key |
| `namespace`       | string | optional | exact event and posterior-state namespace     |

The two scorer-provenance fields are persisted on the feedback event payload and must be
supplied together: a call
carrying exactly one of the two is rejected as invalid parameters (no silent coercion).
Calls carrying neither remain valid — ordinary non-scorer implicit and explicit feedback
is unchanged, folds without dedup, and is still subject to the section 2 clamp. When
both are present, the fold applies the `(scorer_run_id, serve_ledger_id)` dedup before
the clamp check and backfills the ledger row's grade. The verb-vocabulary and AGENTS.md
updates for the new parameters ride with the implementation PR (additive optional
fields; no existing caller changes shape).

The optional `namespace` follows ADR-007's explicit exact-scope escape. When absent,
`brain.auto_feedback` retains the caller's normal/default dispatch namespace. When present, the
runtime mints a single-namespace token and the handler validates that direct callers present a
token authorized for the same namespace; target-ID resolution remains namespace-agnostic, while
the emitted event, fold-gate
accounting key, durable snapshot, and live posterior mutation all belong to exactly that
namespace. Invalid namespace strings fail closed. In particular, feedback emitted into a
measurement namespace cannot mutate the default/live namespace's posteriors.

**Automatic-feedback attribution amendment (#1587/#1588).** `brain.auto_feedback` does
not infer a judgment from rank position. Its existing optional `signal` now has literal
optional semantics: omission appends no `FeedbackExplicit` signal event and changes no
posterior. A nonempty result set returns `emitted=false, reason="no_signal"`; an empty result
set retains the existing `reason="no_results"`. The ordinary dispatch audit row is unchanged.
When `signal` is present, the caller must also supply
`target_id`; that value must exactly equal one and only one `results[].id`. A missing,
out-of-set, or duplicate target is invalid input. The selected result supplies result-level
serve attribution when no top-level attribution pair is present. The full results list and
query remain persisted as candidate context, but neither chooses the target.

Every new `FeedbackExplicit` payload carries `originating_verb`, stamped internally as
`brain.feedback`, `brain.auto_feedback`, or the deprecated `brain.emit` alias. Callers cannot
override it. The event row's
canonical `verb` remains `brain.feedback` so replay and historical verb filters do not split
one signal kind into two vocabularies. `brain.event_counts` exposes
`feedback_by_originating_verb`; legacy rows without the payload marker fall back to their
stored event verb.

ADR-016 batches are per-op independent with no cross-op transaction; that is acceptable
here **because no correctness property lives on the emission surface**: the clamp and
dedup are enforced at the brain fold (section 2), and a partially-failed batch is
recovered by idempotent replay.

A native bulk verb (`brain.feedback_batch(events=[...])`: one dispatch, single event-log
append, atomic budget accounting) is **carried as an option, not adopted**. Adoption
rule: sustained emission above roughly 400 events per day (two scorer passes), or
queue-depth instrumentation showing two-step DSL batches contending on the daemon. New
verb surface is an ADR-023 amendment when triggered.

### 7. Instrumentation rider (#394)

Three daemon-side signals ship together, motivated by the measured serve-path failure
mode (hook-fire-instant latency under concurrent load, not relevance: an identical
recall batch succeeded in 2.14 s with hits above the serve floor 90 seconds after a hook
timeout; the first instrumented caller-side failure sample is a clean 6.017 s timeout
class, not a fast daemon reject):

1. arrival-overlap logging (concurrent request arrival windows),
2. per-recall wall-clock,
3. daemon queue depth sampled at query start.

These discriminate the failure class conclusively and provide the measurement gate for
the section 5 stamp.

## Rollout

1. Scorer emission enabled on one operator lid first, only after grading precision is
   validated on sessions with knowable ground truth; posterior movement compared across
   profiles before widening.
2. Second lid, then remaining lids.
3. v1 promotes scoring to a khive-side batch job and retires the per-loop pass; design
   review at that point decides the substrate (the session mirror ingests the relevant
   records today, but attachment content lives in the raw column only, so a mirror-side
   text hoist or raw extraction is part of that review).

## Consequences

- Positive: the dominant observed waste (junk-tier re-serves) becomes self-correcting;
  negatives finally train the store; posterior quality is protected at the fold, by
  construction, independent of emitter behavior.
- Positive: attribution becomes exact once the stamp ships, and bounded and auditable in
  the ledger before then.
- Cost: a new brain-owned table, one extra read on the recall path, one async write off
  the response path, and per-key decayed-mass bookkeeping at fold time.
- Cost: the implicit weight change (0.5 → 0.1) also affects #517's serve-time
  `implicit_positive`; that is intended — the same saturation argument applies to it.
- Risk: a mis-tuned fractional weight under-trains (too low) rather than corrupts (too
  high); the revisit-on-data note covers it.

## Alternatives considered

- **Measure the weight before pinning.** Rejected: circular, since measurement requires
  emission. The fold-time clamp reduces the sensitivity of the choice; 0.1 with a
  revisit note unblocks the pipeline.
- **A separate scorer-only weight (new wire field, brain-validated).** Rejected for now:
  two implicit weights complicate the invariant math and the weight table for no current
  consumer; revisit if a second implicit emitter with different trust arrives.
- **Emitter-side clamp enforcement.** Rejected: the emission surface is non-atomic
  (ADR-016) and emitters can race; only the fold sees every event exactly once.
- **Hard filter for re-served targets.** Rejected: mutates visibility at the data layer;
  a decaying score penalty preserves the serve history in the ledger and recovers
  naturally.
- **Auto-emitting `wrong` from `contradicted` grades.** Rejected: `wrong` triggers
  supersession review and must remain a deliberate judgment.
- **Memory-pack-owned ledger.** Rejected: splits epistemic state across two packs and
  turns one seam read into two-sided bookkeeping.
- **Keying the clamp by `(target, query_class)`.** Rejected: unboundedly many query
  classes per target would multiply the per-target implicit mass bound away.

## Amendment 1 (2026-10-06): declared recall-event correlation

**Status**: Proposed\
**Scope**: additive recall/feedback correlation for #1731 and #1757, following the
#1509 design consolidation. This amendment does not adopt posterior forgetting or
change the accepted weighting, attribution, clamp, ledger or scorer contracts above.
The response-side companion is the independently Proposed
[ADR-021 amendment](ADR-021-memory-pack.md#amendment-declared-recall-event-correlation-2026-10-06).

### Problem and proposed decision

Automatic feedback already retains the query and candidate IDs supplied by its caller.
Those values cannot distinguish two recalls of the same memories for the same query.
The existing `RecallExecuted` event receives its UUID in the asynchronous emitter, so
the returned result objects cannot identify that particular telemetry row.

Add `recall_event_id` to every actual hit object returned by a successful, nonempty
`memory.recall`. Generate one fresh UUIDv4 per invocation before result projection and
background handoff. Emit canonical lowercase, dashed UUID text. All hits in that
invocation carry the same value; a second otherwise identical recall gets a different
value. Preserve result order, profile stamps, the bare-array shape and existing
verbose, degraded and truncated `results` envelopes. Diagnostic candidate lists are
not additional returned hits. Human-oriented presentations may omit metadata; callers
using this linkage forward the structured result objects.

Carry that UUID through the existing captured serve fields. If the existing
best-effort `RecallExecuted` append succeeds, its physical `Event.id` MUST equal the
returned `recall_event_id`. Do not allocate a replacement UUID in the emitter, add a
second event, or substitute a payload-only identifier. Keep the existing event kind,
write-token namespace, actor, payload fields, timestamp capture, duration and error
handling. This requires no new table, migration or event kind.

An empty recall has no selectable hit. Preserve its existing `[]` or empty `results`
envelope without adding a top-level correlation field. Existing zero-result telemetry
continues and may use its ordinary, unreturned UUID. Failed calls return no correlation
identifier; this amendment adds no failure-telemetry promise.

### Best-effort identity and collision behavior

A returned ID declares the identity that successful telemetry would use; it does not
certify a committed event. Recall remains independent of background task admission,
timeouts, the presence of the brain pack, ledger dispatch failures, event-store
acquisition and append failures. Feedback may commit before the recall event, or the
recall event may never persist. A missing joined row is unknown, not proof that recall
did not happen or that any write rolled back. Do not synchronously await telemetry,
synthesize or backfill a missing event, retry indefinitely, or describe this ID as a
durable receipt.

Choose **refusal** for a duplicate physical event ID, including an identical replay.
If any event already occupies that ID, the telemetry append must fail without changing
the existing event or its observation projections. It must not replace, merge or
silently relabel the row, and must not retry under a newly generated ID. This matches
the ordinary event-store append's `INSERT` into the `events.id` primary key; the
idempotent batch API is not the correlation emitter's path. The append failure uses
the existing best-effort error handling and does not fail the recall response. UUID
equality alone is therefore insufficient evidence of causal membership, including
when a row with that ID exists.

### Automatic and direct feedback

`brain.auto_feedback` keeps its existing unique selection by `id` or `full_id`, alias
counting, target resolution and attribution rules. Read `recall_event_id` from the
selected object only and forward it to the shared feedback handler as optional
metadata. There is no top-level automatic-feedback override and no inference from
query, time, target, rank or current state. Mixed result arrays may contain IDs from
different invocations; the selected object's value wins. Continue to retain the full
candidate-ID list and query as declared context without requiring that they describe
one invocation.

The field has the following input contract:

- Missing or JSON `null` means legacy/no correlation; omit the feedback payload field.
- A non-null selected value must be a string of exactly 36 characters in dashed
  `8-4-4-4-12` UUID syntax. Accept hexadecimal case and normalize to lowercase. Refuse
  prefixes, surrounding whitespace, URNs, non-string values and malformed UUIDs as
  `InvalidInput`, without echoing the supplied value.
- Validate before any `FeedbackExplicit` append or posterior mutation. Unselected
  correlation fields are ignored even if malformed. Defer validation until after
  selection; deserializing every result's field as `Option<String>` would incorrectly
  reject malformed values on unselected objects.
- With no `signal`, do not select a result or validate any correlation. Preserve
  existing namespace, query, result-shape/profile-field and scorer-pair validation,
  the exact `no_signal`/`no_results` acknowledgements and ordinary dispatch auditing.
  No feedback event or posterior fold occurs. A signal with empty results retains its
  existing target/selection refusal.

`brain.feedback` gains the same additive optional field with the same missing/null and
syntax rules; the deprecated `brain.emit` alias follows the shared handler. Neither
requires a recall lookup. Persist the canonical value as `payload.recall_event_id`
only on newly appended `FeedbackExplicit` rows. The feedback's physical `Event.id`
and returned `event_id` remain its own independent identity. No acknowledgement-shape
expansion or historical payload backfill is required.

### Authority, namespaces and scorer separation

Correlation is caller-declared, unverified context. It is not a credential, membership
proof, attribution source, idempotency key or authorization to fold feedback. Existing
target, namespace, profile/lifecycle, signal, attribution, scorer-pair and clamp
checks remain authoritative. A caller may supply a foreign or nonexistent UUID as
declared metadata; no event lookup grants access or discloses its contents.

Recall telemetry retains its current write-token namespace. Feedback retains its
independently authorized dispatch namespace, including automatic feedback's exact
namespace override and direct-token check. Correlation never rehomes an event or
opens another namespace. Downstream joins must apply event-read authorization
independently and examine the actual actor, namespace and selected-target fields when
their analysis requires those properties. Equality of the two IDs does not prove them.

This identifier is separate from `scorer_run_id`, `serve_ledger_id` and each per-target
serve-ledger row. It must not populate the scorer pair, choose a profile, alter ledger
grades or deduplicate ordinary feedback. Repeated ordinary feedback carrying one
correlation may append multiple independently identified events. Existing scorer
deduplication remains unchanged and never rewrites the correlation on an already
committed feedback event.

### Alternatives and consequences

- A synchronous event append would make the ID a stronger persistence signal, at the
  cost of coupling recall success and latency to telemetry storage. This proposal
  retains the accepted best-effort boundary instead.
- Returning per-target serve-ledger IDs would address scorer-grade linkage directly,
  but would couple response construction to asynchronous brain-owned row creation and
  its per-target identity. It remains distinct from invocation-level event correlation.
- Inferring the serve from target, query or time cannot distinguish repeated identical
  recalls. Carrying the ID in the existing result object avoids a separate manual
  lookup while retaining explicit result selection.

The additive field supports joins when both rows exist, with one repeated UUID string
per hit. It neither makes missing telemetry complete nor makes caller-supplied context
trustworthy. No improvement in calibration quality or numeric latency is claimed.

### Acceptance and sequencing

This amendment and its ADR-021 companion require formal acceptance before dependent
implementation merges. Implementation and acceptance must be repinned to actual
`main` after #4277 and #4279 land, preserving their recall and brain changes; their
currently open heads are not a fixed implementation base. The broader #1731/#1757
tracking scope remains open beyond this correlation decision.

Required evidence uses actual registry/handler/event-store paths:

1. Seed memories and perform two identical recalls. Assert each invocation's returned
   hits share one canonical ID, the two IDs differ, and a bounded background-task drain
   yields exactly one physical `RecallExecuted` row per invocation with the matching
   ID, actor, namespace, query and selected targets. Cover bare arrays, verbose envelopes,
   nonempty degraded/truncated results, true-empty, degraded-empty and budget-empty
   responses without adding an ID to an empty envelope.
2. Judge a result from the second recall and from a mixed-invocation array. The new
   feedback row must contain exactly the selected correlation, retain the full declared
   query/candidate context, and have an independent physical ID. Same-object alias
   equality counts once; duplicate matching objects still refuse.
3. Cover direct and automatic missing/null legacy inputs, mixed-case normalization,
   malformed selected refusal with no `FeedbackExplicit` or posterior change,
   malformed unselected acceptance and no-signal abstention. Retain existing result,
   profile, namespace, attribution and scorer-pair refusal checks.
4. Exercise actual task-admission refusal and event-append failure. Recall still returns
   its ordinary successful shape with a possibly dangling ID. Feedback using that ID
   may succeed before or without telemetry; no event lookup or backfill is required.
5. Force an emitter-ID collision with a pre-existing event, including the identical-row
   case. Assert append refusal, unchanged complete event/projection contents and row
   counts, no replacement-ID event, and an unaffected successful recall response.
6. Prove namespace isolation and existing profile/clamp authority with foreign and
   nonexistent correlation IDs. Repeated ordinary feedback remains repeatable;
   scorer replay preserves deduplication, ledger grades and the earlier payload.

The corresponding controls must fail if the emitter regenerates the ID, feedback
selects the first/global correlation, abstention or an unselected value is validated,
correlation populates the scorer pair or grants namespace/profile authority, or a
duplicate event overwrites its predecessor. These are acceptance requirements, not
claims of executed tests; implementation and native/control evidence are pending.

## Amendment 2 (2026-11-28): observed serve rank, attribution and counts

**Status**: Proposed.

[#6701](https://github.com/ohdearquant/khive/issues/6701) asks how many memories an actor
was served on each day under each profile. [#6775](https://github.com/ohdearquant/khive/issues/6775)
asks where a served target appeared in the returned order. [#6776](https://github.com/ohdearquant/khive/issues/6776)
asks how to account for a recall scored with the configured defaults when no profile was
selected. Brain owns the existing `brain_serve_ledger` and its ledger reader. Extend each
committed target row with facts captured at serve time.

### Contract diff

| Field                                                                  | Existing contract                                                                             | Proposed write and historical read                                                                                                                       |
| ---------------------------------------------------------------------- | --------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `rank`                                                                 | Absent                                                                                        | Nullable zero-based position in the final returned hits. Old rows read null.                                                                             |
| `served_to_actor`                                                      | Absent                                                                                        | Caller's resolved actor identity used by the dispatch gate. Old rows and callers with no resolved actor read null.                                       |
| `serve_attribution`                                                    | Nullable `profile`, `unattributed` or `unspecified`                                           | Add `configured_defaults` for a positively established no-profile selection that used the configured defaults. Preserve legacy nulls and unknown values. |
| `served_by_profile_id`, `resolved_profile_id`, `accounting_profile_id` | The generated accounting key selects the serve-time ID first and the recorded fallback second | Keep `COALESCE(served_by_profile_id, resolved_profile_id)`. Defaults have no synthetic profile ID. Unknown historical scoring identity stays unknown.    |
| `served_at`, `namespace`, `consumer_kind`, `target_id`                 | Existing serve timestamp and row dimensions                                                   | Count the existing committed recall target row using its recorded namespace and UTC serve time.                                                          |

`memory.recall` hands the writer the final ordered target IDs and explicitly identifies its
list as the returned order. Capture each original position before skipping an already
recorded row. Other producers leave `rank` null unless they guarantee final response
order. Existing conflict handling keeps the original row and its captured facts.
No migration backfills rank or actor from timestamps, event rows, query text or grade data.

A known serving profile retains `profile`. A failed explicit profile request produces
no served row. An unreadable bound profile retains `unattributed` when the recall falls
back. Record `configured_defaults` only when resolution established that no profile served
and configured defaults were used. If resolution is missing or failed and `memory.recall`
writes a serve row, it stores `unspecified` in `serve_attribution`. This rule names the recall
writer only: a `brain.record_serve` call that names neither `serve_attribution` nor
`served_by_profile_id` stores no marker, and feedback reads that row at zero weight. A later grade or
binding cannot turn a configured-defaults serve into a named-profile serve. The
`accounting_profile_id` rule remains applicable to existing rows, including a known
score-time fallback. A fallback ID alone cannot establish which profile scored the recall.

Proposed [Amendment 1](#amendment-1-2026-10-06-declared-recall-event-correlation)
declares a per-invocation `recall_event_id` for correlating hits and feedback with a
best-effort recall event. Its event identity supplies neither the ordered target position
nor a receipt for committing a target to the ledger. This amendment works with the
existing per-target ledger identity and requires no join to the proposed event ID.

### Counts and coverage

Add an opt-in serve-ledger breakdown to `brain.event_counts`. Select committed
`consumer_kind="recall"` rows in the authorized namespace and serve-time window. Group by
authenticated actor, UTC date, accounting profile and recorded attribution. One unit is
one persisted target row. Repeat serves count according to their existing row identities.
Use one read snapshot for both the grouped rows and coverage totals. Missing actor or
attribution appears as an explicit unknown bucket and contributes once to the authorized
total. Disclose how many visible rows lack each dimension. A scoped actor read excludes
unattributable rows and other actors' rows. Namespace-wide unknown totals require the
existing fleet-reader authority. Never expose a foreign actor or profile through a
coverage subtotal. Report configured defaults as their own category even though their
accounting profile ID is null. Refuse an over-budget exact read instead of returning a
partial number as an exact window total.

Report the number of committed serve rows observed in that snapshot. The recall schedules
the ledger write asynchronously and can return hits when admission or persistence fails.
The number of returned hits for which no row was written is **unknown** from this ledger.
Expose that coverage as unknown, including for an empty window. A drained isolated fixture
with a known offered count can report its observed numerator and denominator. Production
reporting must never assume complete capture or infer a denominator from feedback counts.

Acceptance covers ordered ranks with a skipped duplicate, a producer without ordered
output, a named profile, configured defaults, an unreadable binding, missing historical
dimensions, and the original generated accounting key. A two-actor, two-namespace fixture
crosses midnight UTC and checks filtered and authorized fleet counts. Exercise delayed,
failed and duplicate background writes and check the exact committed row count alongside
unknown response coverage.

### One attribution vocabulary for hits, events and rows

[#7244](https://github.com/ohdearquant/khive/issues/7244) item 10 found that a recall with no
profile binding returns hits marked `unspecified` and commits rows marked
`configured_defaults`. A caller reading the hit cannot tell a confirmed decision to use the
configured defaults from a failed attempt to resolve a binding. The cause is that the recall
carries the core marker and a separate boolean, and translates them only on the way to the
ledger.

The serve-time attribution becomes one four-state value, decided once where the recall resolves
its profile, and that same value is written to the hit, the recall event and the ledger row:

| Resolution at serve time                         | Marker                | `served_by_profile_id` | Automatic feedback route   |
| ------------------------------------------------ | --------------------- | ---------------------- | -------------------------- |
| Explicit profile, or bound profile read          | `profile`             | the profile            | that profile               |
| Binding lookup answered that none exists         | `configured_defaults` | absent                 | the default profile        |
| Binding lookup failed with Brain loaded          | `unspecified`         | absent                 | the default profile        |
| Brain not loaded                                 | `unspecified`, no row | absent                 | default profile, on replay |
| Bound profile selected but its record unreadable | `unattributed`        | absent                 | skipped                    |

The last column covers automatic feedback only: the recall-hit signal that Brain's dispatch hook
folds, and replay of stored recall events. When Brain is not loaded the recall writes no ledger
row and nothing folds at serve time, but the recall event is still stored with `unspecified`, so
a later replay with Brain loaded routes it to the default profile.

An explicit profile that cannot be read still fails the recall and writes no row. The core
attribution type gains the `configured_defaults` state, and the event decoder and the column
decoder both accept it. Automatic feedback routes `configured_defaults` exactly as it routes
`unspecified` today, so no learning route changes: the change makes the record more precise
without moving any signal. A later binding never upgrades a stored marker, and stored nulls and
stored `unspecified` values stay as they are.

Direct feedback (`brain.feedback` on a recalled hit) is a separate route, and this section keeps
its rules. When the feedback names a ledger row, the row decides: a row with an accounting
profile credits that profile; a row without one permits the binding-then-default fallback only
when it is marked `unspecified`; a row marked `configured_defaults` or `unattributed`, or one
with no marker, records the feedback at zero weight, as a `configured_defaults` row does today.
When the feedback names no ledger row and carries `configured_defaults`, it folds into the
default profile and never resolves the caller's current binding, so a binding created after the
serve does not receive it. Feedback that names no ledger row and carries `unspecified` keeps the
binding-then-default fallback.

[ADR-021](ADR-021-memory-pack.md) (section 8, Brain integration) and
[ADR-032](ADR-032-brain-profile-orchestration.md) (Amendment 2, the serve-attribution tri-state)
close the marker set at `profile`, `unattributed` and `unspecified`. When the source for this
section lands, the set has the four values above. Those ADRs keep their status, and this section
is where the fourth value is defined.

For callers, the `serve_attribution` string on a hit gains one value. A recall with no binding
returns `configured_defaults` where it returned `unspecified`. Callers should treat an
unrecognised value as unknown. The upgrade note names the change.

Considered and not taken: keeping the hit at `unspecified` and adding a separate boolean to it.
That keeps every existing value but leaves two fields that must agree on every hit, which is
the drift this section removes.

Acceptance checks the hit, the committed row, the recall event, the daily counts, automatic
feedback and replay of a stored event together for each row of the table above, plus a legacy
event that has no marker. The two `unspecified` rows are checked separately: a binding lookup
that fails with Brain loaded commits one row marked `unspecified`, and a recall with Brain not
loaded commits no row and returns hits marked `unspecified`. Direct feedback is checked against
a `configured_defaults` row, where it records zero weight, and with no row, where it folds into
the default profile, including when a binding is created between the serve and the feedback. A
delayed ledger write and a failed one are exercised separately, because a returned hit does not
prove a committed row.

### What `brain.record_serve` trusts

[#7244](https://github.com/ohdearquant/khive/issues/7244) item 8 asks which claims the ledger
writer can take from its caller. `brain.record_serve` is an internal verb: the MCP surface
refuses it, `memory.recall` calls it in process after resolving the profile, and operator
surfaces that do not enforce verb visibility can also reach it. It derives the namespace and
actor from the dispatch identity and takes the profile, the marker and the serve time from its
parameters.

The namespace and actor stay bound to the dispatch identity and are never parameters. The writer
checks the whole batch before it writes anything, and a refused batch commits no row:

- **Marker and profile agree.** `profile` requires `served_by_profile_id`. Every other marker
  refuses one. With no marker, a supplied profile ID implies `profile`, as today.
- **The profile exists.** With `profile`, the named profile must exist in the caller's
  namespace. A profile archived after the serve is accepted, because the recall had already
  checked it was not archived when it served. An unknown profile, or one in another namespace,
  is refused. The writer never reads the current binding: the row records the profile that
  served, even if the binding has changed since.
- **The serve time is recent.** A missing `served_at` means now. A supplied time must fall
  within 24 hours before the write and 5 minutes after it. The lower bound covers a delayed
  background write, which still counts toward the day it was served. The upper bound allows for
  clock skew. A time outside the window is refused.

This verb does not import history. Tests that need historical times use an explicit clock on
the writer rather than a looser rule. A trusted import path, if one is needed later, is its own
verb with its own authority and its own attribution, never a flag on this one.

Daily counts therefore report what was verified and what was asserted. The actor and namespace
come from the dispatch identity, and the profile is confirmed to exist. The serve time is the
caller's claim, accepted only inside the window above. When the recall's own write is refused,
it logs a warning and the recall result is unchanged, as with any other ledger failure.

Acceptance covers unknown, foreign, explicit, archived and rebound profiles, each contradictory
marker pairing, a missing time, a delayed write that crosses UTC midnight, and times just
outside both bounds. Each refused batch is followed by a count read that shows no rows from it.
The existing duplicate handling and the half-open daily count test keep passing. That test
moves to the explicit clock and creates the profiles it names.
