# ADR-103: Resource Attribution Model

**Status**: Accepted
**Date**: 2026-07-08
**Depends on**: ADR-018 (Authorization Gate), ADR-094 (Sequencing-Assertable Lifecycle
Telemetry Events), ADR-091 (WAL Snapshot Lifetime)

## Context

### The daemon has no way to attribute its own resource use

The daemon runs as a single long-lived process serving many concurrent callers (multiple
agent sessions on a dev machine, or multiple tenants on a hosted deployment) over a shared
warm ANN index and a shared in-process embedder. A cold-start rebuild that triggers a full
ANN warm, followed by sustained embedder-serving load across many callers, can hold the
process at multi-core CPU utilization for hours with no record of which caller, or which
kind of work, was responsible. The daemon's log is silent by default (background phases
emit no start/end markers under the default deployment shape; see ADR-094 Context), so
after the fact the question "what was the daemon doing, and on whose behalf" is
unanswerable from any artifact that should answer it.

This is not solely a single-deployment problem. The same gap exists for any hosted
deployment: a router that meters accounted requests with a two-phase reserve/finalize meter
failing closed on the reservation write still only answers "how many accounted
requests did this tenant make," which
is a different question from "how much compute did this tenant's work cost," and it is
structurally blind to any cost that is not itself an accounted request — background warm,
shared-embedder serving on behalf of a caller, and any other work that runs off the
request path. Observability, scheduling, quota enforcement, and accounting all need to answer
some version of "which actor's work cost how much," but nothing today defines a shared
unit that all four could read.

### The foundation this design builds on already exists

The daemon already writes one audit event to the `events` table on every verb dispatch.
`VerbRegistry::dispatch` (`crates/khive-runtime/src/pack.rs`) constructs and appends an
`EventKind::Audit` row on both `Allow` and `Deny` outcomes whenever an `EventStore` is
configured, and both production server-construction paths wire that store unconditionally
once authorization succeeds (`crates/khive-mcp/src/server.rs`). That row already carries
`actor`, `verb`, `namespace`, `outcome`, `session_id`, and `created_at`
(`crates/khive-db/sql/events-ddl.sql`), and `payload` is untyped JSON. The schema also has
a `duration_us` column, but the persisted audit row currently defaults it to 0: the
measured dispatch duration is applied only to the opt-in dispatch-hook event, not to the
`EventStore` row (`crates/khive-runtime/src/pack.rs`, `crates/khive-storage/src/event.rs`). ADR-094 confirms and
builds on this same fact for a different purpose (ordered lifecycle sequencing for the
email-channel poll loop and the WAL checkpoint task): "every verb execution produces one"
audit row, "already wired into the daemon's default construction."

Three consequences follow that reshape how this design should be read:

1. **There is already one event plane keyed by actor and verb.** A design that reads as
   "add a new resource-event stream" misreads the current state. Per-actor, per-op
   accounting does not need a new event stream; it needs the audit row to populate its
   existing `duration_us` column (today defaulted to 0 on the persisted row) and to gain
   three payload fields it does not yet carry: a closed `work_class` tag, `cpu_us`, and a
   deterministic `cost_unit`. Those are enrichments of a row already written, not new rows.
2. **A new row per dispatch is a write-load hazard already characterized in this repo.**
   ADR-094 §5 works this arithmetic for a different variant and rejects unconditional
   per-tick emission on volume grounds. A literal per-op resource row would roughly double
   the existing audit stream, concentrated in exactly the high-throughput windows a quota
   would need to reason about, worsening the already-open events-table retention question
   (ADR-032, ADR-041, ADR-094 §5 all record this as unresolved and deferred).
3. **ADR-094 is the substrate this design extends, not a parallel system.** It already
   establishes additive variants on the closed `EventKind` enum (no migration required,
   since the `kind` column is untyped `TEXT`), best-effort direct `EventStore::append_event`
   calls in place of a new verb, edge-triggered emission for rare state transitions, and a
   deferred prune decision. This design's phase-span accounting is the same shape as
   ADR-094's `ChannelPollStarted` / `CheckpointOutcomeRecorded` variants and should extend
   that taxonomy rather than invent a sibling one.

### Is a subsystem warranted, or is this three small features plus metering a hosted deployment already owns?

The steelman for "no subsystem": dev-machine contention is an OS problem solved with an
advisory external lock convention for GPU work; hosted-deployment metering is an
accounting-layer concern handled elsewhere. What remains, on this reading, is phase
logging, a health field, a thread-priority call, and a read surface over existing events —
none of which needs a unifying model.

This does not hold, for three reasons:

- **A request counter cannot attribute non-request work.** It counts accounted
  requests at the router chokepoint. Background CPU work — warm, shared-embedder serving
  triggered by other callers' requests, maintenance passes — does not cross that counter at
  all. A request counter cannot become a cost meter by definition; it meters a different
  quantity.
- **The external GPU-contention convention is GPU-only and outside the daemon's control
  surface.** The daemon is not a party to it. That is precisely the shape of failure that
  motivates this design: a co-tenant process holding that lock has no visibility into, and
  no way to signal, the daemon's own CPU/embedder bursts.
- **The one thing piecemeal delivery cannot produce is a shared attribution unit.** If
  `work_class` and `cost_unit` are defined once, the same unit is read by an observability
  surface, classed by a scheduling posture, budgeted by a quota check at the Gate, and
  priced by accounting. Built piecemeal, the result is four things that do not share a key: a
  request counter, a wall-clock duration, a phase log, and an external lock — none of which
  can be joined to answer "which actor's ops cost how much, and was it warm or serving."

The subsystem survives this refutation, but resized: it is not a new component, storage
substrate, or event stream. It is a closed `work_class` enum, a `cost` sub-schema riding
the existing audit-row payload, reuse of the Gate's already-locked `Obligation` composition
model for quota, and phase-span `EventKind` variants extending ADR-094. The remainder of
this ADR specifies that model. A per-op resource stream, a subsystem that duplicates an
external accounting meter, or an OS-level enforcement layer the daemon has no privilege to
run are each considered and rejected below.

## Decision

The decision is a **unifying attribution model** — actor × `work_class` × a deterministic
`cost_unit` — riding the event plane ADR-094 already established, not a new subsystem. Five
parts:

### (a) A closed `work_class` enum

Four values, stamped on every event (default `interactive`). Cost dimensions (embedder
time, SQL time, inference time) are payload sub-fields, not classes, because embedding and
inference usually run _inside_ an interactive op rather than as a class of their own.

| `work_class`  | Covers                                                                                                                                                                                                                              | Scheduling posture                 |
| ------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------- |
| `interactive` | Request-driven synchronous verb dispatch. Default for all handlers.                                                                                                                                                                 | Highest; never throttled           |
| `warm`        | Cold-start ANN warm, embedder warm, index warm.                                                                                                                                                                                     | Bounded concurrency + low priority |
| `maintenance` | Checkpoint/TRUNCATE, reindex, backfill, prune, vacuum, versioning/merge sync.                                                                                                                                                       | Bounded concurrency + low priority |
| `inference`   | Local model inference run as a distinct background/batch phase (batch rerank warm, batch embed). Does not cover inline rerank or inline embedding inside an interactive op — those are dimensions of that op, not a separate class. | Bounded concurrency + low priority |

A fifth value requires an ADR amendment, matching how the existing closed taxonomies
(entity kinds, edge relations, note kinds, `EventKind`) are governed.

### (b) A `cost` sub-schema as payload enrichment of the existing audit row — no new row

Every dispatch already produces one `EventKind::Audit` row. (Amendment 3 narrows this for one
bounded case — transient audit-lane admission pressure on a fixed, named set of read verbs — where
the row may be dropped best-effort instead of committing; see that amendment for the exact scope.
Amendment 7 narrows it again for the successful dispatches of six named polling and
channel-maintenance verbs, which write no row or a sampled one.)
This design adds a `resource` object to that row's existing JSON `payload`, with no new row and no
migration:

```jsonc
// events.payload for the existing per-dispatch EventKind::Audit row, gains:
{
  "resource": {
    "work_class": "interactive", // the closed enum above
    "cpu_us": 1840000, // thread CPU time delta, always-on
    "cost_unit": 12, // deterministic i64, op-class weight
    "dims": { // present only when a sampling flag is set
      "embedder_us": 1700000,
      "sql_us": 90000
    }
  }
}
```

`cpu_us` (thread CPU time via `CLOCK_THREAD_CPUTIME_ID` on Linux, the corresponding macOS
thread-time API) is always-on: one clock read before and after the handler runs, at
negligible marginal cost since the row is already written. `cost_unit` is a deterministic
`i64` computed from an op-class weight table (embedding-bearing verbs weigh more than a
verb like `stats`); this is the number quota and accounting count, because it is replayable
independent of measurement noise. `cpu_us` is the measured, non-deterministic number
diagnostics read. The `dims` split (embedder time vs. SQL time vs. inference time) sits
behind a sampling flag: most ops do not need the split, and it is cheap to sample but
expensive to always compute.

Row identity fields already present and reused: `actor`, `verb`, `namespace`, `outcome`,
`session_id`, `created_at`. The existing `duration_us` column becomes the wall-clock
measure and must be populated at this stage (the persisted audit row currently defaults
it to 0).

An update dispatch's success row carries resource.record = {kind, text_bytes}: the kind of the
record updated and the UTF-8 byte length of its stored text after the update; it carries no id
and no text, and it is not part of units or the response usage.

### (c) Phase-span `EventKind` variants, extending ADR-094's additive mechanism

Background work that is not itself a verb dispatch (an ANN warm pass, a reindex, a
checkpoint-triggered maintenance pass) gets new `EventKind` variants in the same style as
ADR-094's `ChannelPollStarted` / `ChannelPollFailed` / `CheckpointOutcomeRecorded` family:
`PhaseStarted`, `PhaseCompleted`, `PhaseCancelled`. These are additive to the existing
closed `EventKind` enum (no schema migration, since `kind` is untyped `TEXT`) and are
edge-triggered — one pair of rows per phase occurrence, not a per-tick row:

```jsonc
// EventKind::PhaseStarted | PhaseCompleted | PhaseCancelled
{
  "work_class": "warm",
  "phase": "ann_warm",
  "corpus_size": 553000, // on Started
  "wall_us": 41000000, // on Completed / Cancelled
  "cpu_us": 514000000 // on Completed / Cancelled
}
```

Emission is best-effort, direct `EventStore::append_event`, matching ADR-094's emission
contract exactly: not a new wire-surface verb, logged and swallowed on a write failure, and
a no-op when no `EventStore` is configured.

**Write-load bound.** The WAL pathology this repo has previously hit (issue #580, ADR-091)
was a reader pinning the checkpoint boundary — a growth-by-pin failure, not a
growth-by-row-count failure. This design keeps added row count small and bounded
regardless: payload enrichment adds zero new rows (roughly 80-120 extra bytes on a row
already written, well under the SQLite page size, no material change to frame-per-row
cost). Phase-span rows are rare and edge-triggered — on the order of a few per cold start
or per maintenance occurrence, a bound of under 1,000 rows/day even on a busy multi-seat
box, well under 300 KB/day. The rejected alternative, a literal per-op resource row, was
estimated at roughly double the existing audit stream — at an illustrative sustained 10
dispatches/second that is over 800,000 rows/day of pure duplication, concentrated in the
same high-throughput windows a quota would need to reason about. That alternative is
refuted on this arithmetic and is not what this design does. The events-table
retention/prune question stays open and unresolved by this ADR (see Open Questions); this
design adds a small, known, bounded increment to a growth class that already exists, not a
new one.

### (d) Quota as Gate `Obligation` composition — one mechanism, two policies

Quota is enforced at exactly one seam, the Gate (ADR-018), keyed on actor attribution,
never on namespace, matching the standing architecture (namespace is attribution, not
isolation). The mechanism wraps the base `Gate` by composition, the same pattern ADR-018
already anticipates for a `StrictGate` adapter:

```rust
// Obligation::RateLimit is already locked (ADR-018) and currently unenforced.
// Meter is a proposed addition, the counting variant this design needs.
enum Obligation {
    RateLimit { window_secs: u64, max: u32 },  // ADR-018, shape locked, unenforced today
    Meter     { tag: String, dimensions: Vec<String> },  // proposed
    // ...existing Audit / Custom
}

/// Wraps any base Gate.
struct QuotaGate<G: Gate> {
    inner: G,
    counter: Arc<dyn QuotaCounter>,   // durable, shared across the multi-seat topology
    policy: QuotaPolicy,              // Hard (cloud) | Soft (local)
}

trait QuotaCounter: Send + Sync {
    fn usage(&self, actor: &ActorRef, window: Window) -> Result<i64, QuotaError>;
    fn reserve(&self, actor: &ActorRef, est_cost: i64) -> Result<ReservationId, QuotaError>;
    fn finalize(&self, id: ReservationId, actual_cost: i64) -> Result<(), QuotaError>;
}
```

One mechanism, two policies, over the same `cost_unit`:

- **Hard (cloud):** over-budget denies (`Deny` with a rate-limited reason), reserving the
  estimated cost before dispatch and failing closed if the reservation write itself fails —
  mirroring the delivered cloud router's reserve/finalize design rather than
  fire-and-forget metering, which has previously under-counted credits when it lacked a
  synchronous pre-check.
- **Soft (local):** over-budget allows, with an obligation that lowers the op's
  scheduling posture (a separate `qos_posture` field on the obligation, e.g.
  `defer_behind_interactive`), never a refusal. The op's `work_class` is not mutated:
  `work_class` records what the work _is_ (the attribution join key), while the quota
  obligation records how it is _scheduled_; an interactive request that is over budget
  remains attributed as interactive.
- **Advisory-first staging:** meter, expose, and alert now; wire enforcement behind
  configuration later. This matches ADR-018's own precedent of locking an obligation's
  shape before enforcing it (`RateLimit` today) and how other staged-authority surfaces in
  this system have shipped an authoritative floor with advisory behavior above it.

Two separate mechanisms — one local, one hosted — would mean building and reconciling a
meter twice and risking drift on what a "unit" even is. One mechanism with two policies
keeps a single attribution unit across internal stability and accounting, at the cost of
designing the counter's durability and shared-state model once, correctly, for the
multi-tenant topology.

### (e) Contention signal: pull, not push — the daemon does not join the external lock

Co-tenant contention (a long-running GPU-bound measurement sharing the same box as the
daemon) is resolved by a pull-based health surface plus a voluntary, TTL-bounded deferral
flag, not by the daemon blocking on the fleet's external advisory lock convention.

- The daemon exposes busy/dirty state via a health read surface. Co-tenants poll it.
- Any caller can request quiet with a TTL via a dedicated verb. Background phases
  (`warm`, `maintenance`) check this flag at their existing yield points and voluntarily
  defer or slow down. The TTL bound means a crashed requester cannot wedge the daemon
  indefinitely.
- The daemon takes no code dependency on the external lockfile and does not block on it. A
  holder of that lock can additionally request quiet from the daemon before measuring; the
  two conventions coexist without the daemon becoming a party to the lock itself.

Making the daemon a party to the external lock (blocking acquisition before entering a
heavy phase) was considered and rejected: it couples daemon liveness to a convention that
lives outside this repo, and risks priority inversion — a long external measurement could
starve ANN warm indefinitely, which defeats the purpose of a warm daemon. A warm daemon
must degrade to slower under contention, never to stopped.

## Rejected alternatives

| Alternative                                                                       | Why rejected                                                                                                                                                                                                                                                                                                                                                          |
| --------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| A new durable `resource` event row on every verb dispatch                         | Roughly doubles the existing per-dispatch audit stream at exactly the high-throughput windows a quota would need to reason about (illustrative: +800K+ rows/day at a sustained 10 dispatches/sec), worsening the already-open events-table retention question instead of adding a small bounded increment. Accounting instead rides the row already written.          |
| A live in-daemon ring buffer as the only accounting layer, with no durable rows   | Loses post-hoc attribution — the exact failure this design exists to close (the motivating incident could not be reconstructed after the fact from any artifact). A ring buffer remains useful for sub-second live snapshots, but only alongside, not instead of, the durable phase-span layer.                                                                       |
| OS-level scheduling as the sole enforcement locus (cgroups, hard thread priority) | The daemon is unprivileged on both surfaces it must run on — an unprivileged dev-machine process and an unprivileged hosted micro-VM — so real preemption is not available. Cooperative in-daemon work classes are the portable, load-bearing mechanism; OS niceness is a thin, best-effort backstop for the lowest-priority classes only, not the primary guarantee. |
| The daemon as a party to the external GPU-contention lock                         | Couples daemon liveness to a convention outside this repo's control and risks priority inversion (a long external hold starves background warm indefinitely). A warm daemon must degrade to slower, never to stopped; resolved instead by a pull health surface plus voluntary, TTL-bounded deferral.                                                                 |
| One omnibus ADR covering accounting, scheduling, contention, and quota together   | Cannot land as one reviewable unit across scopes of different maturity, and would block the near-term accounting/observability slice on quota semantics that are not yet near-term. Sequenced instead as a capstone model plus incremental sub-ADRs (Staged Landing Plan below), so the near-term slice ships without waiting on the others.                          |

## Staged landing plan

**Stage 0 — this ADR (design only).** The attribution model: the `work_class` enum, the
`cost` payload sub-schema, and the deterministic `cost_unit`. No code changes. Names
ADR-094 as the event-plane substrate it extends, ADR-018 as the enforcement seam, and
ADR-091 as the write-load constraint this design is bound by.

**Stage 1 — accounting and observability (near-term).** Extends ADR-094's `EventKind` set
with the `PhaseStarted` / `PhaseCompleted` / `PhaseCancelled` variants; populates the
existing audit row's `duration_us` (today defaulted to 0 on the persisted row) and adds the
`resource` payload enrichment; adds a daemon resource self-report (cumulative CPU, RSS,
current background-phase name) to the existing health read surface; adds a windowed,
per-actor, per-kind read verb over the event plane that also surfaces the new `work_class`
/ `cost_unit` fields. Payload-only and additive-enum-only — no new migration, no new table.
In terms of the filed issues: this stage covers #723 asks 1 and 2 (phase logging, health
self-report) and #724 Ask A (windowed event counts). #723 ask 3 (QoS for warm-path work)
lands in Stage 2, and #724 Ask B (section co-usage aggregates) is a knowledge-pack read
surface outside this ADR's scope, tracked on that issue independently.

### Stage 1 clarification: audit-row write timing

Populating `duration_us` on the existing audit row (above) requires knowing how long dispatch
took, which is only known after dispatch returns. The implementation therefore defers the
Allow-outcome audit row's durable append until after `pack.dispatch` resolves, so the row can
carry the measured `duration_us` and an outcome derived from the actual dispatch result
(`Success` for `Ok`, `Error` for `Err`) instead of a value fixed before the result is known.

The consequence: if the process crashes, panics, or is killed mid-dispatch — after the gate
allows the call but before the deferred row is appended — that one dispatch's audit row is
lost entirely, not merely incomplete. This widens a pre-existing narrow-case trade-off (the
prior implementation deferred only around a single verb shape) to every Allow-outcome verb.

This is accepted, not an oversight. The alternative — appending a row before dispatch runs, so
a crash cannot drop it — means every Allow-outcome row starts life recording an outcome that
has not actually happened yet (`Success`, before the handler has returned) and a `duration_us`
of 0. That row is not more complete; it is a preserved misattribution that a crash prevents
from ever being corrected. The event log is the attribution and cost-accounting plane this ADR
specifies — it is not the crash-forensics surface; the daemon's own process log is, and it is
unaffected by this trade-off.

**Upgrade path (not built in Stage 1).** If audit completeness across a crash ever becomes a
hard requirement (for example, a compliance obligation), the design moves to a durable
pre-dispatch append plus a narrow finalize/update seam on the event store that sets the final
`duration_us` and outcome once dispatch resolves — two rows' worth of state collapsed onto one
row's identity, rather than one row written twice. That seam does not exist today; this
paragraph records the fork so it is findable if the requirement arrives.

**Stage 2 — scheduling and QoS (sub-ADR).** The per-work-class bounded-concurrency
semaphore and lowered thread priority for the `warm` and `maintenance` classes (#723 ask
3); the voluntary quiet-request verb and TTL-bounded deferral at background yield points;
the external-lock reconciliation described in (e). Telemetry-first: class thresholds are
chosen against Stage 1's measured data, not guessed, consistent with this repo's existing
instrument-before-enforcement doctrine (ADR-091).

**Stage 3 — quota at the Gate (sub-ADR).** The `QuotaGate` composition wrapping the base
`Gate`, wiring the durable shared counter, advisory-first per (d) above.

No stage invalidates a filed shape of a prior near-term ask; each stage is additive on top
of the previous.

## Open questions

1. **Whether per-actor embedder CPU can be attributed at all.** The embedder is a shared
   in-process resource serving many callers' ops concurrently. Thread CPU time measured on
   the dispatching task may not capture CPU the embedder thread spends on that task's
   behalf, and embedder time is the dominant cost component in every embedding-bearing op —
   the actual mechanism of the incident that motivates this design. If attribution fails,
   the per-actor `cpu_us` under-counts exactly the cost that matters most, though
   `cost_unit` (a deterministic op-class weight, not a measurement) is unaffected by this
   risk and remains the accounting-safe fallback. This is the riskiest assumption in this
   design and is not resolved here: a measurement spike to confirm or refute per-actor
   embedder-CPU capture is needed before `cost_unit` weights are finalized, ahead of Stage 1
   shipping any accounting-facing use of the number.

   **Resolved 2026-07-08 — NOT-CAPTURED.** The measurement spike returned a verdict against
   per-actor embedder-CPU attribution, for reasons sharper than the mechanism feared above:

   - The embedder does not escape to another thread. `lattice-embed`'s `encode_batch` runs
     synchronously inline on the OS thread polling the dispatching task (`spawn_blocking`
     is used only for one-time model loading, not per-call inference), so the feared
     dispatch-thread/embedder-thread split does not exist.
   - The codebase has no per-thread CPU measurement at all. The only CPU capture is
     process-wide `getrusage(RUSAGE_SELF)` (`khive-runtime/src/resource.rs`), wired into
     the ANN warm-task phase spans and the `comm.health` resource snapshot; the
     per-dispatch audit row's `duration_us` is wall-clock only.
   - Measured: process-wide `getrusage` over-attributes by a factor matching concurrent
     worker occupancy (a reproducible ~2x on a 2-worker runtime, variance under 0.15%
     across 30 samples). Extended to per-dispatch rows it would charge each actor for
     other actors' concurrent CPU — actively contaminated, not merely incomplete.
   - Measured: under contention, half of async tasks migrated OS threads across a single
     `.await` point, so any `CLOCK_THREAD_CPUTIME_ID` bracket wider than the single
     non-yielding embed call is unsound without a same-thread guard, which does not exist
     in the codebase today.

   Consequence: `cost_unit` weights are finalized as deterministic op-class weights (the
   fallback this section anticipated). Measured `cpu_us` is not a calibration source for
   embedding-bearing ops and, where surfaced, is documented as process-wide rather than
   per-actor.
2. **Events-table retention and prune.** This design adds a small, bounded increment to an
   existing, already-unaddressed growth pattern. It does not resolve the retention question
   recorded as open in prior ADRs (ADR-032, ADR-041, ADR-094) and does not attempt to; it is
   flagged here, not decided.
3. **Whether the internal Gate quota or the delivered cloud router meter is authoritative
   in a hosted deployment.** This is a product and resource decision, not a design
   decision, and is deliberately deferred rather than resolved by this ADR. The
   recommendation carried forward is that both meters count the same `cost_unit`, so
   whichever is authoritative in a given deployment, the two coexist without drifting on
   what a unit means; which one gates a request in the hosted product is left to a
   separate, later decision by whoever owns that product surface.

## Consequences

### Positive

- One attribution unit — actor × `work_class` × `cost_unit` — is defined once and read by
  four consumers (observability, scheduling posture, Gate quota, and accounting) instead of
  four independently-defined, non-joinable measures.
- No new storage substrate. Accounting rides the audit row ADR-094 already established as
  the daemon's default construction; phase spans extend the same closed `EventKind`
  mechanism ADR-094 already specifies. No new migration for Stage 1.
- Quota reuses the Gate's existing composition and obligation-staging pattern (ADR-018)
  rather than inventing a second enforcement seam.
- The write-load cost of Stage 1 is small and bounded (payload bytes plus a low daily count
  of edge-triggered rows), quantified against the specific pathology (checkpoint-pin, not
  row-count) this repo has previously hit.
- Sequencing by maturity (Staged Landing Plan) lets the near-term accounting slice ship
  without waiting on quota or scheduling design.

### Negative

- `cost_unit` weights cannot be finalized with confidence until the embedder-attribution
  open question is resolved; shipping Stage 1 before that spike means the diagnostic
  `cpu_us` field may be known-incomplete for embedding-bearing ops from day one.
  Mitigated: `cost_unit` (deterministic, weight-based) is distinct from `cpu_us` (measured)
  precisely so a measurement gap in one does not compromise the other's use for accounting.
- Two Gate-quota policies (hard, soft) over one mechanism means the shared `QuotaCounter`
  durability model must be correct across a multi-seat topology from the start; getting
  this wrong affects both deployments at once, since they share the mechanism.
  Mitigated: reuses the already-delivered cloud reserve/finalize design rather than
  inventing a second model.
- A closed four-value `work_class` enum will eventually need a fifth value (a new
  background-phase category) requiring an ADR amendment, matching every other closed
  taxonomy in this system.

### Neutral

- Stage 1's write-load addition is negligible against current growth (see Decision (c)) but
  is not zero; it is one more small, known contributor to the still-open events-table
  retention question, unchanged in kind.
- The contention-signal design (e) does not replace the external GPU-contention lock
  convention; it coexists with it. Fleet-wide reconciliation of the two conventions across
  processes other than the khive daemon is out of scope for this ADR.

## Not covered (deliberate scope exclusions)

- System-wide or cross-machine scheduling and orchestration outside this daemon.
- Replacing or taking ownership of the external GPU-contention lock convention.
- An external accounting meter and its reserve/finalize/payment integration — the
  internal Gate quota is its analog and is designed to share its `cost_unit`, not to rebuild
  it.
- Events-table prune/retention policy — an inherited open question (see Open Questions).
- Any WAL journal-mode or writer-serialization redesign — out of scope per ADR-091.
- Memory/RSS hard caps or OOM policy — Stage 1 only self-reports RSS; no enforcement.
- Disk-space quota or a free-space floor — an operator/OS concern, not this subsystem.

## References

- ADR-018: Authorization Gate — the Gate as the sole policy seam; `Obligation` composition
  and staging precedent; the `StrictGate`-style wrapper pattern this design's `QuotaGate`
  follows.
- ADR-091: WAL Snapshot Lifetime — the checkpoint-pin write-load pathology this design is
  bound by; the instrument-before-enforcement doctrine Stage 2 follows.
- ADR-094: Sequencing-Assertable Lifecycle Telemetry Events — the event-plane substrate
  (the existing per-dispatch audit row, the closed additive `EventKind` mechanism, the
  best-effort direct `append_event` emission contract) this design extends rather than
  duplicates.

## Amendment 1 (2026-07-13): Batch-Scaled `cost_unit` and Daemon-Startup Warm-Hook Attribution

**Status**: Accepted and implemented in PR
[#927](https://github.com/ohdearquant/khive/pull/927), merged on 2026-07-13 as
`68e9325a039f0975f9caaa64ee5fb834ba874aa2`.

The shipped boundary is precise: successful dispatch audit rows carry deterministic
`resource.cost_unit`; all dispatch outcomes carry `resource.work_class`; and the kg and knowledge
embedder warm hooks emit phase spans. `brain.event_counts` later gained `total_cost_unit` and
`cost_unit_by_verb` aggregation in PR #958. The formula is implemented, but its current weight
table is still the uncalibrated baseline (`base_weight = 1` for every verb and
`per_item_weight = 1` for embedding-bearing verbs). Stage 2 scheduling and Stage 3 quota
enforcement remain outside this amendment and are not implied by its accepted status.

### Context

Open Question 1 (resolved 2026-07-08, above) settled a narrower question: whether
per-actor embedder CPU time is measurable. It is not, so `cost_unit` was already
committed to being a deterministic op-class weight rather than a measured quantity. This
amendment answers the question that resolution left open: given `cost_unit` is
weight-based, where does the weight attach to an actor, and is the attachment as
specified in Decision (b) and (c) correct. A 2026-07-13 spike traced every embedder call
site to its caller and found two concrete gaps, both closed here without opening new
design surface: the illustrative payload in Decision (b) implies one weight per verb
dispatch, which undercounts batch- and fan-out-shaped verbs by orders of magnitude; and
two daemon-startup warmup call sites run entirely outside any dispatch and are invisible
on the event plane today, contrary to what Decision (c) already specifies for background
phase work. Both gaps stay inside Stage 1 (accounting and observability); neither opens
Stage 2 (scheduling) or Stage 3 (quota) scope.

### Part 1: `cost_unit` scales with batch size and per-item model fan-out, for every dispatch

Decision (b)'s illustrative payload shows `cost_unit` as a single number per verb
dispatch, and its own context already establishes that every dispatch gets a weight from
a deterministic op-class table, with embedding-bearing verbs weighing more than a verb
like `stats`. This amendment keeps that every-dispatch scope (it does not narrow Decision
(b) to a subset of verbs) and corrects two undercounts in how the weight for
embedding-bearing verbs is computed: `knowledge.index` pages and embeds up to the full
selected corpus in one dispatch, not a 1000-item ceiling (see the correction below), and
`create` / `memory.remember` fan out one embed task per registered embedding model, not
one embed call per dispatch (`crates/khive-runtime/src/operations.rs:809-822` for entity
creation, the equivalent note-creation fan-out at `:2722-2735`, reached by
`memory.remember` through `crates/khive-pack-memory/src/handlers/remember.rs:123-136`). A
flat, model-count-blind weight would charge a single-model and an N-model `create`
identically, exactly as it would charge a 1-item and a full-corpus `knowledge.index`
identically.

`cost_unit` is redefined as:

```text
cost_unit = base_weight(verb) + per_item_weight(verb) × item_count × model_count
```

computed with checked `i64` arithmetic (`checked_mul` for each product, `checked_add` for
the sum). On overflow, the row's `cost_unit` clamps to `i64::MAX` rather than the field
being omitted, so determinism and replayability are unaffected and the two-meanings rule
for absence, below, is never given a third case.

- `base_weight` and `per_item_weight` are deterministic, hand-set constants per verb
  class, fixed at implementation time and not measured, consistent with Decision (b)'s
  existing requirement that `cost_unit` stay deterministic and replayable, and with Open
  Question 1's resolution that per-actor CPU is not attributable, so `cost_unit` was
  already the accounting-safe fallback. For every verb that is not embedding-bearing,
  `per_item_weight(verb) = 0`, so `item_count` and `model_count` play no role and
  `cost_unit` reduces to `base_weight(verb)` alone, matching Decision (b)'s original
  `stats`-verb illustration.
- `item_count` is read from the dispatch's own JSON result value, already in scope at the
  emission seam described below, not from a new counter, and is defined per
  embedding-bearing verb family:
  - `create` (kind=entity/note), singleton call, and `memory.remember`: `1`.
  - `create`, bulk call (`items=[...]`): not embedding-bearing. The bulk path routes to
    `create_many`, which intentionally skips embedding for bulk structural ingest and
    backfills vectors later via a separate `reindex` call
    (`crates/khive-runtime/src/operations.rs:4698-4709,4893-4894`). Bulk `create`
    therefore falls under the non-embedding-bearing `base_weight(verb)`-only case above
    (`per_item_weight(verb) = 0`), regardless of its `created`/`attempted` summary
    counts; a distinct structural-ingest cost term, scaled by items actually written
    rather than an invoked-model count, is a separate design question this amendment
    does not open. `link` has no embedding-bearing path either (edges carry no embedded
    body) and is not part of this list; its dispatches fall under the same
    non-embedding-bearing case, regardless of its own bulk summary shape
    (`crates/khive-pack-kg/src/handlers/link.rs:61-72,138-148`).
  - `update`, `memory.recall`, `knowledge.search` / `compose`: `1` (each is a single
    entity/note update, or a single query embedding, never a batch).
  - `knowledge.index`: `result["total"]`, the full selected-item count computed across
    all internally paged reads, not the `batch_size` clamp (see the correction below).
- `model_count` is the number of embedding models actually invoked for this dispatch:
  - `memory.remember`: `1` when the caller passes an explicit `embedding_model`
    parameter naming a single model (`crates/khive-pack-memory/src/handlers/remember.rs
    :117-118,134`); otherwise the length of `registered_embedding_model_names()` read at
    dispatch time. `0` is a valid value when no embedding model is registered at all: no
    embed call is issued, so the whole `per_item_weight(verb) × item_count ×
    model_count` term is `0` regardless of `item_count`, and `cost_unit` is
    `base_weight(verb)` alone for that dispatch. The remember still happened; no
    embedding work backs its cost.
  - `create` (kind=entity/note), singleton call: the length of
    `registered_embedding_model_names()` read at dispatch time, with the same `0` case
    as above. `create`'s parameters carry no `embedding_model` field
    (`crates/khive-pack-kg/src/handlers/params.rs:29-45`), so the explicit-single-model
    override above is `memory.remember`-only and does not apply here.
  - `update`, `memory.recall`, `knowledge.search` / `compose`, `knowledge.index`: `1`.
    None of these paths fan out to more than one embedding model; each invokes exactly
    one (a query-embedding model, or the single configured default embedder).

The emission seam is unchanged from Decision (b): the existing deferred per-dispatch
audit-row construction in `crates/khive-runtime/src/pack.rs`, the block spanning the
measured `dispatch_us` (`:1205-1207`) through the Allow-outcome success arms that build
the row (`:1217-1290`). `verb`, the gate-resolved actor and namespace, and the verb's own
success `result: &Value` are all in scope there for the embedding-bearing verb families
above; no plumbing change reaches into `KhiveRuntime::embed*` itself.

**`knowledge.index` correction.** The `batch_size` parameter
(`crates/khive-pack-knowledge/src/knowledge/index_handler.rs:35`, `clamp(1, 1000)`)
bounds the internal SQL page size and the per-chunk embed grouping only, not the
dispatch's total work: when `ids` is not given, the handler pages through the entire
selected corpus (`:60-88`) and returns the full count as `result["total"]` (`:90,
245`). One `knowledge.index` dispatch can therefore process far more than 1000 items,
and `item_count` above uses that full `total`, never the 1000 ceiling.

Payload shape (extends Decision (b)'s sketch; no new top-level fields):

```jsonc
// events.payload for the existing per-dispatch EventKind::Audit row
// (AuditEvent, crates/khive-gate/src/audit.rs), gains an additive `resource` object:
{
  "resource": {
    "work_class": "interactive",
    "cost_unit": 340 // deterministic i64, checked arithmetic per the formula above
  }
}
```

`resource.cost_unit` remains a single `i64` field. The batch, fan-out, and model-count
signals are inputs to the formula that computes it, never separate persisted fields.
`AuditEvent`'s doc comment already states the compatibility contract this relies on: "the
JSON projection of this struct is the public contract" and "field names are stable.
Adding fields is non-breaking" (`crates/khive-gate/src/audit.rs:10-11`). `resource`, and
`cost_unit` within it, is exactly this kind of additive field: no schema migration, no
change to any existing field's meaning.

**Missing `resource.cost_unit` evidence for a dispatch has exactly four meanings** (the third added
by Amendment 3, the fourth by Amendment 7). In the first two a stored audit row lacks the field; in
the last two the dispatch has no stored row at all:

1. A pre-amendment event, written before a producer emitted this field.
2. A dispatch that errored. The deferred audit path persists an `Error`-outcome row
   (`crates/khive-runtime/src/pack.rs:1260-1274`) with no successful handler `Value` to
   read `item_count` from, so `resource.cost_unit` is omitted rather than computed for
   any failed or incomplete dispatch.
3. A successful dispatch of one of Amendment 3's named read verbs whose audit row was dropped
   best-effort under transient audit-lane admission pressure. Unlike (1) and (2), the caller
   received a successful result — see Amendment 3 for the exact scope and the counters that make
   this case distinguishable from the other two.
4. A successful dispatch of one of Amendment 7's six named verbs whose row that amendment omits or
   does not select, so no row is built. As in (3) the caller received a successful result; Amendment 7's per-verb
   counters count these dispatches.

Because this amendment keeps Decision (b)'s every-dispatch scope, there is no third
"verb not yet covered" case: every dispatch that resolves `Ok` gets a `resource.cost_unit`
value, embedding-bearing or not — except the bounded admission-pressure case Amendment 3 adds for
a fixed, named set of read verbs, where the row (and the `resource.cost_unit` value it would have
carried) may be absent because it was dropped best-effort, not because the verb is uncovered.
Amendment 7 adds a second exception: the success rows it omits or does not select. A
missing value outside those named cases is never inferred, defaulted to zero, or
backfilled after the fact. This mirrors the absence-is-exclusion convention
`counts_by_work_class` already applies to `work_class`: a row with no `work_class` is
skipped, not counted into a default bucket.

### Part 2: daemon-startup embedder warmups get phase-span events, attributed to the daemon principal

`KgPack::warm()` (`crates/khive-pack-kg/src/dispatch.rs:55-57`) and
`KnowledgePack::warm()` (`crates/khive-pack-knowledge/src/pack.rs:101-109`) each call the
runtime's embedder once at daemon construction (or lazily on first pack install) to warm
it. Both run through `PackRuntime::warm(&self)` (`crates/khive-runtime/src/pack.rs:232`),
which takes no `NamespaceToken` argument, so neither call executes inside `dispatch()` or
under the Gate. Before PR #927 there was no actor in scope, no audit row was written (there
was no dispatch to attach one to), and both embedder-warmup passes were invisible on the event
plane entirely, the one concrete gap in Decision (c) as written, which already commits
background phase work of this shape to `PhaseStarted` plus a terminal event.

Both hooks emit `PhaseStarted`, followed by exactly one terminal event: `PhaseCompleted`
for every outcome except a benign shutdown cancellation, and `PhaseCancelled` only for a
benign shutdown cancellation, matching the cited ANN helper's own terminal-selection rule
exactly (`crates/khive-pack-memory/src/ann.rs:1023-1071`). This is one start event and
exactly one of two possible terminal events, never a "triple" or a "pair" emitted
together, and never both terminal events for one warm pass. `work_class: "warm"` is
already a member of the closed enum in Decision (a) (its "Covers" column already names
"embedder warm" explicitly, so no enum amendment is required); `phase:
"kg_embedder_warm"` for `KgPack::warm()`, `phase: "knowledge_embedder_warm"` for
`KnowledgePack::warm()`. `corpus_size` on the `PhaseStarted` payload is optional
(`crates/khive-storage/src/telemetry.rs:112`) and has no meaningful value for an embedder
warmup call (there is no corpus being counted, only a warm invocation); both hooks emit
`None`.

`KgPack::warm()` calls the embedder unconditionally, so its span brackets the whole hook
body unconditionally, matching the current code shape. `KnowledgePack::warm()` only
spawns its embedder warmup when `runtime.default_embedder_name()` is non-empty
(`crates/khive-pack-knowledge/src/pack.rs:101-108`); its span goes only inside that
existing configured-embedder branch, wrapping the spawned `tokio::spawn` body that
performs the actual embed call, not the unconditional part of `warm()` that also runs
`vamana::warm_known_snapshots`. An unconditional span around all of `warm()` would record
a phase for an embedder warmup that never ran whenever no embedder is configured.

Attribution: since `warm()` receives no token, each hook mints its own the same way an
existing precedent in this codebase already does. `khive-pack-memory`'s ANN
background-rebuild task faces the identical shape of problem: it calls
`ensure_ann_for_model` from a daemon-owned background loop with no caller-supplied
token, and mints one via `rt.authorize(Namespace::local())`
(`crates/khive-pack-memory/src/ann.rs:842`) before calling in.
`KhiveRuntime::authorize` resolves the actor from `RuntimeConfig.actor_id`
(`crates/khive-runtime/src/runtime.rs:441-442`): a configured deployment id when one is
set, otherwise `ActorRef::anonymous()` (actor id `"local"`) as the documented fallback
(`crates/khive-runtime/src/runtime.rs:437-440`). This is what "attributed to the daemon
principal" means concretely: not a caller identity, since none exists at startup, but the
same deployment-level actor every other unattributed daemon-internal event already
resolves to. `KgPack::warm()` and `KnowledgePack::warm()` mint their token via
`self.runtime.authorize(Namespace::local())` and use it to emit the `PhaseStarted` /
terminal pair, mirroring the emission helper at
`crates/khive-pack-memory/src/ann.rs:1079-1089` (`emit_ann_warm_phase_event`):
best-effort, `EventStore` resolution failure or payload serialization failure is logged
and swallowed, never propagated to fail the `warm()` call itself. `KhiveRuntime::embed`
itself takes no token (`crates/khive-runtime/src/retrieval.rs:70`), so a token-mint
failure removes only the phase-span telemetry for that warm pass: it is logged, and the
embed warmup call proceeds unaffected by the authorization outcome. This preserves
`PackRuntime::warm`'s documented contract that overriders "must make it idempotent and
infallible: any errors are logged internally, not propagated to the caller"
(`crates/khive-runtime/src/pack.rs:230-231`).

ADR-028 Amendment A2 narrows the persistence side of this rule for read-only
snapshot runtimes: the embedder warm invocation may still run, but the shared
phase emitter returns before `EventStore` resolution and emits no start or
terminal row. A known-rejected append is not considered read-only telemetry;
it would still enter a writer-bearing path. Writable runtimes retain the exact
pair contract above.

This is Stage 1 work: it extends Decision (c) with two additional emission sites, and
requires no `work_class` enum amendment, no `EventKind` amendment, and no schema
migration. It is a wiring gap in two `warm()` implementations, closed by reusing an
already-proven mechanism, not new design surface.

### Consequences

- Positive: the shipped `cost_unit` formula is usable as the deterministic input to future
  Stage 3 quota accounting, since it already accounts for both the batch-size
  and model-fan-out undercounts a naive per-verb weight would have missed at scale. The
  two daemon-startup warmup passes join the rest of the daemon's background work (ANN
  warm, checkpoint, channel poll) on the event plane instead of remaining the one silent
  gap.
- Negative: the deterministic weight table now needs `base_weight` and `per_item_weight`
  per verb class (with `per_item_weight = 0` for every non-embedding-bearing verb), plus
  a fixed `model_count` rule per embedding-bearing verb family; all of it hand-set and
  documented at implementation time, under the same governance Decision (b) already
  established for the single weight it replaces.
- Neutral: this amendment does not change Decision (a)'s `work_class` enum, Decision
  (d)'s quota mechanism, or Decision (e)'s contention signal, and it reaffirms rather
  than narrows Decision (b)'s every-dispatch scope. It corrects how the weight for
  embedding-bearing verbs is computed and closes two Stage 1 emission gaps identified by
  measurement, without opening new design surface or altering the Staged Landing Plan's
  stage boundaries.

## Amendment 2 (2026-07-21): Itemized Executed-Usage Counters — Response-Envelope `usage` and Audit-Row `resource.units`

**Status**: Accepted; partially implemented in PR
[#1231](https://github.com/ohdearquant/khive/pull/1231), merged on 2026-07-22 as
`bb764bf58f06a8c651b93c3d223dd75dcf6f0a74` (ported in the current history as
`b0d92a67aa2f69d070daca6911384057cc9bdca6`).

The shipped implementation provides the seven-counter `UsageContext`, per-operation MCP envelope
`usage`, and the identical frozen audit snapshot at `resource.units` on every audit row that is
written (Amendment 7 names the success rows that are not). Production increments exist
for embedding, FTS, vector probes, graph hops, graph-store round trips, and successfully appended
event rows. Runtime entity/note multi-model create paths explicitly propagate the context into
their joined child tasks.

The remaining gaps are observable in current code and are not papered over by this status:

- `ann_jobs_consumed` has no production increment site, so it is always absent/zero.
- spawned per-model work in `memory.recall` does not re-enter the usage scope, so those child
  tasks can under-report `embed_calls`, `vector_passes`, and related work;
- `db_round_trips` is instrumented at graph-read seams, not as a universal counter for every SQL
  or storage call; and
- Part 5's `[request] max_ops` deployment setting is not parsed or enforced. The shipped parser
  ceiling remains the constant `khive_request::MAX_OPS = 100`.

### Context

Decision (b)'s `cost_unit` is deliberately deterministic and request-shaped: it is
computed from the verb, its params, and its result summary, so it is replayable and
noise-free. Amendment 1 fixed its batch and model-fan-out scaling. What it cannot do,
by construction, is report **executed** work: for a growing verb class the executed
work is not derivable from the request at all:

- Graph verbs (`traverse`, `context`, `neighbors`) cost **edges actually expanded**,
  which depends on the graph at the anchor, not on `max_depth`/`hops` (the BFS in
  `khive-runtime/src/graph_traversal.rs` runs one `batch_neighbors` round-trip per
  frontier level; `max_depth` is only a bound).
- Read verbs perform backlog-dependent ANN index maintenance (the warm-path consumer
  drains `ann_write_log` during `memory.recall` / `knowledge.search`), work whose size
  is a function of the backlog at call time, invisible to the caller.
- Optional parameters change the executed shape: `knowledge.compose` without
  `domain_ids` runs a full internal `suggest` (one extra query embed, FTS pass, and ANN
  pass); `knowledge.search(decompose=true)` splits one FTS pass into per-concept
  passes; `context(entity_ids=..., query omitted)` skips the hybrid-search anchor
  entirely.
- Per-engine fan-out differs per verb: `memory.recall` embeds the query once per
  configured engine, while kg `search` embeds only with the default engine.

A consumer that wants to account for usage by actuals — a quota policy under Decision
(d), an external usage reader, or a diagnosing operator — currently has nothing
per-dispatch except the estimate. This amendment adds the measured, itemized
counterpart without disturbing `cost_unit`'s role.

### Part 1: a closed unit-counter vocabulary

Seven counters, all non-negative integers, all "executed during this dispatch, inline":

| Counter             | Unit meaning                                                                                                                                                                                                                                                                             |
| ------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `embed_calls`       | one text run through one embedding engine — a batch of k texts through one engine counts k, per engine                                                                                                                                                                                   |
| `fts_passes`        | one FTS5 query execution                                                                                                                                                                                                                                                                 |
| `vector_passes`     | one vector/ANN probe (sqlite-vec KNN or Vamana), per engine per query                                                                                                                                                                                                                    |
| `graph_hops`        | one adjacency entry returned by storage during BFS/traversal, counted **before** visited-set de-duplication at the adjacency-read choke point; multi-edges and self-loops each count as returned, as does the one non-retained sentinel row used to prove traversal work-budget overflow |
| `db_round_trips`    | one batched storage round-trip issued by the handler path                                                                                                                                                                                                                                |
| `ann_jobs_consumed` | one `ann_write_log` job drained by the inline warm-path consumer                                                                                                                                                                                                                         |
| `event_rows`        | one event-plane row **successfully appended** by this dispatch **before the audit snapshot is taken** — the enclosing per-dispatch audit row itself is explicitly excluded (it cannot count itself; see Part 3)                                                                          |

The set is closed and amendment-governed, matching every other closed taxonomy in this
repository. Within a complete `usage` object, a counter that a given verb path does
not touch is simply zero, and omitting a key is equivalent to zero. This equivalence
holds **only for a complete object** — see the failure rule below.

Governance note on extensibility: the object is designed to grow by amendment without
wire breakage — consumers must treat unknown keys as additional counters, so future
additions (`rows_scanned` for GQL execution, byte-scaled blob I/O) are additive.

**Usage reporting is best-effort and can never fail a verb.** If the accumulator is
unavailable, poisoned, or any counter cannot be computed, the op result ships with
**no `usage` key at all** — never a partial object. All-or-nothing keeps the unit
semantics unambiguous: a present object is complete (absent key = zero); an absent
object means "not measured", never "zero work". The op's `ok`/`error` status is
decided solely by the verb's own execution; a reporting failure is logged, never
surfaced as an op error.

### Part 2: collection — a dispatch-scoped inline accumulator

A **dispatch-accounting context** in `khive-runtime`, armed by the registry around
each verb dispatch and incremented at the existing runtime choke points: the embedder
call seam (`embed_query` / per-model embed), the FTS query functions, the
vector-search functions, `batch_neighbors` (adjacency entries returned), the inline
ANN consumer drain, and the event append path. Handlers do not thread a context
parameter; the choke points are few and already centralized.

Plain task-local storage is **not sufficient** as the propagation mechanism: `memory.recall`
runs its per-model embed and ANN fan-out on spawned tasks that are then joined
(`crates/khive-pack-memory/src/handlers/common.rs`), and
Tokio task-locals do not cross `tokio::spawn`. The context is therefore an explicitly
propagated handle (an `Arc`-shared accumulator or equivalent) with the following
scope contract:

- **In scope**: the dispatch task itself; futures it awaits or `join!`s directly; and
  every **request-owned spawned child** — a task spawned by the dispatch whose
  `JoinHandle` is awaited before the response is produced. Request-owned children
  receive the context at spawn and their counts are merged only after the join.
- **Out of scope**: detached background tasks (ANN warm, maintenance passes) and any
  work that can outlive the response. These receive no context and remain attributed
  via Decision (c)'s phase-span events under their own `work_class`. This closes the
  snapshot race by construction: nothing holding the context can still be running
  when the response's `usage` object is read.

Implementation must carry a regression test for each class: a joined-child path
(recall's per-model fan-out counts its embeds), and a detached path (a background
warm contributes nothing to the dispatch's counters).

### Part 3: surfacing — two read paths, no new rows

1. **Response envelope.** Each per-op result entry gains a sibling `usage` object next
   to `ok`/`tool`/`result`:

   ```jsonc
   { "ok": true, "tool": "memory.recall", "result": { ... },
     "usage": { "embed_calls": 2, "fts_passes": 1, "vector_passes": 2,
                "ann_jobs_consumed": 6, "event_rows": 3 } }
   ```

   Always-on (the increments are integer adds on hot paths already doing the work),
   additive to the wire shape, zero-valued counters omitted. Batch requests report
   per-op usage per entry; the aggregate response adds no roll-up (callers sum).

   Compatibility: the new key is wire-additive **for tolerant JSON consumers** —
   decoders that reject unknown fields would break, and no shipped envelope contract
   yet obligates unknown-key tolerance. The claim is therefore scoped: known consumers
   (the MCP client surface, the CLI, the audit tooling) are tolerant; a strict
   third-party decoder is a documented compatibility risk, not covered by a guarantee.

2. **Audit row.** The same object lands under the existing per-dispatch audit row's
   `resource` payload as `resource.units`, alongside Decision (b)'s `cost_unit` and
   `cpu_us`. Payload enrichment only — no new row, no migration, same write-load
   argument as Decision (b). Snapshot ordering: the `usage` object is frozen once —
   after all request-owned children are joined and all non-audit event appends have
   resolved, and **before** the enclosing audit row is written — and that single
   snapshot is serialized into both read paths, which is why `event_rows` excludes
   the enclosing audit row (Part 1): the same exact object appears in the response
   and in the audit payload. Amendment 7 later stops writing most success rows of six named verbs;
   for those dispatches the response's `usage` is frozen at the same point and is unchanged, and
   only its audit copy is absent.

### Part 4: relation to `cost_unit`

`cost_unit` remains the deterministic, replayable number quota logic keys on; `units`
is the measured record of what actually ran. They are complementary, not competing:
the hand-set weight table Amendment 1 left open can now be **calibrated from observed
`units` distributions** instead of guessed, under the same governance Decision (b)
established. Nothing in quota enforcement (Decision d) changes.

### Part 5: request-cap configurability (not implemented)

The shipped batch cap is the protocol constant `MAX_OPS = 100`, defined in
`khive-request` and re-exported through its crate root. The parser stays pure: ADR-016
makes `khive-request` a zero-runtime-dependency parser shared by every transport, and a
config-dependent parse would let the same stored input parse under one deployment and fail
under another.

This amendment also decides that a future `[request] max_ops` setting (default 100, valid
range 1..=`MAX_OPS`) belongs at the runtime boundary after parse, while the 1 MiB input
length bound remains a parser constant. Current code has no such config field or post-parse
deployment check; only the fixed protocol ceiling is enforced. This paragraph records the
accepted placement for future implementation, not a shipped operator knob.

### Consequences

- Positive: usage accounting by executed actuals is available on the instrumented MCP paths
  without estimating solely from request shape; graph-expansion costs become visible
  per-dispatch, and Amendment 1's open weight table gains a partial empirical calibration
  source. The gaps listed in the lifecycle note above bound that claim.
- Negative: seven increment sites to keep honest as retrieval paths evolve; a
  regression test per counter per representative verb is required at implementation
  time so a refactor cannot silently zero a counter, plus the two propagation-class
  tests Part 2 mandates (joined-child counted, detached excluded).
- Neutral: `work_class`, quota mechanism, phase-span events, and the staged landing
  plan are all unchanged; the response-envelope addition is additive for tolerant
  JSON consumers (Part 3's scoped compatibility statement).

## Amendment 3 (2026-08-26): Admission-Pressure Read-Cost Undercount for an Explicit Allowlist

**Status**: Accepted, implemented alongside PR #2228 and extended across the reviewed
cross-pack Assertive surface for khive#2217 (khive#2147/khive#2208).

Decision (b) established that accounting rides the per-dispatch audit row: `resource.cost_unit`
lives in the same `EventKind::Audit` row the dispatch's own audit obligation writes
(`ADR-103:127-152`), and Consequences already states that row "is the daemon's default
construction" with no second row (`ADR-103:401-406`). This amendment narrows what "the row
commits" guarantees for one bounded case: transient admission pressure on the audit lane
itself, for a fixed, named set of read verbs.

### The narrowed guarantee

Under audit-lane admission pressure — `AuditTerminalReason::QueueAdmissionExhausted` (the row was
refused before it could be enqueued) or `AuditTerminalReason::AdmissionDeadlineExpired` (the
caller's bounded wait for the row's commit elapsed while the row was still pending or in-flight) —
the per-dispatch audit row for a verb on `VerbRegistry::ADMISSION_DEGRADE_SAFE_VERBS` may be
dropped best-effort instead of failing the dispatch. The caller still receives the read's
successful result. The set is the constant `VerbRegistry::ADMISSION_DEGRADE_SAFE_VERBS`
(`crates/khive-runtime/src/pack/registry_access.rs`), and the list below is that constant grouped by
owning pack. Its count is taken from the code: at this revision the constant holds 95 entries. A
test fails when this list or this count differs from the constant, so an entry added on one side
only cannot pass unnoticed.

- agent: `agent.observe`;
- blob: `blob.get`, `blob.stat`;
- brain: `brain.event_counts`, `brain.event_page`, `brain.profiles`, `brain.profile`,
  `brain.resolve`, `brain.bindings`;
- charter: `charter.compile`, `charter.get`, `charter.list`, `charter.runs`, `charter.waiting`;
- code: `code.coupling`, `code.cycles`, `code.deps`, `code.health`, `code.list`, `code.search`;
- comm: `comm.delivered`, `comm.transport_status`, `comm.inbox`, `comm.unread`, `comm.thread`,
  `comm.health`, `comm.probe`;
- exec: `exec.tree_get`, `exec.receipt`, `exec.runs`, `exec.events`, `exec.identity`;
- forms: `forms.fields`, `forms.resolve`, `forms.neighbourhood`, `forms.check`, `forms.lint`,
  `forms.export`, `forms.terms`, `forms.subjects`;
- git: `git.ingest_cursor`;
- gtd: `gtd.census`, `gtd.counts`, `gtd.next`, `gtd.tasks`;
- kg: `get`, `list`, `stats`, `count`, `search`, `neighbors`, `traverse`, `context`, `query`,
  `resolve`, `whoami`, `schema`, `scan`, `verbs`, `stream.read`, `stream.stat`;
- knowledge: `knowledge.get`, `knowledge.list`, `knowledge.export`, `knowledge.stats`, `knowledge.fold`,
  `knowledge.topic`;
- moodboard: `moodboard.model`, `moodboard.search`, `moodboard.preference`;
- operation: `operation.frontier`, `operation.check`, `operation.resolve`, `operation.export_records`,
  `operation.trace`, `operation.traces`, `operation.list`, `operation.get`, `operation.contract`,
  `operation.conform`, `operation.facts`;
- projects: `projects.list`, `projects.describe`;
- schedule: `schedule.agenda`;
- session: `session.list`, `session.resume`, `session.export`, `session.search`, `session.stats`;
- tool: `tool.suggest`, `tool.describe`, `tool.read`, `tool.list`, `tool.requests`, `tool.policies`.

`code.coupling`, `code.cycles` and `code.health` are on the list because each makes one read-only
read of a registered code map, named by `map`, and writes nothing.

The cross-pack source census classifies every current public Assertive handler exactly once.
`memory.recall` (serve-ledger/accounting writes), `db_diagnostics` (PASSIVE checkpoint I/O),
`knowledge.search` / `knowledge.suggest` / `knowledge.compose` (persistent ANN
consumer/checkpoint maintenance), `git.checkout` / `git.diff` / `git.reconcile` (a durable receipt
on every dispatch), `tool.check` (a required policy decision receipt), `git.receipts` /
`git.gates` / `git.status` / `git.log` / `git.is_ancestor` / `git.pr_state` (each runs that policy check first, so it
carries the same receipt write) and `telemetry.channels` / `telemetry.counts` / `telemetry.emit` /
`telemetry.read` (telemetry answers that must refuse when their audit cannot be recorded) and
`exec.tree_diff` (it writes the full change list as a blob whenever its reply cuts that list, ADR-181
Amendment 18) remain explicitly fail-closed. A new Assertive handler is not
eligible until its side effects are reviewed and the closed census is updated.

Eligibility is bound to the owning pack and verb together, not the verb name alone: each entry on
the allowlist names a `(pack, verb)` pair, and a handler only degrades if the pack that actually
registered it matches the pack named beside that verb. A verb name by itself is not a sound key —
any pack loaded through the same registration path could otherwise declare a handler under a name
that collides with an allowlisted one while performing a durable write of its own, and inherit
degrade-safety it never earned.

A third condition binds this to registration, not self-report: the pack's `name()` is a value the
`PackRuntime` trait object reports about itself, so pack identity alone is not a sound key either
— any pack is free to claim any name, including an allowlisted one, whether or not the real pack
of that name is also loaded (verb names are unique per registry, so this matters exactly when it
is not). Eligibility additionally requires that the pack was registered through the composition
root's trusted path: `PackRegistry::register_packs`/`register_packs_with_runtimes`, which resolve
packs only from `inventory`-discovered `&'static dyn PackFactory` instances collected at link time,
not from request-time or caller-supplied data. A pack registered through the public,
untrusted `VerbRegistryBuilder::register` is never eligible, regardless of what it reports about
itself. This is where trust is granted — at the composition root, not inside the eligibility check
— and the check reduces to a set membership test precomputed once when `VerbRegistryBuilder::build`
runs, not re-derived by scanning packs on every dispatch.

**Consequence, stated precisely:** `brain.event_counts`'s `total_cost_unit` and
`cost_unit_by_verb` aggregation (Amendment 1) undercount those 39 verbs by the `cost_unit` of
every row dropped this way — but the two terminal reasons above are not the same fact, and
conflating them into one counter would report a number no operator could act on:

- **`QueueAdmissionExhausted`** never enqueued the row: it is a confirmed, terminal accounting
  loss. It will never commit.
- **`AdmissionDeadlineExpired`** already enqueued the row before the caller's wait elapsed: the
  generation driver still commits or terminally fails it independently of the caller's timeout, so
  at the moment the dispatch returns, whether that row eventually contributes to
  `brain.event_counts` is unresolved, not known-lost. A count of these rows is an upper bound on
  the eventual undercount, not the undercount itself.

The loss is:

- **Bounded to the allowlisted verb set.** No other Assertive handler, and no write of any kind,
  is affected — see "What does not change" below.
- **Bounded to transient audit-lane admission pressure**, not persistent store failure. A
  persistent commit failure for one of these rows is unaffected by this amendment and is handled
  exactly as any other row of its class.
- **Counted and exported on two disjoint counters, not silent and not conflated.** Every
  `QueueAdmissionExhausted` drop increments a dedicated process-wide counter
  (`AUDIT_ADMISSION_REFUSED_OBLIGATIONS` in `crates/khive-runtime/src/pack.rs`); every
  `AdmissionDeadlineExpired` drop increments a separate one
  (`AUDIT_ADMISSION_UNRESOLVED_OBLIGATIONS`). Both are threaded through
  `VerbRegistry::audit_batch_metrics()` into
  `khive_db::diagnostics::WriterContentionDiagnostics::audit_admission_refused_obligations` and
  `audit_admission_unresolved_obligations` respectively, visible on the `db_diagnostics` verb — an
  operator can read the confirmed loss and the unresolved upper bound separately, instead of a
  single number that cannot distinguish an eventual undercount of zero from one of N.

### What does not change

Writes and every Assertive handler NOT on the allowlist keep hard-fail semantics: a persistent or
admission-pressure commit failure on their audit row still fails the dispatch. This amendment does
not touch `DispatchFailed`, `DispatchObligation` rows for write verbs, gate-denial rows,
unknown-verb rows, or `git.digest` receipts — all of those remain obligation-bearing with no
degradation path. Amendment 7 later adds a separate exception for the success rows of six named
verbs, two of them writes; it is not a degrade path and does not widen this amendment's allowlist.

### Why this is accepted rather than fixed by splitting the row

The alternative — a dedicated accounting row separate from the read-observability row — was
considered and rejected for this PR as new storage-and-plumbing machinery. See the companion
amendment in `docs/adr/ADR-133-incidental-writes-off-the-request-hot-path.md` ("Amendment 1") for
the corresponding narrowing of that record's D4/INV-1 language, which this same PR's change
requires.

## Amendment 4 (2026-09-01): Extending the Admission-Degrade Allowlist to Operational Read Verbs

**Status**: Accepted (2026-09-28).

Amendment 3 scoped the admission-pressure read-cost undercount to eleven KG-base verbs. A
store-pressure incident measured on 2026-08-31 showed the cost of that scoping: during a
sustained admission-pressure window (32 `AdmissionDeadlineExpired` dispatch failures in one
process's stderr over ~3 minutes), the dispatches that failed were `comm.heartbeat`,
`comm.cursor_get`, and `gtd.tasks` — the polling, cursor, and task-listing verbs operational
clients depend on precisely when the store is under pressure. The verbs most needed during an
incident were exactly the ones outside the allowlist, so they kept hard-fail semantics and
amplified the outage: clients retried failed reads into an already-saturated admission lane.

### Decision

Extend `VerbRegistry::ADMISSION_DEGRADE_SAFE_VERBS` with eight operational read verbs, each
individually reviewed under Amendment 3's criterion (declared `VerbCategory::Assertive` AND no
write-shaped call on the dispatch path). The review evidence is a lexical scan for
`INSERT|UPDATE|DELETE|writer()|write_|upsert|persist|execute_script|mark_`
(comment-only mentions excluded), at the revision this amendment was drafted against.

**Evidence depth, stated precisely:** the scan covers each handler's full brace-scoped extent
PLUS each direct helper the handlers call that could carry a write off-extent. The helpers so
scanned — each brace-scoped and found write-free — are `wait_for_inbox_response`
(`crates/khive-pack-comm/src/handlers.rs:683-731`), `query_inbox_response` (`:734-837`),
`count_unread_messages` (`:855-905`), `load_quarantine_counts` (`:2544-2609`),
`notes_seq_high_water_mark` (`:2871-2887`), `query_probe` (`:2889-2986`),
`fetch_all_matching_tasks` (`crates/khive-pack-gtd/src/handlers.rs:802-839`), and
`diagnose_tasks` (`crates/khive-pack-gtd/src/dependency.rs:46-88`). An earlier draft named only
three of these; review found the enumeration incomplete against its own claim, and the other
five were scanned with the same instrument before this text was corrected — all clean, table
unchanged. A lexical scan answers the question it encodes: transitive callees below these named
helpers are covered by the criterion's enforcement point (the census test and review of the
handlers' own code), not by this table.

| Verb             | Category  | Handler extent scanned                             | Dispatch-path writes            | Eligible |
| ---------------- | --------- | -------------------------------------------------- | ------------------------------- | -------- |
| `gtd.tasks`      | Assertive | `crates/khive-pack-gtd/src/handlers.rs:1434-1618`  | none                            | yes      |
| `gtd.next`       | Assertive | `crates/khive-pack-gtd/src/handlers.rs:1291-1358`  | none                            | yes      |
| `comm.inbox`     | Assertive | `crates/khive-pack-comm/src/handlers.rs:462-681`   | none                            | yes      |
| `comm.unread`    | Assertive | `crates/khive-pack-comm/src/handlers.rs:841-853`   | none                            | yes      |
| `comm.thread`    | Assertive | `crates/khive-pack-comm/src/handlers.rs:1511-1834` | none (comment mentions only)    | yes      |
| `comm.delivered` | Assertive | `crates/khive-pack-comm/src/handlers.rs:401-460`   | none                            | yes      |
| `comm.probe`     | Assertive | `crates/khive-pack-comm/src/handlers.rs:2838-2869` | none (doc-comment mention only) | yes      |
| `comm.health`    | Assertive | `crates/khive-pack-comm/src/handlers.rs:2645-2836` | none                            | yes      |

### Named exclusions, with reasons

- **`comm.heartbeat` — excluded by design.** It is `VerbCategory::Declaration` and its primary
  effect is a persist ("Persist a per-channel-credential heartbeat row"). Its audit row is
  obligation-bearing exactly as Amendment 3's "What does not change" requires for writes. Its
  failures during the incident were the mechanism working as specified. (Amendment 7 samples its
  success rows; every row it keeps stays obligation-bearing.)
- **`comm.cursor_get` — excluded as-is, with a named precondition.** Although declared Assertive,
  its dispatch path checks out the writer connection and runs a schema-ensure
  `execute_script` (`crates/khive-pack-comm/src/handlers.rs:3009-3011`) before its SELECT. Two
  consequences: it performs a write-shaped operation per dispatch, and under writer contention its
  body stalls on the writer checkout — so degrading its audit row would not have made it
  incident-safe anyway. Precondition for a future amendment: move the schema-ensure to
  pack initialization and read through a reader connection; only then does it meet the criterion.
  (Amendment 7 omits its success rows on a different criterion; this precondition still governs
  the admission-degrade list.)
- **`memory.recall` and `db_diagnostics`** remain excluded for the reasons Amendment 3's
  implementation records (background accounting write; physical checkpoint I/O).

### What the extension does and does not buy

The exception still covers only the dispatch's OWN audit row under the two transient admission
terminal reasons. It does not make any verb's body immune to store pressure: a read whose body
times out on its own query still fails. The incident evidence supports exactly this scope — the
three failing dispatches named above failed at audit admission (`AdmissionDeadlineExpired`
surfaced as the dispatch error), which is the failure class this mechanism removes for eligible
reads.

### Mechanical requirements

1. **Canonical entry form**: an allowlist entry is the handler's registered `name` — the exact
   dispatch verb string — which is BARE for the KG base pack (`"get"`, `"list"`, ...) and
   NAMESPACED for every other pack (`"gtd.tasks"`, `"comm.inbox"`, ...). The eight additions use
   their namespaced names. `admission_degrade_safe` matches on the dispatch verb string and
   cross-checks the category by walking every registered pack's handlers, so cross-pack
   membership needs no lookup change — but a mis-spelled or dead entry silently never matches,
   which is why requirement 2 makes resolution an asserted property rather than an assumption.
2. The census test (`admission_degrade_safe_verbs_are_registered_assertive`) currently re-derives
   classifications from `crates/khive-pack-kg/src/handler_defs.rs` alone; per its own documentation,
   adding verbs from other packs REQUIRES extending its source scan to
   `crates/khive-pack-comm/src/vocab.rs` and `crates/khive-pack-gtd/src/vocab.rs`. The extended
   census must additionally assert (a) that EVERY allowlist entry resolves to exactly one
   registered handler — so a dead entry fails loud instead of silently never matching; (b) that
   the allowlist equals THIS amendment's enumeration exactly (the eleven Amendment 3 verbs plus
   the eight named here) — so an unreviewed addition on any branch fails the census rather than
   widening the D4/INV-1 exception silently; and (c) that the two named exclusions cannot be
   silently re-added, exactly as the existing test does for `memory.recall` and `db_diagnostics`.
3. The Amendment 3 undercount consequence now covers nineteen verbs; the two disjoint diagnostics
   counters are unchanged and already verb-agnostic.

### Enumeration authority and in-flight coordination

The authoritative enumeration of the exception's verb set is this document, not the constant in
`crates/khive-runtime/src/pack.rs`; requirement 2(b) is what keeps the two mechanically equal. At
drafting time at least one in-flight branch carries a WIDER allowlist (namespaced comm and gtd
entries plus `agent.observe`, `blob.get`, `blob.stat`, and five `brain.*` verbs) with no per-verb
review of the additions. Sequencing: such a branch must either trim its allowlist to this
amendment's enumeration before landing, or its additional verbs must first receive the same
per-verb review (category + brace-scoped dispatch-path scan + named helpers) in a stacked
amendment signed before that branch lands. The census equality assertion enforces this
mechanically: a wider list fails the test until its amendment exists.

ADR-133 Amendment 2 carries the corresponding qualification of D4/INV-1 scope.

### Evidence re-derived and as built (2026-09-28)

The per-verb review was re-derived at `fe272269` with two instruments. The lexical scan above,
same pattern with comment-only mentions excluded, over each handler's brace-scoped extent, the
eight named helpers (all still present, at moved lines) and one level of same-crate callees, finds
no hit for any of the eight verbs; the same pass over known writers finds hits (`comm.heartbeat`
2, `comm.cursor_get` 2, `comm.send` 1, `gtd.transition` 7). That pass also shows the pattern's
limit: `gtd.assign`, which writes tasks through `create_note` and `create_note_with_options`,
scores zero on it, so the pattern alone cannot show a path write-free. The second instrument is a
listing of every method call in the same extents: the eight verbs call only store reads
(`query_notes_*`, `count_notes_*`, `get_note*`, `query_row`, `query_all`, `snapshot`,
`wait_for_change`), and the same listing over `gtd.assign` shows `create_note`. All eight verbs
remain registered, declared `VerbCategory::Assertive` and dispatched: eight of eight eligible, the
table unchanged.

As built, three of the mechanical requirements above differ from the code, and the code is the
record. Requirement 1: an allowlist entry is an `(owning pack, verb)` pair
(`VerbRegistry::ADMISSION_DEGRADE_SAFE_VERBS: &[(&str, &str)]`,
`crates/khive-runtime/src/pack.rs:2351`), not a bare verb string. Requirement 2(b) and the
sequencing paragraph above: the allowlist grew beyond this enumeration, from Amendment 3's eleven
entries to 39 in #2311 (cross-pack reads kept available under audit pressure) and to 61 at
`fe272269` (`pack.rs:2351-2433`), all eight verbs here included; the equality with nineteen is
superseded, and the allowlist is the census-tested set. Requirement 2's named census test: the
live guard is `admission_degrade_safe_assertive_census_matches_live_pack_sources`
(`pack.rs:6064`), which checks every Assertive verb's declared category and its reviewed
safe-versus-incidental classification against the live pack sources.

### Additional admission-path evidence (2026-10-06, #4319)

This record checks the sixteen entries added in #2481 at revision
`2caa23ef66693bb7ebd788e1355612f0fc8415a2`. The last two rows extend the same
receipt-producing helper finding to `git.status` and `git.log`. Every row is
**Assertive** in the named owning pack's vocabulary. The category column gives
that declaration's line; the handler column covers the complete body. Named
helpers and their method calls were inspected as well as write-shaped tokens.
These are source findings, not executed runtime or fault-injection results.

For this table, `E`, `G`, `K`, `T`, and `R` mean, respectively,
`crates/khive-pack-exec/src/`, `crates/khive-pack-git/src/`,
`crates/khive-pack-kg/src/`, `crates/khive-pack-tool/src/`, and
`crates/khive-runtime/src/`. All line references are inclusive and pinned to the
revision above. “Retain” still requires trusted registration, the exact owning
pack, a successful dispatch and the existing transient admission conditions.

| Verb                         | Assertive declaration | Complete handler and checked helpers                                                                                                                                                                                                                                     | Dispatch-path finding and classification                                                                                                                                                                           |
| ---------------------------- | --------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `exec.events`                | E`vocab.rs:140`       | E`handlers.rs:309–318`; `opt_str:51–59`; T`policy.rs::opt_u32:18–28`; E`receipts.rs::events:169–204`, `text:13–19`, `int:21–26`; R`presentation.rs::micros_to_iso:595–599`                                                                                               | Reader `query_all` SELECT and JSON rendering. The plural `events` helper does not call the singular event writer. **Retain**.                                                                                      |
| `exec.identity`              | E`vocab.rs:151`       | E`handlers.rs:320–343`; E`sandbox.rs::read_roots_digest:161–163`, `read_roots_serialization:153–159`, `template_digest:237–239`, `render_profile:168–233`, `quote:60–63`, `Limits::to_json:89–104`; E`tree.rs::digest_hex:778–780`                                       | Hashes and renders already-resolved configuration. Sandbox permissions are rendered string content; no profile installation or process launch. **Retain**.                                                         |
| `exec.receipt`               | E`vocab.rs:117`       | E`handlers.rs:279–286`; `req_str:61–66`, `opt_str:51–59`; E`receipts.rs::get:89–104`, `decode:82–87`, `text:13–19`, `int:21–26`                                                                                                                                          | Reader `query_all` SELECT, then decode and local JSON assignment. No receipt insert or event append. **Retain**.                                                                                                   |
| `exec.runs`                  | E`vocab.rs:127`       | E`handlers.rs:288–307`; `req_str:61–66`, `opt_str:51–59`; T`policy.rs::opt_u32:18–28`; E`receipts.rs::list:106–142`, `decode:82–87`, `text:13–19`, `int:21–26`                                                                                                           | Builds a SELECT with parameters, calls reader `query_all`, then decodes. **Retain**.                                                                                                                               |
| `exec.tree_diff`             | E`vocab.rs:88`        | E`handlers.rs:265–275`; `req_str:61–66`, `opt_str:51–59`; E`tree.rs::load:666–693`, `diff:741–775`, `Change::to_json:730–737`; hydration chain below                                                                                                                     | Two verified manifest reads and an in-memory diff. No blob put, tree store or receipt write. **Retain**.                                                                                                           |
| `exec.tree_get`              | E`vocab.rs:70`        | E`handlers.rs:259–263`; `req_str:61–66`, `opt_str:51–59`; E`tree.rs::load:666–693`, `entries_json:711–718`; hydration chain below                                                                                                                                        | Verified manifest read and local JSON rendering; no materialization or blob put. **Retain**.                                                                                                                       |
| `git.gates`                  | G`local_vocab.rs:82`  | G`local_handlers.rs:1099–1133`; `checked_policy:272–307`, `required:74–81`, `validate_keys:91–99`, `gate_reason:254–260`; G`params.rs::parse:170–198`, `write_policy.rs::from_config:205–215`, `match_entry:120–152`, `remote_handlers.rs::remote_repository:228–289`    | `checked_policy` dispatches `tool.check`, which appends a required decision receipt. Config/path projection afterward does not remove that effect. **Exclude**.                                                    |
| `git.receipts`               | G`local_vocab.rs:69`  | G`local_handlers.rs:936–988`; `checked_policy:272–307`, `optional:83–89`, `validate_keys:91–99`; G`params.rs::parse:170–198`, `receipts.rs::list_owned:340–388`, `ReceiptPage::to_value:150–155`; T`policy.rs::actor_label:35–37`                                        | The existing-receipt SELECT is read-only, but the preceding `tool.check` dispatch writes a new decision receipt. **Exclude**.                                                                                      |
| `stream.read`                | K`handler_defs.rs:39` | K`handlers/stream.rs:261–275`; `deser` alias K`handlers/common.rs:1094` to R`params.rs::deser_params:16–19`; R`streams.rs::stream_read:1436–1485`, `validate_stream:48–55`, `statement:40–46`; R`presentation.rs::micros_to_iso:595–599`                                 | Reader `query_all` WITH/SELECT snapshot; local validation, JSON parsing and rendering. No stream append or schema ensure. **Retain**.                                                                              |
| `stream.stat`                | K`handler_defs.rs:51` | K`handlers/stream.rs:277–284`; same `deser` helper; R`streams.rs::stream_stat:1488–1497`, `validate_stream:48–55`, `statement:40–46`                                                                                                                                     | Reader `query_row` COUNT/MAX SELECT and local rendering. **Retain**.                                                                                                                                               |
| `schema`                     | K`handler_defs.rs:19` | K`schema.rs::handle_schema:52–122`; R`pack/builder.rs::pack_names:883`, `all_entity_kinds:908`, `all_note_kinds:912`, `all_edge_rules_with_packs:921`                                                                                                                    | In-memory registry declarations sorted and rendered to JSON with a content hash; no store read, no store write, no event. **Retain**.                                                                              |
| `tool.check`                 | T`vocab.rs:219`       | T`handlers.rs:894–909`; `req_str:55–57`, `opt_str:42–53`, `decision_for:831–892`; T`policy.rs::actor_label:35–37`, `decide_with_receipt:798–841`, `Decision::to_json:760–769`; policy chain below                                                                        | Both registered and missing-tool decision branches select `Receipt::Record`; `append_event(ToolCheckDecided).await?` at T`policy.rs:839` is required. **Exclude**.                                                 |
| `tool.describe`              | T`vocab.rs:200`       | T`handlers.rs:765–790`; `resolve_tool:225–245`, `capabilities_of:378–396`, `full:132–140`, shared tool helpers below; T`pin.rs::RegistryPin::from_entity`; T`policy.rs::decide:846–889`                                                                                  | Registry/entity/graph reads and SELECT-based policy/grant evaluation. Calls receipt-free `decide`, not `decide_with_receipt`. **Retain**.                                                                          |
| `tool.list`                  | T`vocab.rs:207`       | T`handlers.rs:792–820`; `registry_entities:146–163`, `summary:116–130`, shared tool helpers below; R`operations.rs::list_entities_filtered:2599–2623`                                                                                                                    | `query_entities_count_free`, validation and local summary rendering. **Retain**.                                                                                                                                   |
| `tool.policies`              | T`vocab.rs:312`       | T`handlers.rs:1091–1105`; shared tool helpers below; T`policy.rs::list_policies:213–242`, `PolicyRow::from_row/to_json`                                                                                                                                                  | Reader `query_all` SELECT from `tool_policy`; local decode/render. **Retain**.                                                                                                                                     |
| `tool.requests`              | T`vocab.rs:274`       | T`handlers.rs:1016–1043`; shared tool helpers below; T`policy.rs::list_grants:507–543`, `GrantRow::from_row/to_json`                                                                                                                                                     | Reader `query_all` SELECT from `tool_grants`; status filtering does not update grants. **Retain**.                                                                                                                 |
| `tool.suggest`               | T`vocab.rs:187`       | T`handlers.rs:632–763`; shared tool helpers, `RegistryPin::from_entity`, receipt-free `policy::decide`; R`retrieval.rs::embed_query:346–352`, `hybrid_search:711–734`, `hybrid_search_with_text_mode:738–767`, `hybrid_search_inner:921–1056`; query/graph chain below   | No domain mutation; cold shared initialization can append best-effort `EmbedderInitialized`. **Retain under the existing independent-telemetry qualification**, detailed below; not a universally write-free path. |
| `git.status` (supplementary) | G`local_vocab.rs:97`  | G`local_handlers.rs:1012–1054`; `read_gate:994–1010`, `checked_policy:272–307`, `required:74–81`, `optional:83–89`, `validate_keys:91–99`, `read_refusal:50–52`; G`params.rs::parse:170–198`, `local_git.rs::status:1417–1447`; R`engine_config.rs::git_program:710–712` | `read_gate` reaches receipt-producing `tool.check` before the native status read. **Exclude**.                                                                                                                     |
| `git.log` (supplementary)    | G`local_vocab.rs:108` | G`local_handlers.rs:1056–1097`; same `read_gate`, `checked_policy`, argument/refusal helpers; G`params.rs::parse:170–198`, `local_git.rs::log:1635–1684`; R`engine_config.rs::git_program:710–712`                                                                       | `read_gate` reaches receipt-producing `tool.check` before reading history. **Exclude**.                                                                                                                            |

**Tree read helper chain.** E`tree.rs::load` obtains an installed store through
`blob_store:643–647`, parses `ContentRef::from_hex`, checks `exists`, and calls
R`blob.rs::BlobHydrator::hydrate_verified:212–256`. It validates the decoded
manifest using E`tree.rs::validate_entries:283–298`,
`validate_relative_path:44–66`, `insert_entry:564–595` and the local prefix/index
helpers. Their insert/remove operations change local maps and arenas. Hydration
acquires process-local permits and tracks a read task through
R`daemon.rs::track_named_background_task:1809–1814` and
`spawn_named_tracked_task:1779–1794`. The shipped filesystem backend's
`get_bounded_verified`/`exists` (`crates/khive-db/src/stores/blob.rs:2732–2844`)
read verified file handles; the S3 counterparts
(`crates/khive-db/src/stores/blob_s3.rs:465–570`) use GET/HEAD. Neither fills a
persistent cache or puts a blob. This describes the shipped read capability,
not arbitrary third-party implementations or incidental OS access metadata.

**Shared tool read helpers.** T`handlers.rs` parameter and presentation helpers
`opt_str:42–53`, `req_str:55–57`, `one_of:91–100`, `entity_uuid:104–106`,
`props_json:108–110`, `prop_str:112–114`, `summary:116–130`, `full:132–140` and
`side_effect_of:142–144` inspect or render local values. T`policy.rs::opt_u32:18–28`, `actor_label:35–37`,
`PolicyRow::from_row:100–129` / `to_json:131–146`,
`GrantRow::from_row:169–187` / `to_json:189–207`, and
`Decision::to_json:760–769` likewise validate or render local values.
`resolve_tool` calls `get_entity`/`resolve_prefix` or
`find_visible_by_name:214–223` and T`pin.rs::visible_registration:149–167` /
`registration_snapshot:91–145`; the latter uses a reader SELECT.
T`pin.rs::RegistryPin::from_entity:36–38`, `from_inputs:40–44`, and
`from_canonical_bytes:48–54` canonicalize and hash existing fields. Runtime
entity/prefix helpers (`operations.rs:2425–2438`, `5979–5987`, `6041–6186`)
use entity reads and reader SELECTs, including the read-only sidecar path.
`capabilities_of` calls runtime `neighbors`, whose helpers
(`operations.rs:3694–3856`, `4094–4255`) perform graph/entity/note reads, sort,
deduplicate and filter. They do not repair or create graph records.

**Required policy receipt chain.** `tool.check` always chooses `Receipt::Record`.
The pure T`policy.rs::decide:846–889` uses
`select_active_grant:345–387` and `select_deciding_policy:288–324`, both reader
SELECTs. `decide_with_receipt:798–841` additionally creates `ToolCheckDecided`
and awaits `rt.events(token)?.append_event(event).await?`; append failure
propagates. G`local_handlers.rs::checked_policy:272–307` calls
G`lib.rs::dispatch_from_token:98–116` with the literal `tool.check`, preserving
caller identity and namespace. `read_gate:994–1010` also calls that helper.
Early validation failures can precede the write, but do not make any of these
five verbs safe to degrade. The correction preserves policy decisions and
receipt writes; it removes their dispatch-audit exception.

**Query embedding qualification.** `tool.suggest` calls `embed_query`, which
reaches R`retrieval.rs::embed_query_with_model_inner:278–306` and
`runtime/embedder_init.rs::embedder_inner:4–73`. A warm service returns directly;
a cold shared entry can emit `EmbedderInitialized` through
`emit_embedder_initialized:75–105`, with `append_event` at line 102. That emitter
returns before event-store resolution on read-only snapshots; writable-runtime
append failure is logged and swallowed at line 103. This is independent
best-effort initialization telemetry, consistent with the existing
`pack/registry_access.rs:331–340` qualification for search/config telemetry,
not a required tool decision receipt. Query inference and
`hybrid_vector_stage:1061–1099` / `vector_search:588–628` perform retrieval,
visibility filtering and local fusion, not document indexing or persistent ANN
maintenance. `usage::count` changes task-local atomic counters, not a durable
ledger. This retained classification expressly records the event-plane write.

**Controls and scope.** G`ingest_cursor.rs::handle_ingest_cursor:38–108` remains
an eligible Git read: it dispatches canonical `get` under the original caller
identity, then reader `query_all` executes `ingest_cursor_snapshot_select.sql`.
It does not call `checked_policy` or mutate a cursor. Conversely,
E`receipts.rs::event:144–167` and `insert:36–78` acquire a writer and INSERT;
E`tree.rs::store:656–662` calls `BlobStore::put` even though the older lexical
pattern misses it. These source controls demonstrate why category/keyword
counts alone are insufficient; they are not executed mutation tests.

The census now classifies the five required decision-receipt writers as known
unsafe. Trusted owning-pack probes and a deterministic saturated-audit-queue
regression cover those five negatives with `tool.describe` as a positive
control. The saturation test isolates registry/audit routing with successful
stand-in handlers; the actual ToolPack decision-receipt tests remain unchanged.
Refusal before enqueue (`QueueAdmissionExhausted`) must fail for the five unsafe
verbs without incrementing the degraded-read refusal counter. Successful strict
operations already enqueued still use `submit_until_resolved`; this correction
does not turn every admission deadline into a failure.

## Amendment 5 (2026-09-10): Caller-Scoped Brain Reads

**Status**: Accepted.

### Default and explicit actor scope

`brain.event_counts`, `brain.resolve`, and `brain.bindings` derive their default
actor scope from the authorized request token, not the identity that constructed
the registry or started the serving process. The caller label is the actor id
when its kind is `actor`, and `kind:id` for other actor kinds.

- With `actor` omitted, `brain.event_counts` counts only that caller's events.
  For kind `actor`, the canonical stored label is `actor:` followed by the
  unmodified raw principal id, prepending that prefix exactly once even when the
  id already begins with a reserved stamped-kind prefix. A historical bare alias
  also matches only when the raw id does not begin with `<kind>:` for any kind in
  `RUNTIME_STAMPED_ACTOR_KINDS`: `actor`, `anonymous`, or `agent`. Such prefixed ids
  match only their canonical stored label. Only this default view combines the
  permitted spellings into one `counts_by_actor` key, using the caller label;
  other kinds match their exact caller label. An empty result has no actor keys.
- With `actor` omitted, `brain.bindings` returns only binding rows whose actor is
  the caller label. This is an exact row filter, not the wildcard fallback used
  during profile resolution.
- With `actor` omitted, `brain.resolve` resolves the caller's profile, retaining
  the existing wildcard binding fallback. Anonymous callers remain the exception:
  their absent actor resolves only wildcard bindings, never an explicit `local`
  or `anonymous:local` binding. Anonymous event-count and binding-list reads still
  default to their own `anonymous:local` label, not all actors.

An explicit `actor` is allowed when it names the caller itself or when the
requested actor id is in the token's visible namespace set. That visibility test
is exact string equality between the requested actor id and one entry of the
token's `visible_namespaces` list: no prefix match, no pattern, and no
derivation of a namespace from the actor id. Other actor reads
fail with `InvalidInput` naming the refused actor. An event-count actor filter
without a reserved stamped-kind prefix matches bare and canonical stored labels.
Every filter beginning with a reserved stamped-kind prefix matches that stored
label exactly. Authorization parses the prefix once: self access requires both
the kind and the remaining id to match the token's kind and id. For foreign
access, an `actor:` filter checks the remaining raw id against visibility;
`anonymous:` and `agent:` filters check the full, unchanged label. There is no
self-access exception for a filter equal to the caller's collapsed label. This
is a query-scope rule using the already-authorized token, not a new
storage-isolation boundary. Existing namespace
and consumer-kind filters retain their meaning.

**Stored-label clarification (2026-09-10).** The distinct ordinary principals
`caller-a` and `actor:caller-a` write canonical labels `actor:caller-a` and
`actor:actor:caller-a`, respectively. The second principal has no bare alias and
uses `actor="actor:actor:caller-a"` for an explicit self read. Its query with
`actor="actor:caller-a"` selects the first principal's canonical label instead
and requires visibility of `caller-a`.

**Runtime-kind clarification (2026-09-10).** The shared
`RUNTIME_STAMPED_ACTOR_KINDS` slice next to `ActorRef` in `khive-gate` reserves
`actor:`, `anonymous:`, and `agent:` from historical bare aliases. A named
principal with raw id `anonymous:local` therefore matches only its canonical
`actor:anonymous:local` stamp by default and uses that same label for an explicit
self filter. The filter `anonymous:local` instead selects the anonymous
principal's canonical stamp; a named caller needs that full label in its visible
set to read it. The same distinction applies to a named id such as `agent:worker`
and the stamp of kind `agent`, id `worker`.

This guarantee is limited to the reserved runtime-stamped kinds in the shared
slice. The kind space remains open: `ActorRef::try_new` accepts any nonempty kind
(and requires a nonempty id); the slice is not a closed validation enum. Adding
a new runtime-stamped kind must extend the shared slice and include per-kind
attributed-event tests that exercise the event-count consumer, so a separate
hard-coded consumer list cannot silently omit the new kind. Custom kinds outside
that slice are not covered by this alias-separation guarantee.

**Binding readback clarification (2026-09-10).** A successful binding write does
not grant read visibility. For example, caller `service:writer` may bind an
existing profile to `service:reader`, but its subsequent `brain.bindings()` still
filters for `service:writer` and does not return that foreign binding.
`brain.bindings(actor="service:reader")` fails with `InvalidInput` unless
`service:reader` is in the caller's visible set. Even with that visibility, the
explicit actor filter is required; default reads remain caller-scoped. Binding
rows identify the target actor, not the writer, and there is no "created by me"
read exception. A write/read check must therefore bind the caller's own actor,
or explicitly read a foreign actor that is visible to the caller.

### Explicit aggregate event counts

`brain.event_counts` accepts optional boolean `all_actors`, defaulting to false.
`all_actors=true` removes the actor filter only when the serving runtime's
`brain.fleet_readers` contains the caller's exact actor id. The corresponding
`[brain] fleet_readers` configuration is a list of strings (`Vec<String>`) and
defaults to empty. The serving process's resolved configuration is authoritative;
neither a client's local configuration nor a wider visible namespace set grants
aggregate access. Allowlisted callers still receive only their own events unless
they explicitly request `all_actors=true`.

`all_actors=true` and an explicit `actor` are mutually exclusive and fail with
`InvalidInput`. False or omitted `all_actors` permits an authorized explicit actor
filter. `all_actors` does not add an aggregate mode to profile resolution or
binding listing.

Explicit actor filters and aggregate reads preserve historical stored actor keys
in `counts_by_actor`; alias collapse applies only to the omitted-actor default.
All existing time-window, event-kind, pagination, truncation, and cost aggregation
rules remain unchanged within the selected actor scope. No event rows are rewritten,
and `brain.bind` and `brain.unbind` retain their write contracts.

### Consequences

Stage 1's windowed per-actor read, `brain.event_counts`, was minted to answer what
the daemon was doing and on whose behalf. After this amendment it answers that
question for the caller by default: a plain call returns the caller's own events
and nothing else. The cross-actor answer, every actor at once, is no longer
available to a caller by widening its own visibility; it requires `all_actors=true`
and the caller's actor id in the serving daemon's `[brain] fleet_readers` list,
which is empty by default and is set only in the serving configuration. An
operator who wants the fleet-wide view therefore adds their actor id to that
list and restarts or reconfigures the serving daemon; a client-side setting
cannot grant it. The same narrowing applies to `brain.resolve` and
`brain.bindings`: a caller sees its own profile and its own binding rows unless
it names an actor it is allowed to see.

## Amendment 6 (2026-09-22): optional verb-by-actor event counts (#2969)

`brain.event_counts` accepts optional `group_by=["verb", "actor"]`. Only this
ordered pair is supported. A reversed pair, repeated dimension, unknown name,
other pair, wrong array length, or non-array value fails input validation.
Omission or JSON null preserves the existing response and adds no crossed map.

When requested, `counts_by_verb_and_actor` is a sparse nested map keyed first by
stored event verb and then by the actor key used by `counts_by_actor`. No
concatenated delimiter key is introduced. The default caller view coalesces the
same permitted historical actor aliases as the existing marginal; explicit
actor filters and `all_actors=true` retain raw stored labels. An empty requested
cross is an empty object.

The crossed aggregation runs over the exact event rows already admitted by the
existing actor authorization, namespace, kind, time-window and fetch paths.
It adds no authorization branch, source query, cross-cell budget, or cap. The
sampled limits count events, not output groups: a sparse cross has no more
occupied cells than aggregated events, even when it has more cells than either
marginal has keys. Cell density alone does not change truncation.

The existing `truncated` value also governs the cross. When true, the normal
key is absent and the same sampled counts are emitted only as
`counts_by_verb_and_actor_page_scoped`. `window_event_total`, existing marginal
fields, scalar renames, audit/non-audit budget segregation and exhaustive
pagination remain unchanged. Exhaustive reads retain the current safety bound
and best-effort live-view semantics; grouping does not turn them into snapshots.

A dispatch-audit census should select `kind="audit"` with the cross, avoiding
aggregation of unrelated domain event kinds. The filter is applied before the
existing cap; the unfiltered audit/non-audit split does not apply to a
single-kind query. `all_actors=true` still requires the exact caller id in the
serving runtime's fleet-reader configuration. No new grouping pair or budget is
approved by this amendment.

## Amendment 7 (2026-10-20): Success Rows of High-Frequency Polling Verbs

**Status**: Accepted (status corrected by ADR-133 Amendment 11).

Decision (b) gives every dispatch one `EventKind::Audit` row, and Amendment 3 narrowed that only
for transient admission pressure. This amendment narrows it for a second, deliberate case: the
**successful** dispatches of six named verbs. Four polling reads write no row on success. Two
channel-maintenance subhandlers write the row of a hash-selected one in ten successful calls, plus
the row of every call whose result reports a state change or a failed poll. Every other outcome of
those six verbs, and every dispatch of every other verb, keeps its row exactly as today. ADR-133
Amendment 10 records the matching exception to that record's audit-row obligations.

### Context

On one single-user development deployment, the UTC day 2026-10-19 wrote 164,793 audit rows
(`brain.event_counts(kind="audit", all_actors=true, exhaustive=true,
since="2026-10-19T00:00:00Z", until="2026-10-20T00:00:00Z")`). Six verbs
produced 135,765 of them, 82.4%:

| Verb                              | Rows on 2026-10-19 | Category, visibility    | What one call does                                                                      |
| --------------------------------- | -----------------: | ----------------------- | --------------------------------------------------------------------------------------- |
| `comm.inbox`                      |             35,460 | Assertive, verb         | lists unread messages                                                                   |
| `comm.cleanup_expired_quarantine` |             25,310 | Declaration, subhandler | deletes expired quarantined messages and reports `deleted` and `routed_owners_detached` |
| `whoami`                          |             25,029 | Assertive, verb         | returns the caller's identity                                                           |
| `comm.probe`                      |             24,656 | Assertive, verb         | write-free unread check (Amendment 4)                                                   |
| `comm.cursor_get`                 |             12,655 | Assertive, subhandler   | reads one channel's ingest cursor                                                       |
| `comm.heartbeat`                  |             12,655 | Declaration, subhandler | records one channel poll on that channel's health row                                   |

They come from two groups of callers. Clients that poll for mail and identity call `comm.inbox`,
`whoami` and `comm.probe`. The server's channel poll loop calls the other three: per cycle it
dispatches `comm.cursor_get` once (`crates/khive-mcp/src/serve/channel_poll.rs:692`),
`comm.heartbeat` once (`channel_poll.rs:658`) and `comm.cleanup_expired_quarantine` up to twice,
once for the channel's slug and, when that succeeds, once for the slugless legacy form
(`crates/khive-mcp/src/serve/channel_ingest.rs:734`, `:741` and `:746`). Cleanup runs first: its
failure records a failed heartbeat and skips the rest of the cycle, and a cursor failure after it
skips the rest of the cycle, heartbeat included (`channel_poll.rs:116-148`). The measured
25,310 = 2 × 12,655 is consistent with the normal path; the counts alone do not identify every
caller.

The poll loop's three verbs are `Visibility::Subhandler` verbs
(`crates/khive-pack-comm/src/vocab.rs:650-652`, `:686-688` and `:906-911`). The agent-facing wire
rejects them (`crates/khive-mcp/src/server/request_dispatch.rs:18-22` and `:201-206`) and the MCP
catalog omits them (`crates/khive-runtime/src/pack/catalog.rs:305`). Only in-process callers and the
operator path (`kkernel exec`, `request_dispatch.rs:56-61`) reach them, so their rows record server
housekeeping and operator calls, never an agent's request.

These rows carry little. An audit row of these six verbs holds the actor, namespace, verb,
outcome, duration, gate decision and `resource` object, and none of the request's arguments, so a
poll's row cannot say which channel or which question it was about. Per-channel poll state lives
on the channel's health row, which `comm.heartbeat` writes: `last_poll_attempt_at`
(`crates/khive-pack-comm/src/handlers/quarantine_heartbeat.rs:541`), `consecutive_failures` (`:549`
and `:621`) and `last_error` (`:622`). That row holds current state, not a history: each failure
overwrites the previous `last_error`.

Their cost is real. The event store's file (`khive.db.events.db`, the store this record's rows live
in) grew from 3,582,369,792 bytes at about 23:11Z on 2026-10-12 to 4,533,735,424 bytes at about
11:05Z on 2026-10-20: 951,365,632 bytes in 7.50 days, about 121 MiB a day. Dividing that rate by
one day's audit rows gives about 770 bytes per row. That is an illustrative ratio, not a measured
size per row: it divides a multi-day growth rate by one day's rows, and the file also holds the
lane's other records, its indexes and free pages.

### Decision

**1. Omitted success rows.** A constant `VerbRegistry::AUDIT_SUCCESS_ROW_OMITTED_VERBS` lists
`(pack, verb)` pairs. At this revision it holds four:

- comm: `comm.inbox`, `comm.probe`, `comm.cursor_get`;
- kg: `whoami`.

In `reduced` mode (item 6), a dispatch of a listed verb whose outcome is `Success` writes no audit
row: no row is built and nothing is submitted to the audit lane.

Eligibility is bound to registration, as Amendment 3 binds its allowlist. The `(pack, verb)` pair
must match, and the pack must have been registered through the composition root's trusted path
(`PackRegistry::register_packs` and `register_packs_with_runtimes`,
`crates/khive-runtime/src/pack/loading.rs:282` and `:380`, and the factory variant at `:412`). A
pack registered through the untrusted `VerbRegistryBuilder::register` is never eligible, whatever
it reports about itself. Membership is precomputed when `VerbRegistryBuilder::build` runs, into a
set of its own. Amendment 3's set cannot be reused: its builder keeps only `Visibility::Verb`
handlers of category Assertive (`crates/khive-runtime/src/pack/builder.rs:545-550`), which leaves
out all three poll-loop verbs.

`comm.cursor_get` is not write-free in Amendment 4's sense: it checks out the writer and runs the
cursor table's `CREATE TABLE IF NOT EXISTS` statement on every call
(`crates/khive-pack-comm/src/handlers/probe_cursor.rs:202-204`). Once the table exists that
statement changes nothing, and on a store without the table it creates it. Omitting its success
row is a different criterion from Amendment 4's admission-degrade criterion, which `comm.cursor_get`
still does not meet: it stays off `ADMISSION_DEGRADE_SAFE_VERBS`, and Amendment 4's precondition
for that list is unchanged.

**2. Sampled success rows.** A constant `VerbRegistry::AUDIT_SUCCESS_ROW_SAMPLED_VERBS` lists
entries of `(pack, verb, every, forcing rule)`, bound to registration the same way. At this
revision:

- comm: `comm.heartbeat`, every 10; forced unless the result's `outcome` is the string
  `"success"`.
- comm: `comm.cleanup_expired_quarantine`, every 10; forced unless the result's `deleted` and
  `routed_owners_detached` are both the integer `0`.

Selection works as follows:

- Each entry owns one process-wide counter, shared by every registry in the process (item 4).
  Every `Success` dispatch of the entry's verb in `reduced` mode takes exactly one sequence number
  `n` from it by a single atomic fetch-add, at the deferred append described under "Stage 1
  clarification", where the outcome and the handler's result are both known. Numbers are unique
  per process and per verb, start at 0, and are taken by no other outcome. The counter is 64 bits
  wide and wraps only after 2^64 numbers, more than 500,000 years at a million dispatches a second,
  so no wrap rule is specified.
- The dispatch is **selected** when `mix64(n) % every == 0`, where `mix64` is the splitmix64
  finalizer: `z = (z ^ (z >> 30)) * 0xbf58476d1ce4e5b9; z = (z ^ (z >> 27)) * 0x94d049bb133111eb;
  z ^ (z >> 31)`, in wrapping 64-bit arithmetic. `mix64(0) = 0`, so the first success after a
  process start is always selected. Over `n` from 0 to 99 the selected numbers are 0, 2, 8, 12,
  34, 47, 77 and 90.
- The dispatch is **forced** when the entry's forcing rule holds for the trusted canonical
  handler's result. Each rule names the one value that does not force, so a field that is missing,
  null or of another type forces, and a result the rule cannot read fails toward writing. The rule
  is evaluated only at that seam and only for an eligible registration; no other pack's result is
  parsed.
- A selected or forced dispatch writes its row; any other `Success` dispatch of the verb writes
  none. A written row carries `resource.sampling = {"every": 10, "seq": n, "selected_by": s}`, where
  `s` is `"sample"` when the hash selected it and `"forced"` when only the forcing rule did. A
  dispatch both selected and forced writes one row, labelled `"sample"`, and no counter counts it
  as forced.
- A row describes only its own dispatch: its request id, duration, `resource.units` and
  `cost_unit` are that dispatch's, never a sum over skipped ones.

Why a hash and not `n % every == 0`: in a serial stream where both cleanup passes of every cycle
succeed, the slug pass takes the even numbers and the slugless pass the odd ones. Over 25,310 such
numbers, the measured day's count, the periodic rule selects 2,531 even numbers and no odd ones, so
it would never write a row for the slugless pass; the hash selects 1,297 even and 1,281 odd. A real
stream need not alternate exactly, since callers interleave and a failed slug pass skips the
slugless one, but a selector that cannot alias with a period-two pattern needs no assumption about
the stream. A fixed function of `n` also keeps the selected set exact and testable, which a random
draw would not.

Why one counter per verb and no per-key state: a row stands only for itself, so nothing has to
track which dispatches a row covers. The fetch-add is the only shared step, there is no map to cap
or evict, and concurrent dispatches cannot lose or share a number.

Why state changes and failed polls are forced: a cleanup that deleted or detached something and a
poll that failed are the dispatches whose row a reader is most likely to look for, and forcing keeps
a row for each of them. That row records only that the dispatch happened, when and for whom: like
every row of these verbs it holds no channel, error or result, so it is not a history of failures.
Nothing else is one today either: the health row keeps only the latest `last_error`, and the poll
loop appends a `ChannelPollFailed` event only for the first failure of a class
(`channel_poll.rs:481-484`).

**3. Every other outcome is unchanged.** The cut is made from the domain outcome, at the seam
where it is known. Gate denials, `Error` outcomes and unknown-verb dispatches never reach it: for
these six verbs their rows are written exactly as today, carry no `sampling` object and take no
sequence number. For `comm.inbox`, `comm.probe`, `comm.cursor_get` and `whoami` the omission covers
`Success` dispatches only: every non-`Success` dispatch of those four verbs writes its row,
unsampled, exactly as today. Denial receipts keep surfacing `audit_event_id`
(`crates/khive-runtime/src/pack/dispatch.rs:223`) on the same conditions as today. A heartbeat that
records a failed poll (`channel_poll.rs:648-656`) resolves `Ok` when its handler persists the
failure, with `outcome = "failure"` in its result
(`crates/khive-pack-comm/src/handlers/quarantine_heartbeat.rs:730-735`), so it is a `Success`
dispatch here, and the forcing rule keeps its row.

What happens after the cut is unchanged as well. A selected or forced row is produced, admitted and
committed exactly as a row is today, and keeps its obligation: when its admission is refused, its
append fails or the caller's resolution deadline elapses, the dispatch ends as it does today
(ADR-133 Amendments 3 to 6), and Amendment 3's degrade path still applies only to its own
allowlist. The row keeps the sequence number and `sampling` object it was given at the cut through
all of these, including when the driver commits it after the caller has stopped waiting. A number
is never taken back or given to another dispatch, so a row that never commits leaves a gap in the
stored numbers. An omitted or skipped success never reaches the audit lane, so it is never
admitted, refused or degraded and moves none of Amendment 3's admission counters. The
operational-read admission tests that drive `comm.inbox` and `comm.probe` through a real trusted
pack (`crates/khive-mcp/tests/operational_read_admission.rs:283-300`) therefore run in `all` mode.
In `all` mode every row of these six verbs, Amendment 3's degraded rows included, behaves as before
this amendment.

The response is unchanged too. Today the dispatch freezes its usage context while it builds the
row's `resource` payload (`stamp_usage_units`, `crates/khive-runtime/src/cost_unit.rs:187` and
`:198-207`), and the response envelope's `usage` reads the frozen object
(`crates/khive-mcp/src/server/dispatch_helpers.rs:543-554`), or a live snapshot when nothing froze
it (`crates/khive-storage/src/usage.rs:93-99` and `:133-138`). An omitted or skipped success builds
no payload, so the cut freezes the context itself at the same point, after the handler's children
are joined and its non-audit appends have resolved, and the response carries the `usage` it carries
today. Amendment 2's statement that the same object also lands in the audit row holds for every row
that is written.

**4. Counters.** Per verb, exported through `VerbRegistry::audit_batch_metrics()` beside
Amendment 3's counters and visible on `db_diagnostics`:

- `audit_success_rows_omitted`: item 1 dispatches that wrote no row;
- `audit_success_rows_sampled_out`: item 2 dispatches that were neither selected nor forced;
- `audit_success_rows_forced`: item 2 dispatches the forcing rule alone sent to be written.

Each dispatch increments at most one of the three, once, at the cut. They count decisions, not
commits: a forced row whose admission is refused or whose append fails is still counted, and its
dispatch ends as item 3 says. Like Amendment 3's counters and the sequence counters of item 2, they
are process-wide: every registry in a process adds to the same counts and takes numbers from the
same per-verb counter, so numbers stay unique per process and per verb however many registries the
process builds. They reset when the process restarts, and they are the only record of omitted and
skipped dispatches. Beside them, `audit_success_rows_mode` reports the mode of the registry
answering, which item 6 fixes per registry.

**5. Readers.** Every reader of audit rows keeps reading stored rows, with its current meaning.
For these six verbs, after this amendment:

- `brain.event_counts` counts each stored row once
  (`crates/khive-pack-brain/src/event_counts_grouping.rs:105`) and adds its `cost_unit` to
  `total_cost_unit` and `cost_unit_by_verb` (`event_counts_grouping.rs:151`). Every existing field
  keeps that meaning and those values. The omitted verbs appear only through their non-success
  rows. The sampled verbs appear through their written rows, so their counts and `cost_unit` sums
  are sampled totals, not dispatch totals.
- `brain.event_counts` gains one field, `sampled_success_rows`, keyed by verb, with `rows` (stored
  rows carrying `resource.sampling`), `sample_rows` (those with `selected_by = "sample"`),
  `forced_rows` (those with `selected_by = "forced"`), `unsampled_rows` (stored `Success` rows of
  the verb with no `sampling` object: rows written before this amendment or in `all` mode) and
  `every` (the value the window's `sampling` objects carry, or null when they carry more than one
  value or the window has no complete `sampling` object; in the second case `sample_rows` is 0 and
  the estimate below is unaffected).
  A row whose `sampling` object lacks one of these fields or holds another value counts in `rows`
  only. The field is computed over the same authorized, filtered and fetched rows as the other
  fields (Amendment 6). When the fetch is truncated it is named `sampled_success_rows_page_scoped`,
  as the verb-by-actor cross is.
- A reader can estimate a window's successful dispatches of a sampled verb as
  `unsampled_rows + every × sample_rows`. Forced rows are neither multiplied nor added: their
  dispatches belong to the population the second term estimates. The estimate has sampling error,
  and it is biased at restarts: the first success of every process is always selected, so a window
  covering many short process lifetimes overstates (ten processes of one success each estimate
  100). It is never an exact count.
- `count(kind="event", group_by=...)` (`crates/khive-pack-kg/src/handlers/stats.rs:83-87`),
  `brain.event_page` (`crates/khive-pack-brain/src/handlers/event_page.rs:178-182`),
  `list(kind="event")` (`crates/khive-pack-kg/src/handlers/list.rs:935`) and the `query` event
  source (`crates/khive-query/src/compilers/sql.rs:434`) return and count only stored rows. They
  see fewer rows for these verbs, page and truncate accordingly, and scale nothing; those that
  return rows show `resource.sampling` as part of the row's payload.
- The event store's own reads (`EventStore`'s query, page, count and grouped count,
  `crates/khive-storage/src/event.rs:331-354`) and the events daemon that serves them
  (`crates/khive-runtime/src/events_split/server.rs:306-328`) behave the same way: their counts are
  stored-row totals, their pages and lookups keep every stored payload and id, and neither
  reconstructs dispatches or scales by `every`.
- `get` (`crates/khive-pack-kg/src/handlers/get.rs:371`) and `resolve`
  (`crates/khive-runtime/src/operations/identity_reads.rs:283`) keep reading every row already
  stored. An omitted or skipped success never had an event id, so there is nothing for them to
  find.
- The performance bench joins each client sample to its audit row by `resource.request_id`
  (`scripts/perf/mcp_bench_client.py:493`) and reports a sample with no row as `no_audit_row` with
  a null server duration (`mcp_bench_client.py:502-504`). A bench therefore runs its daemon in
  `all` mode (item 6), and the bench client reads `audit_success_rows_mode` from `db_diagnostics`
  before its first sample and refuses to run unless it reads `all`: `reduced`, a missing or
  unknown value and an unreadable `db_diagnostics` all refuse.

**6. Mode.** One runtime setting, `KHIVE_AUDIT_SUCCESS_ROWS`, read once when each registry is
built. The registry keeps that mode for its lifetime, and a later change to the environment does
not move it. `reduced` (the default, and the mode when the variable is unset) applies items 1 and
2; `all` writes every success row as before this amendment, takes no sequence numbers, adds no
`sampling` object and raises none of item 4's counts. A builder option overrides the environment
variable for the registry it builds, so an embedder or a test fixes the mode without touching the
process environment. An unrecognized value resolves to `all` and logs a warning naming the value.
The setting can only restore rows: no value removes a row this amendment keeps.

The daemon a performance bench launches runs with `all`. A deployment that needs a complete
per-dispatch record, or that bills from `cost_unit`, runs with `all`. ADR-168's
`aggregate_then_archivable` rule, that any class serving quota or admission accounting declares a
verified durable aggregate (`docs/adr/ADR-168-event-retention-classes.md:64-68`), stands: the
reduced population is not complete accounting input, and no sampled count substitutes for that
aggregate.

### Growth

Applied to the 2026-10-19 counts with one process for the day: item 1 removes 97,800 rows. Item 2
takes sequence numbers 0 to 12,654 for `comm.heartbeat` and 0 to 25,309 for
`comm.cleanup_expired_quarantine`; the hash selects 1,268 and 2,578 of them, 3,846 rows against the
3,796.5 of an exact one in ten. The day falls from 164,793 rows to 32,874 before forced rows, an
80.05% cut. Forced rows add to that, and each restart starts the sequence again at 0, whose
first success is always selected. If file growth tracks audit rows, it falls from about 121 MiB a
day to about 24 MiB a day, plus what each kept row's `sampling` object adds. That projection is
conditional, and acceptance arm 12 measures it. Rows already written stay; removing old rows is
retention's question (ADR-168), not this amendment's.

### Alternatives considered

1. **Sample the four polling reads at 1 in 100 instead of omitting them.** About 978 rows a day.
   Unlike the process-lifetime counters, those rows would keep poll volume by actor, namespace and
   time across restarts, so omission loses information that sampling would keep. Not chosen: the
   constraint this amendment implements is that a pure poll's success writes no row. The sets are
   constants, so moving a verb between them is a one-line amendment.
2. **Exact block weights per key** (the first draft of this amendment): one counter per
   `(pack, verb, actor, namespace)` and a `represents` count on each written row. Rejected: a
   weight cannot be split across a reader's time window, the tail after the last written row is
   lost at exit or eviction, concurrent dispatches need a reservation protocol, and the capped map
   needs eviction rules. A row that stands only for itself needs none of that.
3. **Select by a hash of the event id.** Stateless, and deterministic for given ids, but production
   ids are random, so the selected set differs from run to run unless a test supplies the ids. A
   sequence gives the same selected set in every run without that.
4. **Retention alone.** Deleting old rows bounds the store but leaves the write volume, the
   audit-lane admission load and the WAL churn. It is needed as well (ADR-168), not instead.
5. **A periodic summary row per poller.** One row per interval with a count. Needs a new row shape,
   a timer and a flush at shutdown; the counters of item 4 give in-process totals and the sampled
   rows give a durable estimate without one.
6. **Poll less.** Client poll intervals and the server's double cleanup pass are worth revisiting,
   but they are client and channel behavior, not the audit contract.

### Acceptance

Each arm names the control that must turn it red.

1. In `reduced` mode, a `Success` dispatch of each of `comm.inbox`, `comm.probe`,
   `comm.cursor_get` and `whoami` through the trusted registry writes no audit row and increments
   that verb's `audit_success_rows_omitted` by one. Control: removing any one entry from the
   omitted constant turns that verb's case red.
2. The omitted constant equals exactly the four pairs of item 1 and the sampled constant exactly
   the two entries of item 2, each written out in the test as literals; the two are disjoint, every
   entry resolves to a handler of the named pack, and the precomputed sets equal the constants. A
   pack named `comm`, registered through `VerbRegistryBuilder::register`, serves `comm.inbox` and
   `comm.heartbeat`, and its heartbeat returns exactly `{"outcome": "success"}`, the value that
   does not force. After a test-only reset it is called 20 times for each: it writes 20 success
   rows of each, none with a `sampling` object; the three counters of item 4 are unchanged for
   both verbs; and the next trusted `comm.heartbeat` dispatch writes its row with `seq` 0. A
   trusted dispatch of a verb on neither list (`stats`) writes its row with no `sampling` object.
   Control: adding an entry to either constant fails the literal comparison, and dropping the
   trusted-registration condition from either set makes the untrusted pack's rows omit or sample:
   for `comm.heartbeat`, 4 of the 20 rows are written (numbers 0, 2, 8 and 12) and the next
   trusted dispatch takes 20.
3. From a fresh counter (a test-only reset), one hundred serial `Success` dispatches of
   `comm.heartbeat` with a passing result write rows whose `seq` values are exactly 0, 2, 8, 12,
   34, 47, 77 and 90, each with `every = 10` and `selected_by = "sample"`, and
   `audit_success_rows_sampled_out` rises by 92. A second reset, standing for a process restart,
   starts again at 0 and writes that row. Control: replacing the hash with `n % 10 == 0` turns the
   set red.
4. From a fresh counter, eight tasks on a multi-threaded runtime start together at a barrier and
   dispatch `comm.cleanup_expired_quarantine` 1,000 times each with zero results: the numbers taken
   are exactly 0 to 7,999 with no repeat, the written rows are exactly the 775 hash-selected numbers
   in that range, and `sampled_out` rises by 7,225. Control: in place of the fetch-add, a counter
   that loads, waits at a two-task rendezvous so that two tasks hold the same loaded value, and then
   stores takes a number twice and turns it red.
5. Forcing, at sequence numbers the hash skips, through an injected trusted result: cleanup results
   with `deleted` = 1, `routed_owners_detached` = 1, either field missing, either field null, either
   field the string `"1"`, -1 or 0.5 each write their row with `selected_by = "forced"` and
   increment `audit_success_rows_forced`; heartbeat results with `outcome` = `"failure"`, missing,
   null or the number 1 do the same. A cleanup returning both counts as `0` and a heartbeat
   returning `"success"` write none. At a hash-selected number a result the rule forces writes one
   row labelled `"sample"` and no forced count. Through the real handlers, a cleanup that deletes
   one expired message and a heartbeat recording a failed poll are forced. Control: removing either
   field from the cleanup rule, reading a value of another type as zero, or dropping the heartbeat
   rule turns its cases red, and writing two rows for the overlap turns that case red. A census test
   pins each handler's result key set and each field's type, so a new or retyped field fails it
   until the forcing rule is reviewed.
6. Outcomes before the cut: a `comm.heartbeat` with an empty `channel_kind`, a cleanup that returns
   an error, an unknown verb, a gate-denied `whoami`, and an invalid-argument `Error` dispatch of
   each of `comm.inbox`, `comm.probe` and `comm.cursor_get` write their rows as today with no
   `sampling` object, the denial returns `audit_event_id`, and none takes a sequence number, so the
   next success takes the next one. Control: applying the cut before the outcome is known, or to
   every outcome of a listed verb, drops them.
7. Obligation after the cut, through an injected audit lane, for each of a hash-selected
   `comm.heartbeat`, a force-only `comm.heartbeat` and a force-only
   `comm.cleanup_expired_quarantine`: when admission is refused or the append fails, the dispatch
   returns the audit-obligation error it returns today, carrying the handler's success as its
   domain disposition (ADR-133 Amendment 3); when the caller's resolution deadline elapses and the
   driver commits the row afterwards, the dispatch returns `ResolutionDeadlineExpired` and the
   committed row carries the `seq` and `sampling` object given at the cut. In every case the next
   success takes the next number. A skipped heartbeat under the same injection succeeds. The
   operational-read admission tests pass in `all` mode. Control: sending force-only rows down a
   best-effort path makes their cases succeed, and giving a number back on failure makes the next
   success repeat it.
8. `db_diagnostics` reports per verb the three counts and the answering registry's mode. Over arms
   1, 3, 5 and 7 each count rises by exactly the dispatches those arms give it, a forced row whose
   append fails included, and a registry built `all` that dispatches each of the six verbs raises
   none. Control: counting in `all` mode, or counting a forced row twice, breaks the deltas.
9. Readers, over one stored fixture holding pre-amendment rows, `all`-mode rows and sampled rows
   (both `selected_by` values) of both sampled verbs for two actors and two namespaces: every
   existing `brain.event_counts` field equals the value a build without this amendment returns over
   the same rows; `sampled_success_rows` equals stated expected values under actor, namespace, kind
   and time filters, keeps the two verbs apart, and counts a row with a malformed `sampling` object
   in `rows` only; and with a row cap below the fixture size it is named
   `sampled_success_rows_page_scoped`. For `comm.heartbeat` in one window the fixture holds 100
   `all`-mode success rows and the 8 sample rows of numbers 0 to 99: `unsampled_rows` reads 100,
   `sample_rows` 8, and the item 5 estimate 180. `count(kind="event")`, `brain.event_page`,
   `list(kind="event")`, `get`, the `query` event source and the event store's own reads return the
   stored rows unchanged. Control: scaling an existing field by `every`, or leaving the unsampled
   rows out of the estimate, breaks the equality.
10. The bench client refuses to run when `db_diagnostics` reports `reduced`, reports no mode or an
    unknown one, or cannot be read. Against a daemon it launched in `all` mode, at least 50
    successful samples of each of `comm.inbox`, `comm.probe` and `whoami` each join exactly one
    audit row and report a server duration. Control: with the refusal removed, a `reduced` daemon
    makes every successful sample of those three verbs `no_audit_row`, and a preflight that reads a
    missing mode as `all` runs against a daemon that reports no mode, so the missing-mode case turns
    red.
11. With `KHIVE_AUDIT_SUCCESS_ROWS` unset the mode is `reduced`; an unrecognized value resolves to
    `all` with one warning; the builder option overrides the environment variable in both
    directions; and changing the variable after a registry is built leaves that registry's mode
    unchanged. Control: reading the variable at dispatch instead of at build turns the last case
    red.
12. A replay of the 2026-10-19 verb mix at 1/100 scale through a test registry (each of the six
    verbs called its measured count divided by 100, rounded, with passing results, and 290 calls of
    unaffected verbs) writes exactly 330 rows in `reduced` mode, against 1,649 in `all` mode, a
    79.99% cut. Control: emptying either constant changes the count. Separately, 24 hours of a
    deployment with this change record the six verbs' per-verb audit counts and the event store's
    daily file growth beside the 2026-10-19 figures above; that record is an observation, not a
    gate.
13. Response usage: for each of the six verbs, a dispatch whose row is omitted or skipped returns
    the same `usage` object as the same dispatch in `all` mode, equal to the `resource.units` that
    `all`-mode row stores. Control: leaving the context unfrozen when no payload is built turns it
    red under a test hook that adds to the context after the freeze point.
14. Two registries in one process: with one `reduced` and one built `all`, each `db_diagnostics`
    reports its own mode and only the `reduced` one raises the counts; with two `reduced`, their
    `comm.heartbeat` successes take numbers from one counter with no repeat. Control: a counter per
    registry repeats numbers in the second case.

### Consequences

- About 80% fewer audit rows on a deployment shaped like the measured one, and the same share less
  audit-lane admission traffic.
- Poll volume for the omitted verbs is visible only on process-lifetime counters; across a restart
  it is gone.
- `brain.event_counts` counts and `cost_unit` sums undercount the six verbs' successes. For the two
  sampled verbs, `sampled_success_rows` supports an estimate, biased upward across short process
  lifetimes (item 5); nothing recovers the omitted ones.
- The response's `usage` is unchanged for every dispatch, including those that write no row.
- Every dispatch whose row is omitted or skipped returns its result without a committed audit row;
  ADR-133 Amendment 10 names this as an exception to that record's obligations.
- A verb joins either set only by amendment, with the same evidence: its row count, what its row
  records that nothing else does, and which readers depend on it.

## Amendment 8 (2026-12-06): Property Bytes on Successful Update Audit Rows (#7283)

**Status**: Accepted (2026-12-06). The field, measurement and presence rules below are accepted
for implementation. Until that implementation lands, successful update rows keep the two-field
record object described in Decision (b).

### Context

Decision (b) already records `resource.record.kind` and `resource.record.text_bytes` for a
successful `update`. Those fields describe the record after the update. Issue #7283 asks for its
properties size alongside kind and text size.

The common audit enrichment receives the successful update's full record result. Entity and note
updates return their normalized properties there, including retained values and persisted derived
fields. Measuring that value follows the existing text-size rule and uses data already available
to the audit path. The request's `properties` can be absent on a content-only update or contain
only a patch. A later store read can observe another update and attribute its size to the wrong
request. Use the result size captured for this operation.

### Measurement and presence rules

Add `properties_bytes` to each successful `update` audit row that already carries
`resource.record`:

```json
{ "kind": "observation", "text_bytes": 24, "properties_bytes": 18 }
```

The field is a nonnegative JSON integer measuring the effective `properties` value in that
update's normalized successful record result. It describes the whole resulting properties value,
including a successful unchanged result. For a successful atomic unit, use each supported update
member's own resulting record. Each result belongs to that member's transition even when an
existing supported workflow allows a later member to update the same record again.

| Effective properties in the successful result                         | `properties_bytes`                         |
| --------------------------------------------------------------------- | ------------------------------------------ |
| Member absent                                                         | `0`                                        |
| JSON `null`                                                           | `0`                                        |
| Empty object `{}`                                                     | `2`                                        |
| Any other non-null JSON value already admitted by the update contract | Compact UTF-8 JSON length as defined below |

Absent and null both mean no effective properties document for this measurement. The current
record serializers can represent an absent optional properties value as JSON null. Both receive
zero because the common result preserves that shared representation. An explicit empty object
remains distinct. Existing public update validation continues to determine which properties
values are allowed. A null value _inside_ a properties object is part of that document and counts
normally.

For a non-null value, count exactly the bytes produced by compact `serde_json` serialization of
that result's `serde_json::Value`, as with `serde_json::to_vec`. Include property names, values,
punctuation and required JSON escapes. Non-ASCII characters use UTF-8 and retain their existing
Unicode normalization. The encoding has no indentation, byte-order mark, trailing newline or
outer `"properties":` wrapper. Use the serializer's normal representation of the typed JSON
numbers. Object members can retain their order because member order leaves the byte count
unchanged. For example, `{"label":"naïve"}` is 18 bytes, while `{}` is 2 bytes.

The measurement covers the normalized logical JSON value. Physical SQLite encoding, the caller's
original JSON whitespace, historical versions, indexes and other response fields are outside
that value. All retained and derived fields actually present in the resulting properties count.
Response metadata such as indexing reports and degradation notices remains outside `properties`.
Content-only and properties-only updates use the same rule.

### Compatibility and privacy

Keep `kind` and `text_bytes` unchanged. Existing readers can continue selecting those fields and
ignore the additive member. A historical audit row without `properties_bytes` means the size was
not recorded. Preserve that unknown state and the stored row unchanged. New zero measurements
remain distinguishable by the presence of the numeric field.

The enrichment's complete field set is `kind`, `text_bytes` and `properties_bytes`. The two sizes
contain only counts. Properties, keys, values, record identifiers, text, serialized documents and
document digests remain excluded from this object. A byte count is diagnostic evidence of record
size. Existing content comparison and authorization rules retain their own evidence. Derive the
count directly from the already authorized successful result. Existing fields elsewhere in the
audit envelope are unaffected.

Keep `resource.record` beside `resource.units`. The response's `usage`, the closed usage counters,
`cost_unit`, audit row counts, admission and settlement remain unchanged. Record enrichment is
limited to successful updates. Failed, refused and rolled-back updates retain their existing
audit shape. Existing compare-and-set, unchanged-update, embedding, indexing, retention and
version semantics remain in force. This amendment applies only to existing supported update
forms.

### Acceptance before implementation release

Use synthetic records through the normal registry and the supported atomic dispatch path,
reading persisted audit rows as the integration oracle.

1. A successful entity update and note update retain their exact kind and text size and add the
   expected properties size. A content-only update with retained properties reports those
   properties' size. A properties update counts the normalized resulting value, including
   retained or derived fields where the existing route supplies them. A control that measures
   only the request patch must fail this comparison.
2. Cover UTF-8 and JSON escapes with a literal expected compact byte sequence. In particular,
   `{"label":"naïve"}` measures 18 bytes. Include a nested null and an escaped control character
   so a character count, raw string-content count or pretty-JSON count fails. Assert the
   enrichment's exact three-field shape and expected numeric values. Fixture identifiers,
   property names, values and text remain outside that object.
3. An actual successful update of a record without effective properties records zero. A record
   with an empty object records two. Cover both missing and null result members in the common
   enrichment test while retaining public update validation. A historical two-field audit row
   remains unchanged and its missing field remains unknown to a reader.
4. Equivalent successful ordinary and supported atomic updates produce equal record enrichment.
   Use distinct records for atomic members. If the existing workflow admits multiple writes to
   the same record in one unit, also prove that each member uses its own resulting record. A
   successful unchanged update reports the size of its retained properties and preserves its
   existing version and write behavior.
5. Missing-record, authorization and compare-and-set refusals, and an atomic unit rolled back by
   another member, retain their existing error audit shape without successful record enrichment.
   Their errors and domain snapshots remain unchanged. A successful control with the correct
   version in the same fixture produces the expected enrichment. Verify that the refused path
   preserves its existing read boundary for inaccessible records.
6. Response `usage` and audit `resource.units` retain their existing closed fields and equality.
   Audit row counts and admission behavior are unchanged.
