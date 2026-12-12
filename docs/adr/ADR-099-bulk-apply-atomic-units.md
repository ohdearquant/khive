# ADR-099: Cross-Op Atomicity for Bulk Apply — Prepared Write Plans over the Single-Writer Seam

**Status**: Accepted (2026-07-06)
**Date**: 2026-07-06
**Issue**: #195 (true cross-op atomicity for `exec --ops-file` bulk apply)
**Depends on**: ADR-067 (Write-Owner Daemon — single-writer task and the `atomic_unit` seam), ADR-005 (storage capability traits), ADR-016 (request DSL)
**Amends**: none (a companion ADR-067 amendment records the now-final write-path inventory; see D6)

---

## Context

### What bulk apply does today

The `exec --ops-file` command reads a newline-delimited file of `{"tool": ..., "args": ...}`
operations, groups them into chunks of 100, and dispatches each chunk as a **parallel batch** of
independent ops through the same in-process dispatch path the `request` tool uses (`apply_ops_file`
→ `dispatch_request_local` in `crates/kkernel/src/exec.rs`). The daemon fast-path is deliberately
bypassed for bulk apply, so the ops run against an in-process runtime. The ops-file JSON form is
independent ops: `$prev` substitution is not available, so one op cannot reference an identifier
produced by an earlier op in the same file unless that identifier is caller-known.

Each op inside a chunk dispatches through its own verb handler, and each handler acquires a write
path and commits independently. Two consequences follow:

1. **No rollback across ops.** A failure in op 47 of a 100-op chunk leaves ops 1..46 committed.
   There is no rollback across ops within a chunk, and none across chunks.
2. **Chunk boundaries are a transport artifact.** The chunk size of 100 exists to bound frame
   size, not to define a meaningful unit of work.

This is acceptable for idempotent mass updates (the original bulk-apply value: one process instead
of N spawns, parse-first safety, dry-run preview). It is **not** acceptable for cleansing
operations that require all-or-nothing semantics — the salience-recalibration and mass-cleanse use
cases that motivate issue #195. Those are mass mutations over existing rows (`update` / `delete` /
`link`), not create-then-reference chains with intra-file dependencies.

### The transaction seam that shipped with ADR-067, and its hard constraint

ADR-067 shipped a transaction-enlisted execution seam on the `SqlAccess` trait
(`crates/khive-storage/src/sql.rs`):

```rust
async fn atomic_unit(&self, op: AtomicUnitOp) -> StorageResult<Box<dyn Any + Send>>;
```

`atomic_unit` runs a caller-supplied closure inside one open write transaction. It has a **hard
constraint that governs this entire ADR**: on the single-writer path (the production daemon), the
closure is executed on the writer task's connection through a single-poll driver
(`block_on_sync`, `crates/khive-db/src/sql_bridge.rs`). That driver returns a typed error if the
closure's future ever reaches a real suspension point. The closure may therefore issue only
**synchronous DML** against the provided writer (the `InlineWriter`, whose methods are pure
rusqlite calls that never await). A closure that performs asynchronous work — embedding, ANN
warming, a network or channel round-trip — suspends, hits the error path, and fails.

This constraint is not incidental; it exists because the writer task drives the closure inside a
synchronous `spawn_blocking` context and must not block that context on external async work while
holding the single write connection. It is the correct constraint, and this ADR is designed to
honor it rather than to relax it.

> **Design invariant — the Synchronous-DML Atomic-Unit contract (call it the _atomic-unit
> suspend-free invariant_):** any closure passed to `SqlAccess::atomic_unit` must complete on its
> first poll — it may issue only synchronous DML against the provided writer and must never reach a
> real suspension point (no embedding, no ANN warming, no service or channel `await`). On the
> single-writer path a violation fails loudly through `block_on_sync`; on the flag-off path it
> would silently succeed, so the invariant is a correctness contract the caller must uphold, not
> something the type system enforces. Every decision in this ADR that touches the seam (D1, D3, D5)
> is justified against this invariant, and migration step 0 writes it into the seam's own
> doc-comments so the next consumer is warned in the code, not only here.

**Consequence for the design:** the cross-op atomic unit cannot dispatch full verb handlers
inside `atomic_unit`, because real write handlers suspend. `create_entity` awaits
`embed_document_with_model` before its vector insert (`crates/khive-runtime/src/operations.rs`);
`memory.remember` embeds and then invalidates and warms ANN state
(`crates/khive-pack-memory/src/handlers/remember.rs`). Any design that wraps those handlers in one
`atomic_unit` would either hit the suspension error on the daemon path or behave differently
depending on whether the single-writer flag is on — an unacceptable liveness-dependent fork.

### The remaining standalone-writer hole in this ADR's scope

The `SqlAccess` trait also exposes `begin_tx(options)`, which opens a **standalone connection** and
issues its own `BEGIN IMMEDIATE` outside the single-writer task. Within this ADR's scope, its one
live production caller is the session-mirror ingest path (`write_events_and_cursor` in
`crates/khive-pack-session/src/mirror/ingest.rs`): it opens a transaction, loops over parsed
session events inserting session/message rows and advancing a file cursor, and commits once. Its
no-partial-state contract (the cursor advances only if the row writes commit) is covered by a
regression test in the same file. All other `begin_tx` references are tests or explanatory
comments.

A second unmanaged write path — the vector store's `orphan_sweep`, which opens its own
`BEGIN IMMEDIATE` outside the writer task — is **out of scope here**. Its conversion is tracked
and in flight as a separate change under the companion ADR-067 amendment (D6). This ADR's
competing-writer statements and acceptance criteria are therefore scoped specifically to the
`begin_tx` / session-ingest path and make no claim about `orphan_sweep`.

---

## Decision

Add cross-op atomicity as an **opt-in, prepared-write-plan** unit, and retire the session-ingest
`begin_tx` caller onto the same `atomic_unit` seam.

- **D1 (mechanism)**: `--atomic` runs in two phases. First, an **async prepare pass** materializes
  each admissible op into a synchronous write plan (all suspension-bearing work — validation,
  identifier generation, and, for verbs that need it, embedding — happens here, outside any
  transaction). Second, a **single `atomic_unit`** applies every plan as synchronous DML under a
  per-op SAVEPOINT, committing all or rolling back all. `atomic_unit` therefore only ever runs
  synchronous DML, honoring its `block_on_sync` contract identically on the flag-on and flag-off
  paths.
- **D2 (unit)**: whole-file, opt-in via `--atomic`, default off (per-op, unchanged), bounded by a
  configurable op-count guard.
- **D3 (admissible verbs)**: only verbs that expose a prepare/apply seam are admissible; the v1
  set is the DML-only mutations. Embedding-bearing verbs and all read verbs are rejected at parse
  time. Including embedding-bearing verbs is a named extension path, not v1.
- **D4 (error shape)**: the CLI response preserves the existing `results` + `summary` shape and
  adds an `atomic` block; nothing is removed or repurposed.
- **D5 (`begin_tx`)**: convert the session-ingest caller to `atomic_unit` (its closure is verified
  suspension-free), closing that standalone-writer hole; remove the trait method if no non-test
  caller remains.

The MCP `request` wire tool is **not** changed. `--atomic` is a `kkernel` CLI concern; the wire
contract in ADR-016/ADR-023 and the agent-facing tool description are untouched.

---

## Per-fork decisions

### D1 — Mechanism for cross-op atomicity

**Decision: two-phase — async prepare (materialize per-op write plans outside any transaction),
then one synchronous `atomic_unit` that applies all plans as DML with a per-op SAVEPOINT.**

The atomic path never dispatches a full verb handler inside `atomic_unit`. Instead:

1. **Prepare pass (async, per op, outside any transaction).** Each admissible op runs its verb's
   `prepare` step — the same validation, identifier generation, secret masking, and (for verbs
   that require it) embedding computation the handler does today — and produces a materialized
   **write plan**: the concrete set of `SqlStatement`s that op will apply (base rows, FTS rows,
   and any precomputed vector rows), plus a record of any post-commit side effect (e.g. ANN warm)
   to run after the transaction. The ops-file is independent ops (no `$prev`), so prepare never
   needs to _reference_ another op's output — but prepare-time validations can still be
   invalidated by an earlier op in the same file naming the same caller-known identifier; plans
   therefore carry in-transaction guards, per the validation-staleness rules below.
2. **Commit pass (synchronous, one `atomic_unit`).** The runner opens one `atomic_unit`; inside
   the closure — which drives only the `InlineWriter` and therefore never suspends — it applies
   each op's plan under a named SAVEPOINT (`op_<n>`). On plan success the SAVEPOINT is released; on
   the first plan error the whole unit rolls back and the failing op index is recorded. The unit
   commits all plans or none.
3. **Post-commit pass (async).** Deferred side effects recorded in prepare (ANN warming / index
   maintenance) run once, after the commit, outside the transaction.

The commit-pass closure is, by construction, DML-only, so it satisfies the _atomic-unit
suspend-free invariant_: behavior is identical whether or not the single-writer flag is on. This
is the whole reason the previous draft's "dispatch real handlers inside `atomic_unit`" mechanism
was rejected — it violated the invariant. Two-phase relocates every suspension-bearing step
(embedding, ANN) to the prepare and post-commit passes, leaving only synchronous DML under the
transaction. It also keeps the SQLite write transaction open only for the DML apply, never across
embedding or ANN work, which is what makes the writer-hold and daemon-coexistence bounds (D2,
"Daemon coexistence") honest.

The handler-logic-duplication objection is answered by **refactoring** each admissible verb to
expose its own `prepare` → apply seam, reusing the handler's existing compute and statement
generation. The bulk-apply crate calls that seam; it does not re-derive identifier generation,
validation, or index maintenance. This is the same "transaction-enlisted execute-only" pattern the
codebase already uses where a durable append must enlist in a caller-owned transaction: expose a
step that runs statements on a provided writer and opens no transaction of its own, and let the
caller wrap N of them in one unit.

**This two-phase shape is the chosen mechanism. Its two known weak points, examined rather than
assumed away:**

- **Prepare/commit staleness.** In two-phase, an op's write plan is materialized in the prepare
  pass, before the transaction opens. Staleness therefore has two distinct classes, and they are
  handled differently:

  **Content-derived staleness** (a precomputed value goes stale): if a _later_ op in the same file
  mutates the same target, an earlier op's precomputed value can be committed against content the
  later op overwrote — e.g. an embedding computed for content C, committed while a later op sets
  the content to C'. **v1 is immune to this class:** the v1 admissible set is DML-only (D3), so
  the prepare pass computes no embeddings and materializes only parameterized statements; there is
  nothing content-derived to go stale. The hazard exists **only** for the deferred
  embedding-bearing extension, and it is a hard precondition on that extension: before any
  embedding-bearing verb is admitted, the atomic runner must detect intra-file write-write
  conflicts on the same target (reject, or recompute the loser's embedding in target order).

  **Validation staleness** (a prepare-time validation goes stale): prepare validates each op
  against **pre-transaction** state, but ops in one file can name the same caller-known
  identifier, so an earlier op in the commit pass can invalidate what a later op's prepare
  checked. This class is NOT excluded by DML-only scoping, and `graph_edges` has no foreign-key
  enforcement (endpoint integrity is handler-validation only), so SQLite will happily commit the
  inconsistency. Concrete v1 hazards: a file `[delete(X, hard), link(A, X)]` would commit a
  dangling edge; `[link(from, Z), merge(into, from)]` would strand a live edge on the merged-away
  entity if merge's plan pre-enumerated edge rows at prepare; `[delete(X), update(X)]` would
  report a committed success whose UPDATE affected zero rows. **v1 closes this class with two
  mandatory plan rules:**

  1. **Predicate-based plans wherever a write's scope depends on current state.** A plan whose
     effect covers "all rows matching a condition" must be materialized as a predicated statement
     evaluated **inside** the transaction (e.g. merge's edge rewire is
     `UPDATE graph_edges SET source_id = :into WHERE source_id = :from`), never as a
     prepare-time-enumerated row list. In-transaction evaluation sees every earlier op's writes,
     so this rule eliminates the merge-rewire hazard structurally.
  2. **Affected-row guards wherever prepare assumed row existence.** Any plan statement whose
     prepare-time validation asserted that a target row exists (an edge insert's endpoint check, an
     update's target check, a delete's target check) carries an expected-effect guard checked in
     apply: if the affected-row count (or an in-transaction existence probe for inserts whose
     validity depends on another row) does not match what prepare assumed, the op **fails inside
     the unit** and the whole unit rolls back. A prepare-time validation is thus a plan
     _hypothesis_, re-verified under the transaction, never a commitment.

  The immunity claim is deliberately narrow: DML-only scoping buys immunity to **content-derived**
  staleness only; **validation** staleness is closed by the two plan rules above, and the
  dangling-edge acceptance criterion pins the worst case. (A conservative alternative — rejecting
  any `--atomic` file with two ops naming the same target — was considered and rejected for v1:
  same-target sequences like transition-then-complete are legitimate, and the guard rules make
  them safe rather than forbidden.)
- **Refactoring surface of "the handler's own factored code."** Each admissible verb must grow a
  `prepare`/apply split. For the v1 DML-only set the split is small: those handlers already reduce
  to "validate and resolve identifiers, then execute statements," so `prepare` returns the
  statements and `apply` runs them. The cost is real but bounded to the v1 verb list, and it is a
  factoring of existing code, not new logic. The embedding-bearing extension is where the split
  becomes a genuine per-handler refactor (hoisting embedding out of the write), which is the second
  reason it is deferred out of v1.

Neither weak point sinks two-phase; both are contained by scoping v1 to DML-only verbs, and both
are stated as explicit gates on the extension. That is why two-phase is chosen over the rejected
alternatives below.

**Alternatives considered:**

- **(a) Dispatch full verb handlers inside one `atomic_unit` (the previous draft's mechanism).**
  Rejected — unsupported by the shipped seam. Real handlers suspend (embedding, ANN warm);
  `atomic_unit`'s flag-on driver (`block_on_sync`) returns an error on suspension, and the flag-off
  path would silently permit it, producing liveness-dependent behavior. This is the blocker that
  forced this redesign.
- **(b) Redesign `atomic_unit`/`WriterTask` to drive async closures on the writer connection.**
  Rejected. Allowing the writer task to `await` external work while holding the single write
  connection reintroduces exactly the long-held-write-lock starvation ADR-067 eliminated: an
  embedding call inside the held transaction would pin the write lock for the embedding latency.
  It also enlarges the most safety-critical seam in the storage layer for a CLI feature.
- **(c) Compile ops to raw SQL directly in the bulk-apply crate, bypassing handlers.** Rejected.
  It duplicates handler logic (identifier generation, dedup, endpoint validation, FTS/vector index
  maintenance, secret masking) and guarantees drift. The prepare/apply seam gives the same
  synchronous-DML result while reusing the handler's own code.
- **(d) Unbounded writer lease across arbitrary dispatch.** Rejected — the general lease holds the
  writer's transaction open across arbitrary async dispatch, the wedge shape ADR-067 removed. The
  two-phase design is the bounded, DML-only realization of the same intent.
- **(e) Savepoint-per-op.** Adopted as a component of the chosen design (the per-op SAVEPOINT in
  the commit pass), not an alternative to it.

### D2 — Unit of atomicity for `--ops-file`

**Decision: whole-file, opt-in via `--atomic`, default off (per-op, unchanged). Bounded by a
configurable op-count guard.**

- **Whole-file, not per-chunk.** The 100-op chunk is a transport-framing constant; all-or-nothing
  across a chunk boundary is not a semantically meaningful unit. A cleansing file is atomic as a
  whole or not at all.
- **Opt-in.** `--atomic` is off by default. Idempotent mass updates keep today's non-atomic,
  per-op-independent behavior with no latency change.
- **Bounded.** The commit pass holds the single writer for the duration of the DML apply. Because
  embedding and ANN work are hoisted out of the transaction (D1), the hold is a clean, near-linear
  function of the plan's DML statement count — no embedding latency inside the window. Even so, an
  unbounded 10k-op atomic file is a multi-second exclusive DML hold and a product-visible stall for
  every other writer on the process. Under `--atomic`, a file exceeding a configurable maximum op
  count (recommended default on the order of a few thousand ops; final value tuned against the
  load harness) is **rejected before execution** with a clear error directing the caller to split
  the file or run without `--atomic`.

**Alternatives considered:**

- **Per-chunk atomicity (all-or-nothing per 100).** Rejected: the boundary is arbitrary and gives
  the caller no guarantee they can reason about.
- **Always atomic (no flag).** Rejected: it would impose the whole-file writer-hold and the verb
  restriction on the common idempotent-update case and break callers relying on partial progress.

### D3 — Admissible verbs under `--atomic`

**Decision: admit only verbs that expose a prepare/apply seam whose in-transaction phase is
synchronous DML. The v1 admissible set is the DML-only mutations; embedding-bearing verbs and all
read verbs are rejected at parse time.**

- **v1 admissible (explicit per-verb list, never a pack-level category):** `update`, `delete`,
  `link`, `merge`, the task-lifecycle transitions (`gtd.transition`, `gtd.complete` —
  property-only status mutations that trigger no reindex), and the governance verbs
  (`propose`/`review`/`withdraw`) — the verbs whose prepare is validation and identifier
  resolution only and whose apply is pure DML.
- **v1 rejected — note-creating mutations.** `comm.send`, `comm.reply`, and `comm.ingest` are
  **not** DML-only today: each creates a message note, and note creation awaits embedding before
  its vector insert (`crates/khive-runtime/src/operations.rs`). `gtd.assign` is rejected for the
  same reason (it creates a task note). All are treated exactly like `create` and
  `memory.remember` below — rejected at parse time as embedding-bearing until a note prepare/apply
  seam exists.
- **`update` and `merge` caveat (verified at source) — applies to BOTH substrates.** Under the
  current handlers, an entity `update` triggers a reindex when name or description change, and a
  **note** `update` triggers a reindex when note name or content change (`reindex_entity` in
  `crates/khive-runtime/src/curation.rs` / `reindex_note` in
  `crates/khive-runtime/src/curation/note_reindex.rs`); both reindex paths await embedding
  under the existing best-effort model contract.
  Property-only updates on either substrate skip reindex entirely (covered by existing
  regression tests). `merge` already performs its vector re-insert **after** its transaction,
  precisely because embedding is async — the handler's own documentation states this. So the
  codebase already contains the pattern this design needs: row and FTS DML commit inside the
  transaction; embedding reindex runs as a post-commit side effect, under reindex's existing
  best-effort warn-and-continue contract (a failed re-embed leaves a stale vector, never a
  failed write). Under `--atomic`, `update` (entity **and** note shapes) and `merge` follow that
  same split: their write plans carry the row/FTS DML; any needed reindex — entity or note — is
  recorded as a post-commit side effect and computes its embedding from the **committed** row
  content, which also means no prepare-time embedding exists to go stale. The v1 prepare pass
  therefore still computes no embeddings, and the staleness-immunity claim in D1 holds. The
  admissibility metadata for `update` covers the whole verb only because this split is a
  precondition of admitting it: an implementation that runs any reindex inside the transaction
  violates the suspend-free invariant and must fail the suspend-trap test.
- **v1 rejected — embedding-bearing:** `create` (entity/note/document) and `memory.remember`
  compute embeddings and warm ANN as part of the write. They are excluded from `--atomic` v1
  because their prepare seam (hoisting embedding out of the transaction) is not yet built. An
  `--atomic` file containing one is rejected before execution with an error naming the line and
  verb and stating that embedding-bearing verbs are not yet atomic-eligible.
- **v1 rejected — reads:** `search` / `recall` / `query` / `traverse` / `list` / `get` /
  `neighbors` / `context` and the other read verbs are rejected: they do not belong in an
  all-or-nothing write unit, and (per the prepare/apply model) they have no write plan to apply.

The admissibility of a verb is a static property — does its apply phase honor the _atomic-unit
suspend-free invariant_ (reduce to synchronous DML with no in-transaction await)? — declared per
verb as pack metadata. The parser consults that metadata and rejects any inadmissible op before
the prepare pass runs. This is additive pack metadata, not a change to handler signatures. The
admissibility flag is the design-time expression of the same invariant the suspend-trap regression
test enforces at runtime (Acceptance criteria).

**Extension path (not v1):** embedding-bearing verbs become admissible once their handlers hoist
embedding computation into the prepare pass so the transaction still applies only synchronous DML.
This is deliberately deferred: it is a larger per-handler refactor, and the #195 driver
(salience recalibration, mass cleanse) is satisfied by the DML-only set.

**Alternative considered: admit all write verbs and hold the transaction across their embedding.**
Rejected: it holds the write lock across embedding/ANN latency, making the writer-hold and
daemon-coexistence bounds dishonest, and it conflicts with the `atomic_unit` suspension contract.

### Daemon coexistence under `--atomic`

Bulk apply runs in-process and does not traverse the daemon. When a live daemon is serving the same
database file, an `--atomic` run holds a **cross-process** `BEGIN IMMEDIATE` on that file for the
duration of the commit pass, while the daemon's write owner operates inside its own process. The
single-writer guarantee is per-process; the two processes coordinate through SQLite's file-level
write lock.

**Decision: accept bounded cross-process coexistence; do not route `--atomic` through the daemon.**

- This coexistence is not new. The non-atomic bulk apply already writes cross-process against a
  live daemon today — each op takes its own short-lived write lock. `--atomic` changes the
  **duration** of the hold, not its existence, and the duration is exactly what the D2 op-count
  guard bounds. Because embedding is hoisted out of the transaction (D1), the held window is
  DML-only, so the guard's op-count-to-duration relationship is clean and the bound is honest.
- Expected daemon-side behavior during the window: daemon writes wait on the configured
  `busy_timeout` and proceed when the unit commits. A window shorter than the busy timeout delays
  daemon writes without failing them; a window that exceeds it surfaces `SQLITE_BUSY` to daemon
  callers. The op-count guard default is therefore sized (from harness measurement) so the
  worst-case DML hold stays well inside the default busy timeout, and the `--atomic` documentation
  directs operators to run large atomic cleanses in a maintenance window or against an idle daemon.
- **Alternative considered: route `--atomic` through the daemon when one is live.** Rejected for
  this ADR. It requires a new daemon bulk-transaction protocol surface, reintroduces the transport
  frame cap that in-process bulk apply exists to avoid, and creates a behavioral fork (semantics
  differ by daemon liveness). If operational experience shows the bounded window is insufficient,
  daemon-routed atomicity can be a follow-up.
- **Alternative considered: refuse `--atomic` when a live daemon is detected.** Rejected: liveness
  detection is racy and a hard refusal blocks the legitimate bounded case the guard covers.

### D4 — Error response shape for partial-failure rollback

**Decision: preserve the existing `results` + `summary` shape and add an `atomic` block. Pin the
field names.**

The non-atomic (default) CLI output is **unchanged**. The `--atomic` output is the same
`results` + `summary` shape plus one additive top-level `atomic` object:

```json
{
  "results": [ { "ok": true,  "tool": "update", "result": { ... } },
               { "ok": false, "tool": "delete", "error": "..." },
               { "ok": false, "tool": "update", "error": "unit rolled back" } ],
  "summary": { "total": 3, "succeeded": 0, "failed": 3 },
  "atomic":  { "committed": false, "rolled_back": true, "failed_op_index": 1,
               "error": "<message from the failing op>" }
}
```

- On full success: `"atomic": { "committed": true, "rolled_back": false, "failed_op_index": null }`,
  and `results`/`summary` carry the per-op outcomes as usual.
- On abort: `committed=false`, `rolled_back=true`, `failed_op_index` = the zero-based index of the
  first failing op, `error` = that op's error message. Because the unit rolled back, no op is
  reported as `succeeded` in `summary`; each entry in `results` reflects not-committed. The
  failing op's `results` entry carries its real error; the others carry a uniform "unit rolled
  back" marker so a reader can distinguish the cause from the collateral.
- The `atomic` object appears only on the `--atomic` path. `results` and `summary` retain the exact
  meaning ADR-016 defines; no field is removed or repurposed. This is the `kkernel exec`
  CLI-printed shape and does not alter the MCP `request` wire envelope.

**Alternative considered: a separate `ops` array instead of `results`.** Rejected: it diverges from
the established `results`/`summary` contract for no benefit; the additive `atomic` block carries
everything the atomic path needs.

### D5 — Fate of `begin_tx()`

**Decision: convert the session-ingest caller to `atomic_unit`, closing that standalone-writer
hole; then remove the `begin_tx` trait method if no non-test caller remains.**

The session-mirror ingest path (`write_events_and_cursor`) is a clean `atomic_unit` shape: it
performs a sequence of DML statements (session upsert, message insert, cursor advance) and commits
once, with no branch-on-read logic that needs a live incremental handle. It converts by moving the
loop body into the `atomic_unit` closure; the cursor advance is the closure's last statement; the
all-or-nothing contract is preserved because `atomic_unit` commits once or rolls the whole closure
back.

**Suspension-safety (verified — this closure must satisfy the _atomic-unit suspend-free
invariant_).** The converted closure drives **only** the provided writer with inline-built
`SqlStatement`s: it issues session and message INSERTs and the cursor UPDATE and does no embedding,
no ANN warming, and no other `await` on an external service. On the single-writer path the closure
therefore resolves on its first poll and satisfies the invariant; on the flag-off path it runs
under the manual transaction identically. The conversion is admissible precisely because the ingest
write is already pure sequential DML. The implementation must keep it that way: no embedding or
service call may be introduced inside the closure, and the acceptance suite includes a test that
the closure does not suspend.

Once converted, `begin_tx` has no live production caller **in this ADR's scope**. The hole is closed
by removing the caller, independent of whether the method is deleted. Implementation then:

1. Greps for any remaining non-test caller of `begin_tx` and of the `SqlTransaction` trait.
2. If none remains and `SqlTransaction` is not load-bearing forward-deployed infrastructure,
   removes `begin_tx` from `SqlAccess` and its `SqlBridge` implementation and collapses the dead
   machinery.
3. If `SqlTransaction` is genuinely forward-deployed infrastructure, keeps the trait but leaves
   `begin_tx` with no production caller and a doc note that production atomicity goes through
   `atomic_unit`. Either way the competing-writer hole from this path is closed.

Removing a method from `SqlAccess` touches the storage trait surface (declaration, `SqlBridge`
implementation, test callers). The trait is internal to the runtime; no external SDK consumes it,
so the change is contained.

**Alternatives considered:**

- **(i) Migrate `begin_tx` onto the writer task as a lease.** Rejected: a live incremental handle
  held across caller-driven calls is the long-held-lock shape ADR-067 removed, and the one live
  caller needs one atomic closure, which `atomic_unit` already provides.
- **(iii) Keep `begin_tx` standalone as a permanent exemption.** Rejected: as long as a live caller
  opens a standalone `BEGIN IMMEDIATE` outside the writer, the single-writer guarantee has a hole.
  `atomic_unit` is the seam to move the caller to.

### D6 — Document structure

**Decision: confirm the split.** This follow-up ADR carries the design (D1–D5). A **separate,
small ADR-067 amendment** records the now-final write-path facts as merged: the session-ingest
`begin_tx` conversion, the `orphan_sweep` residual and its separately-tracked conversion, and the
top-level maintenance seam (`execute_script_top_level`) as shipped.

Rationale: the amendment is a documentation-truth correction to an already-accepted ADR and can
land independently; the design ADR is a forward decision that goes through the design-review gate.
Keeping them separate matches the repository convention of not bundling a documentation correction
with a design change, and lets neither block the other. `orphan_sweep`'s conversion is tracked
under that amendment as its own change and is **not** absorbed into this ADR's migration steps.

**Alternative considered: one combined document.** Rejected: it couples an immediately-landable
inventory correction to a design that needs review.

---

## Migration steps

0. **Warn the seam in its own code.** Add a doc-comment to `SqlAccess::atomic_unit` (the trait
   declaration in `crates/khive-storage/src/sql.rs`) and to its `SqlBridge` implementation
   (`crates/khive-db/src/sql_bridge.rs`) stating the _atomic-unit suspend-free invariant_
   explicitly: the closure must complete on its first poll and may issue only synchronous DML; any
   real `await` (embedding, ANN, service, channel) fails on the single-writer path and silently
   passes flag-off. This near-shipped twice in one day; the warning must live in the code the next
   consumer reads, not only in this ADR.
1. Add a per-verb `prepare`/apply seam to the v1 admissible verbs (`update`, `delete`, `link`,
   `merge`, `gtd.transition`, `gtd.complete`, the governance verbs): `prepare` runs the
   existing async validation/identifier work and returns a materialized write plan (the
   `SqlStatement`s plus any post-commit side effect); apply issues those statements on a provided
   writer with no transaction control of its own.
2. Add per-verb atomic-admissibility metadata and the parse-time rejection for inadmissible verbs
   (embedding-bearing and read verbs) under `--atomic`.
3. Add the atomic runner: an in-process entry that runs the prepare pass over the file, opens one
   `atomic_unit`, applies each plan under a per-op SAVEPOINT, commits or rolls back, then runs the
   post-commit side effects.
4. Add `--atomic` to `exec --ops-file`: enforce the op-count guard (D2), route the file through the
   atomic runner, and print the additive `atomic` envelope (D4).
5. Convert `write_events_and_cursor` (session-mirror ingest) from `begin_tx` to `atomic_unit`
   (D5), preserving the cursor-advances-only-on-commit contract and its suspension-free property.
6. Grep for remaining non-test `begin_tx`/`SqlTransaction` callers; remove `begin_tx` from
   `SqlAccess` and its implementation if none remains, else document the no-live-caller state.
7. Land the companion ADR-067 amendment separately (D6). `orphan_sweep` conversion is tracked
   there, not here.

Schema is unchanged; no migration file is required. Pack rules gain only additive per-verb metadata.

---

## Acceptance criteria

- **Atomic rollback end-to-end.** An `--atomic` ops-file of admissible verbs with a deliberate
  mid-file failure leaves the database **unchanged**: none of the file's writes are present after
  the run, and the response reports `atomic.committed=false` with `failed_op_index` set to the
  first failing op.
- **Suspend-trap regression test (fails loudly, never silently).** Two paired assertions enforce
  the _atomic-unit suspend-free invariant_: (a) the real commit-pass closure over admissible DML
  verbs resolves on its first poll and commits, proving the happy path is genuinely synchronous;
  and (b) a closure that deliberately routes a _suspending_ future (a real embedding-bearing
  handler, or a stand-in that awaits) through the atomic path returns the `block_on_sync`
  suspension error and aborts the unit — it must fail loudly, not silently succeed or wedge. This
  is the guard that a future change admitting an embedding-bearing verb without hoisting its
  embedding is caught by a test, not discovered in production on the single-writer path.
- **Embedding-bearing verb rejected.** An `--atomic` file containing `create`, `memory.remember`,
  `gtd.assign`, `comm.send`, or `comm.reply` is rejected before execution, naming the line and
  verb and stating embedding-bearing verbs are not yet atomic-eligible.
- **Read verb rejected.** An `--atomic` file containing a read/recall/query verb is rejected before
  any write occurs, naming the line and verb.
- **Op-count guard.** An `--atomic` file exceeding the configured maximum op count is rejected
  before execution with an actionable error.
- **No dangling edge from intra-file validation staleness.** An `--atomic` file of the form
  `[delete(X, hard), link(A, X)]` must **not** commit a dangling edge: the run is either rejected
  up front or the unit rolls back in-transaction (the link op's affected-row/existence guard fails
  once X is gone). After the run, the database contains neither the edge nor a partial subset of
  the file's writes.
- **Merge rewires see earlier in-file writes.** An `--atomic` file of the form
  `[link(from, Z), merge(into, from)]` commits with the new edge rewired to `into`: the merge
  plan's predicated rewire statements are evaluated inside the transaction and therefore cover
  the edge the earlier op inserted. No live edge remains on the merged-away entity. This pins the
  predicate-based-plan rule — a plan that pre-enumerated edge rows at prepare time fails this
  test.
- **Note-content update reindexes post-commit only.** An `--atomic` file containing
  `update(kind="note", content=...)` commits with the note's row and FTS DML inside the unit and
  its embedding reindex deferred to the post-commit pass: no embedding computation occurs inside
  the transaction (the suspend-trap assertion covers this path), and after the run the note's
  vector reflects the committed content. This pins the note shape of the `update` caveat — an
  implementation whose admissibility metadata admits `update` while running `reindex_note`
  in-transaction fails this test.
- **Zero-row apply fails the unit.** An `--atomic` file of the form `[delete(X, hard), update(X)]`
  does **not** report success: the update's affected-row guard observes zero rows inside the
  transaction, the op fails, and the whole unit rolls back (X is restored, `atomic.committed` is
  false). This pins the affected-row-guard rule.
- **Non-atomic parity.** With `--atomic` absent, bulk apply output and per-op semantics are
  byte-identical to the pre-change behavior (per-op independence preserved; a failing op does not
  abort siblings).
- **Envelope contract.** On both success and abort, the `--atomic` output preserves `results` and
  `summary` per ADR-016 and adds the `atomic` block with the pinned field names (D4).
- **Session-ingest suspension-free.** A test asserts the converted `write_events_and_cursor`
  closure does not suspend (drives only synchronous DML), so it is `block_on_sync`-safe on the
  single-writer path.
- **Single-writer concurrency test (mandatory).** Concurrent session-mirror ingest plus normal
  write traffic, with the single-writer task active, shows **no standalone `BEGIN IMMEDIATE` from
  the session-ingest path** outside the writer owner after conversion. This path is not exercised
  by the general write-load harness and must be covered explicitly. (This criterion is scoped to
  the session-ingest path; `orphan_sweep` is out of scope, tracked under the ADR-067 amendment.)
- **Daemon coexistence under `--atomic`.** With a live daemon serving the same database file and
  carrying concurrent write traffic, an `--atomic` run within the op-count guard commits
  successfully, the daemon's concurrent writes complete (delayed at most by the window, none lost,
  no corruption), and any daemon-side `SQLITE_BUSY` is observed only if the window is deliberately
  driven past the busy timeout. This cross-process case is covered by neither the general
  write-load harness nor the in-process suite and must be exercised explicitly.
- **Revert-companion test.** The key session-ingest and atomic-rollback tests demonstrably **fail**
  against the pre-change shape (standalone `begin_tx`; per-op non-atomic bulk apply), proving the
  tests are non-vacuous.
- **Session-ingest no-partial-state preserved.** The existing regression that asserts the mirror
  cursor advances only when row writes commit passes after the `atomic_unit` conversion.

---

## Open questions

1. **v1 admissible-set boundary — resolved at source.** `update` does embed on a name or
   description change (via `reindex_entity`), and `merge` reindexes as well; property-only
   updates skip reindex. Resolution adopted in D3: the reindex embedding moves to the
   post-commit pass, following the pattern `merge` already uses today (its vector re-insert
   runs after its transaction) and reindex's existing best-effort contract. Migration step 1
   implements this split per verb; any verb whose embedding cannot be deferred post-commit is
   moved to the deferred embedding-bearing set instead.
2. **Op-count guard default.** The exact maximum-ops threshold for `--atomic` should be set from a
   harness measurement of DML-only writer-hold time versus op count, not guessed. Ships configurable
   with a conservative default.
3. **`SqlTransaction` retention.** Whether the `SqlTransaction` trait is forward-deployed
   infrastructure worth keeping after `begin_tx`'s last caller is gone, or dead machinery to
   collapse. Resolved by the implementation-time grep in migration step 6.

---

## References

- ADR-067 — Write-Owner Daemon: single-writer task, the `atomic_unit` seam and its synchronous-DML
  (`block_on_sync`) contract, per-request SAVEPOINT isolation, and the `--ops-file` cross-op
  atomicity deferral this ADR resolves.
- ADR-005 — Storage capability traits: `SqlAccess`, `atomic_unit`, `begin_tx`, `SqlTransaction`.
- ADR-016 — Request DSL and the `results`/`summary` response contract this ADR preserves and
  extends on the CLI atomic path.
- Issue #195 — true cross-op atomicity for `exec --ops-file` bulk apply.

---

## Amendment 1 (2026-07-07)

The B3 implementation (`--atomic` CLI surface) initially re-implemented per-verb prepare
logic in `khive-runtime/src/atomic_prepare.rs`. Parity analysis surfaced twenty
behavioral gaps between that re-implementation and the canonical verb handlers,
confirming the risk this ADR's handler-logic-duplication section anticipated. The
implementation was restructured to the seam this ADR mandates:

1. **Single-sourced decide steps.** Each admissible verb's validation, identifier
   resolution, idempotence checks, and statement generation live in one place, called by
   both the canonical handler and the atomic path:
   - `update` / `delete` (entity, note, and edge substrates): decide-step functions in
     `khive-runtime`, over shared `SqlStatement` builders in `khive-db`'s stores.
   - `link`: `merge_entry_metadata` relocated to `khive-runtime` and shared.
   - `gtd.transition` / `gtd.complete`: `prepare_transition` / `prepare_complete` in
     `khive-pack-gtd::handlers`, returning typed decisions applied by both paths through
     `gtd_transition_statement`.
   - Event appends: both paths emit through `khive-db`'s `event_insert_statements` — one
     event implementation.

2. **Seam invariant.** Prepare functions are async and read-only; the atomic unit applies
   plans in a suspend-free synchronous closure (the `block_on_sync` contract), preserving
   the single-writer discipline. Canonical handlers call their own prepare and apply
   immediately in their own transaction — canonical behavior is unchanged and canonical
   handler tests are the control group for any future change to a prepare function.

3. **Commit-time conflict resolution for symmetric edge updates.** The atomic path does
   not probe for natural-key conflicts at prepare time (a prepare-time probe is stale by
   commit time under concurrent same-unit ops). Instead it always emits two statements:
   a delete-if-conflict statement, then a refresh/update statement whose arms are gated
   on SQLite `changes()` from the preceding delete. Affected-row guards make the target
   edge's commit-time existence provable: conflict absorption requires the requested-row
   delete to affect exactly one row; the no-conflict in-place update requires the
   requested id to affect exactly one row. Post-commit result rendering derives the
   surviving edge id by a fresh natural-key lookup rather than trusting any prepare-time
   advisory value.

4. **One conflict-arm generation root.** The edge natural-key conflict-arm SQL is
   produced by a single shared builder consumed by the singleton upsert, the atomic
   guarded insert, and the batch upsert path. An exhaustive workspace enumeration of
   every hand-written edge-conflict SQL site was recorded in PR #683; the two
   remaining hand-copied sites (entity-merge and note-merge curation SQL) are documented
   residuals tracked by issue #690 rather than blockers under this slice's
   closure policy.

5. **Superseded deferrals.** The two previously documented divergences
   (kind-vs-substrate NotFound shape on `update`; the `link`
   target-backend conflict arm) are obsolete: both paths now execute the same code, so
   the divergences no longer exist and no compensating documentation is required.

---

## Amendment 2 (2026-08-11) — committed post-processing degradation is non-retryable

The successful commit is the irreversible retry-safety boundary. Once the commit pass returns
`AtomicRunOutcome::Committed`, neither deferred index maintenance, canonical result rendering, nor
publication of an optional `--save-file` may produce an outcome that invites replay. The base DML
is already durable at that point.

A post-commit reindex or result-rendering failure therefore returns the ordinary successful
`results` and `summary` envelope with the D4 atomic facts preserved:
`committed=true`, `rolled_back=false`, `failed_op_index=null`, and `error=null`. The `atomic` object
also carries these additive fields:

```json
{
  "status": "committed_degraded",
  "retryable": false,
  "degradations": [
    {
      "stage": "post_commit_reindex",
      "op_index": null,
      "tool": null,
      "error": "<diagnostic>"
    }
  ]
}
```

The closed stage spellings in this amendment are `post_commit_reindex`, `result_rendering`, and
`save_file_publish`.
For a rendering failure, the affected result entry remains `ok=true` because its mutation
committed; it carries `result=null`, `status="committed_degraded"`, `retryable=false`, and the same
typed degradation object with its `op_index` and `tool`. `summary.succeeded` continues to count
durable mutations, not successful presentation reads. Other committed results are still rendered,
so one failed read does not erase the outcomes that remain available.

With `--save-file`, a successful publication returns the ordinary manifest and copies the entire
top-level `atomic` object from the execution envelope unchanged. The JSONL rows are not sufficient
reconciliation evidence because they cannot carry this unit-level commit fact. If a row write,
flush, or final rename fails after the database commit, the destination is not claimed as
published; the CLI first writes the full execution envelope to stdout with a
`save_file_publish` degradation and `retryable=false`, then exits non-zero for the requested file
failure. The non-zero status reports output-publication failure, not mutation failure. Automation
MUST inspect stdout and MUST NOT replay a unit whose envelope says `committed=true`.

The reindex stage remains best-effort as D3 already requires. Its failure means the derived search
index may need repair; it does not mean the source row update failed. Full success, pre-commit
failure, and rollback envelopes are unchanged. This is a CLI-only additive contract and does not
change the MCP `request` wire surface.

The opted-in post-commit report retains eligible note model failures with their model and stage
(embedding, vector validation, vector store, or vector publication), which the atomic CLI
discloses through `post_commit_reindex` degradation while preserving successful sibling
truncation warnings, legacy best-effort embedding success, and fail-closed lexical indexing and
excluded-model cleanup.

---

## Amendment 3 (2026-08-12) — endpoint-bounded typed dispatch for non-atomic ops-files

The non-atomic ops-file path accepted endpoint-specific limits that were wider than the raw
`request.ops` string boundary: 96 MiB per physical JSONL line, 512 MiB per file, 32 MiB per
dispatch chunk, and 100 operations per chunk. After validating and decoding those JSONL rows, the
implementation serialized each typed chunk back into a `RequestParams.ops` string and called
`dispatch_request_local`. That redundant second parse incorrectly applied
`MAX_OPS_INPUT_LEN` (1 MiB), so one valid large operation or multiple individually valid image
operations could fail before any handler ran. The documented ops-file limits were therefore not
an executable contract.

**Decision:** a validated non-atomic ops-file chunk enters the existing MCP server dispatcher as
an already-decoded typed JSON batch. The ops-file reader remains the only owner of the wider raw,
line, file, chunk-byte, and operation-count limits. Before dispatch, the typed parser preserves
the JSON batch's structural validation: non-empty and at most 100 operations, array/object nesting
depth, no `$prev` anywhere in JSON values, and rejection of request-envelope fields inside verb
arguments. The resulting `ParsedRequest` joins the same `run_parsed` path as string requests, so
write-conflict handling, pack dispatch, identity and namespace attribution, gate/audit behavior,
bounded concurrency, presentation, strict refusal annotation, output rendering, ordered rows,
and save-file reconciliation do not fork.

The raw serialized-body limit remains endpoint-class-specific. MCP, HTTP, daemon frames, inline
`kkernel exec` strings, and every other untrusted string request continue to call
`parse_request`, which rejects more than 1 MiB before expensive parsing. This amendment does not
raise `MAX_OPS_INPUT_LEN`, add a larger public wire envelope, route bulk payloads through the
daemon, or make the typed Rust API suitable for an unbounded caller. The additive
`TypedJsonOp`/`parse_typed_json_batch` and local-exec server methods are narrow host APIs whose
precondition is an independently byte-bounded trusted transport; they do not promise a stable
remote protocol.

Mutation-sensitive acceptance tests pin both sides of the boundary:

- a single typed ops-file operation larger than 1 MiB reaches handler-level validation;
- a multi-operation chunk larger than 1 MiB preserves ordered result rows, save publication, and
  strict-failure classification;
- the ordinary raw dispatch surface still rejects an operation string above 1 MiB; and
- typed parsing preserves count, nesting, `$prev`, and reserved-envelope guards.

Non-atomic output and commit semantics remain unchanged: operations are independent, chunk commits
are incremental, and the legacy no-save summary plus save-file manifest contracts retain their
existing shapes. Atomic ops-files continue through the separate ADR-099 prepare/apply runner and
are unaffected by this amendment.

---

## Amendment 4 (2026-08-12) — opt-in serial scheduling for constrained resources

Real image-ingest smoke testing proved the Amendment 3 typed transport reaches the handler and
loads one shared model as intended, but also exposed a distinct resource boundary: two independent
image handlers in the same default parallel batch can concurrently contend for a constrained
SQLite reader and fail at `sql_bridge.reader_open`. Spawning one process per image would discard
the warm runtime/model advantage and is not an acceptable bulk-execution contract.

**Decision:** add the explicit operator flag `kkernel exec --ops-file <path> --serial`. The
ordinary default remains bounded parallel for backward compatibility. Serial mode keeps one
in-process `KhiveMcpServer` and the same loaded model instances. It parses and submits each full
logical typed batch through the same Amendment 3 server path while selecting a trusted scheduler
cap of one, so a handler's complete response settles before the next handler starts. Maximum
handler concurrency is therefore exactly one; no child process is spawned per operation.

The source is still independent JSON operations, not a DSL chain: `$prev` remains forbidden.
Before runtime construction or the first mutation, the entire byte-bounded stable snapshot
receives both its existing JSONL validation and a bounded typed-parser pass, preserving
operation-count, nesting, `$prev`, and reserved-envelope validation for later rows. Serial
execution then retains the existing 100-op/32 MiB logical chunk boundaries, input order,
incremental per-op commits, whole-batch write-key conflict preflight, progress cadence, strict
refusal classification, save-file row ordering/publication, the single aggregate response budget,
and success/aborted reconciliation. It changes scheduling only.

The established request-read deadline remains one absolute deadline around the complete logical
batch; serial mode does not renew or bypass it per operation. Trusted long-running local model
batches must explicitly select the existing bounded `KHIVE_REQUEST_READ_TIMEOUT_SECS` operator
configuration (1–3600 seconds when accepted; 1–86400 since ADR-091 Amendment 23) and record that setting in run evidence. Public request policy and
wire limits remain unchanged.

`--serial` requires `--ops-file` and conflicts with positional inline ops and `--atomic`. Atomic
mode already defines a different whole-file prepared transaction contract; silently composing
both flags would make the scheduling flag misleading. Dry-run may use `--serial`, but since
dry-run stops after whole-file preflight it performs no dispatch.

Mutation-sensitive tests pin the decision:

- Clap and direct-library boundaries reject missing ops-file, inline, and `--atomic --serial`
  combinations while defaulting the flag off;
- a concurrency probe observes exactly one in-flight handler in serial mode and the existing
  eight-handler server bound in the bounded-parallel default;
- a constrained-reader probe fails overlapping parallel handlers but succeeds for every serial
  operation on the same server;
- serial and default scheduling share full-batch write-key conflict detection and canonical
  aggregate response-budget errors; the budget never resets per operation;
- ordered result/save rows, middle-operation failure, strict classification, and logical
  progress/summary semantics survive serial scheduling; and
- replacing the source after validation cannot change execution, while a later typed-invalid
  `$prev` row is rejected before an earlier valid write lands.

This operator-only CLI flag does not change the MCP/HTTP/raw DSL wire protocol, its 1 MiB limit,
or the additive typed Rust host API stability statement in Amendment 3.

## Amendment — Revision guards on prepared full-row plans (#1753)

This amendment qualifies the following accepted rule:

> “**Affected-row guards wherever prepare assumed row existence.** Any plan statement whose
> prepare-time validation asserted that a target row exists ... carries an expected-effect guard
> checked in apply.”

It also clarifies the relationship between that rule and the existing plan statement contract:

> “a present `guard` is checked against the affected-row count of applying `statement` alone.”

### Current gap

The current `PlanStatement` guard checks only the affected-row count of its own statement
(`crates/khive-runtime/src/atomic_plan.rs:26-39,58-63`). The entity update plan currently emits an
unconditional full entity upsert with `AffectedRowGuard::exactly(1)`
(`crates/khive-runtime/src/atomic_prepare.rs:887-892`). The non-symmetric edge update plan does
the same with a full edge upsert (`crates/khive-runtime/src/atomic_prepare.rs:1043-1050`). Those
upserts can affect exactly one row even when the row changed after preparation: the entity SQL is
an unconditional `INSERT OR REPLACE` (`crates/khive-db/src/stores/entity.rs:57-82`), and the edge
SQL has unconditional conflict-update arms (`crates/khive-db/src/stores/graph.rs:90-124`). Thus
`AffectedRowGuard::exactly(1)` is satisfied by a blind overwrite; it does not currently prove that
the plan's read revision is still current.

### Decision

Prepared full-row entity and edge replacement plans carry the read revision captured during the
prepare pass, together with the expected deletion state where applicable. Their apply statements
use the shared guarded replacement operations from ADR-009. The in-transaction predicate checks
the target id, expected revision, and expected deletion state, and requires the replacement
revision to strictly advance the expected revision.

`AffectedRowGuard::exactly(1)` remains an execution-effect guard on the guarded statement. It is
not the concurrency predicate and is not removed; it now verifies that the guarded replacement
actually matched one row. Zero affected rows means the row moved under the plan (it disappeared,
its revision or deletion state changed, or the replacement revision did not advance). That plan
operation fails with the distinct storage conflict result, its SAVEPOINT is rolled back, and the
whole atomic unit rolls back. No blind retry is performed inside the atomic runner.

This closes the gap between ADR-099's existing requirement for in-transaction predicate guards
and the prior implementation. It does not replace predicate-based plans: whenever a write's scope
depends on current state, the plan still evaluates that scope inside the transaction so earlier
operations in the same unit remain visible (`docs/adr/ADR-099-bulk-apply-atomic-units.md:196-201`).

### Atomic behavior that does not change

The two-phase prepare/commit structure, synchronous-DML requirement inside `atomic_unit`,
per-operation SAVEPOINTs, whole-file rollback, admissible-verb rules, response envelope, op-count
guard, post-commit side effects, and non-atomic bulk-apply behavior are unchanged. The MCP
`request` wire contract is unchanged. Predicate-based merge rewrites continue to be evaluated in
the transaction; this amendment adds revision predicates to full-row replacements and does not
turn them into prepare-time row lists.

### Scope

This change covers these eight production-graph sites:

1. Runtime entity curation (`crates/khive-runtime/src/curation.rs:853-928`).
2. Runtime non-symmetric edge curation (`crates/khive-runtime/src/operations.rs:5662-5816`).
3. Runtime symmetric edge curation (`crates/khive-runtime/src/operations.rs:5559-5639,5747-5771`),
   which replaces both directed rows in place.
4. Atomic entity plans (`crates/khive-runtime/src/atomic_prepare.rs:804-892`).
5. Atomic non-symmetric edge plans (`crates/khive-runtime/src/atomic_prepare.rs:863-1050`).
6. Atomic symmetric edge plans (`crates/khive-runtime/src/atomic_prepare.rs:1000-1040`).
7. `comm.heartbeat` channel-health persistence (`crates/khive-pack-comm/src/handlers.rs:2321-2411`;
   dispatch at `crates/khive-pack-comm/src/pack.rs:291-292`).
8. Scheduled-event finalization (`crates/khive-mcp/src/pending_events.rs:1113-1128,2149-2213`),
   covering every finalization branch rather than the normal dispatch path alone.

Sites 3 and 6 are the symmetric edge paths. They are in scope because they replace rows through the
same unguarded full-row statement (`crates/khive-db/src/stores/graph.rs:303-306`, whose `WHERE`
clause pins only namespace and id) as the non-symmetric paths. Excluding them would leave the
contract stated here true of one edge path and false of the other, which is not a contract.

Site 8 covers all six finalization branches, not only the normal one. The pre-action, error, missed
and non-action branches finalize on claim identity alone; the guard stated here binds the serialized
properties snapshot as well, because a claim token is an ownership fence and not a content fence, so
a property writer landing between claim and finalization is otherwise overwritten while the
finalizer reports success.

The 19 code-map sites in `khive-pack-code` are not covered by this amendment. They are tracked
separately in public issue #2231.

### Explicitly rejected approaches

- Relying on the write queue alone is rejected: the entity store routes writes through the
  pool-wide writer task (`crates/khive-db/src/stores/entity.rs:182-205`) while entity reads use a
  separate reader (`crates/khive-db/src/stores/entity.rs:726-742`), so it cannot bind a
  prepare-time read to a later write.
- Blind retry of a stale row is rejected: it would allow the same stale plan to overwrite the
  intervening update after the conflict was detected.
- Unconditional `SET properties = ?` for a document race is rejected: it does not carry the
  expected revision and therefore leaves the lost-update window intact.

No open design question remains within this atomic-unit amendment. The affected-row guard remains
an effect check, the revision predicate becomes the stale-plan check, and a zero-row guarded apply
is a unit failure with rollback.

## Amendment: Mutation-free read assertions (2026-09-09)

Prepared atomic plans admit one additional statement kind: the typed, same-status GTD
transition plan (`idempotent_noop=true`) executes a `SELECT` assertion on the same writer
connection, inside its operation SAVEPOINT and the enclosing atomic transaction. Its exact
prepare-snapshot predicate includes the task id, note version, update timestamp, deletion
marker, and semantic status; its guard requires exactly one result row. A mismatch fails the
operation and rolls back the whole unit, including earlier operations. The assertion never
executes an equal-value `UPDATE`, advances a note version, or appends a lifecycle audit or
transition note. This extends the DML-only statement contract, not the admissible user-verb
set: other plan statements retain affected-row guards and no external work may suspend inside
the writer transaction. ADR-172's unconditional version trigger still advances the version
for every matched `UPDATE`, including equal-value assignments.

Atomic v1 refuses a nonblank same-status note during preparation because “a caller reading
the envelope recorded the annotation as delivered” even though nothing was written (#2849).
An omitted, null or blank note retains the guarded read assertion. The canonical annotation
in ADR-019 does not extend the atomic plan.

## Amendment 7 (2026-09-25) — a rolled-back unit exits non-zero

Status: Accepted (2026-09-25). Refs #3275.

### Context

D4 pins the `--atomic` envelope (`results`, `summary` and the additive `atomic` object) and says
nothing about the process exit status. The CLI's behaviour today:

- `kkernel exec --ops-file --atomic` (`crates/kkernel/src/exec.rs`, `run_exec_ops_file`) prints the
  rollback envelope, with `summary.succeeded = 0`, `summary.failed = <total>`, `atomic.committed = false`
  and `atomic.rolled_back = true`, and returns success. This holds with and without `--strict`.
  Admissibility, prepare and seam errors print their envelope and exit non-zero. A `--save-file`
  publication failure after a commit exits non-zero (Amendment 2). A committed unit with a post-commit
  degradation exits zero (Amendment 2).
- Every other `exec` mode exits non-zero when no op succeeded, with or without `--strict` (#1339):
  the inline path and the non-atomic ops-file path both bail with "every op failed". The `--strict`
  help text opens with "Exit non-zero when any op in the batch fails" and then exempts `--atomic`.
- `docs/operations.md` states that a plan-level rollback "currently exits zero even with `--strict`".
  The zero exit was preserved from the first atomic implementation; no decision record chose it. It is
  pinned by `atomic_rollback_preserves_zero_exit_with_or_without_save_and_strict` in
  `crates/kkernel/src/exec.rs`, by `atomic_strict_rollback_classifies_each_not_committed_operation` in
  `crates/kkernel/tests/exec_refusal_reasons.rs`, and by two assertions in
  `crates/kkernel/tests/gtd_context_update_atomic.rs`.

A caller that checks only the exit status therefore reads a unit that applied nothing as a success.

### Decision

A unit that rolls back (`atomic.committed = false`, `atomic.rolled_back = true`) exits non-zero, with
or without `--strict`. The rollback envelope is written to stdout first, unchanged, and with
`--save-file` the manifest is published first, as the non-atomic path already does before its policy
exits. The envelope, not the exit status, still distinguishes the cause: a rollback carries
`rolled_back = true` and `failed_op_index`, while an admissibility or prepare refusal carries
`rolled_back = false`. No new exit code is introduced; the value is the one the CLI returns for its
other failures.

The rule follows from the envelope D4 already pins. A rollback reports every op as failed, so it is
the all-failed case #1339 made non-zero in every mode, and it is also a batch in which an op failed,
which `--strict` promises to report as non-zero. `--strict` keeps its additive `strict-op-failure`
classification of not-committed rows.

Exit statuses that do not change: full success exits zero; a committed unit with a post-commit
degradation exits zero, because its mutation is durable and must not be replayed (Amendment 2); a
`--save-file` publication failure after a commit, and every pre-commit refusal, exit non-zero as today.

### Alternatives considered

- _Record the current behaviour: a rollback exits zero and `atomic.committed` is the only signal._
  Rejected: it keeps `--atomic` as the one `exec` mode where an all-failed batch exits zero, and it
  contradicts the first sentence of the `--strict` help text.
- _Exit non-zero only under `--strict`._ Rejected: the default invocation would still report an
  all-failed unit as success, which is the case #1339 closed for every other mode.
- _A distinct exit code for a rollback._ Rejected: `exec` has no exit-code taxonomy, and the envelope
  already carries the cause.

### Consequences

- A script that treats exit zero as "the unit ran" and then reads `atomic.committed` keeps working if
  it reads stdout on a non-zero exit; a script that discards stdout on a non-zero exit loses the
  envelope and must change.
- The code change sits in `run_exec_ops_file` after the envelope or manifest is printed. The tests
  named above invert, and `docs/operations.md`, `crates/kkernel/docs/design.md` and the `--strict`
  help text are updated in the same change.
- The MCP `request` wire envelope is unaffected; this is the CLI contract only.

Acceptance:

1. A unit whose second op fails its guard prints the rollback envelope and exits non-zero, with and
   without `--strict`; the database is unchanged.
2. The same unit with `--save-file` publishes the manifest with the copied `atomic` object, then exits
   non-zero.
3. Controls: a fully committed unit exits zero; a committed unit with an injected post-commit reindex
   failure exits zero with `status = "committed_degraded"`.

## Amendment 8 (2026-12-08): a read deadline per serial op

Status: Accepted 2026-12-08 (#7562). Refs #7558.

### Context

Amendment 4 says the request read deadline "remains one absolute deadline around the complete
logical batch" and that serial mode does not renew it per operation. The code applies it per chunk,
not per file. `kkernel exec --ops-file` submits each chunk of at most 100 ops and 32 MiB as one
request, and the request dispatcher scopes that request to one read deadline of
`KHIVE_REQUEST_READ_TIMEOUT_SECS` seconds (30 by default, 1 to 86400), started when the chunk
starts and widened only for `comm.inbox` waits (`parsed_read_timeout` in
`crates/khive-mcp/src/request_policy.rs`). Every op of the chunk shares it, with `--serial` or
without. Once it has passed, each later read in that chunk is refused with a storage timeout, and
the next chunk starts a deadline of its own.

Under `--serial` this makes a chunk's later ops pay for its earlier ones: an op that would finish
well inside the deadline on its own is refused because the ops before it in the same chunk used the
time. Serial mode exists for resources that take one slow op at a time (Amendment 4), so it is the
mode where a chunk's shared deadline runs out first.

### Decision

1. Under `--serial`, each op gets its own read deadline: the one the request policy computes for
   that op alone, from `KHIVE_REQUEST_READ_TIMEOUT_SECS` and that op's own `comm.inbox` wait,
   started when the op starts. In serial mode the chunk's request installs no chunk-wide read
   deadline, because a nested scope keeps the earlier deadline and a chunk deadline would cap every
   op at it.
2. Without `--serial`, a chunk keeps one read deadline from its start, shared by its ops, as today.
   Its ops run concurrently, at most eight at a time, so the chunk's deadline is already the wall
   time each of them waits within. Inline `exec`, the MCP `request` tool and the daemon frame keep
   one read deadline per request.
3. A deadline refusal does not poison later ops. In serial mode an op refused at its own deadline
   is a failed op of the file like any other: the next op starts with a full deadline of its own,
   and the file goes on in order. The failed entry names the deadline that stopped it: its seconds,
   the setting that sets it, and the read that was running.
4. No read deadline bounds a whole file. A serial file's reads can take up to its op count times the
   per-op deadline, and a default file's up to its chunk count times the chunk deadline. A file's
   size is bounded (512 MiB, the chunk limits, the single aggregate response budget); its time is
   bounded only by its op count and the lifetime of the `kkernel` process. A caller that needs a
   wall-clock bound for a whole file sets it around the process.

The deadline is a read deadline and stays one: it bounds how long a read may run, and a write an op
makes is not stopped by it.

### Alternatives considered

- _Keep one deadline per chunk under `--serial` and document it._ Rejected: the operator's only
  remedy is a deadline long enough for the slowest whole chunk, which also lets one stuck read hold
  the chunk for that long.
- _One deadline per op in every mode._ Rejected: in a default chunk the ops overlap, so per-op
  deadlines would let a full chunk of 100 ops run for up to 13 deadlines, one per wave of eight,
  where today it runs for one, with no read stopped any earlier.
- _One deadline for the whole file._ Rejected: it is what Amendment 4's wording described, but a
  file has no request of its own to carry it, and a long file would need a deadline sized to the
  file rather than to a read.

### Consequences

- The code change is on the serial path (`dispatch_typed_json_batch_serial_local_for_exec` and
  `ParsedDispatchPolicy::serial` in `crates/khive-mcp/src/server/request_dispatch.rs`): the chunk
  scope drops its read deadline there and each op's dispatch is scoped to its own.
- The `--ops-file` and `--serial` help text in `kkernel exec` changes in the same change, from the
  chunk deadline it describes to the per-op one.
- The MCP `request` wire contract, the daemon frame and the default ops-file scheduling are
  unchanged.

Acceptance:

1. A serial ops file of three reads that each take two seconds, run with
   `KHIVE_REQUEST_READ_TIMEOUT_SECS=3`: all three succeed. On the code before this amendment a
   read still running when the chunk's three seconds pass is refused, and so is every read after
   it.
2. The same file where the second read alone takes four seconds: the second is refused naming the
   3 s deadline, and the first and third succeed.
3. Control: the first file without `--serial` keeps one chunk deadline; a read still running after
   it passes is refused naming it.
4. Control: an inline batch and a daemon request keep one deadline per request.

## Amendment 9 (2026-12-08): a pack may pass its own operation maximum

Status: Accepted 2026-12-08 (#7576). Refs #7558.

### Context

D2 bounds an `--atomic` ops file by a configurable maximum op count. The same bound,
`ATOMIC_MAX_OPS_DEFAULT` (2,000), is applied by `prepare_canonical_changeset` in
`crates/khive-runtime/src/canonical_apply.rs` to every canonical changeset a pack writes as one
atomic unit, with no way for the caller to choose another.

The forms pack writes each `forms.load` and each `forms.replay` as one canonical changeset, so the
bound caps the size of a form and of a namespace export. A form stages about three operations per
printed item or rule, so a form past about 515 items is refused, and a namespace whose export holds
more than 2,000 nodes and edges cannot be replayed at all.

Measured on a release build with a file-backed store and no other writer, for a synthetic form of N
printed items and N/4 rules, the time the atomic unit holds the writer:

| items | operations | writer hold |
| ----: | ---------: | ----------: |
|   512 |      1,933 |      201 ms |
| 1,024 |      3,853 |      415 ms |
| 2,048 |      7,693 |      899 ms |
| 4,096 |     15,373 |    1,893 ms |

The hold is linear at about 0.12 ms per operation. Replaying the same form's export stages the same
number of operations and takes the same time within 5%. The hold under a concurrent writer was not
measured.

### Decision

1. `prepare_canonical_changeset` keeps the 2,000-operation default. A sibling,
   `prepare_canonical_changeset_within`, takes the caller's maximum, and the default form calls it
   with `ATOMIC_MAX_OPS_DEFAULT`.
2. The forms pack passes 16,000 for every forms write. Every forms write, `forms.load` and
   `forms.replay` among them, reaches the runtime through one call, so one constant sets it.
3. A changeset over the maximum is refused before any preparation, and the refusal names the
   operation count and the maximum.
4. The other callers of `prepare_canonical_changeset` (the kg pack's canonical apply, the operation
   pack's graph writes and entity creation) keep the 2,000 default. `kkernel exec --atomic` keeps
   its own `--atomic-max-ops`.

A pack passes a maximum above the default only for a write that its own contract makes one unit.

### Alternatives considered

- _Raise the default._ Rejected: every caller would get the longer writer hold, including ones
  whose writes could be split.
- _Split a forms write into several units._ Rejected for `forms.load`: a form is loaded whole or
  not at all. For `forms.replay` it is the right fix and changes replay's contract, so it is a
  separate amendment; this one only moves replay's ceiling.

### Consequences

- A forms write at the maximum holds the writer for about two seconds, and other writers wait for
  it.
- A namespace whose export is over 16,000 nodes and edges still cannot be replayed.

Acceptance:

1. A form of 700 printed items and 175 rules, past 2,000 operations, loads, and its export replays
   into an empty namespace and exports equal.
2. Control: a caller without its own maximum is refused at 2,001 operations, naming 2,001 and
   2,000.
3. A caller's maximum admits a changeset at it and refuses one past it, naming both numbers.
