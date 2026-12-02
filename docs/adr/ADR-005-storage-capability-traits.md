# ADR-005: Storage Capability Traits

**Status**: accepted\
**Date**: 2026-05-22\
**Authors**: khive maintainers\
**Amended by**: [ADR-160](ADR-160-shared-pack-infrastructure.md) (accepted 2026-08-16), which adds the required
backend-enforced bounded-and-verified BlobStore read while leaving admission and lifecycle policy
in runtime, binds vector operations to a complete embedding-space identity, and implements
ADR-121's attachment capability, completing the current ten-capability surface.

## Context

khive separates storage contracts from storage implementations. Backend code (SQLite,
sqlite-vec, FTS5) lives in `khive-db`. Every other crate that touches persistence — runtime,
packs, coordinator — depends on traits defined in `khive-storage`, never on `khive-db`
directly.

The trait crate exists for dependency inversion. If the runtime called SQLite directly,
swapping or testing backends would require recompiling the runtime. Traits let the runtime
compile against contracts; the binary wires in concrete backends at startup.

The constraints on `khive-storage`:

1. **Zero backend implementations.** The crate defines what a single backend can do. It does
   not decide which backend to call, when to call it, or what is valid input. Backend-neutral
   request cancellation/deadline propagation is a shared execution contract, not a storage
   backend.
2. **Placement-blind.** Hot/cold/frozen tiers, backend IDs, ATTACH schema aliases, and
   federation topology are runtime/coordinator concerns. Storage traits define capabilities,
   not topology.
3. **Kind-agnostic.** Entity kinds, note kinds, entity_type validation, and edge endpoint
   legality are runtime concerns (ADR-001, ADR-002, ADR-003). Backends persist and filter
   fields; they do not govern vocabulary.
4. **Single-backend scoped.** Each trait instance talks to one backend. Cross-backend
   orchestration lives in the SubstrateCoordinator (ADR-003, ADR-029 (Substrate Coordinator)).

## Decision

### Original eight capability traits

```rust
pub trait SqlAccess: Send + Sync + 'static {
    async fn reader(&self) -> StorageResult<Box<dyn SqlReader>>;
    async fn writer(&self) -> StorageResult<Box<dyn SqlWriter>>;
    async fn begin_tx(&self, options: SqlTxOptions) -> StorageResult<Box<dyn SqlTransaction>>;
}

pub trait NoteStore: Send + Sync + 'static {
    async fn upsert_note(&self, note: Note) -> StorageResult<()>;
    async fn upsert_notes(&self, notes: Vec<Note>) -> StorageResult<BatchWriteSummary>;
    async fn get_note(&self, id: Uuid) -> StorageResult<Option<Note>>;
    async fn delete_note(&self, id: Uuid, mode: DeleteMode) -> StorageResult<bool>;
    async fn update_note_properties(&self, id: Uuid, properties: Option<Value>,
                                    updated_at: i64) -> StorageResult<bool>;
    async fn set_note_property(&self, id: Uuid, key: &str, value: Value,
                               updated_at: i64) -> StorageResult<bool>;
    async fn query_notes(&self, namespace: &str, kind: Option<&str>,
                         filter: Page) -> StorageResult<Vec<Note>>;
    async fn count_notes(&self, namespace: &str, kind: Option<&str>) -> StorageResult<u64>;
}

pub trait EntityStore: Send + Sync + 'static {
    async fn upsert_entity(&self, entity: Entity) -> StorageResult<()>;
    async fn upsert_entities(&self, entities: Vec<Entity>) -> StorageResult<BatchWriteSummary>;
    async fn get_entity(&self, id: Uuid) -> StorageResult<Option<Entity>>;
    async fn delete_entity(&self, id: Uuid, mode: DeleteMode) -> StorageResult<bool>;
    async fn query_entities(&self, namespace: &str, filter: EntityFilter,
                            page: Page) -> StorageResult<Vec<Entity>>;
    async fn count_entities(&self, namespace: &str, filter: EntityFilter) -> StorageResult<u64>;
}

pub trait GraphStore: Send + Sync + 'static {
    async fn upsert_edge(&self, edge: Edge) -> StorageResult<()>;
    async fn upsert_edges(&self, edges: Vec<Edge>) -> StorageResult<BatchWriteSummary>;
    async fn get_edge(&self, id: LinkId) -> StorageResult<Option<Edge>>;
    async fn delete_edge(&self, id: LinkId) -> StorageResult<bool>;
    async fn query_edges(&self, filter: EdgeFilter, page: Page) -> StorageResult<Vec<Edge>>;
    async fn count_edges(&self, filter: EdgeFilter) -> StorageResult<u64>;
    async fn neighbors(&self, query: NeighborQuery) -> StorageResult<Vec<NeighborHit>>;
    /// Batched form of `get_edge`: fetch multiple edges in one round-trip via
    /// `WHERE id IN (...)`. Default impl loops `get_edge`; SQLite backend overrides.
    async fn get_edges(&self, ids: &[LinkId]) -> StorageResult<Vec<Edge>> { ... }
    /// Batched form of `neighbors`: expand multiple source nodes in one round-trip,
    /// returning `(source_id, hit)` pairs. Default impl loops `neighbors`; SQLite overrides.
    async fn batch_neighbors(
        &self,
        sources: &[Uuid],
        query: NeighborQuery,
    ) -> StorageResult<Vec<(Uuid, NeighborHit)>> { ... }
    async fn traverse(&self, request: TraversalRequest) -> StorageResult<Vec<GraphPath>>;
}

pub trait EventStore: Send + Sync + 'static {
    async fn append_event(&self, event: Event) -> StorageResult<()>;
    async fn append_events(&self, events: Vec<Event>) -> StorageResult<BatchWriteSummary>;
    async fn get_event(&self, id: Uuid) -> StorageResult<Option<Event>>;
    async fn query_events(&self, filter: EventFilter, page: Page) -> StorageResult<Vec<Event>>;
    async fn count_events(&self, filter: EventFilter) -> StorageResult<u64>;
}

pub trait VectorStore: Send + Sync + 'static {
    async fn insert(&self, namespace: &str, subject_id: Uuid,
                    field: &str, vectors: Vec<Vec<f32>>) -> StorageResult<()>;
    async fn insert_batch(&self, records: Vec<VectorRecord>) -> StorageResult<BatchWriteSummary>;
    async fn delete(&self, subject_id: Uuid) -> StorageResult<bool>;
    async fn count(&self) -> StorageResult<u64>;
    async fn search(&self, request: VectorSearchRequest) -> StorageResult<Vec<VectorSearchHit>>;
    async fn info(&self) -> StorageResult<VectorStoreInfo>;
    async fn rebuild(&self, scope: IndexRebuildScope) -> StorageResult<VectorStoreInfo>;
}

pub trait SparseStore: Send + Sync + 'static {
    async fn insert(&self, namespace: &str, subject_id: Uuid,
                    field: &str, indices: Vec<u32>, values: Vec<f32>) -> StorageResult<()>;
    async fn insert_batch(&self, records: Vec<SparseRecord>) -> StorageResult<BatchWriteSummary>;
    async fn delete(&self, subject_id: Uuid) -> StorageResult<bool>;
    async fn search(&self, request: SparseSearchRequest) -> StorageResult<Vec<SparseSearchHit>>;
    async fn count(&self) -> StorageResult<u64>;
}

pub trait TextSearch: Send + Sync + 'static {
    async fn upsert_document(&self, document: TextDocument) -> StorageResult<()>;
    async fn upsert_documents(&self, docs: Vec<TextDocument>) -> StorageResult<BatchWriteSummary>;
    async fn delete_document(&self, namespace: &str, subject_id: Uuid) -> StorageResult<bool>;
    async fn get_document(&self, namespace: &str, subject_id: Uuid)
        -> StorageResult<Option<TextDocument>>;
    async fn search(&self, request: TextSearchRequest) -> StorageResult<Vec<TextSearchHit>>;
    async fn count(&self, filter: TextFilter) -> StorageResult<u64>;
    async fn stats(&self) -> StorageResult<TextIndexStats>;
    async fn rebuild(&self, scope: IndexRebuildScope) -> StorageResult<TextIndexStats>;
}
```

`SqlAccess` decomposes into `SqlReader`, `SqlWriter`, and `SqlTransaction` subtypes to
enforce read/write/transactional boundaries at the type level.

### Amendment: BlobStore and AttachmentStore extend the surface to ten

ADR-111 added the ninth capability, `BlobStore`, for content-addressed bytes. ADR-121 and
ADR-160 Phase 4 add the tenth, `AttachmentStore`, for role-keyed `ContentRef` metadata owned by
entity or note records. `AttachmentStore` provides upsert, exact role lookup, stable listing, and
role deletion. `EntityStore::upsert_entity_with_attachments` is the atomic entity-plus-initial-
roles seam and has a conservative `Unsupported` default so existing third-party entity-store
implementations remain valid.

The trait remains placement-blind: it does not know which database is canonical. Runtime/host
boot routes attachments to main/core and prevents a secondary backend from becoming invisible
blob liveness.

`EntityStore` is separate from `NoteStore` because Entity and Note are different substrates
(ADR-004) with different field sets, lifecycle rules, and validation paths.

`EntityStore` is separate from `GraphStore` because graph nodes (entities) and graph links
(edges) have different operation shapes. `EntityStore` persists graph nodes; `GraphStore`
persists graph links and supports traversal. This keeps Edge inside the Entity substrate
without creating an `EdgeStore`. When Link gains namespace and timestamps (ADR-004),
`GraphStore` will need namespace-filtered edge queries — the trait surface will evolve
accordingly.

`SparseStore` is separate from `VectorStore` because sparse vectors (BM25 term weights,
SPLADE activations) have different storage layouts, index structures, and query patterns
from dense vectors. Combining them forces backends to implement both or stub one.

`VectorStore` is inherently multi-capable. A record may carry one vector (the common
dense-embedding case) or many vectors (per-token embeddings, per-section embeddings,
per-modality embeddings, per-time-slice embeddings, any aggregation khive or a pack
chooses to store). The capability is "access to vector representations" — record
cardinality is a record-shape concern, not a capability boundary. The trait signature
reflects this: `insert` accepts `Vec<Vec<f32>>`, where the common case is a
single-element outer vec.

The trait does not enumerate retrieval methods. Different backends (and different
khive subsystems) compute relevance from multi-vector records in different ways —
ColBERT-style late interaction is one option, but salience-weighted aggregation,
decay-weighted token mixing, per-section reranking, learned aggregations, and
hand-rolled khive-native recall methods are all valid. The `VectorSearchRequest`
carries query vectors and opaque backend-specific parameters; aggregation strategy
is the backend's responsibility, not the trait's contract. Backends that support
only single-vector records reject multi-vector inserts with `StorageError::Unsupported`.

`EventStore` is append-only by construction. There is no `update_event` or `delete_event`.

### Atomic note-property mutation

`update_note_properties` remains the explicit whole-document replacement operation. Callers that
own only one field must use `set_note_property`: it sets one literal top-level key and refreshes
`updated_at` as one backend operation. A backend must not implement it as `get_note` followed by
`update_note_properties`, because two writers setting different keys would still lose the earlier
write. SQLite lowers the operation to one `UPDATE ... json_set(...)` statement.

The value retains its JSON type, including explicit JSON `null`; this is set semantics, not JSON
Merge Patch deletion semantics. A SQL-NULL document starts as `{}`. A live row whose stored
properties value is an array, scalar, or JSON `null` is not an object and is left unchanged, with
the method returning `false`. Missing and soft-deleted rows also return `false`. The method is a
storage capability only: runtime/pack code still owns authorization, kind rules, secret checks,
and reserved-field policy. Keys containing U+0000 are rejected with `InvalidInput`: SQLite's JSON
path implementation cannot address an object label past that code point and could otherwise mutate
a shorter sibling key instead of the requested literal key.

### Dispatch: `Arc<dyn Trait>`

All runtime-facing storage dependencies use `Arc<dyn Trait + Send + Sync>`.

The coordinator holds multiple backends of the same trait type (hot and cold `NoteStore`
instances) and selects at runtime based on namespace, kind, or placement policy. This
cannot be monomorphized — the choice happens at runtime. `Arc<dyn Trait>` is the natural
representation.

Generic storage parameters are allowed inside backend implementation crates (`khive-db`),
but not at the runtime/coordinator boundary.

Virtual dispatch overhead is negligible relative to storage I/O.

### Default method policy

Default trait methods are allowed only if they are semantically equivalent to a composition
of required primitive methods and introduce no policy.

**Allowed**: serial batch wrappers (loop-over-get), pagination helpers, idempotent
convenience delegation.

```rust
// Allowed: mechanical delegation with no policy
async fn get_notes_batch(&self, ids: &[Uuid]) -> StorageResult<Vec<Note>> {
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        out.push(self.get_note(*id).await?);
    }
    Ok(out)
}
```

**Forbidden in `khive-storage`**: quota enforcement, retention policy, lifecycle
transitions, semantic validation, ranking policy, namespace authorization, backend
placement.

```rust
// FORBIDDEN: quota is namespace policy, not a storage primitive
async fn upsert_note_if_below_quota(&self, note: Note, max: u64) -> StorageResult<bool> {
    // ... this belongs in khive-runtime
}
```

### StorageError: single-backend scope

`StorageError` describes failures from a single backend call. It carries a
`StorageCapability` discriminant identifying which subsystem failed.

```rust
pub enum StorageError {
    NotFound { capability, resource, key },
    AlreadyExists { capability, resource, key },
    Conflict { capability, operation, message },
    InvalidInput { capability, operation, message },
    Unsupported { capability, operation, message },
    Pool { operation, message },
    Timeout { operation },
    Transaction { operation, message },
    Serialization { capability, message },
    IndexMaintenance { capability, message },
    Driver { capability, operation, source },
}
```

`StorageError` does NOT contain federation variants. Cross-backend partial failure,
backend routing failure, and federation commit failure are coordinator errors that wrap
per-backend `StorageError` values:

```rust
// In kkernel or khive-runtime, NOT in khive-storage
pub enum CoordinatorError {
    BackendUnavailable { backend_id, operation, source: StorageError },
    PartialFailure { operation, succeeded, failed: Vec<BackendFailure> },
    Storage { backend_id, source: StorageError },
}
```

### StorageCapability: one variant per trait

`StorageCapability` maps exactly to the ten capability traits. Each variant corresponds
to a real trait. No placeholders.

```rust
pub enum StorageCapability {
    Sql,
    Notes,
    Entities,
    Graph,
    Events,
    Vectors,
    Sparse,
    Text,
    Blob,
    Attachments,
}
```

### VectorStore and RuVector

`VectorStore` is the khive-facing contract. RuVector is an implementation detail inside
`khive-db`. Callers depend on `Arc<dyn VectorStore>`, not on RuVector's concrete API.

`khive-storage` does not depend on RuVector types. `VectorSearchHit` carries scores as
`i64` (the raw `DeterministicScore` representation) — the storage layer does not import
the `DeterministicScore` newtype from `ruvector-core`. The runtime converts between the
raw i64 and `DeterministicScore` at the boundary.

`VectorSearchRequest` includes a `filter: Option<FilterExpression>` field as the extension
point for filter pushdown into vector indexes. The `FilterExpression` type is defined in
`khive-storage` as a simple expression tree (`Eq`, `Ne`, `Gt`, `Lt`, `Range`, `In`, `And`,
`Or`, `Not`). When a backend with filter pushdown replaces or supplements sqlite-vec, the backend maps
`FilterExpression` to ruvector-filter's expression tree.

`VectorSearchRequest` carries query vectors (`Vec<Vec<f32>>` — one or many) and an
opaque `backend_hints: Option<serde_json::Value>` field for backend-specific tuning
(aggregation strategy name, decay coefficients, salience weights, learned parameters,
etc.). The trait does not standardize what hints mean across backends — that is each
backend's contract with its callers, documented in the backend crate, not in the
trait surface. ruvector-core HNSW + ColBERT, khive-db's brute-force vector index,
khive's hand-rolled recall pipelines, and future backends each define their own
hint vocabularies.

A future RuVector integration ADR may replace `VectorStore` with a thinner `VectorIndex`
trait if RuVector's public API stabilizes. The hint mechanism is the seam that makes
this possible without locking khive into ruvector's aggregation taxonomy.

### Index choice is a backend concern, not a trait

Different vector index data structures — Flat (brute force), HNSW, IVF, IVF-PQ, ScaNN,
DiskANN, GNN-based learned indexes — are different `VectorStore` implementations, not
different traits. The capability surface is one: "store vectors, return top-k similar
results." Each backend picks its index strategy.

```text
khive-db current: Flat / brute-force via sqlite-vec
retrieval crates shipped: HNSW via khive-hnsw and Vamana via khive-vamana; backend integration remains explicit, not implied by khive-db
hypothetical future backends: IVF-PQ, DiskANN, GNN-based, learned
```

Index-specific tuning (HNSW's `ef_search`, IVF's `nprobe`, multi-vector's aggregation)
flows through `VectorSearchRequest.backend_hints`. Index selection itself is deployment
configuration — `khive.toml` declares which backend a pack uses (ADR-003); each backend
binds to one index implementation.

Adding `HnswVectorStore` / `IvfVectorStore` traits would force every retrieval pipeline
to branch on index type. The retrieval composition layer (ADR-012) is index-agnostic by
design: it consumes `Arc<dyn VectorStore>` and composes hits, indifferent to what
algorithm produced them.

The same principle applies to sparse and text indexes. `SparseStore` abstracts over
SPLADE, learned BM25, inverted index variants. `TextSearch` abstracts over FTS5,
Tantivy, Lucene-style implementations. The capability is the abstraction; the index
is the backend's choice.

## Crate Boundary

| Belongs in `khive-storage`                                               | Does NOT belong in `khive-storage`               |
| ------------------------------------------------------------------------ | ------------------------------------------------ |
| Ten capability traits                                                    | `StorageProfile` / `PlacementRole`               |
| Storage-facing record types (`Note`, `Entity`, `Edge`, `Event`)          | `BackendId` / `BackendHandle`                    |
| Pagination / result types (`Page`, `PageRequest`, `BatchWriteSummary`)   | ATTACH schema aliases (`SqlScope`)               |
| Single-backend `StorageError`                                            | `CoordinatorError` / federation errors           |
| `StorageCapability` enum (10 variants)                                   | `CoordinatorStore` / `StorageCoordinator` trait  |
| Mechanical default methods                                               | Policy default methods (quota, retention)        |
| Filter types (`EntityFilter`, `EdgeFilter`, `EventFilter`, `TextFilter`) | `registered_kinds()` / kind discovery            |
| Shared types (`SqlValue`, `SqlRow`, `VectorSearchHit`, `TextSearchHit`)  | Placement / routing logic                        |
| Backend-neutral request cancellation/deadline context                    | Driver interrupt/progress-handler implementation |

### What `SqlAccess` does not own

`SqlAccess` executes complete SQL statements. It does not expose backend topology, ATTACH
aliases, or placement metadata.

When SQLite ATTACH is used for multi-backend queries, the SubstrateCoordinator owns the
schema alias through its backend metadata and constructs schema-qualified table names before
calling `SqlAccess`. The coordinator builds `SELECT * FROM hot.entities WHERE ...`; `SqlAccess`
runs it. `SqlAccess` never knows it is part of a multi-backend deployment.

### What stores do not validate

Storage traits are kind-agnostic. A backend stores and filters `kind` / `entity_type` columns,
but does not decide whether a kind is valid. It does not advertise which kinds it serves.

Kind validation, entity_type normalization, edge endpoint validation, and namespace
enforcement live in `khive-runtime`. The `EntityTypeRegistry` (ADR-001) and endpoint
validator (ADR-002) are runtime constructs. Backends persist what the runtime has already
validated.

If future placement routes by note kind or entity type, the coordinator uses boot-time
registry + placement metadata from `khive.toml`, not store-trait discovery.

## Rationale

### Why no storage backends?

If `khive-storage` contained SQLite code, every crate depending on it would transitively
depend on `rusqlite`, `sqlite-vec`, and FTS5 headers. The crate has zero heavy driver
dependencies: capability traits, shared values, and request execution context remain
backend-neutral. Backend crates bring their own dependencies.

### Why the original eight traits (and later additions) stay separate

Each trait maps to a substrate or index capability with distinct operation shapes:

| Trait             | Record type    | Key operations                    | Why separate                                           |
| ----------------- | -------------- | --------------------------------- | ------------------------------------------------------ |
| `NoteStore`       | `Note`         | CRUD, kind filter, temporal query | Temporal/cognitive substrate                           |
| `EntityStore`     | `Entity`       | CRUD, kind+type filter            | Graph node substrate                                   |
| `GraphStore`      | `Edge`         | Link CRUD, neighbors, traversal   | Graph link operations                                  |
| `EventStore`      | `Event`        | Append-only, no update/delete     | Audit substrate                                        |
| `VectorStore`     | `VectorRecord` | Insert, search, rebuild           | Dense vector index (single or multi-vector per record) |
| `SparseStore`     | `SparseRecord` | Insert, search                    | Sparse vector index                                    |
| `TextSearch`      | `TextDocument` | Upsert, search, stats             | Full-text index                                        |
| `SqlAccess`       | `SqlRow`       | Raw SQL, transactions             | Escape hatch                                           |
| `BlobStore`       | opaque bytes   | CAS put/read/stat/delete/GC       | Backend object I/O and integrity                       |
| `AttachmentStore` | metadata       | role-keyed CRUD                   | Record-owned blob liveness without graph edges         |

Collapsing EntityStore into NoteStore would merge two substrates with different field sets
(`entity_type` vs `salience`/`decay_factor`), different validation paths
(`EntityTypeRegistry` vs `NoteKindSpec`), and different lifecycle rules.

Collapsing EntityStore into GraphStore would merge node CRUD (key-value with typed fields)
with edge CRUD (source/target resolution, endpoint validation, traversal) — semantically
unrelated operations on the same trait.

### Why placement-blind?

If placement logic (hot/cold/frozen) leaks into the trait crate, backends must declare tier
awareness. This couples the abstraction boundary to an operational model that varies per
deployment. A test backend and a production backend should implement the same trait surface.

### Why single-backend errors?

`StorageError` and `CoordinatorError` have different recovery semantics. A single-backend
`NotFound` means the record doesn't exist. A federation `PartialFailure` means one backend
succeeded and another failed — the correct response might be rollback, retry, or degraded
read. Mixing them into one error type forces callers to handle federation semantics even
when talking to a single backend.

### Why `Arc<dyn>` and not generics?

Multi-backend requires runtime selection. A coordinator holding two `NoteStore` instances
(hot and cold) and selecting based on namespace cannot be expressed as
`Coordinator<HotNote: NoteStore, ColdNote: NoteStore, ...>` — the type parameter list
compounds with each backend. `Arc<dyn NoteStore>` in a `Vec<BackendBinding<dyn NoteStore>>`
is the natural representation.

## Consequences

### Positive

- Runtime, packs, and coordinator compile without `rusqlite` on the dependency tree.
- Swapping or mocking backends requires no recompilation of upstream crates.
- `StorageCapability` diagnostics are precise — every variant maps to a real trait.
- Default method policy is explicit — future contributors know the line.
- Federation complexity stays above the trait layer.

### Negative

- Ten traits is more implementation surface per full backend. Each backend implements only the
  capabilities it advertises; optional/default seams remain conservative.
- `Arc<dyn Trait>` precludes compile-time specialization inside the runtime. Backends
  that could benefit from monomorphization (e.g., a hot-path HNSW search) must absorb
  the virtual dispatch cost.

### Neutral

- `StorageError` variant set is unchanged by this ADR.
- No new dependencies added to `khive-storage`.

## Implementation

- `crates/khive-storage/src/lib.rs`: re-exports all ten traits plus shared types.
- One source file per trait: `sql.rs`, `note.rs`, `entity.rs`, `graph.rs`, `event.rs`,
  `vectors.rs`, `sparse.rs`, `text.rs`, `blob.rs`, `attachment.rs`.
- `capability.rs`: `StorageCapability` enum (10 variants).
- `error.rs`: `StorageError` with `StorageCapability` discriminant.
- `types.rs`: shared types (`SqlRow`, `SqlValue`, `Page`, `BatchWriteSummary`, filter
  types, hit types).
- `request_context.rs`: backend-neutral task-local request cancellation, absolute
  deadlines, child inheritance, and async phase guards.

## Amendment: bounded `GraphStore::traverse` execution (2026-08-01)

ADR-091 Amendment 4 makes traversal safety part of the storage capability
contract rather than a SQLite-only implementation detail. A `GraphStore`
implementation must validate `TraversalRequest`, apply the request's finite
per-root result limit while expanding, and charge every returned adjacency row
before first-visit de-duplication to the shared one-shot execution budget.
Clones of a request share that budget so coordinator/runtime fan-out cannot
multiply the public work or deadline ceiling. Exceeding either ceiling fails
the operation without returning partial paths.

Traversal selection is breadth-first: each retained node is reached at its
minimum depth, while order among nodes at the same depth remains unspecified.
The SQLite implementation uses indexed frontier statements and
statement-scoped autocommit snapshots; its consistency and WAL-lifetime choice
is governed by ADR-091, not by a stronger cross-backend snapshot promise in
this placement-blind trait.

## Amendment: bounded raw-SQL result materialization (2026-08-02)

Issue #1442 adds `SqlReader::query_page(statement, PageRequest)` as an additive,
object-safe pagination primitive. Its default implementation mechanically
delegates to `query_all` and slices the owned result, preserving compatibility
for alternate backends. Implementations that expose a row cursor should
override it and stop row conversion after `limit` retained rows. The SQLite
bridge does so without rewriting caller SQL: it advances past `offset`, owns at
most `limit` rows, and drops the statement cursor immediately afterward.

`query_all` remains the compatibility operation that returns the complete
result set and therefore has no implicit row ceiling. A caller whose statement
does not already contain a storage-side bound must use `query_page` to make
owned allocation finite. `query_row` now has the stronger primitive contract
its name already implies: implementations advance and convert no more than the
first matching row.

The SQLite bridge also bounds its file-backed caller-held connections without
changing their connection-local semantics. Permit state lives on the shared
`ConnectionPool`, so constructing multiple `SqlBridge` values cannot multiply
the budget. Live reader handles are capped at the pool's effective reader count
(minimum one); live standalone writer connections are capped at one. Under
queue-first write routing (ADR-136 D1), a `writer()` handle that obtained a
`WriterTaskHandle` opens no standalone connection and holds no writer permit —
its reads lazily open a read-only connection under a reader permit instead —
so the one-permit writer budget counts exactly the standalone read-write
writer handles (the flag-off/degraded `writer()` path and the manual
`atomic_unit` path). Acquisition uses the existing finite `checkout_timeout`,
returns a typed timeout when saturated, and normally releases the permit when
the boxed handle drops. If cancellation drops a handle while SQLite work is
already running on a blocking thread, the connection and permit remain one
owned resource until that blocking operation actually finishes; cancellation
therefore cannot temporarily exceed the live connection budget. The writer
task's fixed connection and store-internal operation-scoped connections are
outside this raw-SQL handle budget and retain their ADR-067/ADR-135
contracts.

## Amendment: operation-scoped raw-SQL reader admission (2026-08-09)

Issue #1828 supersedes the preceding amendment's reader-handle lifetime rule.
The pool's effective reader count bounds concurrent file-backed raw-SQL reader
opens and active read operations, not the number of retained `SqlReader`
handles. `SqlAccess::reader()` may cache a read-only connection on its returned
handle, but the permit used while opening that connection is released when the
open finishes. Each ordinary `query_row`, `query_all`, and `query_page` call
acquires a reader permit before moving the cached connection onto the blocking
thread and releases it only after SQLite finishes the operation; the explicit
read-transaction exception below treats its multi-call span as one operation.
Saturation keeps the existing finite `checkout_timeout` and returns
`StorageError::Timeout` with operation `sql_bridge.reader_open` or
`sql_bridge.reader_operation`, respectively.

The same rule applies to reads through a queue-backed `SqlWriter`: its lazily
opened read-only connection remains cached without a reader permit, while each
ordinary active query or explicit read-transaction span uses the shared
permit. If an awaiting task is
cancelled after SQLite work starts, the detached blocking closure retains the
connection and permit together until that work actually finishes. Cancellation
therefore cannot oversubscribe active reads, while idle retained handles no
longer consume permanent admission capacity.

Cached read-only connections may carry one explicitly admitted, top-level
deferred read transaction across calls. A successful `BEGIN`, `BEGIN
TRANSACTION`, or `BEGIN DEFERRED [TRANSACTION]` moves that call's reader permit
onto the cached handle. Every query in the snapshot reuses the same permit;
`COMMIT`/`END` or full `ROLLBACK` releases it only after SQLite reports
autocommit. `BEGIN IMMEDIATE`/`EXCLUSIVE`, `START`, nested `BEGIN`, savepoints,
`RELEASE`, and `ROLLBACK ... TO` remain typed `StorageError::InvalidInput`
because they either reserve write-side locks or require a nested lifecycle the
single-level admission state does not represent. This exception is specific to
single-statement reader calls: every `execute_batch` path continues to reject
all transaction control before executing anything.

Defense in depth distinguishes admitted and unadmitted non-autocommit state.
An ordinary operation that leaves the cached connection outside autocommit is
rolled back before its operation permit is released; if autocommit cannot be
restored, the connection is discarded first. An admitted read transaction
retains its permit across errors until a terminal control restores autocommit.
On cancellation or handle drop, the connection is destroyed before its
transaction permit, so SQLite closes the snapshot before admission returns.
Thus an idle cached reader is autocommit and cannot pin WAL, while every live
multi-call snapshot remains inside the `max_readers` active-read budget.

The `multiple_long_lived_idle_cached_readers_allow_bounded_checkpoint_progress`
regression is scoped to #1828: it retains eight cached reader handles against a
two-reader budget after each handle completes its one-shot read, disables
SQLite autocheckpoint, drives repeated write cycles, and observes the central
ADR-091 PASSIVE checkpoint copying every WAL frame each cycle while the file
size remains bounded. This proves idle handles no longer retain reader
admission without depending on a zero-reader TRUNCATE window or undoing #1848's
central checkpoint owner.

The regression does not reproduce or close #1460 or #1812. An idle autocommit
connection does not pin WAL; those issues concern production stdio/multiprocess
pinning and continuous concurrent-session WAL bounds, respectively, and remain
open pending their own production-shaped regressions and fixes.

This amendment does not change the one-permit standalone writer budget. A
read-write connection still retains its writer permit for its handle lifetime,
including while one of its reader-supertrait methods runs; that read also
acquires the ordinary active-read permit. The cached-reader admission state
does not apply to this writer connection, so reader-supertrait calls within a
legitimate manual `atomic_unit` do not terminate its transaction. Cached idle
reader connections are enforced autocommit connections and do not retain a WAL
snapshot (ADR-091), but their count is no longer a `max_readers` contract:
callers that retain arbitrarily many handles remain responsible for their
process's file-descriptor budget.

## Amendment: pooled file-backed reads (2026-08-30)

This amendment supersedes the 2026-08-09 amendment's ordinary cached-connection
route while preserving its explicit transaction lifecycle.
A file-backed `SqlAccess::reader()` now owns no SQLite connection while idle.
Each ordinary `query_row`, `query_all`, or `query_page` checks out a pre-opened
`ConnectionPool` reader for exactly that operation; ordinary reads through a
queue-backed `SqlWriter` do the same. All typed SQLite stores use the identical
pool route for file-backed and in-memory reads. Pool exhaustion returns the
existing bounded admission error and MUST NOT fall back to a standalone open.

The reader admission semaphore is now the pool-wide total reader budget, not a
raw-SQL-only budget. A pooled guard acquires one permit before taking a pooled
connection and releases it only after reset/replacement. The single preserved
request-path standalone exception — an explicit top-level deferred read
transaction — acquires from the same budget, lazily opens its connection on
`BEGIN`, and closes it after terminal control restores autocommit. Boot-time
schema/model inspection before a pool exists and diagnostics that truly require
an independent snapshot are the only infrastructure exceptions. The exception
set is a closed, crate-private enum; ordinary traffic has no fallback variant.

`KHIVE_CHECKOUT_TIMEOUT_SECS` (default five seconds) bounds each admission
attempt. A pooled wait that expires before any statement begins returns
retryable `StorageError::AdmissionTimeout`; request cancellation remains
`StorageError::Timeout`. The standalone explicit-transaction open retains the
compatible `StorageError::Timeout` at `sql_bridge.reader_open`. An operation
that performs several sequential reads can therefore spend several bounded
admission windows in aggregate; no individual attempt exceeds its configured
window and none responds to saturation by opening a fresh connection.

Route and contention evidence is additive under
`db_diagnostics.reader_contention`: configured/available admission slots,
pooled checkouts, request and infrastructure standalone opens, admission
timeouts, active/peak/completed pooled checkouts, and maximum completed pooled
hold time. Counters are pool-scoped and reset only with pool reconstruction;
the active and available fields are point-in-time. Hold duration includes
connection reset/replacement before reuse. Cooperative cancellation is not
miscounted as admission saturation.

The earlier `multiple_long_lived_idle_cached_readers...` fixture remains a WAL
lifetime regression, but idle handles are now stronger: they own neither a
snapshot nor a SQLite connection. Explicit transactions keep the existing
registry, maximum-age, cancellation, cleanup, and fail-closed rules.

## Amendment: request-scoped cancellation of SQLite reads (2026-08-11)

Issues #1895, #1843, and #1893 supersede this ADR's statements that a cancelled
raw read always continues naturally in a detached blocking closure. Every
request-owned SQLite read now carries merged cancellation sources and one
absolute monotonic deadline across MCP, daemon, coordinator, pack, and spawned
child boundaries. The exact connection executing a read-only statement owns
one progress callback (1,000 VM operations) and one `InterruptHandle`; either
the request signal or deadline records the first cause and interrupts that
connection. The async boundary waits for SQLite to stop, subject to the
validated `KHIVE_SQLITE_INTERRUPT_GRACE_MS` settlement bound. `spawn_blocking`
cannot be force-aborted once started, so grace expiry does not detach the
worker: it escalates to a second, longer join bounded by
`KHIVE_SQLITE_INTERRUPT_HARD_CAP_MS`, and the caller's response is only
returned once that join resolves — either the real worker settled (its
connection and admission are released before the response, by construction)
or the hard cap was also exhausted, in which case the worker is detached and
does continue to own its connection and admission until it eventually exits
on its own. A cancellation that arrives before a raw-SQL statement is
classified as a read or a write takes the same bounded path; only a
statement already classified and executing as an admitted write or
transaction-control statement is completion-preserving (see
[ADR-091](ADR-091-wal-snapshot-lifetime.md) Amendment 12 for the full
settlement contract). Final hard-cap detachment and late write admission use
one atomic phase: an admitted write is joined to real completion, while a
worker that loses to detachment must return the typed timeout before executing
SQLite.

The merged task-local scope, absolute deadline, child inheritance, and async
phase guards live in `khive-storage` so runtime and pack callers depend only on
the backend-neutral contract. `khive-db` consumes an opaque context snapshot
and owns all `rusqlite` progress callbacks, interrupt handles, teardown, and
connection quarantine. SQLite fault-injection controls remain local to
`khive-db` tests and are not part of the shared request context.

The prepared `rusqlite::Statement::readonly()` result is the write-safety
authority. `INSERT`/`UPDATE`/`DELETE ... RETURNING`, transaction-control
statements, `execute_batch`, writer-task work, migrations, checkpoints, and
atomic units never register for read interruption. Cancellation may stop
awaiting a read; it must not turn an admitted write into `SQLITE_INTERRUPT`,
partial execution, or a fabricated retryable timeout. Request-owned spawned
read tasks explicitly inherit the same absolute deadline; nested scopes take
the earlier deadline and merge rather than replace cancellation sources.

Read teardown is ordered: finalize the statement/cursor; roll back an
interrupted explicit read transaction or mark its connection for discard;
clear the connection-global progress callback; retire the interrupt target;
only then make the connection reusable and release its permit. A callback
install/clear or interrupted-rollback failure is fail-closed: standalone and
pooled readers close/replace the connection, while a degraded shared-writer
reader quarantines its pool connection. `SQLITE_INTERRUPT` becomes a typed
`StorageError::Timeout` only when the read control recorded a request or
deadline cause; an unrelated SQLite error racing cancellation is preserved.
Graph traversal composes its work/time budget into this single live callback,
with first-cause ordering, rather than installing an independent competing
request handler.

Async read phases that do not execute SQLite VM instructions (embedding
inference, reader admission, and OS holder census) select or cooperatively poll
the same absolute request context. `db_diagnostics` keeps its PASSIVE checkpoint
outside interruption because it can backfill database pages, then registers
only the graph-integrity SELECT and runs the process/fd census as a fresh
cooperative phase. Cancellation is never converted into a degraded diagnostic
or partial-success search. Coordinator fan-out stamps each child completion and
accepts it only when the stamp is at or before the shared absolute deadline;
the interrupt grace is cleanup time, not extra result time.

## Amendment: bounded, classifiable batch refusals (2026-08-30)

Issue #2079 extends `BatchWriteSummary` without removing or renaming its
legacy `attempted`, `affected`, `failed`, and `first_error` fields. A backend
that makes best-effort per-item decisions now records a bounded `errors`
sample. Each entry carries the zero-based input index, the input's stable
store identity when one exists, a stable error class, explicit retryability,
and a bounded diagnostic message. `error_counts` covers the complete failed
set by `(class, retryability)`, including details omitted after the sample
fills. `errors_truncated` and `errors_omitted` make that loss explicit.

The detail sample is capped at 128 entries and each sampled message at 512
Unicode scalar values. `first_error` deliberately retains its original value
and size semantics for compatibility. New fields use serde defaults and are
omitted when empty, so legacy JSON deserializes and successful summaries keep
their previous wire shape. Alternate trait implementations may continue to
construct summaries with `Default`; they should use
`BatchWriteSummary::record_failure` when making per-item refusal decisions.

The SQLite entity, note, text, sparse, and vector best-effort loops populate
the new evidence. Validation and serialization refusals are permanent;
SQLite busy/locked results are transient; an interrupted SQLite operation is
transient; constraint failures are permanent; and unclassified driver errors
remain explicitly unknown. The guarded all-or-nothing graph batch reports the
bad edge as permanent invalid input and the otherwise-valid collateral items
as `batch_aborted` with unknown per-item retryability. Ordinary all-or-nothing
methods continue to return `Err(StorageError)` on a failed write rather than
fabricating partial-success details.

## Amendment: SQLite WAL capacity failure is a storage failure, not cancellation (2026-09-23)

ADR-194 adds an enforced per-database SQLite WAL extent ceiling. This amendment states how its
capacity refusal interacts with this ADR's completion rule for an admitted write (Amendment:
request-scoped cancellation of SQLite reads, above): that rule is scoped to cancellation and
timeout paths, and it does not by itself promise successful commit under an enabled
storage-capacity limit.

Completion preservation requires the owning worker to be joined to the admitted write's actual
terminal outcome; it does not guarantee that outcome is a successful commit when an enabled WAL
extent policy is exhausted. A WAL extent violation is a storage failure, never a read cancellation,
and it is never converted into `SQLITE_INTERRUPT` or a fabricated timeout. The prohibited WAL write
is refused before it reaches the underlying I/O implementation, the whole affected transaction is
rolled back, and a conditionally retryable capacity result (ADR-194 §3) is returned only once
rollback and connection state are proven, never merely attempted. An ambiguous or failed rollback
preserves this ADR's existing outcome-unknown and connection-retirement contract instead of
guessing at settlement. No completed commit, and no earlier committed unit within a multi-commit
request, may be described as retryable work that never ran.

## Amendment: optional grouped entity counts (2026-09-30)

**Status: Accepted (2026-09-30).**
Existing accepted decisions remain in force.

`EntityStore` adds the provided method
`count_entities_by_type(&self, namespaces: &[String]) -> StorageResult<Option<Vec<(Option<String>, u64)>>>`.
Its default is `Ok(None)`, meaning grouped reporting is unavailable, not that the store is empty.
Like the documented `Unsupported` default for `EntityStore::upsert_entity_with_attachments`
and other optional operations, this reporting default need not compose required primitives.
`Ok(None)` denotes ordinary capability absence so callers can retain scalar counts while errors
from an implemented report remain errors. It adds no policy or required implementation method;
existing implementors retain their scalar count behavior.

`Some(groups)` reports complete, disjoint counts of live entities in exactly the supplied namespace
set, from one backend read snapshot. Duplicate namespaces do not multiply counts; an empty set has
no groups. Each observed raw `entity_type` occurs once, with SQL NULL represented by `None` and
strings preserved exactly, independent of registered vocabulary. `SqlEntityStore` obtains these
groups with one grouped SELECT over the full namespace set, rather than separate type, namespace,
or scalar reads. The sum of these groups is the entity total from that snapshot.

Only `Ok(None)` denotes unavailable reporting. A storage error remains an error. The `stats`
consumer's legacy scalar fallback and omitted breakdown are defined by
[ADR-023's stats amendment](ADR-023-declarative-pack-format.md#amendment-optional-stats-entity-type-breakdown-2026-09-30).
No capability category, vocabulary validation, namespace authority, or backend placement rule changes.

## Amendment: input-aligned edge read outcomes (2026-10-01)

**Status: Accepted (2026-10-02).** This additive capability amendment concerns
[#3701](https://github.com/ohdearquant/khive/issues/3701), KG `neighbors` Record and
Edge projections. It must be accepted before dependent implementation merges. The accepted text above remains in force; this proposal does
not change [ADR-007 Rules 1 and 2](ADR-007-namespace.md#rule-1--storage-is-dumb),
the Gate, or namespace attribution. Memory `include_source_id` is outside this amendment.

### Capability and dependency boundary

Runtime depends on `Arc<dyn GraphStore>`, not the concrete SQLite store. A method added
only to `khive-db` cannot serve that abstract capability or alternate backends. Add this
provided method to `GraphStore`; retain the existing `get_edges` signature, defaults,
missing-row omission and batch-error behavior unchanged:

```rust
async fn get_edge_read_outcomes(
    &self,
    ids: &[LinkId],
) -> StorageResult<Vec<StorageResult<Option<Edge>>>>;
```

On outer success, the vector has exactly `ids.len()` outcomes in input order. Each
input ordinal has its own outcome, including repeated IDs. `Ok(Some(edge))` is a live
edge; `Ok(None)` means absent or soft-deleted at that read observation. An inner error
preserves the error for that ordinal rather than substituting `None`, dropping it,
or aborting construction at an unrelated SQL row's position. An empty input succeeds
with an empty vector and issues no edge read. Namespace is not a predicate on this
by-ID read, and the trait adds no vocabulary or authorization policy.

The provided implementation mechanically calls existing `get_edge` in input order and
retains each primitive result as an inner outcome. It can read later IDs after a prior
primitive error. This includes a primitive's admission or query error: a default
point-read backend can attribute that failed call to its input. Existing implementors
need no new required method and are not promised fewer I/O calls. The method introduces
no outcome/error cloning requirement and no public error variant.

An optimized backend distinguishes per-row conversion from batch infrastructure failure:

| Outcome     | Meaning                                                                                                                                                                                                |
| ----------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Inner `Err` | Conversion/type/UUID/relation/metadata failure for one requested row; retain its cause, storage error class and existing `get_edge` operation label.                                                   |
| Outer `Err` | Batch admission, statement preparation/execution, cursor iteration, request-stop or invalid result-ordinal/cardinality failure. No per-ID cause is asserted and no partial-success vector is returned. |

SQLite overrides the method with bounded chunks of at most 900 input ordinals, using a
request-ordinal relation and a live-edge left join by ID. It preserves duplicate
ordinals and missing rows, decodes a present row through the existing `read_edge`
conversion, and records conversion failure inside that row's outcome. Statement and
cursor failures remain outer errors and may use the additive
`get_edge_read_outcomes` operation label. Ordinal/cardinality validation fails closed;
`get_edges`, `batch_neighbors`, traversal and including-deleted reads do not change.
Callers bound each batch; the provided method does not invent a total input ceiling.
SQLite retains this ADR's pooled admission, request cancellation and statement-scoped
reader lifetime, without standalone-open or point-read fallback after batch failure.

### Runtime: validated stored-namespace groups and input-order errors

Add the runtime adapter:

```rust
pub async fn get_edges_by_id(
    &self,
    token: &NamespaceToken,
    ids: &[Uuid],
) -> RuntimeResult<Vec<Option<Edge>>>;
```

The token remains caller context, not by-ID read authority. Process input in consecutive
windows of at most 900 IDs; an empty input performs no read. Do not add a caller-visible
namespace predicate, a returned-row namespace equality filter, or a total 1000-ID cap.
Within each window:

1. Read raw live `(id, namespace)` metadata by ID with no namespace predicate. A missing,
   tombstoned or non-text namespace result retains the existing point-read `None` behavior.
   Validate each text namespace with the existing `Namespace::parse` before observing
   that same input's typed edge decode. Invalid text retains the runtime's
   `edge namespace invalid` error. Metadata admission/query/iteration failure is fatal
   for the window and retains the existing `get_edge_namespace` operation label;
   malformed metadata result identity is likewise a fatal protocol failure, not a
   fabricated per-ID error.
2. Group inputs by their **validated stored namespace**, retaining every original input
   index. Obtain each group's graph capability through that namespace, then call the
   aligned-outcome method for that group's IDs. Do not route all inputs through the caller's
   namespace or through the first valid row's namespace, even where current SQLite
   capabilities share a pool. This is runtime capability selection; the store's ID query
   remains unscoped under ADR-007.
3. Retain namespace validation errors and every group's outcomes until original-order
   folding. A group accessor error, outer batch error, or malformed outcome count is a
   fatal error outcome **at that group's minimum original input index**. This is an
   ordering convention for a group-wide failure, not a claim that the indexed ID caused
   the statement error. Do not return immediately according to group traversal order;
   collect the other group outcomes subject to existing request-stop admission.
4. Fold the original input indices in order and return the earliest input error. A prior
   row decode error therefore beats a later invalid namespace or a later group's accessor
   failure; reversing the requested IDs reverses that precedence. On success, replay
   every ordinal with `Some` or `None`, including duplicates. Missing or corrupt outcomes
   must not shorten the vector or become successful empty rows. Stop before the next
   input window when the current window fails; no partial result escapes the adapter.

These groups are not namespace access-control partitions. ADR-007 Rule 1 still forbids
implicit store scoping and Rule 2 still permits cross-namespace UUID reads. Vocabulary,
namespace validation, capability selection and response policy stay in runtime/packs;
SQLite owns SQL and row conversion. The existing serial live-anchor check and the one
public dispatch Gate check remain unchanged. A missing/deleted KG anchor still fails
before adjacency. A missing/deleted endpoint edge instead remains `None`; this adapter
adds no batched anchor API or per-target Gate.

### Observation, failure timing and bounded cost

This is an explicit bounded batching decision, not a claim of identical serial
interleavings. Metadata and typed hydration remain separate observations. A metadata
miss is not rechecked if the row is restored later; a row that disappears after valid
metadata can hydrate as `None`. The existing second read does not revalidate a changed
namespace, and this adapter adds no such post-fetch check. No whole-request snapshot,
writer lock or read transaction spans the windows.

Within a window, several IDs may now share a metadata or hydration statement. SQLite
reads a group's rows at a statement observation; the default backend can read them at
separate instants. Duplicate inputs retain aligned positions, not a universal promise
of separately timed duplicate reads. Capability acquisition occurs once per group
rather than once per input. More group reads may occur before the earliest input error
is returned. Ordinary group failures participate in the ordered fold; a fatal metadata
statement cannot be retrospectively assigned to an individual row. Existing request
cancellation/deadline settlement still governs whether further reads are admitted and
must never be converted to missing rows, degraded success or retry fallback.

Let `W` be the number of input windows and `G_w` the number of validated namespace
groups in window `w`. The SQLite endpoint-hydration target is one metadata read per
window plus bounded chunk reads for each group, giving work proportional to
`W + sum(G_w)` for these 900-ID windows. It is not a universal constant: a window with
900 different stored namespaces can require 900 group calls. Default backends can
still issue one point read per group input. Capability construction/schema work and
unchanged anchor/adjacency/enrichment reads are separate costs; no measured latency,
reader-checkout total or speedup is asserted by this amendment.

### KG adoption, acceptance and merge order

KG selects/truncates the adjacency hits and computes its cursor before endpoint
hydration. Record and Edge projections use this adapter only for retained hits; Summary
performs no endpoint hydration. Preserve adjacency order, hit identity, stored
source/target direction, null endpoints after deletion, existing limit/envelope/cursor
shape and usage accounting. Do not fetch the extra pagination probe or change the
best-effort entity/note enrichment path. By-ID hydration is not an extra graph hop;
logical batching must not fabricate database-read counts.

Acceptance requires storage, runtime and KG regression tests, each paired with a check that fails when the change is removed, proving:

- input-aligned live/missing/tombstone/repeated/corrupt results and unchanged `get_edges`;
- typed decode and namespace refusal order in both input orders, same-row namespace
  validation before decode, and output parity when requested IDs differ from store order;
- two failing namespace groups in reverse traversal order, plus a later second accessor
  failure behind an earlier decode error: the minimum original input index wins;
- cross-namespace edges route through each validated stored namespace while the real
  public Gate deny and missing-anchor refusal remain intact;
- real reader/work evidence at 1, 900, 901 and 1000 retained hits, with the namespace
  group population stated, Summary zero hydration and no batch-error point-read fallback;
- Out/In/Both stored endpoint direction, unchanged cursor/wire results, and existing
  request-stop/error settlement. Any unexecuted race or fault fixture remains unproven.

This Proposed amendment is a separately reviewable docs change. Acceptance binds the final amendment text before dependent #3701 trait, runtime and KG code merges; landing Proposed text alone is not adoption. Other Proposed amendments,
accepted storage decisions and ADR-007 Rules 1/2 are not superseded. The separate
memory provenance extension requires its own source/API and first-error decisions.

## Amendment: shared streaming event cursor walk (2026-10-01)

**Status: Proposed.** This additive runtime adapter concerns
[#3709](https://github.com/ohdearquant/khive/issues/3709) and
[#3729](https://github.com/ohdearquant/khive/issues/3729). It must be accepted before
dependent implementation merges. Apart from the query_events ordering requirement
below, the EventStore capability, namespace contract, dispatch Gate and event
transport remain unchanged.

### Runtime adapter over the existing capability

Brain and moodboard currently implement the same timestamp cursor state machine.
Move that mechanism into runtime, which already owns event-plane routing and the
transport page cap. EventStore remains backend-neutral and receives no new
required method. Packs continue to depend on runtime and storage traits, with no
concrete SQLite dependency.

Expose an event_walk module with this synchronous, infallible visitor adapter:

```rust
pub async fn walk_events_cursor(
    store: &dyn EventStore,
    filter: &EventFilter,
    page_size: u32,
    max_rows: u64,
    visit: impl FnMut(Event) + Send,
) -> Result<u64, EventWalkError>;
```

On success, the returned count equals the number of events passed to visit.
A zero row budget issues no query and invokes no visitor. The helper adds no
snapshot, total count, ordering key, authorization decision, hidden transaction
or total-input ceiling. Each backend query retains existing reader admission,
request cancellation and statement lifetime. The callback runs synchronously in
delivery order; fallible or asynchronous callbacks require a separate contract.

EventWalkError distinguishes the original storage error, a missing timestamp
boundary during duplicate-page handling, a dense timestamp tie with its fetch
limit, and an out-of-order fetched page. It does not choose a public RuntimeError
or a pack-specific message. Brain retains its original storage-to-InvalidInput
mapping and its brain messages; moodboard retains its original storage conversion
and moodboard messages. Both callers map each mechanical variant explicitly,
including the out-of-order-page variant.

### Exact cursor behavior

Every EventStore::query_events implementation must return rows ordered
created_at DESC, id DESC. This is a trait requirement for every backend; the
implementation change adds this same requirement to the trait's method doc.
The cursor walk below is defined only under that order. A page in any other
order is outside the contract, including a page returned through a forwarding
or merged-store adapter.

The adapter reproduces the existing collectors with one additional page-order
check, including these edge cases:

- Before any row of a fetched page is admitted, check that the complete page is
  non-increasing by (created_at, id). If it is not, return the out-of-order-page
  error and pass nothing from that page to the visitor. This check precedes
  boundary deduplication and final-page budget clipping.
- Clone the input filter for every query, replace only before, always use offset
  zero and clamp the requested page size to 1 through the existing transport cap
  of 4096. Keep all other namespace, actor, kind and time predicates.
- Deliver fresh events in the backend's original order. Track UUIDs already
  admitted at the current boundary timestamp; suppress only the same boundary
  UUIDs when the timestamp is re-read.
- Derive the boundary and UUID set from the complete fresh page before clipping
  its final admitted prefix to the remaining row budget. Surplus rows are never
  passed to the visitor. A short page ends the walk.
- Advance the exclusive before bound to boundary + 1. At i64::MAX, keep the
  previous cursor because no larger bound exists.
- A full page containing only already-seen boundary rows doubles the fetch limit
  with saturation, capped at 4096. A short duplicate page ends the walk.
- At the cap, retain the original count query: clone the original filter and set
  after to boundary.checked_sub(1).or(original_filter.after). If that count
  equals the already-admitted count, advance before to the boundary and continue;
  otherwise return the dense-tie error. A duplicate page before any boundary
  returns the missing-boundary error. There is no point-read fallback.

The walk consists of independent live reads. A count observed before or during
the walk can differ from the delivered rows when concurrent writes occur.
Preserve that behavior and each caller's current truncation/completeness handling;
the returned admitted count does not certify a snapshot or an exhaustive result.

### Pack adapters and ordered aggregation

Moodboard remains a vector consumer through a collecting callback, retaining its
existing judgment decoding and subsequent sorting. Bounded brain reads retain
their audit/non-audit partition budgets and concatenation order. Exhaustive
brain counts use a private accumulator directly and remove their Vec-returning
production path; tests exercise the same streaming path that the handler uses.

The accumulator preserves all response fields, marginal and optional cross maps,
actor aliases, historical fallback fields, work-class precedence, omission of
absent cost fields, empty requested cross maps, and page-scoped names on
truncation. The 2,000,000-event exhaustive preflight limit is unchanged.

Consume signed cost units in delivered order using the existing saturating_add.
Signed saturating addition is not associative: MAX, 1, -1 in that order yields
MAX - 1. Parallel page reductions, regrouping, or a SQL SUM are not substitutes
for the ordered fold.

Sharing actor-filter policy must preserve ADR-103's token-derived visibility,
self identity, default aliases and fleet-reader allowlist. Telemetry continues to
validate nonempty labels, its length bound and control characters before using
the shared policy. Packs retain their existing error text and response labels;
explicit scopes do not gain default-scope alias collapsing. This adapter grants
no new actor or namespace access.

### Retention boundary and acceptance

For exhaustive brain aggregation, live handler memory comprises fetched pages,
the current boundary UUID set and output accumulator maps, rather than all
admitted Event payloads. Output-key cardinality and boundary UUID cardinality
remain real costs. Backend and merged-store buffers are outside this handler
claim; individual payload size is not bounded by this amendment. Moodboard's
vector consumer does not gain a streaming memory claim.

Acceptance requires regression tests for every cursor branch and caller-specific
error mapping above, complete Event ID order for collectors, and complete
response parity for aggregation. Include ties below, at and beyond 4096,
i64 extrema, duplicate re-reads, final-page budget clipping, storage failures,
count/walk divergence, and the signed saturation-order witness. Migrate all
existing tests of the removed exhaustive Vec path onto the shipping visitor.

Order conformance must cover differing timestamps, equal-timestamp UUID ties,
and paginated output for every production EventStore implementation:

- SqlEventStore has query_events_orders_by_created_at_then_id_desc in
  crates/khive-db/src/stores/event_tests.rs. It currently checks the equal-timestamp
  UUID tie; extend it to cover timestamp order and pagination.
- AttributedEventStore delegates query_events unchanged to its inner store.
  It needs attributed_query_events_preserves_created_at_then_id_desc to check
  that delegation with an ordered backing store.
- ForwardingEventStore returns the received page unchanged. It needs
  forwarding_query_events_preserves_created_at_then_id_desc to check the
  complete forwarded page order through the event transport.
- SplitEventStore sorts its merged page by created_at DESC, id DESC before
  applying the requested offset and limit. Its existing
  split_store_routes_plain_to_legacy_idempotent_to_lane_and_merges_reads checks
  membership, not order. It needs
  split_query_events_orders_by_created_at_then_id_desc across both stores,
  timestamp and UUID ties, and page boundaries.
- The cursor walk's Store test double in
  crates/khive-runtime/tests/event_cursor_walk.rs must return that order too.
  It needs cursor_store_orders_by_created_at_then_id_desc to check its query
  output.
- AppendAfterCountStore in crates/khive-pack-brain/src/tests.rs delegates
  query_events unchanged and must retain that order in the concurrent-boundary
  fixture.
- The implementation must include ascending_query_events_page_is_detected_or_refused
  with a deliberately ascending page. The walk must return the out-of-order-page
  error within a bounded number of queries and admit no row from that page; it
  must never accept silent repeated delivery as successful traversal.

A dedicated integration test binary must measure actual peak live allocation
against increasing admitted populations with fixed output-key cardinality,
separately accounting for boundary UUIDs and backend buffers. Without that
executed evidence, no measured retention or speedup claim is accepted. Each
load-bearing change has a compiling independent removal control whose named
test fails when the corresponding behavior is removed.

Acceptance applies to the final reviewed text and its conformant implementation.
This proposal changes neither git.receipts pagination nor event-plane WAL
configuration; those have separate contracts.

## Proposed amendment: count-free entity list pages (2026-10-05)

**Status: Proposed.**

`EntityStore` adds the provided method
`query_entities_count_free(&self, namespace: &str, filter: EntityFilter, page: PageRequest) -> StorageResult<Page<Entity>>`.
An implementation returns the same filtered row projection and page order as
`query_entities`, with `total: None`, without computing an exact matching count.
Callers that need `has_more` request one lookahead row. An absent total does not
mean the population is empty or exhausted.

The default returns `StorageError::Unsupported` for the Entities capability and
this operation. It must not call `query_entities` or `count_entities` as a
fallback. Existing implementors remain source-compatible, but a custom backend
must implement this operation to serve runtime entity lists. Storage failures
from an implemented operation remain errors rather than capability absence or
an empty successful page.

Runtime scalar, composed and tagged entity lists use the count-free operation.
Reference resolution and callers that require an exact total retain
`query_entities`; explicit entity count operations retain `count_entities`.
Existing complete-ID and candidate-name total exceptions on the exact query
operation remain unchanged. The SQLite implementation preserves filter
intersections, alias membership, namespace selection, live-row filtering,
attachment content references, name ranking and pagination validation.

This is a single-backend read capability. It adds no vocabulary, namespace
authority, placement rule, maintained count or snapshot-isolation promise.
Count-free paging does not itself bound skipped offset entries, residual-filter
work or payload sizes. SQLite access paths and their measured acceptance are
specified by ADR-015's proposed ordered entity-list amendment.

## Amendment: count-free compound event pages (2026-10-06, #4118)

**Status: Accepted (2026-10-06).** Acceptance is required before dependent implementation merges.
This is an additive capability; the preceding streaming-walk proposal and existing
`query_events`/`count_events` contracts remain unchanged.

`EventStore::query_event_page(EventPageQuery)` returns an `EventPageWindow` containing
`EventPageRow { event, order_key }` values and an optional `budget_stop` order key.
Its default is an explicit
`Unsupported(Events, "query_event_page")` error. There is no offset-query fallback.
The query carries inclusive `since_us`, exclusive `until_us`, canonical kind and
actor lists, namespace exclusions, an optional compound `after` key, and `max_rows`.
The scoped store supplies the namespace. Empty kind/actor lists impose no predicate.
Every predicate, including exclusions and strict seek, applies before ordering and
the row limit. The operation performs no count or offset query.

Order is ascending signed microsecond `created_at`, then the exact physical event
ID text in binary collation. `EventOrderKey` preserves that text before UUID decoding;
normalizing UUID spelling before seeking can skip or repeat rows. Returned physical
IDs must parse as complete UUIDs equal to their decoded `Event.id`. The wire event ID
remains the canonical UUID. Existing producer identity and split-plane multiset
semantics are unchanged; this method introduces no deduplication or repair policy.
If a returned leaf or merged prefix contains equal physical time/ID keys, the page
must refuse before truncation. A strict cursor cannot resume between such rows;
silently returning only one would lose data. Existing query/count behavior is unchanged.

A leaf accepts 1 through 4096 rows. SQLite checks borrowed source text lengths before
decoding each event and never returns a cumulative raw-text window above 1 MiB. When a
row would pass that budget, the leaf stops before it and returns the rows already read
with `budget_stop`, the order key of the row it did not return, so the refusal names
the blocking row. A window shorter than `max_rows` without `budget_stop` means the
leaf is exhausted. A stopped window is never presented to a caller as a short
successful page, and no payload is truncated. Existing reader
admission and cancellation remain applicable. Runtime normally requests `limit + 1`
(at most 1001), over at most 16 namespaces and two event planes. The resulting 32 MiB
raw-input bound is neither a measured RSS bound nor a bound on SQLite execution work.
The public handler separately checks its actual serialized JSON against 4 MiB.

Acceptance includes more than 4096 equal-time rows, physical UUID spelling order,
predicate-removal controls with exact successful output oracles, no COUNT/OFFSET
query observations, and explicit row/byte-budget refusals. The public live-window
semantics are specified in [ADR-022](ADR-022-events-query-surface.md)'s compound-page
amendment; transport composition is specified in
[ADR-133](ADR-133-incidental-writes-off-the-request-hot-path.md) Amendment 8.

## Amendment: guarded partial note property updates (2026-10-09, #5069)

**Status: Accepted (2026-10-17).** This amendment was reviewed with its implementation.

`NoteStore` adds the provided method
`try_patch_note_properties(&self, id: Uuid, namespace: &str, kind: &str, patch: &NotePropertyPatch) -> StorageResult<bool>`.
The default returns `Unsupported(Notes, "try_patch_note_properties")` without
reading or mutating storage. Existing implementations remain source-compatible.
There is no read-and-replace or unguarded upsert fallback.

`NotePropertyPatch` contains an AND-combined vector of
`NotePropertyPrecondition`, a `BTreeMap<String, serde_json::Value>` named `set`,
`extend_expires_at: Option<i64>` and `updated_at: i64`. Both timestamps are signed
microseconds since the Unix epoch. The map must contain 1-32 writes; there may be
0-32 preconditions. Keys denote literal top-level properties, not JSON paths;
U+0000 is refused before writer acquisition.

The preconditions have four explicit comparison contracts:

| Variant                 | Fields                         | Match                                                                                                                           |
| ----------------------- | ------------------------------ | ------------------------------------------------------------------------------------------------------------------------------- |
| `ExtractEquals`         | `key: String, value: SqlValue` | Extracted value equals the bound scalar using the existing storage scalar comparison. SQL NULL does not equal a bound SQL NULL. |
| `AbsentOrExtractEquals` | `key: String, value: SqlValue` | The property is absent, or the extracted equality matches.                                                                      |
| `AbsentOrTextEquals`    | `key: String, value: String`   | The property is absent, or is JSON text equal to the supplied string.                                                           |
| `TrueOrTextTrue`        | `key: String`                  | JSON boolean true or the exact JSON string `"true"`; numeric 1 is excluded.                                                     |

In SQLite, extracted equality is `json_extract(properties, path) = value`, and
absence is `json_type(properties, path) IS NULL`. Explicit JSON null is present
and never gains the absent branch. Preconditions are combined with the supplied
ID, exact namespace, exact kind and live-row predicate in the mutation itself.
The namespace is a requested equality guard, not an authorization boundary; the
namespace-agnostic contracts of other by-ID operations are unchanged.

All writes apply together to the current stored object, preserving their JSON
types, including explicit JSON null. SQL-NULL properties initialize as an empty
object; other non-object documents do not match. Unmentioned properties and note
columns remain unchanged. An absent expiry extension leaves `expires_at`
unchanged. A supplied extension installs a missing expiry or advances an earlier
one, never shortening a later deadline. `updated_at` becomes the maximum of its
stored and supplied values. The ordinary matched-update version behavior remains
in force. Missing, deleted or nonmatching rows return false without modification;
storage errors do not become false.

The SQLite implementation binds paths and values into one UPDATE. When the map
contains `next_attempt_at`, that same statement maintains `strict_due_key` and
`due_source` with the existing strict timestamp parser. Other patches omit those
columns from the SET list. It executes through `SqlBridge::writer().execute()`
over the note store's existing pool, preserving queued admission, standalone
file fallback, in-memory settlement and storage error context. The method adds
no private retry, alternate pool, queue or error taxonomy.

Runtime's public note-store decorator applies its existing reserved-target and
provenance protections before forwarding. A separate
`KhiveRuntime::try_repair_quarantined_note_retention` entry point requires
`ChannelIngestCapability` and constructs a fixed two-property patch for a live
message in the token's namespace. It sets only `channel_slug` and
`quarantine_content_ref`. The guards require an absent or equal content reference,
the exact channel kind, an absent or text-equal slug, and a boolean-or-text true
quarantine marker. It retains the original runtime backend and does not route a
secondary note mutation to the main backend. The original attachment ownership
checks and their ordering remain outside this single-note mutation.

Acceptance covers missing/null/type distinctions, stale preconditions, unrelated
concurrent property changes, expiry and timestamp boundaries, version behavior,
typed writes, retry-deadline projection maintenance, invalid input before writer
admission, default refusal, public policy refusal and capability routing. Writer
route tests cover queue, standalone fallback and in-memory behavior with existing
error/settlement fixtures. A duplicate replay whose quarantine precondition changes
after lookup must retain the existing refusal and leave the current note untouched;
matching replay remains a positive control. No schema, wire verb, general JSON
path mutation or attachment-transaction contract is added.

## Amendment: optional grouped note counts (2026-12-01, #7127)

**Status: Proposed (2026-12-01).**
Existing accepted decisions remain in force.

`NoteStore` adds the provided method
`count_notes_by_kind(&self, namespaces: &[String], annotates: Option<Uuid>) -> StorageResult<Option<Vec<(String, u64)>>>`.
Its default is `Ok(None)`, meaning grouped note reporting is unavailable, not that the store
holds no notes. As with `count_entities_by_type` above, the default need not compose required
primitives, and it adds no required implementation method; existing implementors keep their
behavior.

`Some(groups)` reports complete, disjoint counts of live notes (`deleted_at` null, any lifecycle
status) in exactly the supplied namespace set, from one backend read snapshot. Notes whose kind
is `message` are never counted. Duplicate namespaces do not multiply counts; an empty set has no
groups. Each observed stored note kind occurs once, preserved exactly. With `annotates`, only
notes that are the source of at least one live `annotates` edge targeting that id are counted,
each once. The method neither resolves nor authorizes the anchor or the namespaces: the caller
does both first, under
[ADR-022's grouped note counts amendment](ADR-022-events-query-surface.md#amendment-grouped-note-counts-2026-12-01-7127).

`SqlNoteStore` obtains the groups with one grouped SELECT over the full namespace set, with the
anchor filter as an existence test over `graph_edges` in the same database, which the graph
store already joins to `notes`. A backend that cannot apply the anchor filter inside the same
snapshot returns `Ok(None)` rather than a partial answer. Delegating stores (`StorageBackend`
and the runtime's policy-enforcing note store) forward the method under the same namespace
authority as `count_notes_in_namespaces`; a delegating store that does not forward it reports
unavailable, and acceptance exercises the forwarded path. Only `Ok(None)` denotes unavailable
reporting; a storage error remains an error. No capability category, schema, vocabulary
validation, namespace authority or backend placement rule changes.
