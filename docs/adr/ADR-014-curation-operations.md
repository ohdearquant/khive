# ADR-014: Curation Operations

**Status**: accepted\
**Date**: 2026-05-23\
**Authors**: khive maintainers

## Context

A knowledge graph that only grows is incomplete. Agents need to correct names,
refine descriptions, dedupe duplicate entities, retype edges, and remove records
that no longer reflect current understanding. Without curation, a KG accumulates
noise faster than signal.

Curation operations are the runtime-level methods that transform existing records
in-place (or in semantically-aware composite operations like merge). They sit
between primitive storage operations (`upsert_entity`, `delete_edge`) and the
agent-facing verb surface (`update`, `merge`, `delete`).

The curation surface must satisfy:

1. **Patch semantics, not replace.** Updates express intent (change this field)
   rather than forcing fetch-modify-write round trips.
2. **Validation chain.** entity_type, edge endpoint legality, note kind, and
   namespace ownership all validate before persistence. Curation goes through the
   same validation as creation.
3. **Index consistency.** Updates that change indexed fields (name, description,
   content, or other embedding source text) persist the record and then immediately
   await reindexing in the same runtime operation. FTS5 is updated through the text
   store, and vector storage is updated only when an embedding model is configured.
   The shipped update path does not create an outbox or `pending_reindex` record;
   durable retry queues are deferred to a future ADR.
4. **Substrate-aware merge.** Merging two entities rewires their edges. Merging
   two notes rewires their `annotates` edges and `supersedes` chain. Edges
   themselves don't merge.
5. **Single-backend execution.** Curation runs in one backend transaction.
   Cross-backend merge is not supported; it returns an error.
6. **History-preserving where it matters.** Supersession (history-preserving)
   and merge (destructive) are different operations with different semantics.

## Decision

### Data vs view (curation guardrail)

**Data vs view (curation guardrail).** Curation verbs (`update`, `delete`, `merge`) are tools for **deliberate correction** of stored records. They are not mechanisms for hiding stale-but-historical data from query results. The "don't show stale / superseded / non-current info" pattern is always a **view-layer filter** problem — never a reason to delete, mutate, copy, or transfer data. `supersedes` (ADR-002) is the canonical mechanism for marking superseded data without losing it; queries filter superseded records at the view layer. Use curation only when a stored record is actually **wrong** (factual error, schema migration, deduplication), never to clean up "noisy" but historically valid data.

### Five curation verbs, all routed through `update` / `merge` / `delete`

The agent-facing surface from ADR-016 (Request DSL) routes curation through five
verbs:

| Verb                                                    | Substrates         | Effect                           |
| ------------------------------------------------------- | ------------------ | -------------------------------- |
| `update(kind=..., id=..., ...)`                         | entity, edge, note | Patch-style field updates        |
| `merge(kind=..., into_id=..., from_id=..., policy=...)` | entity, note       | Deduplicate two records into one |
| `delete(kind=..., id=..., hard?=...)`                   | entity, edge, note | Soft (default) or hard delete    |
| `link(source_id=..., target_id=..., relation=...)`      | edges              | Create or replace a typed edge   |
| `get/list(kind="edge", ...)`                            | edges              | Inspect existing edges           |

Edges have no `merge` operation. Two edges sharing the same
`(namespace, source, target, relation)` are deduplicated at insert time by the
unique-triple constraint (ADR-002 symmetric canonicalization + ADR-009 upsert
semantics). Edge curation is `update_edge` + `delete_edge`.

`link` preserves replacement semantics for an already-live natural-key row:
the incoming weight and metadata replace the stored values and the response
reports `mutation="updated"`. It never resurrects a tombstone implicitly.
Callers must pass `resurrect=true`, which reports `mutation="resurrected"`;
omission refuses without modifying the tombstone. A new row reports
`mutation="created"`. These dispositions are determined in the storage write
transaction, not reconstructed by a post-write lookup.

### Patch-style updates

Entity, edge, and note updates use patch semantics. Only `Some(_)` fields modify
state; absent fields are unchanged. The `description` field uses
`Option<Option<String>>` to distinguish "leave unchanged" from "clear":

```rust
pub struct EntityPatch {
    pub name: Option<String>,
    pub description: Option<Option<String>>,
    pub entity_type: Option<Option<String>>,
    pub properties: Option<Value>,
    pub tags: Option<Vec<String>>,
}

pub struct EdgePatch {
    pub relation: Option<EdgeRelation>,
    pub weight: Option<f64>,
    pub properties: Option<Value>,
}

pub struct NotePatch {
    pub name: Option<Option<String>>,
    pub content: Option<String>,
    pub salience: Option<Option<f64>>,
    pub decay_factor: Option<Option<f64>>,
    pub properties: Option<Value>,
    pub kind_status: Option<String>,
}
```

For `properties`, shipped update semantics are a top-level merge with patch values
winning at patched keys. Top-level keys absent from the patch are preserved; if a
patched key contains a nested object, that nested value replaces the previous value
at the same key rather than recursively merging. To remove a property key, the
caller must pass a complete `properties` JSON object reflecting the desired
post-state (or use a future `unset` mechanism). For `tags`, semantics are
**replace**: `Some(vec)` sets tags to exactly `vec`.

The MCP JSON wire layer translates `null` → `Some(None)` (clear) and absent key →
`None` (leave alone). Tests in `khive-mcp` cover the boundary mapping.

### Validation chain on updates

`update_entity` runs through the same validation chain as `create_entity`:

```text
1. Fetch existing record from storage.
2. Verify namespace ownership (NamespaceToken comparison, ADR-007).
3. Apply patch fields.
4. If entity_type changed:    normalize via EntityTypeRegistry (ADR-001).
5. If kind changed:           reject — kind is immutable on entities.
6. Persist via upsert_entity.
7. If indexed fields changed: re-index FTS5 + vector store.
```

`update_edge` validates:

```text
1. Fetch existing edge from storage.
2. Verify namespace ownership.
3. Apply patch fields.
4. If relation changed: validate new (source_kind, relation, target_kind) endpoint
   triple against ADR-002 base rules + pack-registered rules (ADR-017, Pack Standard `const EDGE_RULES`).
5. Persist via upsert_edge with DO UPDATE semantics (ADR-009).
```

`update_note` validates:

```text
1. Fetch existing note from storage.
2. Verify namespace ownership.
3. Apply patch fields.
4. If kind_status changed: validate transition against NoteKindSpec lifecycle
   (ADR-004, e.g., GTD's inbox→next→active→done).
5. If kind changed: reject — kind is immutable on notes.
6. Persist via upsert_note.
7. If content changed: re-index FTS5 + vector store.
```

Validation failures return descriptive errors with the offending field, expected
values, and the rejection reason. Storage is never partially mutated on
validation failure — the runtime validates before any storage call.

### Index consistency

When `update_entity` or `update_note` changes indexed fields (name, description,
content), the runtime persists the record and then immediately re-indexes FTS5
and vector storage in the same awaited runtime operation. The reindex uses the
authorized namespace token for the record path to prevent cross-namespace pollution.
Property-only or tag-only updates skip reindexing because v1 does not index
properties or tags as FTS body content.

### `EntityDedupMergePolicy`: the entity merge strategy

Entity merge has its own policy enum, deliberately named `EntityDedupMergePolicy`
to avoid collision with KG versioning's `SnapshotMergeStrategy` (ADR-010):

```rust
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EntityDedupMergePolicy {
    /// Default. `into` values win on conflict. Tags are unioned. Properties from
    /// `from` fill in keys that `into` doesn't have.
    #[default]
    PreferInto,
    /// `from` values win on conflict.
    PreferFrom,
    /// Deep-merge: object properties merge recursively. Scalar conflicts go to `into`.
    Union,
}
```

The two `MergeStrategy` names previously used (curation merge and snapshot merge)
now live in different namespaces with explicit names. No naming overload between
substrate dedup and graph versioning.

### `content_strategy`: description merge is independent of `policy` (amendment, #778/#814)

`policy` (`EntityDedupMergePolicy`) governs `name`, `properties`, and `tags`.
Description merge is governed by its own parameter, `content_strategy`
(`ContentMergeStrategy`, defined in ADR-039 for note merge and shared here):

```rust
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ContentMergeStrategy {
    /// Default. Concatenates `into`'s and `from`'s descriptions with a
    /// `\n\n---\n\n` separator. Lossless — the only default that never
    /// discards content.
    #[default]
    Append,
    /// Keeps `into`'s description unchanged; `from`'s description is discarded.
    PreferInto,
    /// Replaces `into`'s description with `from`'s description.
    PreferFrom,
}
```

`content_strategy` is selected directly — it is **not** derived from `policy`.
An explicit `content_strategy=prefer_from` takes effect even when `policy`
stays at its default `prefer_into`, and vice versa: the two parameters are
independently settable, matching the note-merge design in ADR-039.

### `merge_entity` semantics

`merge_entity(namespace, into_id, from_id, policy, content_strategy, dry_run)`:

```text
1. Resolve namespace via NamespaceToken (ADR-007).
2. Open BEGIN IMMEDIATE transaction on the backend.
3. Read both entities; verify both alive (deleted_at IS NULL) and same namespace.
4. Verify both on the same backend (cross-backend → CoordinatorError::Unsupported).
5. Collect all edges incident to from_id (outbound + inbound, deduped by edge id).
6. For each edge:
   a. Rewire endpoints: source_id == from_id → into_id; target_id == from_id → into_id.
   b. If rewire produces a self-loop: drop the edge.
   c. Otherwise, probe the unique triple `(namespace, source, target, relation)`.
      With no collision, update the edge in place. With a collision, retain the
      existing row unchanged and hard-delete the incoming duplicate.
   d. Before a collision delete, capture the complete incoming edge row and every
      incident edge the hard-delete cascade will remove. Cascade recursively so an
      annotation of an annotation cannot be left dangling. Preserve those preimages
      in the synchronous summary and merge audit event.
7. Merge entity fields:
   - name:        per `policy`
   - description: per `content_strategy` (independent of `policy` — see above)
   - properties:  per `policy` (deep-merge for Union; key-add for PreferInto;
                  full-override for PreferFrom)
   - tags:        always unioned
   - entity_type: per policy (validated via EntityTypeRegistry)
8. Upsert merged into entity. Re-index FTS5 + vector store.
9. Tombstone from entity: set deleted_at = now(), merged_into = into_id,
   merge_event_id = (emit MergeEvent id). Remove from FTS5 + vector store.
   The entity row is NOT hard-deleted; it carries merged_into provenance.
10. Commit transaction.
11. Emit MergeEvent for audit trail (entity_merged event with into_id, from_id,
    edges_rewired count, policy, content_strategy). Skipped when `dry_run` is true.
```

`dry_run=true` short-circuits all writes in step 6 (edge rewire), step 8 (upsert +
reindex), step 9 (tombstone), and step 11 (event emission) — it is a read-only
preview. `edges_rewired` in the returned summary is still accurate: it counts the
edges that _would_ be rewired, computed without writing.

Returns:

```rust
pub struct MergeSummary {
    pub kept_id: Uuid,
    pub removed_id: Uuid,
    pub edges_rewired: usize,
    pub edges_contract_skipped: usize,
    pub edge_conflict_preimages: Vec<MergeEdgeConflictPreimage>,
    pub properties_merged: usize,
    pub tags_unioned: usize,
    pub content_appended: bool,
    pub dry_run: bool,
}
```

#### Reversible edge-conflict resolution (amendment, #1463)

A natural-key collision does not merge weights or metadata: doing so would invent
a value neither edge asserted. The existing row survives unchanged, while the
incoming row is removed. Before that destructive step, the runtime captures its
full stored state: id, namespace, endpoints, relation, weight, metadata, storage
timestamps, deletion state, and target-backend stamp. The preimage also names the
surviving edge id. This applies ADR-101's accepted full-preimage rule for destructive
merge steps to the direct curation path; the runtime shape additionally retains the
storage-only target-backend stamp needed for exact restoration.

An edge is a legal `annotates` target under ADR-002. Therefore a raw conflict-row
delete can leave an annotation pointing at a missing edge. The conflict path uses
the accepted hard-edge-delete cascade instead: it recursively captures and removes
every row incident to the dropped edge, including already-soft-deleted annotations.
Those rows are stored as `incident_edge_preimages` under the conflict entry, in
root-to-leaf order, so restoring the dropped edge followed by that list reconstructs
the destroyed subgraph. `dry_run=true` computes the same preimages without deleting
anything.

Merge operations keep their separate transaction boundary: SQL/FTS changes happen
inside the backend transaction, while vector re-insert for the retained record is
awaited after the SQL transaction commits because embedding generation is async and
cannot run inside `BEGIN IMMEDIATE`. The shipped code does not persist an outbox or
`pending_reindex` retry record; callers may retry idempotent reindex operations when
exposed, and durable retry is deferred.

`force=true` suspends the entity merge safety floor. It is a privileged argument: the
authorization decision belongs to the gate, which receives the call's arguments, and ADR-018
Amendment 5 states the rule, what it binds, and the audit marker the merge event carries when
a caller uses it.

### `merge_note` semantics

Note merge follows the same structure with substrate-specific rules. Notes are
tombstoned (not hard-deleted) on merge — the merged-away note remains as a
tombstone row with provenance metadata, consistent with the note retention model
(NoteStatus state machine).

```text
merge(kind="note", from_id, into_id):
  1. Load from_id and into_id under &NamespaceToken
  2. Validate same note_kind compatibility (or policy-allowed cross-kind)
  3. Apply merged content on into_id
  4. Atomically re-point edges from from_id to into_id
  5. Tombstone from_id with merged_into=into_id and merge_event_id
  6. Emit NoteMerged event
```

The tombstone model:

```rust
pub struct Tombstone {
    pub deleted_at:     Timestamp,
    pub deleted_by:     ActorRef,
    pub merged_into:    Option<Uuid>,
    pub merge_event_id: Uuid,
    pub reason:         TombstoneReason,
}
```

After a successful merge, `from_id` has `status = deleted`, `deleted_at` set to
the merge timestamp, and `properties["_merged_into"]` = `into_id`. The record
is NOT removed from storage. This preserves recovery options and audit trails
for authored content.

Different-kind merge (e.g., observation + insight) is rejected. If an agent
genuinely needs to consolidate notes of different kinds, they create a new note
of the appropriate kind and `supersedes` both.

### Hard-delete is a separate purge op

Hard-delete is NOT the merge default. `merge` produces tombstones. An explicit
administrative `purge(id=..., kind=..., policy=...)` op handles true hard-delete
and is governed separately by ADR-018 (authorization gate). To permanently
remove a tombstoned note after merge, the caller explicitly calls
`delete(kind="note", id=from_id, hard=true)`.

### Soft vs hard delete

Default delete is **soft** for entities and notes (sets `deleted_at` timestamp).
Hard delete is opt-in via `hard: true`:

```text
delete(kind="entity", id="...", hard=true)
delete(kind="note",   id="...", hard=true)
delete(kind="edge",   id="...")                    # edges are always hard
```

Soft delete:

- Sets `deleted_at = now()` on the record.
- Removes from FTS5 (search results don't include soft-deleted records).
- Removes from vector store (vector search doesn't return soft-deleted records).
- Leaves edges in place; edge queries filter by alive endpoints in the runtime.

Hard delete:

- Removes the row from storage.
- Cascades to incident edges (edges become orphans if endpoints are hard-deleted;
  the runtime filters orphans on read).
- Removes from FTS5 and vector store.
- Cross-backend cascade follows ADR-009's `_cross_backend_wal` design.

Edges have no soft-delete state. `delete(kind="edge")` is always hard. Edges
don't carry identity worth recovering — if an edge was wrong, recreate it.

### Cross-backend constraints

Per ADR-009 (S20), cross-backend `merge_entity` and `merge_note` return
`CoordinatorError::CrossBackendUnsupported` with the constraint message. Both
records must reside on the same backend. This applies in v1 and v2.

If the caller needs to consolidate entities that span backends, the workflow is:

1. Copy one entity to the other's backend (manual or via future relocation ADR).
2. Run `merge_entity` on the single backend.

Edge curation (`get_edge`, `update_edge`, `delete_edge`) supports cross-backend
edges through the SubstrateCoordinator (ADR-003, ADR-029). An edge's
namespace and endpoints uniquely identify it; the coordinator resolves which
backend owns the edge before dispatching.

### Edge CRUD

Edge curation is symmetric to entity curation, minus the merge operation:

```rust
async fn get_edge(&self, namespace: &str, edge_id: Uuid) -> RuntimeResult<Option<Edge>>;

async fn list_edges(
    &self, namespace: &str, filter: EdgeListFilter, limit: u32,
) -> RuntimeResult<Vec<Edge>>;

async fn update_edge(
    &self, namespace: &str, edge_id: Uuid, patch: EdgePatch,
) -> RuntimeResult<Edge>;

async fn delete_edge(&self, namespace: &str, edge_id: Uuid) -> RuntimeResult<bool>;

async fn count_edges(
    &self, namespace: &str, filter: EdgeListFilter,
) -> RuntimeResult<u64>;
```

`EdgeListFilter` supports the common cases: `source_id`, `target_id`, relations
(as `Vec<EdgeRelation>`), weight range. The filter is index-friendly (source +
relation, target + relation are both indexed in `graph_edges`).

### Audit trail via events

Every curation operation emits an event to `EventStore`:

```text
update_entity → entity_updated  { id, namespace, changed_fields }
update_edge   → edge_updated    { id, namespace, changed_fields }
update_note   → note_updated    { id, namespace, changed_fields }
merge_entity  → entity_merged   { into_id, from_id, policy, edges_rewired, edges_contract_skipped, edge_conflict_preimages }
merge_note    → note_merged     { into_id, from_id, policy, edges_rewired, edges_contract_skipped, edge_conflict_preimages }
delete_entity → entity_deleted  { id, namespace, hard }
delete_edge   → edge_deleted    { id, namespace }
delete_note   → note_deleted    { id, namespace, hard }
link (create) → link_created    { id, namespace, mutation, source_id, target_id, relation, weight, metadata }
link (replace/resurrect) → edge_updated { id, namespace, mutation, source_id, target_id, relation, weight, metadata, previous }
```

Events carry the actor (from `NamespaceToken.principal_id`) and the timestamp.
This provides an audit trail without requiring callers to manage history
explicitly. Storage of events is governed by ADR-038.

### Property unset and edge property updates

`v1` does not support `unset(key)` as a first-class operation. To remove a key
from `properties`, the caller passes the desired post-state object. A future
extension may add explicit unset semantics if a concrete use case justifies it.

`update_edge` patches `relation`, `weight`, and `properties`. The original ADR-014
restricted edge updates to relation+weight; this rewrite expands to
properties for symmetry with entities. Edge properties remain free-form JSON.

## Rationale

### Why patch semantics?

A patch ("change this field") expresses intent directly. Replace semantics
("here's the new full state") force the agent to fetch first, modify
client-side, then send the full record back — costing a round trip and risking
lost updates if the agent's snapshot is stale. Patch lets the agent reason about
changes rather than full states.

### Why rename `MergeStrategy` to `EntityDedupMergePolicy`?

Two distinct operations use "merge" in khive: substrate-level entity/note
deduplication, and graph-versioning snapshot merge. Both had types named
`MergeStrategy` in the codebase. Renaming to `EntityDedupMergePolicy` (this ADR)
and `SnapshotMergeStrategy` (ADR-010) eliminates the collision. The name reflects
intent: this policy controls how duplicate entities are deduped.

### Why no edge merge?

Edges aren't dedup candidates the way entities are. Two edges that share
`(namespace, source, target, relation)` are inherently the same edge — the
unique triple constraint enforces this at the storage layer. Edge weights,
properties, and metadata don't carry the kind of identity that warrants merging.
If a caller wants to consolidate two edges, they update one and delete the
other; or rely on `upsert_edge` deduplication.

### Why one-backend-only merge?

Cross-backend merge requires coordinated updates to entities, edges, FTS5
indexes, and vector indexes across multiple SQLite files — none of which can
participate in a single atomic transaction. Without atomicity, partial failure
leaves the KG in an inconsistent state that's hard to recover from. The
constraint is documented and surfaced as a typed error so callers know how to
work around it.

### Why audit trail via events?

Curation operations are state changes that humans and other agents need to be
able to inspect. Putting the audit trail in `EventStore` reuses the existing
append-only substrate and keeps the curation API simple. Callers that don't
need the audit can ignore the event stream; callers that do need it (e.g.,
replay, anomaly detection) query `EventStore` directly.

### Why soft delete by default?

In a research KG, most "deletes" are mistakes the agent wants to undo later
("oh, this entity was actually right after all"). Soft delete preserves
recoverability at low cost (one timestamp column, one filter clause on read).
Hard delete is opt-in for the cases where the caller knows the record should
not be recoverable.

Edges are exempt — they don't carry identity worth recovering. An edge gone
wrong is recreated, not undeleted.

### Why kind is immutable on update?

Changing an entity's kind from `concept` to `document` would change the legal
edge endpoint set (ADR-002, ADR-017 Pack Standard `EDGE_RULES`), invalidate `entity_type` (which is
kind-scoped per ADR-001), and require revalidating every incident edge.
Effectively it's a delete + recreate. Forcing the agent to do it explicitly
keeps the curation API honest.

Same logic for note kind. To "change" a note's kind, supersede it with a new
note of the right kind.

## Alternatives Considered

| Alternative                                                          | Why rejected                                                                         |
| -------------------------------------------------------------------- | ------------------------------------------------------------------------------------ |
| Wholesale PUT (full replace) on `update_entity`                      | Forces fetch-modify-write; lost-update races. Patch wins.                            |
| Auto-merge via embedding similarity                                  | Wrong calls are unfixable; ambiguous policy. Curation must be explicit.              |
| `set_property(key, value)` / `unset_property(key)` as separate verbs | Surface bloat; wholesale `properties` patch covers the common case.                  |
| Soft-delete for edges                                                | Edges don't carry recoverable identity. Symmetry not worth the query complexity.     |
| Same name (`MergeStrategy`) for entity merge and snapshot merge      | Collision causes confusion; rename to intent-specific names.                         |
| Cross-backend `merge_entity` with eventual consistency               | No atomicity; partial failure modes are hard to reason about. Return error in v1+v2. |
| Mutable kind                                                         | Equivalent to delete + recreate; better expressed as such.                           |
| Curation operations bypass validation                                | Reintroduces the failure modes ADR-001/002 fix. Curation must validate.              |
| No audit trail                                                       | Operations on shared state need history. Events are the right substrate.             |

## Consequences

### Positive

- Patch semantics match agent intent; no fetch-modify-write round trips required.
- Validation chain ensures `entity_type`, edge endpoints, and note kinds are
  always consistent after curation.
- Index consistency: FTS5 re-indexed in-transaction; vector reindex awaited after the SQL
  transaction (no durable outbox/`pending_reindex` in shipped code; durable retry
  deferred to a future ADR).
- Naming clarity: `EntityDedupMergePolicy` vs `SnapshotMergeStrategy`.
- Single-backend merge constraint is surfaced as a typed error; callers know
  exactly what's unsupported.
- Audit trail via `EventStore` reuses existing substrate.
- Soft delete + hard delete distinction matches recoverability needs.

### Negative

- Curation requires a `NamespaceToken` per call. Same overhead as any
  namespace-scoped operation.
  Mitigated: the token is pass-by-ref; cost is negligible.
- Cross-backend merge unsupported. Callers must relocate before merging.
  Mitigated: documented constraint; relocation is a future ADR.
- Vector re-indexing happens post-transaction (because embedding is async). If
  it fails, the entity is correct but the vector index is stale.
  Mitigated: failure is logged; idempotent retry mechanism via `reindex_entity`.
- No `unset_property` verb in v1. Removing keys requires full `properties`
  replacement.
  Mitigated: rare in practice; can extend later if needed.

### Neutral

- Edge soft-delete is provided. A later `link` with the same natural key does
  not reverse it unless the caller explicitly passes `resurrect=true`.
- Note merge requires same-kind. Different-kind merging is expressed via
  supersession.
- The verb-dispatch surface (ADR-016) routes `update/merge/delete` through the
  `kind` discriminant; this ADR specifies semantics per kind.

## Implementation

- `crates/khive-runtime/src/curation.rs`: `update_entity`, `merge_entity`,
  `update_edge`, `merge_note` (new), `update_note` (new).
- `crates/khive-runtime/src/operations.rs`: `get_edge`, `list_edges`,
  `delete_edge`, `count_edges`, `delete_entity`, `delete_note`.
- `crates/khive-runtime/src/curation.rs` and `crates/khive-runtime/src/operations.rs`: each
  curation event is appended inline by the operation that writes it (`EntityUpdated`,
  `EntityMerged` and `NoteMerged` in `curation.rs`; `EdgeUpdated`, `EntityDeleted`,
  `NoteDeleted` and `EdgeDeleted` in `operations.rs`); there is no separate event-helper module.
- `EntityDedupMergePolicy` type lives in `khive-runtime` (curation policy, not a
  substrate type).
- Cross-backend merge guard: SubstrateCoordinator checks that
  `into_id` and `from_id` resolve to the same backend; returns
  `CoordinatorError::CrossBackendUnsupported` otherwise.

### Public curation DSL uses `kind`, not `substrate`

The public curation DSL uses `kind` as the discriminator across `create`,
`list`, `search`, `update`, `delete`, and `merge`. `substrate` is the
lower-level resolved storage family (entity / note / event / pack-owned backend)
and is internal to the registry — never a public DSL parameter.

```text
merge(kind="note",    from_id=..., into_id=...)
merge(kind="entity",  from_id=..., into_id=...)
merge(kind="concept", from_id=..., into_id=...)  # granular kind; resolves to entity substrate
merge(kind="task",    from_id=..., into_id=...)  # granular kind; resolves to note substrate
```

The registry maps each granular `kind` to its storage substrate and owning pack
internally via `KindResolution { substrate, granular_kind, owner }`. Callers
never specify `substrate` directly.

## References

- ADR-001: Entity Kind Taxonomy — entity_type validation via EntityTypeRegistry.
- ADR-002: Edge Ontology — 15 base relations, endpoint legality. (Amended by ADR-055: current total is 17.)
- ADR-004: Substrate Observables — Note kind_status lifecycle validation.
- ADR-005: Storage Capability Traits — `EntityStore`, `GraphStore`, `NoteStore`,
  `EventStore`, `VectorStore`, `TextSearch` are the primitives curation composes.
- ADR-007: Namespace — `NamespaceToken` for namespace enforcement.
- ADR-009: Backend Architecture — `upsert_edge` DO UPDATE semantics; cross-backend
  cascade constraints.
- ADR-010: KG Versioning — `SnapshotMergeStrategy` (the other "merge" in khive).
- ADR-013: Note Kind Taxonomy — supersession via edge for cross-kind transitions.
- ADR-016: Request DSL — verb surface that exposes curation to agents.
- ADR-101: KG Change-Set Model — full preimages for destructive merge operations.
- ADR-038: Events — event substrate for audit trail.

## Amendment — Refusable stale-snapshot curation (#1753)

This amendment qualifies the following accepted text:

> “**Patch semantics, not replace.** Updates express intent (change this field) rather than
> forcing fetch-modify-write round trips.”

and the update validation steps:

> “6. Persist via upsert_entity.”

> “5. Persist via upsert_edge with DO UPDATE semantics (ADR-009).”

### Decision

Curation updates retain patch semantics, validation, property merging, tag replacement, edge
relation validation, and index-maintenance behavior. The persistence failure mode changes for a
caller whose patch was derived from a stale full-row snapshot: the caller receives a distinct
optimistic-concurrency conflict instead of silently overwriting the newer row.

For the eight production-graph sites in scope, a full-row replacement carries the revision read
before patch application into the shared guarded store operation. The operation succeeds only if
the row still has that revision and deletion state and the replacement revision strictly advances
it. A conflict performs no curation update; the caller must fetch current state and explicitly
choose whether to reapply, merge, or abandon the requested patch. A stale full row is never
blindly retried, and the write queue is not treated as a substitute for this guard.

The patch is still interpreted exactly as documented: entity properties are merged at the top
level with patch values winning, nested objects at patched keys are replaced rather than
recursively merged, and tags are replaced when supplied. Edge properties retain their documented
wholesale replacement semantics (`docs/adr/ADR-014-curation-operations.md:80-101`; edge write
application at `crates/khive-runtime/src/operations.rs:5701-5704`). A guarded refusal changes the
failure mode, not these patch semantics. Merge policy, description `content_strategy`, edge
natural-key handling, validation ordering, audit meaning for successful operations, and
post-transaction reindex behavior are not changed. In particular, this amendment does not change
merge behavior; it makes stale curation updates refusable.

### Current behavior being corrected

The entity curation preparation reads the entity, applies the patch, and regenerates its revision
(`crates/khive-runtime/src/curation.rs:852-903`); the current write then calls the unguarded
`upsert_entity` (`crates/khive-runtime/src/curation.rs:918-928`). The non-symmetric edge curation
likewise reads the edge and applies the patch (`crates/khive-runtime/src/operations.rs:5662-5704`)
before calling unguarded `upsert_edge` (`crates/khive-runtime/src/operations.rs:5811-5816`).
Those paths are the full-row stale-snapshot cases addressed here.

The existing note curation path is already refusable: it rechecks the snapshot and calls
`replace_note_if_unchanged`, refusing a changed row rather than persisting stale derivations
(`crates/khive-runtime/src/curation.rs:1587-1623`). This amendment does not weaken or replace that
behavior.

### Caller contract

Callers of the affected curation operations must handle the typed conflict response as a normal
concurrency outcome. They must not interpret it as proof that the record never existed, and they
must not resubmit the stale full row without a fresh read. A caller that wants a merged result must
read the current record, recompute the documented patch or merge from that state, and submit the
new revision as a new guarded attempt.

The conflict travels on the existing error taxonomy rather than a new one. A refused write returns
`ErrorKind::Conflict`, which serializes as `kind: "conflict"` and carries HTTP status 409. That
taxonomy is closed, so the value is stable across versions and both in-process and over-the-wire
callers may branch on it directly rather than parsing message text. This is why the wire surface is
unchanged: the distinction a caller needs already existed, and no new error kind is added. Note that
the guarded entity and edge paths reach it through `KhiveError::conflict`, not through
`StorageError::Conflict`, which the note path used; a reader searching only for the latter will
conclude no typed conflict is produced.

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

### Rejected alternatives

The following do not satisfy the curation contract and are rejected:

- Relying only on the write queue, because the entity store's writer-task routing
  (`crates/khive-db/src/stores/entity.rs:182-205`) is separate from its entity reader
  (`crates/khive-db/src/stores/entity.rs:726-742`) and therefore does not protect the read
  snapshot that produced the replacement.
- Blind retry of a stale row, because it converts a detected conflict back into a silent
  last-writer-wins overwrite.
- Unconditional `SET properties = ?` for a document race, because a complete stale document can
  still erase a concurrent change even when the SQL is described as a patch.

No open design question remains within this curation amendment. The intended patch and merge
semantics remain fixed; only stale full-row persistence becomes explicitly refusable.

## Amendment — Merge event committed with the merge (#3262)

**Status**: Accepted (2026-09-25)

This amendment qualifies steps 9 to 11 of `merge_entity` semantics, step 6 of `merge_note`
semantics, and the transaction-boundary paragraph after "Reversible edge-conflict resolution". The
accepted text above is left as written until it is accepted.

### Context

The accepted steps read "10. Commit transaction." and then "11. Emit MergeEvent for audit trail ...
Skipped when `dry_run` is true", and the edge-conflict paragraph says the preimages are kept so that
"restoring the dropped edge followed by that list reconstructs the destroyed subgraph". The
transaction-boundary paragraph defers durable retry for the post-commit vector re-insert only.

In `crates/khive-runtime/src/curation.rs`, `merge_entity_with_validation` mints `merge_event_id`
before the transaction, writes it into the tombstone inside the transaction, commits, runs
`reindex_entity_with_plan` (which returns early on error), and only then builds the `EntityMerged`
payload holding `self_loop_edge_preimages` and `edge_conflict_preimages` and appends it with
`append_event`. The note merge appends `NoteMerged` after its commit the same way, before its reindex.
The event payload is the only durable copy of those preimages. A process exit, or for the entity
merge a reindex or append error, between the commit and the append leaves the merge applied, the
tombstone naming an event that does not exist, and the hard-deleted edges unrecoverable (#3262).

### Decision

The `EntityMerged` or `NoteMerged` event row, keyed by the pre-minted `merge_event_id` and carrying
the preimages, is inserted inside the merge's own backend transaction, with the namespace and actor
stamping the event store applies on append. The merge commits only if that insert succeeds; if the
insert fails, the merge rolls back and the caller receives the error. `dry_run` writes no event, as
now. The vector re-insert stays after commit, as the transaction-boundary paragraph says.

This is consistent with [ADR-170](ADR-170-events-daemon-split.md): plain `append_event` rows already
stay on the domain store ("Plain appends (`append_event`/`append_events`) stay on the domain store
unchanged"), trait reads merge both stores, and its compliance note says an audit class with non-loss
requirements "must ride the domain store's transaction". A merge event whose payload is the only copy
of destroyed rows is such a class.

### Alternatives considered

- Keep the post-commit append and add a durable outbox row written inside the transaction, replayed
  idempotently by `merge_event_id`. It closes the window too, with a second table, a replay path and
  a period in which the preimages exist only in the outbox.
- Keep the post-commit append and make its failure non-fatal. That fixes the reported error but not
  the loss (#3219 names the crash window as out of its reach).

### Consequences

- A new caller-visible failure: an event insert failure aborts the merge instead of following a
  committed one.
- The tombstone's `merge_event_id` always names an existing event.
- #3219's lost-event case after a reindex error no longer arises for the event. Reporting a
  post-commit reindex error on the summary (`post_commit_reindex_error`) instead of failing a
  committed merge, as the note merge already does, remains compatible with this amendment.
- Acceptance: with a file-backed store, a process that exits right after the merge commits leaves an
  event whose id equals the tombstone's `merge_event_id` and whose payload holds the dropped self-loop
  edge's preimage, for an entity merge and for a note merge; control, an exit before the commit leaves
  neither the merge nor the event.

### Refs

#3262, #3219, #3174.

## Amendment 6: Link mutation and lifecycle event commit together (#3675)

**Status**: Accepted (2026-09-30)

This amendment qualifies this record's "Audit trail via events" section for the four link
paths below. It retains the accepted natural-key replacement, explicit resurrection,
transaction-observed disposition and event payload rules.

### Context

`KhiveRuntime::link_observed`, `link_with_target_backend_observed`, `link_many_observed` and
`link_commit_annotation_if_absent` commit their graph write before calling
`append_link_mutation_event` (`crates/khive-runtime/src/operations.rs`). An append failure
returns an error while the edge is already live. Retrying an upsert reports `Updated` and
emits `EdgeUpdated`; retrying the create-only commit annotation reports `ExistingLive` and
emits nothing. Neither retry records the lost `LinkCreated`. A later batch append failure
can leave every edge committed with only a prefix of its events.

The request-atomic link path already includes the mutation and event in one unit
(`crates/khive-runtime/src/atomic_prepare.rs`). ADR-099's accepted canonical-parity rule
does not extend that stronger event boundary to these four canonical paths. The accepted
merge-event amendment above provides the corresponding single-backend precedent.

### Decision

For each of these four paths, the source backend's edge mutation, its lifecycle event row
and all derived `event_observations` rows form one writer transaction:

| Path                                | Transaction contents                                                                       |
| ----------------------------------- | ------------------------------------------------------------------------------------------ |
| `link_observed`                     | Guarded observed edge upsert and its lifecycle event/projection                            |
| `link_with_target_backend_observed` | Observed edge upsert and its lifecycle event/projection on the source backend              |
| `link_many_observed`                | Every observed edge write and every lifecycle event/projection in the batch                |
| `link_commit_annotation_if_absent`  | Guarded create-only annotation and its `LinkCreated` event/projection, only when `Created` |

The transaction commits only after every required edge, event and projection write
succeeds. An event append or observation insert failure rolls back its edge mutation;
for a new edge, that edge is absent afterwards. An edge-write failure leaves no lifecycle
event or observation for that attempted mutation. A later event/projection failure in
`link_many_observed` rolls back earlier edges, events and observations as well as the
failing row. Failed replacement and resurrection attempts leave their exact prior edge
rows intact. Return the failure after the transaction owner has established its outcome;
retry is safe after confirmed rollback. Existing writer outcome-unknown reporting still
applies when commit or rollback cannot be established.

For `link_with_target_backend_observed`, only the source backend participates in this
transaction. The target backend's state is explicitly outside this atomic unit and
remains unchanged. Endpoint location and validation remain the coordinator's responsibility;
this decision does not make remote endpoint validation transactional with the source
write or claim cross-backend atomicity. The persisted edge keeps its existing
`target_backend` stamp.

The event kind and payload are built from the result observed inside that same graph
transaction: `Created` emits `LinkCreated`; `Updated` and `Resurrected` emit `EdgeUpdated`
with the existing preimage. Capture `EventAttribution` from the sealed `NamespaceToken`
before writer admission and stamp through that helper, preserving namespace, actor and
operation attribution. Persist through the existing event insertion/projection engine,
with ADR-041 Amendment A4's endpoint kinds, positions, historical decoding defaults and
event-endpoint omission unchanged. The lifecycle event stays in the source domain store;
it is not dispatched to a separate audit lane or a deferred append queue.

A graph refusal writes no link mutation event or observation. This includes a missing
endpoint, a tombstone without `resurrect=true`, or a failed commit-note/project/cursor
guard. `ExistingLive` and `Tombstoned` annotation outcomes change no edge and emit no
event. After a rolled-back annotation attempt, a successful retry creates one edge and
one `LinkCreated`; a subsequent `ExistingLive` retry emits no second event. Normal live
upserts retain their accepted replacement semantics and emit their corresponding update
event.

### Internal composition seam

Introduce an internal transaction-enlisted graph composition seam that opens no
transaction of its own. It reuses the existing `observed_edge_upsert`,
`observed_edge_batch_upsert` and `conditional_commit_annotation_insert` engines in
`crates/khive-db/src/stores/graph.rs`, including their endpoint, natural-key, tombstone and
cursor guards. The transaction owner composes those engines with the existing
`append_event_in_transaction` or `event_insert_statements` event engine and commits once.
Do not copy their classification or SQL into an independent runtime implementation.
Event generation uses the transaction-observed result, and a batch result-count mismatch
must fail before commit.

Use the existing WriterTask and compatibility transaction owners with the same outcome
on file-backed and in-memory storage. Work under the writer transaction remains bounded,
SQL-only and suspension-free under ADR-067/ADR-099; it performs no endpoint network lookup,
embedding, filesystem work or nested asynchronous store dispatch. This amendment adds no
agent-facing verb, GraphStore trait contract, schema or `EventKind`; raw storage writes
outside these four runtime paths do not gain automatic lifecycle events.

### Alternatives considered

- Keep the separate append and reconcile missing events later: rejected. Reconciliation needs a detector for mutations whose event never landed and an event-identity rule that tells a re-appended event from a duplicate, and with both in place it still gives only eventual agreement between a mutation and its event, a weaker invariant than one source-backend commit boundary.

### Acceptance and controls

1. For **each of the four paths**, start with a valid new-edge fixture and force the
   lifecycle event insert to fail after the graph DML has run. Require the injected
   diagnostic, an absent new edge afterwards, and zero event/observation rows for that
   attempt. Remove the fault and retry: `Created`, one persisted edge, one `LinkCreated`
   and its complete expected projection. **Control:** restore that path's old
   post-commit append order; its test must run and fail the edge-absence assertion.
2. For **each of the four paths**, force the edge insert itself to fail with otherwise
   valid input. Assert no event or observation exists for that attempt. **Control:**
   persist the event outside the edge transaction before the failing graph write; the
   corresponding no-event assertion must fail.
3. Fail the second event in a batch after the first edge, event and observations have
   been written. Assert that every edge, event and projection from the unit rolls back.
   Independently fail an observation insert and require the same rollback. **Controls:**
   commit a prefix before the later failure, or append projections after commit; each
   corresponding rollback assertion must fail.
4. Exercise live replacement, explicit resurrection and canonical symmetric endpoint
   order. Event/projection failure preserves the exact preimage; success preserves the
   existing row ID and creation time and reports the existing disposition. Missing
   endpoints and default tombstone conflicts write no mutation event. **Control:**
   classify from a post-write lookup or omit a guard; the corresponding disposition or
   refusal assertion must fail.
5. For the commit annotation, preserve both selected cursor rows byte-for-byte on
   failure, success and retry. Cover `SourceChanged`, `TargetChanged`, `CursorChanged`,
   `Tombstoned` and `ExistingLive` as event-free outcomes. A rolled-back fresh attempt
   retries to `Created`, then `ExistingLive` with a stable event count. **Control:**
   emit on a no-write outcome or use a post-commit append; the event-count or absence
   assertion must fail.
6. Compare event actor, namespace, operation attribution and projected referent kinds/
   positions with the existing token-stamped event engine, including a note annotating
   an event. Cross-backend fixtures must show the event and observations on the source
   store, the unchanged target store and the correct `target_backend` stamp. **Controls:**
   omit sealed attribution, omit projection rows or route the event to the target store;
   each corresponding parity/placement assertion must fail.
7. Drive the matrix on file-backed WriterTask and compatibility routing and in-memory
   routing. The fault must be witnessed at the intended write, and controls must reach
   their stated assertions; a compile failure, skipped test or zero-test filter is not
   a control result. A process stopped after a successful commit leaves the edge, event
   and projections; a stop before commit leaves none of that unit's writes.

### References

- [ADR-009](ADR-009-backend-architecture.md): source-backend placement and observed upsert semantics.
- [ADR-038](ADR-038-bulk-operations.md): all-or-nothing bulk links.
- [ADR-041 Amendment A4](ADR-041-event-provenance-projection.md#amendment-a4-linkcreated-carries-endpoint-substrates): event projection parity.
- [ADR-067](ADR-067-write-owner-daemon.md) and [ADR-099](ADR-099-bulk-apply-atomic-units.md): writer ownership, shared DML and suspension-free atomic units.
- [ADR-088 annotation repair](ADR-088-amendment-1-git-digest.md): create-only historical commit annotations and unchanged cursors.

## Amendment 7: Recover unfinished indexes after a committed entity update (#4755)

**Status**: Accepted 2026-10-23. It does not change the status of the base ADR or of earlier amendments. **Source pin**: `8493167aaa4e43349372ed6519c00b6f364dde3c`.

This amendment qualifies Context item 3, the Index consistency section, and the index-consistency consequences for the deferred entity-update route: updates whose required search indexes publish after the entity commits. Other routes retain their existing boundaries and durable-retry deferral.

### Context

The deferred route commits the entity replacement, attempts its event append, and then reindexes. A process exit between commit and publication leaves no durable indexing obligation. Embedding or vector-write failures can leave an old vector while the operation returns success; each failed vector replacement rolls back its own index transaction. An FTS revision-guard miss returns an empty successful report; a vector guard miss stops subsequent models and can return a partial report. Neither return proves publication, although a concurrent update may already have produced a newer search view.

Property-only and tag-only patches skip reindexing but advance the entity version. Entity vector publication clears provenance without attesting the replacement, so missing provenance cannot establish freshness. Existing record-index repair handles missing or stale FTS documents and missing vectors, but preserves existing vectors. Updates that commit required indexes with the entity keep that stronger boundary.

### Decision

1. **Commit one pending record with the update.** A covered update requiring indexing creates or replaces its pending-index record in the entity's transaction and domain store; a known failure to write it rolls back that update. The unique key is entity id within that store, independent of namespace. The record holds the observed namespace and source version, a non-reused generation id, first-pending time, required targets, completion state and retry metadata. It holds no entity copy, caller credentials or serialized request.

2. **Coalesce obligations without erasing failures.** A newer covered indexed update requires FTS, its newly captured models and every still-unfinished older model target. Equal storage names and dimensions coalesce; conflicting dimensions under one storage name retain both definitions and existing retry state as one visibly blocked target, with neither definition winning. Recovery cannot resolve that conflict by substitution or omission. Every replacement or refresh gets a new generation and resets every retained target's completion state to unfinished; it preserves first-pending time and, for unchanged definitions, attempt count, last error category and next eligible time. A genuinely new definition starts with zero attempts, no error and immediate eligibility; adding a conflicting definition does not reset the existing target's retry state. Restart, repeated updates and namespace moves cannot bypass these delays.

3. **Find the live entity, then refresh.** Recovery looks up the entity by id in its resolved domain store, uses the live row's namespace, and never treats failure to find it under the stored namespace as deletion. Read or authorization failure is not evidence of absence. If its namespace or version differs, a short transaction rechecks the live row and compares the observed generation before replacing it for that live revision, retaining its target set under rule 2; a concurrently installed generation wins. Compute from a fresh read after refresh. FTS publication covers the complete current document, including its stored metadata and timestamp; a property-only or tag-only update without pending work still creates none.

   Under ADR-189, the pending table has an explicit subject-keyed census disposition by entity id. In single-target and partitioning moves, each record follows its entity's destination in the same store transaction, with no change to its identity key. That transaction refreshes the moved record's namespace, source version and generation under rule 2, carries all its targets, and performs no embedding. A move neither consumes unfinished work nor creates a second record; recovery later publishes under current authority in the destination namespace.

4. **Capture model storage name and dimensions only.** Take one consistent snapshot of registered models, resolved to storage names and dimensions, before entering the update transaction; persist that fixed snapshot with the record. Recovery never enrolls a later registration; a subsequent covered indexed update may capture it. A missing model or mismatched dimensions leaves its target blocked, never dropped or substituted. Removal from configuration never retires an obligation; retirement requires a separate decision. FTS remains required with an empty captured model set. **Limit:** this identifies storage and vector shape only; reconfiguration of the model or input construction under the same name and dimensions is undetected. No model-revision field is introduced.

5. **Share one publication protocol.** Covered inline publication and recovery use the same entity-index publisher and target-consumption protocol. Embedding and preparation run outside the writer. Before any index writes, the publication transaction checks the record's generation, the target's unfinished and unblocked state, and the live entity's id, namespace, version and non-deleted, non-merged state. It publishes that target and marks it done atomically; the final completion removes the record in that transaction. Vector replacement, provenance clearing and ANN-log writes retain their existing order and transaction boundary. A target failure rolls back all of that target's writes without undoing healthy targets. A guard miss, skipped model or ordinary successful return completes nothing. Recovery does not use `repair_record_indexes`: preserving an existing vector cannot replace the stale vector left by a failed update.

6. **Bind pending work to the entity's lifetime.** Every physical entity deletion must remove its pending record in the same transaction, enforced by the database schema on every writer path. Recreating the same id therefore inherits no targets, retry state or generation; only a later covered indexed update can create new pending work. An old worker cannot publish or change that new work because its generation no longer exists. For a missing, soft-deleted or merged-away entity, recovery may retire only its observed generation after rechecking both source state and generation in the same transaction; it never follows a merge redirect or recreates an entity. A live namespace change takes rule 3 instead.

7. **Guard failures and uncertain outcomes too.** Every failure or backoff write compares the observed generation and requires that target still be unfinished. Correctness rests on database transaction predicates, never on a process-local lock or lease: duplicate computation is allowed, but only the first successful consumer writes index rows. An unknown update or publication transaction outcome remains unknown until durable evidence settles it; cancellation, waiter abandonment and record absence alone prove neither rollback nor completion. No unsettled attempt is acknowledged or converted into an ordinary failed attempt; after settlement, any reread and subsequent write must still respect the observed generation.

8. **Use supervised maintenance authority.** After resolving the domain store, model configuration and maintenance authority, the host registers one recovery component per domain store under ADR-119's accepted component-supervision and shutdown contract (ADR-119 Amendment 7 is proposed; this amendment does not depend on it). Both embedding and publication use current maintenance authority for that store and the live entity's namespace, never a saved caller identity or ambient daemon identity as an authorization shortcut; unavailable authority leaves observable blocked work. Recovery writes only derived indexes and their pending state, never the entity, its event, mutation hooks or other domain effects. A one-shot process creates required records and attempts inline publication through rule 5, but starts no recovery loop.

   On cancellation, stop starting work and join within the component's shutdown timeout and daemon drain bound. Blocking work uses a bounded pool or subprocess boundary. Abandoning an async waiter does not settle its blocking call or writer transaction, and the component cannot restart over a still-running predecessor. If that work cannot satisfy the accepted shutdown bound, use ADR-119's required subprocess isolation before enabling recovery; no new host termination policy is introduced.

9. **Bound recovery and preserve progress.** The host schedules the first bounded pass without making daemon readiness wait for it, then recovery repeats periodically. Select due records through an indexed query, ordered by first-pending time then entity id; each pass has declared finite limits on target attempts, elapsed work, prepared memory and embedding concurrency. Failed work must not starve other entities or healthy targets. Persist retries with positive exponential backoff and a cap; blocked models and invalid input receive bounded periodic revalidation rather than repeated embedding. Per-target failures spend target retries; component infrastructure failures use supervisor backoff. Without a capable daemon, records remain durable but make no background progress.

10. **Report committed-but-unfinished indexing.** The update response distinguishes a committed entity with completed indexes from one with unfinished targets, naming each unfinished target and its failure, blocking or supersession stage; unknown outcomes remain explicit under rule 7. It never tells the caller to repeat the entity update to repair indexing. Operator-local structured logs and metrics report pending and blocked counts, oldest pending age, last successful publication, retry timing and sanitized error categories; entity content and credentials are excluded from error metadata. An empty pass shows loop activity, not backlog completion. No public recovery or component-health verb is added.

### Clarification of rule 8: current maintenance authority (#4755)

**Status**: Accepted 2026-12-06 (#7470). It clarifies Amendment 7 rule 8 only and does not change the status of this amendment or of any other rule.

1. **One seam.** Recovery uses one maintenance-authority seam that answers allow or refuse for the resolved domain store's identity and the live entity's namespace at the time of use. Recovery holds the seam, never a principal, token or saved identity.
2. **Host-installed binding.** The first implementation is a binding the host installs explicitly at composition, naming a dedicated maintenance principal and the domain store's identity (an identity, not a path). Each check goes through the installed Gate with that principal and the live entity's namespace. The ambient daemon identity and any creator or caller identity recorded on the entity, its event or its pending record never satisfy it.
3. **No default allow.** Runtime supplies none. With no binding installed, the recovery component registers, reports its work as blocked and makes no provider call. The kkernel host composition may install the binding for its own stores as an explicit, named step; a deployment with a tenant Gate grants the maintenance principal the required access or its work stays blocked.
4. **Checked twice per target, outside the writer.** Authority is checked for the live entity's namespace, read at that moment, before any embedding or other provider work, and again for the namespace read again after preparation, immediately before the publication transaction opens. Neither check runs inside the writer. If the second read names a different namespace from the first, nothing is completed and the target takes Amendment 7 rule 3's refresh path. The publication transaction's precondition read under Amendment 7 rule 5 then requires the live row's namespace to equal the namespace the second check authorized; a different namespace completes nothing and takes the same refresh path.
5. **Three blocked states.** A Gate denial, a Gate error and a missing binding are reported as distinct blocked states. None of them is treated as absence of the entity, and none of them retires work.
6. **One seam for later sources.** A later adapter over the durable authority store implements the same seam and is not built by this clarification. The seam's inputs stay the store identity and the namespace, so nothing in the binding of item 2 assumes that adapter will never exist.

### Not decided

- Enqueuing note updates, merge survivors or any other route; required indexes already committed with an entity retain their atomic boundary.
- Pre-existing stale indexes, damage after completion, orphan-index cleanup, and backfill for later models.
- Model or input-construction revisions, entity-vector provenance attestations and reconciliation scans.
- Redefining or retiring blocked model obligations, a lease protocol or a general job framework.

## Amendment 8: Edge property updates merge at the top level (#6243)

**Status**: Proposed 2026-10-28. It does not change the status of the base ADR or of earlier amendments.

This amendment replaces one sentence of the stale-snapshot amendment (#1753), "Edge properties retain their documented wholesale replacement semantics", for curation updates: `update` on an edge, on the direct path and on the prepared atomic path. Archive import keeps its own rule (ADR-020: present edge `properties` replace the stored ones); its write path is separate and is not changed.

### Context

The kg `update` verb documents `properties` as "Properties to merge in (shallow merge)", and the section "Property unset and edge property updates" added edge properties for symmetry with entities. The edge write path instead replaced the stored metadata with the patch, so every key the patch omitted was dropped (#6243). Entity and note updates already merge.

### Decision

1. An edge update that carries `properties` merges the patch into the stored metadata with the rule entity and note updates use: each top-level patch key replaces the stored value at that key, a nested object at a patched key replaces the stored value rather than merging into it, keys the patch omits are kept, and an edge with no stored metadata takes the patch as given.
2. A `null` value in the patch is stored as a literal `null` at its key. The `update` verb exposes no key removal for any record kind, and this amendment adds none for edges. The base section's sentence that a caller removes a key by passing the desired post-state object does not hold under a top-level merge; key removal through `update` stays undecided (below).
3. The reserved secret-gate property check runs on the patch before the merge on both paths. Stored metadata passed the same check when it was written, so the merged map cannot gain the reserved key.
4. The direct and prepared atomic paths apply the same merge helper, so their results are identical for the same stored edge and patch.

### Not decided

- A first-class unset of a property key, for any record kind.
