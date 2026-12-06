# Operations — Design Notes

`operations.rs` composes storage capabilities into the runtime's user-facing verbs (create, get,
list, search, link, traverse, query, recall, etc.). This document collects design rationale that
doesn't belong as inline comments: the module boundaries and fault-injection testing infrastructure.
The in-source comments carry only short pointers here.

## Module layout

`operations.rs` retains shared types, endpoint matching and base rules, note creation and search,
and note restoration. Its other concerns live in private children:

| Module under `operations/` | Responsibility                                                                   |
| -------------------------- | -------------------------------------------------------------------------------- |
| `read_helpers.rs`          | Search result types, UUID prefix helpers, previews and embedding-task collection |
| `record_ops.rs`            | Record reads, counts, event listing and note-plan preparation                    |
| `identity_reads.rs`        | UUID prefix and substrate resolution                                             |
| `graph_rules.rs`           | Endpoint validation, relation rules and edge metadata                            |
| `link_ops.rs`              | Single and batch links and edge construction                                     |
| `traversal.rs`             | Neighbors, traversal and graph-result enrichment                                 |
| `delete_restore.rs`        | Atomic hard deletion, entity/edge restoration and record deletion                |
| `edge_query.rs`            | Graph queries and edge reads, updates and deletion                               |

Entity create and claim live in `operations/entity_create.rs`; bulk entity preparation lives in
`operations/entity_bulk.rs`. `operations/entity_indexes.rs` prepares required indexes and
attachments before admitted candidates enter the writer. Public method and type paths remain
unchanged through inherent implementations and parent reexports. Fault-injection state,
scoped guards and arming helpers live in `src/operations/fault_injection.rs`; the parent re-exports
the existing public and crate-visible APIs and imports only the private state its operations use.
The child exposes those internal items to its parent with `pub(super)` access.

Unit tests remain in `src/operations_tests.rs` under the same `operations::tests` module and retain
access to the parent helpers. Manifest route tests live separately in
`secret_gate_finalizer/entity_route_tests.rs` and enter the real runtime methods.

## Entity candidate finalization

`secret_gate_finalizer/entity_admission.rs` captures one immutable manifest snapshot and checks
the final candidate. Production snapshots are empty. Only namespace-scoped `cfg(test)` fixtures
can supply a match; there is no caller, configuration or environment switch for admission.
Ordinary updates preserve the legacy patch-only scan under an empty snapshot. A non-empty
snapshot scans the complete merged candidate; caller-supplied and carried reserved stamps
remain refused, including unchanged echoes.

For a match, `entity_transaction.rs` owns the stamped row, conditional insert or revision guard,
required effects and exemption audit inside the caller's outer atomic unit. Embeddings are
prepared before acquiring its writer. `Exempted` is observed only after commit acknowledgement.
Confirmed rollback allows a separate best-effort failure audit; an uncertain acknowledgement
retains the storage error. Failure-audit errors emit a redacted diagnostic through an independent
log sink. Cloned plans have independent failure state.

Direct source and finding ingest retain a captured `EntityCandidateContext` through early
preflight, final preparation and retries. The public facade returns either an untouched legacy
candidate, a committed admitted candidate, or conditional-write contention. It accepts no SQL,
manifest installation, caller stamp or audit-verb override. Source ingest keeps its bounded CAS
rebase; finding ingest keeps its legacy upsert for clean candidates and uses insert-if-absent
for admitted candidates. Notes, atomic prepare and administrative curation remain reservation-only.

## Memory creation references

`create_note` and its embedding, decay, report and visibility variants validate a
non-null memory `properties.supersedes` through the same target guard as note
updates. The target must be a complete UUID naming a live memory in the carrier's
namespace, shared `local`, or a namespace the caller owns. An unreadable target
and an absent target have the same refusal. Other note kinds retain ordinary
property handling.

The direct creation path checks the target inside the row-and-sequence writer
transaction. Its existing policy checks and later indexing, annotation and
compensation behavior remain intact. Options-based creation, atomic note sets and
prepared AddNote plans use the same guard inside their existing transaction.
Keyed creation checks the current holder before creation-only target validation.
A refusal rolls back the entire unit, including any earlier note in that unit.

The legacy conditional `try_create_note` primitive retains its existing database
insert-or-ignore, external-ID deduplication and attachment transaction. It is a
separate entry and does not acquire this creation guard.

## Memory merge references

A memory merge validates a newly written non-null `properties.supersedes` after
property selection and any guarded replacement. The same live-memory and namespace
rules apply as in update. Validation uses the state the merge would leave behind,
so a new reference to the merged-away note refuses. A newly copied reference to
the survivor itself also refuses. A reference already on the survivor and retained
unchanged keeps its exact value, including a legacy prefix or a reference to the
merged-away note.

The refusal names the existing carrier UUID and `properties.supersedes`, with no
stored value or expanded target. Correct or clear the carrier with `update`, then
retry the same merge. Explicit guarded replacements use update criteria and name
the survivor on refusal. Their provenance remains explicit even when the supplied
value equals the loser's stored value.

Dry-run and applying merge use the same admission check before any row, revision,
edge, index or event write. Existing incident-edge behavior and census output are
unchanged.

## Fault-injection arm migration

Namespace-targeted fault injection uses scoped guards. The former `arm_fts_fail`,
`arm_fts_fail_many`, `arm_fts_fail_many_partial`, and `arm_vector_fail` names were removed in
favor of their `_scoped` variants so stale statement-form calls fail to compile. Statement-form
arming cannot be preserved because dropping the returned guard at the semicolon disarms an
unconsumed injection.

## Concurrency and correctness notes

### Legacy create/delete and conditional-ingest post-commit results

The report-returning runtime create/delete methods return the committed record or
delete result together with every failed post-commit stage. Older methods keep
their original Rust return types. If a post-commit stage fails, those methods
return a structured `RuntimeError::Khive` with `reason=post_commit_degraded`,
`committed=true`, `retryable=false`, the operation and committed `record_id`,
and a JSON array in `post_commit_degradations` (each entry has `stage` and
`error`). Its projected `domain_disposition` is `committed`. The caller must
reconcile that ID and failed stage rather than repeat the create/delete. The
report-returning methods remain the preferred API when a caller can handle the
committed value and diagnostics in one successful result.

Conditional note ingestion uses the same existing typed error after a newly inserted
note encounters FTS acquisition/upsert, embedding, vector-store acquisition or vector
insertion failures. `operation=try_create_note` identifies all three conditional-note
entry points. Healthy models continue, and a duplicate returns `None` without indexing.
The trusted `comm.ingest` handler preserves its committed acknowledgement and one inbox
wake while adding `post_commit_degradations`; precommit and unrelated errors still
propagate. This additive ingest response is specified in the 2026-10-05
amendment to [ADR-056](../../../docs/adr/ADR-056-channel-transport-layer.md).

### atomic_hard_delete_with_edge_purge

The endpoint row delete and the incident-edge cascade used to run as two independently-committing
storage calls. A concurrent guarded write (`upsert_edge_guarded`/`upsert_edges_guarded`) landing
between them could see the endpoint still live, insert a fresh edge against it, and then survive
the cascade that already ran — a durably dangling edge with no second purge. Routing both
statements through one `run_atomic_unit` call closes the window: since every write (this one and
the guarded insert) funnels through the same single-writer queue, a concurrent guarded write
either fully commits before this unit starts (and its edge is then swept by the purge below, in
the same transaction as the row delete) or fully commits after this unit has already committed
(and its own endpoint-existence check then sees the endpoint gone and refuses the write) — there
is no state in which it can observe the endpoint alive with edges already purged.

### merge_traversal_paths_by_root

`traverse` queries every namespace in the token's visible set independently — including
namespaces that don't own the root at all, which still contribute a root-only entry when
`include_roots` is set — and each per-namespace call already enforces `limit` on its own results.
Concatenating them naively would let a root visible in N namespaces return up to N * limit nodes,
would keep whichever namespace's copy of a shared node happened to arrive first (wrong
depth/`via_edge` when that wasn't the shortest path, non-BFS ordering), and would rebuild a
seen-set from scratch per namespace (quadratic in namespace count). The merge keys by
`(root_id, node_id)`, keeps the node's shallowest depth and the `via_edge` that produced it
(first-namespace-processed wins ties at equal depth — deterministic but not otherwise decidable
which tied edge is "more correct"), reorders BFS-style (ascending depth), and re-applies `limit`
to the merged non-root node count.

### Guarded symmetric-edge updates

`update_edge` calls `GraphStore::update_symmetric_edge_if_unchanged` with the record's stored
namespace, canonical endpoints, patch fields and exact revision/deletion snapshot. The SQLite
implementation in `khive-db/src/stores/graph/symmetric_update.rs` owns the conflict probe and
one guarded mutation inside a single writer transaction. It retains the dedicated
`UpdateSymmetricEdge` route and unbounded-wait `WriterTaskHandle::send` admission; the generic
graph helper has a different bounded-admission policy. Compatibility fallback retains the
pooled writer guard's transaction.

The storage result distinguishes an in-place update, absorption into an unchanged live or
tombstoned survivor, and a stale snapshot. The survivor identifier is returned as stored text
and parsed by the runtime after commit. Refetch and the separate EdgeUpdated audit append also
remain after commit; their failures do not undo the graph mutation. The in-place response keeps
its existing runtime timestamp behavior, while the persisted revision strictly advances.

Backend failures cross the storage capability boundary. On the direct fallback this changes
`RuntimeError::Sqlite` (and a blocking-task join's `Internal`) to `RuntimeError::Storage`, including
its reason and rendered prefix. The SQLite source is retained under the storage envelope;
capacity and unknown writer settlement keep their typed classification. The queue's existing
confirmed-rollback or unknown-settlement wrapper propagates unchanged.

It binds `khive_db::stores::graph::EDGE_SYMMETRIC_CONFLICT_PROBE_SQL` for the probe,
`EDGE_SYMMETRIC_DELETE_NONCANONICAL_GUARDED_SQL` for the absorbed arm, and
`EDGE_SYMMETRIC_UPDATE_INPLACE_SQL` for the in-place arm.

**Only the probe text is still shared with the atomic path.** The atomic `prepare_update_edge`
symmetric branch builds its two write statements from
`edge_symmetric_delete_if_conflict_statement` and
`edge_symmetric_absorb_or_update_inplace_statement`, which carry their own SQL. They are not
textual copies of the constants above: the atomic delete additionally requires a surviving row
at the natural key via an `EXISTS` subquery, and the atomic in-place statement is a single
two-armed `UPDATE` selected by `changes()` rather than a probe followed by a branch. Changing
one path's SQL therefore does **not** change the other's, and an edit to either has to be
mirrored deliberately.

`EDGE_SYMMETRIC_DELETE_NONCANONICAL_SQL` (unguarded) is bound by neither of these. It remains
in use by merge's predicate-based rewrites in `khive-runtime::curation`, which run inside their
own single-writer transaction.

## Fault-injection static state

The `thread_local!`/`static` items in `src/operations/fault_injection.rs` back the test-only fault-injection surface
(`cfg(any(test, feature = "fault-injection"))`), gated out of production/published binaries.
External integration test crates enable it via `khive-runtime = { ..., features =
["fault-injection"] }`.

- `LINK_FAIL_AFTER` (test-only): failure injection for `create_note_inner`.
- `VECTOR_FAIL_AFTER`: count-targetable vector-INSERT fault. When set to `N` (N > 0), the next N
  vector insert calls (entity or note, single- or multi-model) succeed and the (N+1)-th returns an
  injected error, then the counter resets to 0. `thread_local!` gives per-thread isolation
  (`#[tokio::test]` uses a current-thread runtime, so there's no thread migration mid-test),
  letting a test fail one specific model's insert in a multi-model fan-out without depending on
  `VECTOR_FAIL_NS`'s namespace match.
- `FTS_FAIL_NS` / `VECTOR_FAIL_NS` / `ENTITY_COMPENSATION_FAIL_NS` / `FTS_FAIL_MANY_NS` /
  `FTS_FAIL_MANY_PARTIAL_NS`: namespace-keyed one-shot arm sets, not a single `Option<String>`
  slot. `create_note_inner` and `create_entity_inner` share `FTS_FAIL_NS`/`VECTOR_FAIL_NS`, and a
  single-slot design let a concurrently running test's `arm_fts_fail_scoped(other_ns)` overwrite
  this test's armed namespace before its own create call consumed it, so the intended injection
  silently never fired (#1095). Keying by namespace fixes that at the root — arming `ns_B` inserts
  `ns_B` without evicting `ns_A`. These are process-wide (not thread-local) so a caller may arm on
  one OS thread and run the triggering `create_note`/`create_entity` on another (e.g. via
  `tokio::spawn` on a multi-thread runtime); the check-and-remove under the mutex lock keeps
  exactly-once semantics even under concurrent same-namespace creates. `FTS_FAIL_MANY_NS` /
  `FTS_FAIL_MANY_PARTIAL_NS` are separate from `FTS_FAIL_NS` so `create_note_inner` and
  `create_many` tests cannot disarm each other (#1263) — the "partial" variant returns
  `Ok(BatchWriteSummary)` with `failed > 0` so the `summary.failed > 0` rollback branch is
  exercised, distinct from the hard-`Err` variant.
- `ENTITY_COMPENSATION_FAIL_NS`: entity-create compensation failure injection. The matching
  compensation skips only the entity-row delete; FTS/vector cleanup still runs so tests can
  inspect the exact residual state and combined error contract.
- `PREFIX_RESOLVE_FAIL_NS`: storage-failure injection for `resolve_prefix_inner`, keyed by the
  scanned prefix string rather than a namespace — `resolve_prefix_unfiltered` and
  `resolve_prefix_unfiltered_including_deleted` pass `namespaces: None` by contract, so there is
  no namespace to key on. Armed via `arm_prefix_resolve_fail_scoped(prefix)`; the next call
  scanning that exact prefix returns an injected `StorageError::Timeout` instead of running the
  table scan, then disarms. Used to prove callers that resolve an id through a prefix (e.g. the
  `get` verb's fallback chain) distinguish a storage fault from a genuine no-match instead of
  reporting both as not-found.

## Guarded create-only links

`KhiveRuntime::link_if_absent_with_guards(token, spec, guards)` validates the
link's namespace, endpoints, relation and fields through the normal edge builder,
then evaluates caller-owned statement guards and inserts on one writer
transaction. `resurrect=true` is rejected because this API never changes an
existing edge. Registry hook dispatch remains the caller's responsibility, as
with other direct runtime link helpers.

The result is `EdgeInsertIfAbsentOutcome`: `Created(edge)`, `ExistingLive`,
`Tombstoned`, or `GuardFailed(failure)`. Only `Created` emits `LinkCreated`, using
the actual endpoint kinds and the token's event attribution. Other outcomes
leave edge and event state unchanged. Guard failures carry a caller label and
a typed predicate/result-shape reason; SQL driver failures remain errors.
See the [graph composition contract](../../khive-db/docs/api/graph.md#caller-supplied-statement-guards-and-create-only-insertion)
for ordered guard evaluation and exact boolean-result requirements.

`link_many_guarded_observed` evaluates supplied guards even for an empty
batch. Its existing tuple-returning API reports a guard refusal as a storage
conflict containing the label and reason. Existing callers with no statement
guards retain their prior behavior.
