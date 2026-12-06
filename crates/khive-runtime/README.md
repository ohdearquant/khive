# khive-runtime

Composable Service API used by khive's daemon, MCP server, and CLI: entity/note CRUD,
graph traversal, hybrid search, and curation, plus the pack registration and
verb-dispatch machinery that lets packs (`kg`, `gtd`, `memory`, …) extend the surface.

## Features

- **`KhiveRuntime`** — a cloneable handle wrapping a `khive-db::StorageBackend` with
  namespace-scoped accessors for every storage capability, plus a lazily-configured
  embedder registry
- **`BlobHydrator`** — one store-paired, runtime-shared weighted byte budget for
  bounded, digest-verified whole-blob reads. Its non-cloneable `VerifiedBlob`
  keeps admission until callers finish using the borrowed bytes, and tracked
  supervisors keep native work visible to daemon drain after request cancellation
- **Role-keyed attachments** — main-backend-only record metadata over `ContentRef`,
  atomic entity-plus-role publication, compatibility `content_ref` projection,
  and transactional hard-delete cleanup
- **`VerbRegistry` / `VerbRegistryBuilder`** — registers packs (`PackRuntime` impls),
  an authorization `Gate`, an actor identity, and dispatches verbs by name
- **`PackRuntime` trait** — the object-safe runtime counterpart to `khive-types::Pack`;
  every pack declares handlers, owned entity/note kinds, edge-endpoint extensions, and
  an optional auxiliary `SchemaPlan`
- **Curation** (`EntityPatch`, `NotePatch`, `EdgePatch`, `MergeSummary`,
  `MergeEdgeConflictPreimage`, `MergeEdgePreimage`, `EntityDedupMergePolicy`) —
  update/merge semantics, including reversible natural-key edge-conflict drops, per
  [ADR-014](https://github.com/ohdearquant/khive/blob/main/docs/adr/ADR-014-curation-operations.md)
- **Retrieval objectives** (`RrfFusionObjective`, `VectorSimilarityObjective`,
  `TextRelevanceObjective`, `TemporalRecencyObjective`,
  `AmplifiedDecayAwareSalienceObjective`, …) composed into a `MemoryRecallPipeline`, plus
  `DecayAwareSalienceObjective` for standalone fixed-rate scoring
- **Graph traversal** (`PathNode`) and **validation** (`ValidationRule`,
  `ValidationReport`, `Violation`) for domain-specific graph-shape rules
- **Daemon** (unix only) — `run_daemon`, socket/pid path helpers, and the
  request/response frame types for the persistent `kkernel mcp --daemon` process

## Usage

```rust
use khive_runtime::KhiveRuntime;
use khive_types::namespace::Namespace;

// In-memory runtime with embedding models disabled. Production callers use
// khive-mcp/kkernel's async host builders so legacy V21 attachment cutover is
// completed before any runtime is exposed.
let runtime = KhiveRuntime::memory()?;

// Every read/write is scoped by a NamespaceToken minted through the configured Gate.
let token = runtime.authorize(Namespace::local())?;
let entities = runtime.entities(&token)?; // Arc<dyn khive_storage::EntityStore>
let graph = runtime.graph(&token)?; // Arc<dyn khive_storage::GraphStore>
```

Async callers acquire notes with `runtime.notes_async(&token).await?`. It returns
the same policy-enforcing store as `notes(&token)`, after schema initialization
and any required legacy insertion-sequence repair have finished off the async
worker. A caller may then safely run direct SQL that reads the notes tables.
Concurrent cold acquisitions share the DB initialization gate and its bounded
retry policy. The synchronous accessor remains eager for existing synchronous
callers; hosts still complete the ADR-154 serving schema barrier before readiness.

`recover_entity_indexes` is an explicit Rust maintenance pass for durable unfinished
entity indexes (ADR-014 A7). Its caller supplies an optional synchronous
`EntityIndexMaintenanceAuthority`, finite pass limits, a UTC retry clock, and a
cancellation receiver. The host has selected the actual domain store. The checker
receives its opaque backend-instance identity and the live namespace before
preparation and again after preparation, immediately before the publication
transaction. The writer performs no Gate work: it revalidates equality with the
second authorized namespace, plus source version and pending generation. Recovery
holds no principal or token. Missing binding, denial, and Gate error remain distinct blocked
states; there is no built-in binding or automatic recovery loop.

The pass uses the existing guarded index publisher, preserves per-target retry
state, and returns a continuation even when a bounded page contains only deferred
work. Carry that continuation to the next pass; an empty page is not a completed
backlog. Oversized or unauthorized work remains pending. Unknown writer outcomes
remain typed errors rather than retry or completion claims. Cancellation and the
elapsed budget stop new work while already admitted reads, providers, and writers
settle. Hosts must retain the pass future and resolve providers and derived-index
schemas within their drain contract before enabling a supervised loop. Recovery
uses only an already cached service and never starts cold ambient initialization.
The declared payload budget bounds
pending/source hydration and prepared statements; it is not a provider RSS limit.

`KhiveRuntime::new` is suitable for fresh, exact-current, and in-memory
databases. It deliberately refuses a legacy V20 database that needs verified
application-assisted migration, with `RuntimeError::AttachmentCutoverRequired`;
an embedding host runs `khive_runtime::coordinate_attachment_cutover` over that
database and then constructs the runtime again. When the database holds legacy
moodboard preference models, that call needs a legacy-preference verifier and a
blob hydrator; without them it fails closed and the cutover stays resumable. Official production boot uses the async
`khive_mcp::serve::build_single_backend_runtime` or multi-backend builders and
then `KhiveRuntime::from_prepared_backend`. The infallible `from_backend`
constructor is a low-level assembly seam whose caller must already have
completed V21; it is not a migration or serving entrypoint.

Before any Phase-4b builder is deployed, the Phase-4a GC compatibility build
must converge on every process sharing the database/blob root and all pre-Phase-4a
processes must be drained. Phase 4a leaves V20 schema/data unchanged and only
fail-closes transactional GC unless the database is exact completed V21.
Every Phase-4a application-serving/read-write process must also be quiesced for
cutover, or proven unable to access the database. Only a GC-only worker has
narrow completed-V21 compatibility; start Phase-4b serving after exact-current
topology validation.

Artifact publication uses `create_entity_with_attachments`; the former
single-column `create_entity_with_content_ref` seam is removed. Packs assigned
to a secondary database must call `runtime.core().attachments()` because only
the canonical main database participates in blob GC liveness.

For an already resolved KG origin, a pack can use
`VerbRegistry::neighbors_for_resolved_kg_read_with_entity_kinds` to obtain a window
whose destinations have also been screened on the other configured backends. The
caller verifies the origin and its record-kind scope first; the registry retains
the original token and does not repeat that lookup for every namespace or page
window. The returned scan count includes rows dropped by the destination screen.

`neighbor_scan_for_kg_read` and `neighbor_scan_for_resolved_kg_read` retain screened
rows in `KgNeighborScan`. Callers may inspect its window immutably, then use
`into_prefix` to restrict those fetched rows to a common scan boundary. Arbitrary
caller-supplied rows cannot be compared with a private boundary. A
`NeighborCursorScope` binds the effective page/query parameters, projection,
mailbox view, caller, read namespaces, anchor and runtime/backend instance. Its
scan watermark includes rows dropped by the destination screen; among
unexhausted namespace windows it is the earliest boundary, so a consumer can
avoid skipping another namespace's unseen rows. The consumer still applies the
current mailbox policy before returning hits.

Encrypted continuations last only for the life of the issuing process and its
runtime/backend binding. The format starts with version 1, followed by an
XChaCha20-Poly1305 nonce, encrypted boundary and authentication tag, encoded as
unpadded base64url. No durable key or per-cursor state is stored. A restart,
deploy, changed scope or replaced runtime can invalidate a cursor. The named
`neighbor_cursor_unavailable` refusal tells the client: "This neighbor cursor can
expire when the process restarts or is replaced by a deploy. List again from the
start without after." It is not an instruction to retry the same cursor.
Existing finite visible JSON cursors keep their separate legacy path; encrypted
cursor failures never fall back to interpreting their contents as plaintext.
The kg pack's `neighbors` verb uses these APIs. A limited page that ends at its
scan ceiling returns an encrypted `next_after`, and a full page keeps its
visible JSON cursor; the kg pack README, "Neighbor scan continuations",
describes both.

Packs are composed through the builder, not `KhiveRuntime` directly:

```rust
use khive_runtime::{VerbRegistryBuilder, GateRef, AllowAllGate};
use std::sync::Arc;

let mut builder = VerbRegistryBuilder::new();
builder
    .with_gate(Arc::new(AllowAllGate) as GateRef)
    .with_default_namespace("local");
    // .register(KgPack::new(...))  // any Pack + PackRuntime impl
let registry = builder.build()?;

let result = registry
    .dispatch("search", serde_json::json!({"kind": "entity", "query": "LoRA"}))
    .await?;
```

## Refusal audit provenance

Failed handler dispatches retain their existing `error_class`. When the typed error
establishes the refusing policy, the same audit payload also carries `policy.name`:
`secret_gate`, `remote_namespace_read_only`, `compound_write_budget`,
`storage_capacity_floor`, or `stream_member_immutable`. These identifiers survive
the runtime's error-evidence and storage-write wrappers; they contain no rejected
value, masked excerpt, namespace, volume path, or denial sentence. No `policy.rule`
is emitted: the current public secret-match detector field accepts arbitrary text
and does not establish a validated rule identifier.

Generic handler permission errors, unauthorized errors and refusal receipts do not
identify their policy issuer, so they keep their existing class without a `policy`
field. Registry gate refusals and successful dispatches also have no such field.
This provenance does not change authorization, error replies, write disposition or
the audit persistence rules.

## Architecture

```text
              KhiveRuntime::new(RuntimeConfig)
                        │
              StorageBackend (khive-db)
                        │
     ┌──────────────────┼─────────────────────────────┐
authorize(ns)     entities/graph/notes/…   BlobHydrator / embedder(name)
     │             (khive-storage traits)  (bounded bytes / lattice-embed)
     ▼
NamespaceToken ──── VerbRegistryBuilder::register(pack) × N
                         │
                    VerbRegistryBuilder::build()
                         │
                    VerbRegistry::dispatch(verb, params)
                         │           │
                    Gate::check  first pack whose handlers() match verb
                    (authoritative
                     Deny; errors
                     fail closed)
```

`dispatch` short-circuits to `describe_verb` when `params["help"] == true`, otherwise
resolves the request namespace (explicit `namespace` arg, else the registry default),
checks the `Gate`, and routes to the first registered pack whose `HandlerDef`s cover
the verb. `KhiveRuntime::authorize` mints a `NamespaceToken` whose read-visibility set
defaults to `[ns]`; `authorize_with_visibility` widens it for callers that read across
namespaces (e.g. an agent reading both its own and a shared namespace) while writes
stay pinned to the primary.

## Where this sits

`khive-runtime` sits directly above `khive-db`/`khive-query`/`khive-gate`/`khive-fusion`
and below every pack crate:

```text
types -> score -> storage -> db -> query -> runtime -> pack-kg / pack-gtd / … -> mcp
```

It re-exports the `khive-db` and `khive-gate` types packs need
(`StorageBackend`, `ConnectionPool`, `Gate`, `GateDecision`, `ActorRef`, …) so most
pack crates depend on `khive-runtime` alone rather than reaching past it. Governing
ADRs: pack contract and object-safe dispatch
([ADR-017](https://github.com/ohdearquant/khive/blob/main/docs/adr/ADR-017-pack-standard.md)),
verb surface, visibility and composition
([ADR-023](https://github.com/ohdearquant/khive/blob/main/docs/adr/ADR-023-declarative-pack-format.md)),
dynamic pack loading via self-registration
([ADR-027](https://github.com/ohdearquant/khive/blob/main/docs/adr/ADR-027-dynamic-pack-loading.md)),
pack-scoped backends and per-pack schema
([ADR-028](https://github.com/ohdearquant/khive/blob/main/docs/adr/ADR-028-pack-scoped-backends.md)),
and the authorization gate
([ADR-018](https://github.com/ohdearquant/khive/blob/main/docs/adr/ADR-018-authorization-gate.md)).

## License

Apache-2.0.

## Shared embedding models

Hosts can [share model instances between stores](docs/api/shared-embedding-models.md)
without sharing vector rows or named-vector caches. Fresh construction validates
the destination configuration and index bindings before reusing the source's
provider registry.

## Direct atomic write failures

Stream-batch append and keyed-write plan failures, and note restores that check a
stored supersedes reference, report the failed statement label without its
storage error text. After the transaction owner confirms rollback, one warning
retains the storage cause and failed member index. Expected sequence, version,
fence and namespace refusals keep their existing replies and do not produce
these storage-failure warnings. The ordinary atomic runner retains its existing
logging; direct ledger writes and other typed storage-error paths are unchanged.

## Bounded memory supersede census

`MemoryCensusScope::new(runtime, token).page(cursor)` supplies the internal
read-only consumer boundary for ADR-021 Delta 4. It uses only the token's
resolved readable namespaces. Each page charges at most 1,000 source rows,
endpoint probes, carrier/edge rechecks and lookahead probes. Empty findings can
still carry a continuation. The Memory pack owns the public verb and projection.

Source heads and unfinished prefix scans stay in an authenticated encrypted
continuation bound to the process key, actual runtime/backend, effective caller
and read set. Resume rechecks the live source in its readable namespace before
using its captured reference or endpoints. Carrier version and exact value must
match. The reader finishes a prefix before advancing to the next source ID.
Targets include tombstones; hidden target IDs and namespaces never leave the
reader. Absent and hidden source endpoints share the same `Unreadable` value.

Remote-stamped edges produce `RemoteTarget` evidence containing only the readable
edge ID and namespace. The existing coordinator represents same-backend edges
without a stamp; any stamped route is left to that coordinator. A genuinely
absent local primary target produces separate `LocalDangling` evidence. Present
non-memory targets and memory targets in the edge's namespace or `local` are
excluded. These reads never activate note stores, recall telemetry or schema
maintenance.

The row cap is fixed. State size scales with the authenticated readable namespace
set: one paid source head per namespace and population, with an envelope bound
of 2,048 plus 1,024 bytes per namespace. There is no new namespace-count cap or
silent scope truncation. The process key and AEAD implementation are shared with
neighbor continuations, whose existing version-1 bytes, bindings and restart
refusal remain unchanged.
