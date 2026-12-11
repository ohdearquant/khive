# khive-db

SQLite storage backend for the khive knowledge graph runtime: entity, note, event,
edge, attachment, and content-addressed blob storage; FTS5 text search; and
optional `sqlite-vec` vector storage over a WAL-mode connection pool.

## Features

- **WAL-mode connection pool** — one writer, N concurrent readers (`ConnectionPool`)
- **Capability-trait factories** — `StorageBackend` hands out `Arc<dyn EntityStore>`,
  `GraphStore`, `NoteStore`, `EventStore`, `VectorStore`, `SparseStore`, `TextSearch`,
  `BlobStore`, `AttachmentStore`, and `SqlAccess` from `khive-storage`
- **Forward-only versioned migrations** — `run_migrations` applies `MIGRATIONS` in
  order, tracked in `_schema_migrations`
- **Legacy pack-scoped schema plans** — `ServiceSchemaPlan` / `apply_schema_plan` for
  pack-auxiliary tables tracked in `_schema_versions`
- **FTS5 trigram search** (CJK-safe) via `text()` / `text_with_tokenizer()`
- **`sqlite-vec` vector storage** (feature `vectors`) — per-model `vec0` virtual
  tables with a namespace-scoped embedding-model registry
- **Periodic WAL checkpoint task** (`checkpoint` module)

## Usage

```rust
use khive_db::StorageBackend;

// File-backed (WAL mode, 1 writer + N readers) or StorageBackend::memory() for tests.
let backend = StorageBackend::sqlite("/path/to/khive.db")?;

// Core migrations through the pool's own write admission. The raw
// `run_migrations(conn)` takes the volume lease itself, so it is not called on a
// connection borrowed from a pool writer that is still held.
backend.pool().run_migrations()?;

let entities = backend.entities()?; // Arc<dyn khive_storage::EntityStore>
let attachments = backend.attachments()?; // Arc<dyn khive_storage::AttachmentStore>
let graph = backend.graph()?; // Arc<dyn khive_storage::GraphStore>
let text = backend.text("entities_fts")?; // Arc<dyn khive_storage::TextSearch>
let sql = backend.sql(); // Arc<dyn khive_storage::SqlAccess>, for pack-owned tables
```

Most legacy capability accessors (`entities`, `graph`, `notes`, `events`,
`vectors`, `sparse`,
`text`) apply their own DDL idempotently on first call. `attachments()` is the
exception: it never installs schema on demand because the coordinated V21
cutover owns table creation, GC fences, and legacy-column removal as one
boot-gated operation. Callers never need a separate "create schema" step per
store. Namespace-scoped variants
(`entities_for_namespace`, `graph_for_namespace`, …) validate that the namespace is
non-empty; the store itself remains namespace-agnostic — callers pass namespace on
each query.

For note acquisition on an async task, use `backend.notes_async().await` or
`backend.notes_for_namespace_async(namespace).await`. Both return a ready store after the
notes schema and sequence repair finish on a blocking thread. The backend's `NoteStore`
capability methods use this path too. Existing `notes()` and `notes_for_namespace()` remain
eager synchronous accessors, including for callers using them as schema barriers before
direct SQL; they can block and should not be used for cold acquisition on an async worker.

Lazy notes initialization shares one attempt plus one retry for nonretryable failures across
handles and namespaces. An attempted failure retains its original error. Request cancellation,
writer-pool checkout timeout, volume-lock contention, and SQLite busy/locked refusals do not
consume this budget or replace the last nonretryable failure. After both counted attempts fail,
later acquisition refuses without another writer checkout and reports the last failure; reopen
the backend before retrying. This bound does not replace the serving schema barrier. Cancellation
before admission performs no schema work. Once admitted, the unit finishes and retains its result
even if its caller stops waiting. A successful sequence repair is still counted once per backend.

## Bounded database copies

`SqlAccess::copy_database(destination, deadline)` implements ADR-100's accepted
storage copy with parameter-bound `VACUUM INTO`. The destination must be absolute,
with an existing parent and no destination or destination sidecars. Source and
source-sidecar names are refused after resolving the parent. The operation keeps
an exclusively created output handle, checks its identity before and after the
statement, and requires a nonempty held file before reporting its path and size.
On Unix it also syncs the parent directory. In-memory databases and governed code
maps refuse this operation.

A copy uses its own read-only source connection with `SQLITE_OPEN_NOFOLLOW` and
verified synchronous/query-only settings. It consumes no pooled reader,
reader-admission slot, or writer task. Its infrastructure open is counted and a
fixed `database-copy` span attributes the held snapshot to the pool's source
identity. Only one copy per physical source runs in a process. An interrupt
watcher and SQLite progress callback enforce the required deadline; the span and
connection are released on completion, refusal, timeout, or unwind.

Concurrent writers can commit, but the copy can delay WAL checkpoint progress
while its read snapshot is held. The holder registry is process-local; an
out-of-process backup scheduler must separately report its activity. Copying does
not directly open or copy source sidecars. Destination checks are separate from
SQLite's open: directory-entry substitution remains outside the caller-owned
directory boundary documented in ADR-100. Failure removes the destination only
while it still names the owned file. Journal cleanup begins only once the SQLite
statement is attempted; a sidecar appearing before that point is left alone. If
initial output identity capture fails, one retry may establish ownership for
cleanup only. If identity remains unavailable, the error names the retained
output instead of unlinking by path alone. Cleanup errors name their paths.
A killed process can leave incomplete files, and only an
`Ok` result marks a copy complete. Cancellation of the awaiting task does not
stop its blocking worker before the required deadline.

This is the storage primitive. Scheduling, backup-registry configuration-time
map exclusion, and cross-process backup health remain host responsibilities.

## Guarded note property patches

`NoteStore::try_patch_note_properties` updates one live note only while its ID,
namespace, kind and property preconditions still match. The supplied namespace is
an explicit match predicate, not an authorization boundary. The operation merges
up to 32 top-level property writes into the stored object and accepts up to 32
preconditions. It preserves JSON types, unrelated properties and row identity.
Missing properties remain distinct from explicit JSON null in absent-or-equal
conditions. A non-object properties document does not match; SQL-NULL properties
start from an empty object.

The same statement installs or extends an optional expiry and takes the maximum
of the existing and supplied update timestamps. Writing `next_attempt_at` also
maintains its derived retry-deadline columns. A false result means no row matched;
storage failures remain errors. Backends without the operation return
`Unsupported` instead of replacing a fetched note.

The SQLite implementation executes through the existing `SqlBridge` writer over
the same pool, retaining queued admission, standalone file fallback and settlement
behavior. Runtime's public note accessor enforces its property protections on this
operation. Comm's duplicate-quarantine repair reaches it through a capability-gated
runtime method that constructs only the channel-slug and original-reference patch.

## Filtered note reads and guarded attachment cleanup

`NoteFilter::created_before(micros)` and `expires_before(micros)` add inclusive
upper bounds (`<=`) measured in microseconds since the Unix epoch. An expiry
bound excludes notes whose `expires_at` is absent. Bounds compose with the
existing namespace, property and minimum-creation selectors and apply to filtered
pages, counts and cursors. Defaults remain live-only and unbounded.

`NoteFilter::include_deleted()` includes tombstones in those reads. It does not
relax the live-row precondition of either scalar or atomic property patches.
Tombstone reads do not pin indexes whose predicates require live notes.
Both filtered patch APIs also validate each JSON filter path before writer
admission; malformed paths refuse without changing any target.

`NoteFilter::expiry_fallback` accepts a `NoteExpiryFallback` with inclusive
`expires_at_or_before` and `created_at_or_before` bounds. It matches an expiry at
or before the first bound, or an absent expiry with creation at or before the
second. A future expiry never falls back to old creation time. Other bounds
remain additional AND constraints.

For a bounded cleanup page, `time_order` accepts `NoteTimeOrder::ExpiresAt` or
`ExpiresAtOrCreatedAt`: ascending expiry or `COALESCE(expires_at, created_at)`,
then ascending ID. Counted, count-free and bounded pages apply this order before
LIMIT. Counts ignore ordering; keyed/sequence reads and filtered mutations
reject it. It cannot be combined with property/instant/unordered ordering or
cursor fields. Existing ordering remains unchanged when it is absent.

Two generic property operators preserve legacy JSON selectors:
`MissingNullOrSpaceEmptyText` matches missing/null values or text empty after
SQLite's ASCII-space-only trim; tabs and Unicode whitespace do not match.
`TrueOrTextTrue` matches JSON boolean true or exact text `"true"`, excluding
numeric 1. Their `PropertyFilter.value` is unused. These predicates run in SQL
before ordering and LIMIT, so rejected rows cannot starve a bounded page.

`AttachmentStore::delete_attachment_if(id, role, substrate, &content_ref)` removes
one attachment only while all four values match in the same conditional write.
It returns `false` for a missing or changed attachment, leaves other roles and
owners untouched, and does not delete blob content. SQLite uses its existing
writer admission and queue routes; backends without this primitive return
`Unsupported` instead of using a read followed by an unguarded delete.

These are storage foundations for comm cleanup; comm consumers still use their
existing queries and cleanup policy.

## Bounded writer telemetry capture

Ordinary writer telemetry is unchanged. An opt-in measurement may set both
`KHIVE_WRITER_CAPTURE_REQUEST_ID_MIN` and
`KHIVE_WRITER_CAPTURE_REQUEST_ID_MAX_EXCLUSIVE` before process startup to decimal
u64 bounds with `min < max`. This half-open range selects `writer_attempt` and
`queue_saturation` rows by their captured request ID. Other IDs and uncorrelated
rows are suppressed before routing, sequence allocation, or enqueue. The range is
read once per process; it does not enable per-attempt logging by itself.

Each sink startup advertises numeric `capture_request_id_min` and
`capture_request_id_max_exclusive`. A scoped measurement must verify both fields
against its planned IDs in every segment. Missing, malformed, or incomplete
environment bounds retain ordinary capture and omit these fields, so they cannot
prove scoped completeness. Selected rows still consume the existing bounded
queue and byte allowance, and any loss retains the ordinary sequence gaps and
drop counters. Other diagnostic kinds, retention, and sync behavior are unchanged.

## Migrations

Two migration systems coexist, both defined in `migrations.rs`:

- **Versioned** (`MIGRATIONS: &[VersionedMigration]`, applied by `run_migrations`) —
  the forward-only pipeline for core substrate tables (entities, notes, edges,
  events). `V1` is the consolidated fresh-start baseline loaded from
  `sql/schema.sql`; later versions are incremental `.sql` files applied in order and
  tracked in `_schema_migrations`. A database whose recorded version is ahead of the
  latest known migration fails loudly rather than silently skipping the baseline.
- **Legacy per-service** (`ServiceSchemaPlan` / `apply_schema_plan`) — used by packs
  that declare their own auxiliary DDL, tracked per-service in `_schema_versions`.

Schema DDL is authored in `crates/khive-db/sql/*.sql` and pulled in via
`include_str!` — never hand-written as inline Rust string literals. Adding a
migration means a new `.sql` file plus a new `VersionedMigration` entry; `V1` itself
is never edited on an existing database.

V21 is a coordinated Phase-4b exception to ordinary eager application. A
zero-reference database may complete it atomically inside `run_migrations`; a
legacy V20 database stops at V20 and requires the async MCP/kkernel host
coordinator to hold the blob-GC owner, stage attachments, authenticate pack-owned
roles, and finalize. The V21 ledger row is written only in that final transaction.

Phase 4b may run only after the separately shipped Phase-4a transactional-GC
epoch gate has converged across every process sharing the database/blob root and
all pre-Phase-4a processes have been drained. Phase 4a leaves V20 untouched and
refuses transactional GC on V20 or any incomplete/malformed V21 state in both
dry-run and destructive modes; it does not create or backfill attachments.
Before cutover, also quiesce every Phase-4a application reader/writer or prove
it cannot access the database. Only a GC-only worker has narrow completed-V21
compatibility; start Phase-4b serving after exact-current topology validation.

## Admin inspection

Use `inspect_database` only from an external admin process with no SQLite connection
to the target database or its sidecars, including through an alias. This caller
precondition is not detected at runtime. Header and sidecar probes open and close
ordinary file handles; on POSIX, a close can release the calling process's SQLite
locks on the same inode. A daemon must not inspect its own open store through this
API. A writer in a separate process can remain open during inspection.

`inspect_database(path, include_integrity)` reads an existing database without
migrations or checkpoints. A live WAL database with an existing readable,
metadata-writable shared-memory index uses ordinary SQLite read-only access.
The database and WAL are not written; SQLite can update shared-memory reader
slots. The existing `inspect_schema_version`, `inspect_schema_is_current`,
`inspect_page_accounting` and `inspect_integrity` APIs retain their frozen-snapshot
opening rules.

The returned `AdminInspection` keeps the readable schema version, canonical
schema-validation error, page-accounting result and optional integrity result
separate. An integrity refusal does not discard the schema version.
`AdminInspectionError::RecoveryRequired` distinguishes missing or unusable SHM
beside a nonempty WAL; `Unavailable` retains other file or SQLite failures.
Callers can report each backend independently without matching error text or
turning an unreadable version into zero. Recovery means providing a complete
frozen snapshot or recovering a writable copy, never deleting a live sidecar.

The access mode describes the opening policy, not proof that a writer exists.
Sidecar metadata is observed before open and can race concurrent filesystem
changes. `WalReader` uses ordinary locking; the snapshot branch retains its
existing frozen-file requirement where it uses immutable mode. The inspector
does not promise unchanged live SHM bytes or an atomic snapshot across its
diagnostic reads.
This library API does not itself change the `kkernel db check` command.

## Vector storage

`vectors_for_namespace(model_key, embedding_model, dimensions, namespace)` creates a
`vec_<model_key>` virtual table (via `sqlite-vec`, feature `vectors`) sized to
`dimensions`, with cosine distance. `model_key` must be ASCII
alphanumeric/underscore. Tables predating the `field`/`embedding_model` columns
(pre-v0.2.8) are rejected with an explicit error rather than silently dropped —
vector data is a cache, so callers re-embed after recreating the table.

`VectorStore::provenance_batch(ids)` reads unique subjects in the handle's existing
model-table and namespace scope. It acquires one reader, probes for the provenance
sidecar once, and reuses the same indexed point statement and digest validation as
`provenance(id)`. Missing vectors are omitted; present vectors can retain unknown
fingerprints. An empty batch needs no reader. Read and decode errors fail the
batch without returning a partial map. The batch shares reader admission but does
not promise a new cross-record snapshot.

The backend advertises `supports_entity_filter` separately from generic
`supports_filter`, which remains false. An Entity search can restrict canonical
entity kinds and exact non-null entity types through either metadata-filter
carrier; the carriers combine conjunctively. Namespace-only and Entity-only
filters also require a live entity in the same backend. An unfiltered search
retains its existing population, including orphan vectors.

Backend-created vector handles bind to that backend's authoritative entity
source without initializing another store's schema. Serving schema preparation
or the ordinary entity accessor establishes that schema. A direct standalone
`SqliteVecStore` has no authority binding and refuses activated entity filters;
a bound backend with an absent entity schema returns the actual read error. No
entity table is created by acquiring or searching an unfiltered vector handle.

Filtered eligibility, native KNN, tie retries and scalar fallback share one read
snapshot. A single JSON ID restriction intersects live entities with IDs present
in the selected physical vector table, without one SQL placeholder per ID. Each
returned query independently applies its vector namespace, model, substrate and
field predicates. Batch searches retain one shared reader and transaction, even
when all slots contain preparation errors. The `entity_filter` trace target
reports population sizes, dimensions, attempts, fallback reason and elapsed
eligibility/search/total time; these measurements impose no latency threshold.

## Where this sits

`khive-db` implements the `khive-storage` capability traits
([ADR-005](https://github.com/ohdearquant/khive/blob/main/docs/adr/ADR-005-storage-capability-traits.md))
against SQLite, sitting directly above `khive-storage`/`khive-score`/`khive-types` and
below `khive-query` and `khive-runtime` in the storage dependency chain:

```text
types -> score -> storage -> db -> query -> runtime -> pack-* -> mcp
```

`khive-runtime`'s `KhiveRuntime` wraps `StorageBackend` and layers namespace
authorization and pack dispatch on top. Schema evolution follows
[ADR-015](https://github.com/ohdearquant/khive/blob/main/docs/adr/ADR-015-schema-migrations.md).

## License

Apache-2.0.

## Deferred entity-index recovery storage

`pending_index::due_page` reads a bounded page in one already authorized domain
store. It uses the V71 `(first_pending_at, entity_id)` index, then applies the
unfinished-target retry predicate on generation- and size-guarded point reads.
The recorded namespace does not filter the page. Callers resolve the live entity
by id and authorize its current namespace before preparation or publication.

The caller supplies positive row and byte budgets and a request read deadline.
`examined` counts metadata candidates, including deferred rows. `bytes` counts
stored text bytes and two eight-byte integer fields admitted to due evaluation,
including ineligible rows. SQLite's `octet_length` measures the database encoding;
normal UTF-8 stores therefore count UTF-8 bytes. Fixed metadata and Rust decoded
object overhead are separate from that payload budget. An oversized body is not
loaded or decoded: the page reports its identity, generation and required bytes
and continues. Its durable obligation remains intact. Callers must carry `next`
across bounded passes even when no due records were returned. Reaching the end
finishes one sweep and does not prove that the backlog is empty.

`read_live`, `read_observed`, `refresh` and `retire_inactive` provide the existing publisher's
recovery prerequisites. `read_observed` checks generation and the supplied body budget before hydration,
including retry metadata that grew after the page read. Oversized work remains
explicit. The latter two helpers run inside the caller's atomic writer
unit and recheck the observed generation and authorized live metadata. Refresh
preserves the target set and latest retry history while resetting completion for
a changed revision. Retirement only removes that generation after missing or
inactive source state is rechecked. These helpers do not authorize, start a
worker, embed, publish indexes, or change the entity. The existing enqueue and
publication APIs retain their behavior.
