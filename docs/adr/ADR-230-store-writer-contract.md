# ADR-230: Store Writer Contract

- **Status:** Proposed
- **Date:** 2026-12-12

**Requirement.** A pack must be able to write through its configured store without knowing
which engine or SQL dialect executes the write. Make the base smaller by replacing duplicated
statement builders with one bounded contract. Preserve existing features, data, authority,
refusals, audit evidence and recovery behavior.

## Context

[ADR-005](ADR-005-storage-capability-traits.md) defines storage capabilities.
[ADR-028](ADR-028-pack-scoped-backends.md) binds a pack to its backend.
[ADR-099](ADR-099-bulk-apply-atomic-units.md) already separates asynchronous preparation from
one ordered atomic write. [ADR-228](ADR-228-postgres-storage-backend.md) requires equivalent
results on SQLite and Postgres, including connections through a transaction-mode pooler.

The transaction owner can be correct while the prepared operation is tied to another engine.
The runtime's `PlanStatement` carries an executable `SqlStatement`. Its preparation imports
builders from `khive-db`. A renderer for schema markers cannot qualify an unmarked table,
translate two conflict targets into a portable operation or infer the expected outcome.
Selecting a second store must also select the implementation of every admitted operation.

This decision extends the record-store contract that the flat `khive-storage` member holds today. It
depends on the checks in [ADR-229](ADR-229-layer-boundaries-and-package-budgets.md). It creates no
additional database abstraction, new wire verb, format version or implicit transaction across
projects.

## Decision

### D1. Bind once, before admitting a write

The connecting commit hands the flat `khive-storage` member's record-store traits to `khive-store`
(`crates/substrate/store`) and its SQL half, the SQL access traits, statement definitions and
transaction registry, to `khive-db` (`crates/substrate/db`), keeping exactly one owner and one
statement registry throughout. `khive-db-postgres` implements the same SQL access contract beside
`khive-db`, below `khive-store`. A published `khive-storage` import path that must keep working
is re-exported, and the export counts toward its new owner's size under ADR-229 D1.

Composition reads the approved pack configuration and obtains an authorized binding. `khive-store`
keeps the project, store identity, access mode, logical schema and engine private to that
binding. A scoped handle exposes the permitted operations to the caller. A request cannot
replace its binding with a string, connection or statement. Carry the authenticated actor and
the request's admitted scope throughout preparation and execution.

Check the selected operations and binding before the first mutation. Refuse an unavailable
operation by name, a read-only write, an unprovable store identity or a write that requires two
stores to commit together. Never choose a local store on refusal. Retain allowed cross-backend
references and reads under their current rules. An edge pointing at another backend does not
give its writer permission to mutate that backend.

A Postgres tenant occupies one schema under its role grants. A namespace remains inside that
boundary. The scoped handle resolves IDs within the caller's admitted read set under
[ADR-007](ADR-007-namespace.md) Rev 9, preserving narrower modes. An ID outside that set is
indistinguishable from an absent ID. Literal filter operands require no lookup. Keep the message
read-view qualification, list, search, count and endpoint checks intact. Record outcomes on both
engines, including the existing cross-namespace cases.

### D2. Prepare data, then execute an ordered plan

Use a closed set of typed operations defined by the `khive-store` writer contract. A prepared unit
is inert data. It cannot carry SQL text, an engine enum, an executable callback, a connection, an
authority mint or instructions for external I/O. Keep the caller's operation order and the mapping
of each internal statement and guard back to its source operation.

| Part      | Required information                                                                                                    |
| --------- | ----------------------------------------------------------------------------------------------------------------------- |
| Unit      | Admitted binding identity, operation limit, ordered operations, existing request and receipt identities when applicable |
| Operation | Stable operation kind, input index, typed operands and semantic outcome mapping                                         |
| Predicate | Expected existence or absence, preimage, version, ownership, liveness or relationship constraint at execution time      |
| Effect    | Registered operation name, typed bind slots and the specific affected-row or result-row guard                           |
| Evidence  | Conditional event and receipt obligations, allowed response data and typed descriptors for deferred effects             |

Apply schema, count and unsupported-operation checks before asynchronous work. Preserve the
current 2,000-operation default for canonical changesets and the explicit caller maximum of
ADR-099 Amendment 9. Keep existing lower limits on individual verbs, payloads, keys and fences.
Bound expansion, bind count and returned rows for each operation from its validated input and
declared limits. Reject arithmetic overflow and unverifiable bounds before admitting the unit.
An expanded action cannot evade the unit limit or create an unbounded result in memory.

Prepare any identifiers, immutable values, embedding work, policy decisions and allowed
external inputs outside the transaction. Never use a prepare-time list of matching rows
as a replacement for a set predicate whose truth can change. Run the predicate against
transaction state when that operation is reached. Retain the exact preimage or version
the caller relied upon and recheck it under the writer. Earlier operations in the same
unit are visible to later operations. A zero-row cascade that promises no minimum is
different from a single-row mutation that requires one affected row.

The initial contract needs only the existing record, version, scope, request, refusal, guard and
receipt types. Reuse their owners. Add a shared type to ABI only with an admission register entry
under ADR-229 D2.

### D3. Keep one statement registry

A pack owns the meaning of its tables, logical migration sequence, statement names within
its vocabulary and typed inputs and outputs. The statement registry in `khive-db` owns
executable definitions. Its entry records the operation, schema prerequisites, parameter
order, types and nullability, result columns and order, cardinality and any native conflict
or ordering behavior. An entry supplies a single source verified on both engines or two
adjacent native forms. Both must implement the same logical contract. Refuse a missing or
duplicate name, incomplete pair, unsupported version or shape mismatch before use.

This revises the placement of executable pack statements and dialect selection in ADR-228
Amendment 1, _Pack tables (R10)_ and _Statement text_, for each connected path. A pack declares
data and refers to its operation by name. It cannot select a native form. Preserve pack
ownership of schema evolution, deployed migration bytes, ledger identities and checksums.
Verify existing installations, fresh installation and a repeated upgrade on each engine.
A read-only open performs no migration, claim or DDL.

Resolve executable forms only through the selected writer. Bind values as parameters.
Render approved schema tokens and identifiers under the existing lexical rules, including
the treatment of literals, comments and quoted bodies. Fully qualify Postgres tables.
Never rely on a session search path, a previous checkout or a statement prepared on another
connection. Keep dialect-specific locking, conflict handling and physical maintenance below
the registry boundary. A top-level maintenance command or migration script cannot enter a
user write plan. Use closed transaction and savepoint operations in the SQL access contract, with
internally assigned savepoint identities.

Extend `scripts/lint-sql.sh` to require completeness and parameter and result parity. Check
the rendered statements on the installed schema of each engine, with positive and negative
fixtures for type, order, nullability, cardinality, affected count, conflict and namespace
behavior. Structural checks alone cannot establish semantic equivalence. Keep the independent
checks for engine references, SQL construction and unregistered statements from ADR-229.

### D4. One transaction, one settlement

Retain `SqlAccess::atomic_unit` as the owner of the physical transaction and the existing
runner as the owner of ordering and caller-facing outcomes. Verify binding identity for all
participants. On Postgres check and lock the current writer claim in the write transaction
under ADR-228. Losing authority before admission refuses the unit. Run every statement,
predicate, guard and required transactional event on the same checkout. A separate reader
or checkout cannot prove a guard.

1. Enter one transaction and establish each operation's savepoint in input order.
2. Select the registered operation under the admitted writer. Evaluate its predicates and
   apply its effects in order. Check every guard against exactly its own statement. A read
   assertion checks result cardinality. A mutation checks affected rows. A batch total,
   the last successful write or a previous row count is insufficient.
3. Apply evidence that belongs to the operation under its declared condition. A no-op
   assertion does not manufacture a version, event, note or equal-value update. In
   particular, preserve the same-status GTD assertion of ADR-099.
4. Release the savepoint only after that operation's obligations hold. A failing operation
   rolls back the whole unit, including earlier released savepoints. Commit once after the
   last guard passes. Return success and run deferred effects only after confirmed commit.

SQLite retains its first-poll rule on every writer path. The Postgres driver may await only
its own statements on the transaction's connection under the admitted deadline. No embedding,
filesystem, process, channel, unrelated network request, timer or unbounded computation runs
under the writer. Keep [ADR-091](ADR-091-wal-snapshot-lifetime.md)'s transaction review table
current with each connection.

| Outcome                                         | Required treatment                                                                                       |
| ----------------------------------------------- | -------------------------------------------------------------------------------------------------------- |
| Refused before execution                        | Preserve the typed refusal. No mutation, success evidence or deferred effect.                            |
| Confirmed rollback                              | Preserve failure class, source operation and existing rollback semantics. No surviving partial unit.     |
| Settlement unknown                              | Preserve the uncertain-outcome class. Do not claim rollback, repeat the write or emit a success receipt. |
| Confirmed commit                                | Preserve response, receipt and the identity of every committed record.                                   |
| Confirmed commit followed by a deferred failure | Report degradation under the existing contract. Do not ask the caller to repeat a committed write.       |

Retain existing redaction, attribution and diagnostic obligations on all outcomes. Keep
transactional events distinct from separately specified best-effort telemetry.
Preserve the existing result envelope, ordered per-operation outcomes and nonzero CLI exit
on rollback. A detached follow-up cannot satisfy a required transactional event.

### D5. First connection, KG writes

Connect `create`, `update`, `delete`, `apply_changeset` and the event for `link` on both
engines. Keep the documented admissible operations and all existing unsupported-shape refusals.
A new backend may advertise one of these verbs only after the complete path is usable.

**First connection for #7830.** Connect only the served Postgres `link` mutation first.
The admitted write unit exposes the observed guarded edge upsert with the existing
`EdgeUpsertRequest` and `GuardedEdgeUpsertOutcome`. In Postgres, use
`observed_edge_upsert_in_tx` with the endpoint guard enabled on the writer's own transaction.
A refusal produces no event. A write supplies its actual disposition, surviving edge and
preimage to the existing link event builder. Append that attributed event before commit on
the same checked-out connection. Keep the actor, record namespace and endpoint kinds.
An unconditional upsert, second checkout, nested transaction or later repair is insufficient.

Test creation, replacement, resurrection and endpoint refusal. On an injected append failure
and on a confirmed commit rejection, check the absence of new rows and the preservation of
any prior edge from a fresh connection. On a lost reply after sending COMMIT without proof of
failure, return `StorageError::WriteOutcomeUnknown` with a redacted cause. Successful cleanup
does not establish the outcome. Prove both possible durable states without automatic replay.
Keep these tests on the server and through a transaction-mode pooler. The remaining separate
appends are the ordered connection checklist for later verbs, each with its own fault test.

- Replace the concrete builder imports in `khive-runtime/src/atomic_prepare.rs` and the
  executable statements in the connected paths of `atomic_plan.rs`. Remove dynamic savepoint
  SQL from the runner. Direct and canonical callers share the same named operations.
- Replace `khive-runtime/sql/canonical_identity_exists.sql` with a registered check using
  the selected schema. Keep exact identity checks across the existing record classes.
  Exercise an ordinary create separately from the canonical identity guard.
- Replace the SQLite-specific builders in `khive-db/src/stores/graph/edge_statements.rs`
  used by the connected path. Distinguish an insert guarded by endpoint existence from a
  compatibility upsert. A competing natural-key insert cannot be silently converted to an
  update in the guarded case. Preserve ID conflict, natural-key conflict, canonical endpoint
  order, resurrection, metadata and target-backend semantics on each engine.
- For #7830 on Postgres, `link_on_bound_stores` in `khive-runtime/src/operations/link_ops.rs`
  currently writes an edge and then appends its event separately. Commit the guarded edge and
  its required event in one transaction. Inject an event append failure and a commit failure.
  Read back on a fresh connection and prove neither row survived a rollback. Check that a
  refused update preserved the prior edge. Preserve the identity and non-retryable handling of
  any result that is already durable.
- List every other bound write with a separate event append. Give each the same guarantee or
  record why the stores cannot commit together. Preserve existing behavior for SQLite bindings
  whose graph and event stores may be separate files. Make no cross-file atomicity claim.
- Retire the superseded implementations, selection logic and their exceptions as each path
  connects. Trace all callers before removal. Report gross lines retired, net lines and
  bytes, and retained compatibility code. Preserve neighboring packs that use the same
  writer and retain existing feature combinations.

### D6. Evidence for a connection

Run the same input and normalized outcome fixtures on SQLite, Postgres directly and Postgres
through a transaction-mode pooler. Use a non-default schema, a separate tenant with matching
record IDs, a read-only binding, a writable binding and a denied local fallback. Assert the
observable graph, versions, evidence, refusal type, operation index, receipt and deferred
effects. Compare generated values by their documented invariants. A skipped backend is missing
evidence.

| Case                  | Required control                                                                                                                                   |
| --------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------- |
| Binding and claim     | Missing identity, mixed stores, lost claim and read-only writes fail before mutation. No local pool checkout.                                      |
| Scope                 | Existing by-ID and cross-namespace link outcomes match across engines. Another tenant's row is unreachable.                                        |
| Registry              | A missing form, swapped bind, bad column order, bare tenant table and misplaced dialect branch each fail their own check.                          |
| Write                 | Exercise ordinary and canonical creates, versioned update and delete, empty and multi-operation cases under the existing contract.                 |
| Conflict              | A stale preimage, changed owner or invalidated endpoint fails at its own step. Test both conflict keys and resurrection.                           |
| Sequential visibility | An earlier mutation changes a later predicate. A failed late guard rolls back an earlier released savepoint.                                       |
| Evidence and retry    | A failed required event leaves no edge. A lost commit response cannot trigger a blind retry. A post-commit failure preserves the committed result. |
| No-op and limits      | Exact snapshot assertion, no unintended mutation or audit, configured maximum accepted and one over refused.                                       |
| Regression            | Compare catalog, client results, migration history, reopen, both transfer directions and the existing `khive-storage` trait suites.                |

## Consequences

The registry adds an up-front parity obligation and removes a pack's ability to fix one
engine in isolation. A shared rendering rule covers only operations with equivalent
semantics. A native pair can use different physical statements. Each guard checks the declared effect
at the same point in the operation on both engines.
The binding, transaction and receipt protocols remain shared. Rollout is incremental.
A connection waits for its evidence and removal of the old implementation.
