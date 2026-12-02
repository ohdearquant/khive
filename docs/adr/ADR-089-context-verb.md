# ADR-089: `context` verb — entity-anchored graph context in one call

**Status**: Accepted
**Date**: 2026-07-04
**Depends on**: ADR-002 (edge ontology), ADR-016 (request DSL), ADR-017 (pack standard), ADR-049 (daemon warm state), ADR-081 (recall retune driver)

## Context

Agents that inject khive context into every model turn need entity-anchored context: the
entities matched by the turn's query, plus their immediate graph neighborhood, assembled
under a hard output budget. Today that requires a caller-side chain of two or more calls
(`search` then `neighbors` per hit, or `search | traverse`), which multiplies MCP
round-trips, moves budget enforcement to the caller, and re-ranks without the graph
signal the runtime already has.

The building blocks exist and are warm-path:

- `hybrid_search` (khive-runtime/src/retrieval.rs) resolves a query to ranked entities
  with one embedding inference against the daemon-warm embedder (ADR-049).
- `neighbors_with_query` (the runtime op behind `neighbors`) provides bounded 1-hop
  neighbor expansion with direction, relation, weight, and limit filters; query-aware
  neighbor reranking is a follow-up (see Amendment below).
- `traverse` provides bounded multi-hop BFS.

No existing verb composes them. `traverse` takes explicit roots without semantic anchor
selection; `knowledge.compose` ranks knowledge sections, not KG neighborhoods. The
per-turn hook consumer (the existing prefetch integration) and khivedb end users both need
the composed form, so this is product surface, not an internal convenience.

## Decision

Add one KG-pack verb:

```
context(query?, entity_ids?, hops?, budget?, relations?, direction?, limit?, namespace?)
```

At least one of `query`, `entity_ids` is required; both may be supplied.

### Parameters

| Param        | Type     | Default | Semantics                                                                                        |
| ------------ | -------- | ------- | ------------------------------------------------------------------------------------------------ |
| `query`      | string   | —       | Semantic anchor selection via hybrid search. Does not rank neighbors in v1 (see Amendment below) |
| `entity_ids` | [string] | —       | Explicit anchors (UUID, short prefix, or slug per ADR-046 rules)                                 |
| `hops`       | int      | 1       | Expansion depth; closed range 0..=2. 0 = anchors only                                            |
| `budget`     | int      | 4096    | Output budget in characters, clamped 256..=65536                                                 |
| `relations`  | [string] | all     | Edge-relation filter applied during expansion                                                    |
| `direction`  | string   | "both"  | `outgoing` / `incoming` / `both`                                                                 |
| `limit`      | int      | 5       | Max anchors taken from `query` search, clamped 1..=20                                            |
| `fanout`     | int      | 10      | Max neighbors returned per expanded node per hop, clamped 1..=50                                 |
| `namespace`  | string   | "local" | Standard multi-record namespace default (ADR-007)                                                |

`direction` defaults to `both` for this verb. At the time of this decision the
`neighbors` verb defaulted to `outgoing`, a known agent footgun in the
context-assembly use case; a new verb is not bound by the old default. The
`neighbors`/`traverse` default was later corrected to `both` as well (#517), so
the two verbs no longer diverge.

### Semantics

1. **Anchor selection.** `entity_ids` resolve directly (each through the standard
   slug-then-prefix resolution), are verified to name an existing, visible entity, and
   are honored in full — caller-supplied ids are never clamped by `limit`; an id that
   does not resolve to a visible entity is a request error (`NotFound`/`InvalidInput`
   naming the offending id), not a silently dropped anchor. `query` runs one
   `hybrid_search` over entities and takes hits until `limit` anchors not already present
   among the explicit ids have been added, fetching a wider candidate window than `limit`
   so that overlap with explicit anchors does not under-fill the query leg (bounded by a
   documented cap — see Amendment below). When both are supplied, explicit ids come
   first and search fills up to `limit` additional anchors; duplicates collapse.
2. **Expansion.** For each anchor, `neighbors_with_query` runs with the verb's
   `direction`/`relations` filters and a per-call result cap of `fanout`. Per-hop
   neighbor ordering is edge-weight descending (see Amendment below for the ordering
   contract). `hops=2` expands each first-hop node once more with the same filters and
   the same `fanout` cap per visible namespace; visited-set dedup prevents cycles. Work
   is bounded independently of `budget`, with the visible-namespace and mailbox-refill
   multipliers described in the mailbox-read amendment below. The original
   `anchors × (fanout + fanout²)` estimate (defaults: 5 × 110 = 550) describes one visible
   namespace without refill. `budget` governs output size; `fanout`, `hops`, visible
   namespaces and bounded refill govern expansion work.
3. **Hop-2 representation.** Second-hop records are flattened into their anchor's single
   `neighbors` list, marked `hop: 2`, carrying the `relation`/`direction`/`weight` of the
   edge that discovered them and `via` set to the id of their hop-1 parent (hop-1 records
   carry `hop: 1`, `via: null`). Under visited-set dedup, a node reachable from multiple
   anchors or parents appears exactly once: under the first anchor in selection order,
   via the first discovering parent in the deterministic order below. (Superseded for
   nodes shared between anchors by the Amendment "one visited set per anchor" below.)
4. **Assembly.** The response groups by anchor: anchor record (name, kind, description,
   properties), then its neighbor list (name, kind, relation, direction, weight, hop,
   via, one-line description). Deterministic order: anchors in selection order; within an
   anchor, hop-1 before hop-2, each stratum by edge weight descending, ties by UUID
   (see Amendment below; for `context`, Amendment 4 below puts `created_at` descending
   before the UUID tie-break).
5. **Budget enforcement.** Assembly appends records in the deterministic order until the
   next record would push the running total past `budget`, then stops and sets
   `truncated: true` with counts of dropped anchors/neighbors. The counted quantity is
   the number of Unicode scalar values in the compact (no-whitespace) JSON serialization
   of each appended record — the same serialization the response returns — so the count
   is deterministic across clients. Truncation is a view decision; nothing is mutated or
   re-queried.
   [ADR-140](ADR-140-context-graph-payload.md) §Assembly order and neighbor/edge atomicity
   replaces the single global stop above with a two-pass rule: anchors first, then each
   admitted anchor's neighbor/edge pairs, stopping per anchor. It keeps this cost model and
   charges a neighbor record and its edge row together as one pair. Where the two texts
   differ, ADR-140 governs.

### Response shape

```json
{
  "anchors": [
    {
      "entity": { "id": "…", "name": "…", "kind": "concept", "description": "…" },
      "neighbors": [
        {
          "id": "…",
          "name": "…",
          "relation": "extends",
          "direction": "outgoing",
          "weight": 0.9,
          "hop": 1,
          "via": null,
          "description": "…"
        },
        {
          "id": "…",
          "name": "…",
          "relation": "implements",
          "direction": "incoming",
          "weight": 0.7,
          "hop": 2,
          "via": "<hop-1 parent id>",
          "description": "…"
        }
      ]
    }
  ],
  "truncated": false,
  "dropped": { "anchors": 0, "neighbors": 0 }
}
```

### Latency budget

One embedding inference (query path only; skipped for pure `entity_ids` calls) plus
graph reads. No new index, no new storage. The verb must not regress `search` or
`neighbors` latency; it reuses their runtime ops unchanged. Per-stage timing follows the
memory-pack instrumentation pattern so the serve cost is measurable from day one.

### Attribution

The verb participates in serve-time attribution the same way `memory.recall` does after
ADR-081 §5 lands: responses carry `served_by_profile_id` when a profile resolves, and
serves append to the ledger asynchronously. This rides the #394 mechanism; it is not a
separate design.

## Alternatives rejected

1. **Caller-side chain (`search | neighbors`)** — works today and remains supported, but
   the chain cannot dedup across anchors, cannot enforce a global budget server-side,
   pays N+1 MCP ops, and every consumer reimplements assembly ordering. Kept as the
   interim path, rejected as the product answer.
2. **Extending `traverse` with a `query` parameter** — conflates two contracts:
   `traverse` returns paths from explicit roots; context returns a budgeted neighborhood
   summary from semantic anchors. Overloading would make `traverse`'s response shape
   polymorphic on input, which ADR-023's surface rules discourage.
3. **A memory-pack verb** — context is graph surface over entities, owned by the KG
   pack's vocabulary and edge rules. The memory pack consumes recall, not graph
   expansion; placing it there would add a second cross-pack seam for no gain.
4. **Token-denominated budget** — character budget is deterministic and
   tokenizer-agnostic; the runtime has no tokenizer dependency and must not grow one for
   a view concern. Callers convert at ~4 chars/token.

## Consequences

- One new `Visibility::Verb` handler in `khive-pack-kg` (composition of existing runtime
  ops; no migration, no new storage trait).
- ADR-023 surface amendment: the verb catalog gains `context`; AGENTS.md and the verb
  reference document it.
- The per-turn hook can replace its flat recall+search injection with one `context` call
  once shipped; measured wall-time comparison against the 2.2 s baseline is part of the
  implementation PR's acceptance evidence.

## Amendment (2026-07-04): neighbor ordering

The implementation PR found that `neighbors_with_query` (the runtime op behind both the
`neighbors` verb and this verb's expansion step) has no query-aware reranking of neighbors
today: `NeighborQuery` carries only `direction`, `relations`, `limit`, and `min_weight`, with
no query text input. The original text above ("query also ranks neighbors", "participates in
neighbor ranking exactly as in the neighbors verb", "fused score descending") described a
capability that does not exist in the shipped `neighbors` op, so `context` cannot inherit it.

This amendment makes the shipped behavior the contract, not a documented gap:

- **Per-hop neighbor ordering is edge-weight descending, ties broken by node UUID
  ascending.** This applies uniformly whether or not `query` is supplied. `query` selects
  and orders anchors (via `hybrid_search`) but does not rerank neighbors in v1.
- This ordering is enforced at the storage layer: `neighbors()` in
  `khive-db/src/stores/graph.rs` applies `ORDER BY weight DESC, node_id ASC` before its SQL
  `LIMIT`, so a `fanout` (or the `neighbors` verb's `limit`) narrower than the full neighbor
  set keeps the highest-weight edges rather than an arbitrary row-order subset. Prior to
  this fix, `LIMIT` was applied with no `ORDER BY` and could silently drop high-weight
  neighbors in favor of low-weight ones.
- **Named upgrade path**: query-aware fused-score neighbor reranking remains the intended
  future direction described in the Context section above. Shipping it requires adding a
  query-text input to `NeighborQuery` and a fused dense+edge-weight scoring path in the
  `neighbors_with_query` runtime op; that is out of scope for this verb's implementation
  PR and tracked as a follow-up ADR/implementation against the `neighbors` op itself, not
  against `context`. Once it lands, `context` inherits it automatically since it calls the
  same op.
- **Query-fill window.** Anchor selection's "search fills up to `limit` additional anchors"
  promise (§1 above) is implemented by fetching a candidate window wider than `limit` from
  `hybrid_search` (4× `limit + len(entity_ids)`) so that hits which collapse into explicit
  `entity_ids` duplicates do not under-fill the query leg. This multiplier is an
  implementation detail of the handler, not a caller-visible parameter; it is documented
  here because it is the mechanism that keeps the "up to `limit` additional anchors"
  contract true when overlap occurs.
- **Explicit anchor validation.** `entity_ids` resolution additionally verifies each
  resolved id names an existing, visible entity (not a note, an edge, or a deleted/absent
  row) before expansion begins; a non-entity or unresolvable id is a request error, not a
  silently absent anchor. This was implicit in "honored in full" (§1) but not stated as a
  validation requirement; this amendment makes it explicit.

## Amendment: mailbox-scoped graph reads and candidate work (#3764)

`context` applies the same caller mailbox view as generic `get`, `search` and `neighbors`
when a graph reference or neighbor is a `message` note. Explicit anchors retain their live,
visible entity requirement. The handler keeps the original caller token while resolving
origins across the registry's configured KG backends and expanding adjacency on the graph
backend. A separate read of the owning message-note backend checks endpoints, including
tombstones that can outlive adjacency. These reads do not form an atomic snapshot of origin,
edge and record metadata; concurrent deletion or replacement can change what is hydrated.
The [generic message-read contract](../../crates/khive-pack-kg/docs/api/message-read-scope.md)
records the library preconditions and prefix rules.

Each expanded node queries every visible namespace separately. A namespace's candidate
window starts at `fanout`, then doubles when mailbox filtering under-fills it, up to a
10,000-candidate window. Successful namespace windows contribute at most `fanout` admitted
neighbors each, which are merged and deduplicated before the next hop. For `V` visible
namespaces and `F = fanout`, the admitted-neighbor bound for two hops is therefore
`anchors × (V × F + (V × F)²)`. Raw candidate work can be larger: the geometric refill reads
repeat prefixes, and each expanded node can inspect windows from all `V` namespaces. The
10,000 cap bounds each window, not the combined request's reads. Output truncation at
`budget` occurs after expansion and does not limit those reads.

If a namespace reaches the scan cap while still under-filled and its raw window may have
more candidates, `context` adds `scan_incomplete: true`. This marks a bounded partial graph
view, independently of the assembly's `truncated` flag. `context` supplies no continuation
cursor, so repeating the same request does not promise progress beyond the cap. The limited
`neighbors` surface separately supplies its normal `next_after` only when an additional
admitted result proves another page exists; `scan_incomplete` alone is not such a proof.

## Amendment (2026-11-26): one visited set per anchor (#6802)

Issue #6802, from the repository owner, asks that a neighbour shared by several anchors be
listed under each of them, and that a matching neighbour the response leaves out be counted as
dropped. This amendment does the first, which makes the second moot for this case.

§Semantics item 3 listed a node reachable from several anchors once, under the first anchor in
selection order. A request for two anchors that share a neighbour therefore showed the neighbour
under the first anchor only, with every `dropped` count at zero, and reversing the anchors moved
it. Nothing in the response said that the second anchor's edge to that neighbour exists.

Each anchor now keeps its own visited set, seeded with every selected anchor:

- A node reachable from several anchors is listed under each anchor that reaches it, with that
  anchor's edge in `edges`. Within one anchor the first discovering parent, in the deterministic
  order above, still owns the node, so a node appears at most once per anchor.
- Anchors stay out of every neighbour list and are never hop-2 parents; edges between anchors
  stay in `anchor_edges` only.
- The work bound is unchanged. Expansion already runs per anchor, and
  `anchors × (V × F + (V × F)²)` counts per anchor. A hop-1 node that two anchors share is now
  expanded at hop 2 once for each of them, which that bound already allows.
- The output grows by the repeated neighbour records. `budget` still bounds it, and a repeated
  pair that does not fit counts in `dropped.neighbors` like any other pair.
- Record hydration still reads each id once, however many anchors list it.

## Amendment 4 (2026-12-01): newest first among equal weights, and current over superseded notes (#7132)

**Status:** Proposed.

Issue #7132 carries row K51 of the user friction list in #7119, which reads, word for word:

| ID  | Issue                                           | Release | Observed behavior                                                                                                                                                                            | Generic reproduction                                                                                      | Why it matters                                                                            | Frequency and roles                                                  | Impact     | Acceptance checks                                                                                                                                                                                                              |
| --- | ----------------------------------------------- | ------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------- | -------------------------------------------------------------------- | ---------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| K51 | Prefer recent current observations in `context` | 0.20.0  | A `context` call with fanout two selected older equal-weight observations while newer observations on the same anchor were available. The earlier report also noted superseded observations. | Attach more same-weight dated notes than the default fanout to a synthetic entity and supersede one note. | A bounded read can surface older notes while omitting newer evidence on the same subject. | Recency reproduced in a read-only comparison. Retrieval integrators. | Costs time | With equal-weight dated observations, the requested recent-first view returns the newest matching notes within the fanout.<br>When a test note is superseded, the current-observation view returns the replacement as current. |

This amendment departs, for the `context` verb, from the tie order the 2026-07-04 amendment
fixed (edge weight descending, ties broken by node UUID ascending), and adds supersession to the
view `context` returns. The reason is the row above. A UUID says nothing about when a record was
written, so when `fanout` is smaller than a group of equal-weight neighbours, the UUID tie-break
keeps an arbitrary subset of that group, and the newest evidence on the anchor can be the part left
out. A superseded note is shown as current because expansion reads no `supersedes` edge.

The row asks for a requested recent-first view and a current-observation view. This amendment
makes both the default behaviour of `context`, with no opt-in parameter: a bounded read should
prefer current evidence without the caller having to ask for it, and `context` has no cursor whose
stability a different order would break. A caller who wants the stored edge set in storage order
reads it with `neighbors` (section 6).

### 1. Scope: `context` only

The storage order and the `neighbors` verb are unchanged. `neighbors()` in
`khive-db/src/stores/graph.rs` still applies `ORDER BY weight DESC, node_id ASC` before its SQL
`LIMIT`, and the `neighbors` verb keeps that order and its `next_after` cursor. That cursor is keyed
on weight, node id and edge id and is sound only over the storage order: re-sorting rows inside a
page would let a later page skip or repeat a row. `context` supplies no continuation cursor (see the
mailbox amendment above), so it can re-order a window it has fetched without breaking any
continuation contract.

### 2. Order

For each expanded node (the anchor at hop 1, each hop-1 record at hop 2) and each visible namespace:

- **Window.** `context` reads a storage window of `W = min(4 × fanout, 10,000)` rows in the storage
  order, where 10,000 is the existing per-window scan cap. When mailbox filtering admits fewer than
  `fanout` rows, the window doubles from `W` as it does today, up to the same cap.
- **Dates.** One batched read per window returns `created_at` for every admitted candidate: entities
  through the entity store, notes through the note batch read, in the caller's visible namespaces.
  The date is the record's stored `created_at`; no property is read as a date. A candidate whose
  record cannot be read is left out, as record hydration already leaves it out.
- **Sort and cut.** Admitted candidates sort by edge weight descending, then `created_at`
  descending, then node UUID ascending, and the first `fanout` are kept. The merge across visible
  namespaces and the hop-2 pool use the same key (the hop-2 pool still breaks a full tie by parent
  UUID).
- §Semantics item 4 and the `edges` order of [ADR-140](ADR-140-context-graph-payload.md) read
  accordingly for `context`: within a stratum, edge weight descending, then `created_at` descending,
  then UUID.

### 3. A complete tie group and a cut one

The kept rows end in a boundary group: the admitted rows whose weight equals the weight of the last
kept row. The recency sort is exact when that whole group is inside the window. That holds when the
storage read returned fewer than `W` rows (the window holds every neighbour), or when the window's
last row has a weight strictly below the boundary weight. Otherwise, rows of the boundary weight may
lie beyond the window and be newer than a kept row, and the response says so: a top-level
`recency_incomplete` array lists, once each and in expansion order, the expanded node ids where the
window was full and its last row carried the boundary weight. The field is absent when there is no
such node, as `scan_incomplete` is absent when false. Weights compare exactly as stored. A larger
`fanout` or a narrower `relations` filter shrinks the group; there is no continuation.

### 4. Current over superseded

A note neighbour `N` is superseded when a live `supersedes` edge points to it from another note
(ADR-002: `new → old`). Entities are not substituted. For each superseded note candidate, `context`
walks toward newer notes: from `N`, the notes with a live `supersedes` edge into it, and from each of
those the same again.

- The walk follows only notes the caller could read with `get`: live, in one of the caller's visible
  namespaces, and admitted by the caller's mailbox view when the note is a message. Where a note is
  superseded by more than one readable note, the walk follows the newest by `created_at`, then the
  lowest UUID. It stops at a note that no readable note supersedes, at a note it has already visited
  (a cycle, which ADR-002 calls incoherent), or after 16 steps.
- When the walk reaches a readable note `R` other than `N`, the neighbour record shows `R`: its `id`,
  `name`, `kind`, `substrate` and `description` are `R`'s. It keeps the position, `relation`,
  `direction`, `weight`, `hop` and `via` of the stored edge to `N`, and adds `via_supersedes` (the id
  of `N`) and `superseded` (the ids walked from `N` up to, and not including, `R`, oldest first).
  When the walk stopped at its step bound, the record also carries `supersession_incomplete: true`.
- The paired `edges` row is the stored edge to `N`, unchanged, with `N`'s name. A client joins a
  neighbour record to its edge row by `via_supersedes` when that field is present and by `id`
  otherwise. This is the one case in which a neighbour record's `id` is not an endpoint of its edge
  row; ADR-140's identical-fields rule still holds for `relation`, `weight`, `direction`, `hop` and
  `via`.
- When no readable note supersedes `N` (each successor is deleted, outside the caller's visible
  namespaces, or refused by the mailbox view), the walk yields nothing and `N` is shown as itself,
  with no supersession field. The substitution never returns a note the caller could not read with
  `get`, and nothing in the response shows that an unreadable successor exists.
- Visited ownership (one visited set per anchor) applies to the record shown. A replacement already
  listed under the anchor is not listed again, and the cut takes the next candidate in order, so an
  anchor still receives up to `fanout` records from each namespace window.
- Hop 2 expands from the record shown, `R`, because the view is the current one.
- Chains are walked lazily from the head of the ordered window: only for a candidate that would be
  kept, and for each next candidate taken in place of a collapsed duplicate.

### 5. Work bound

The first read per expanded node and namespace reads at most `3 × fanout` more rows than today. The
admitted-neighbour bound `anchors × (V × F + (V × F)²)` is unchanged, since a window still admits at
most `fanout` records. Dates cost one batched record read per window. Supersession costs at most 16
relation-filtered incoming reads per kept note neighbour that is superseded, plus one per kept note
neighbour to find that it is not. No new storage, index or migration.

### 6. What does not change

`neighbors`, `traverse`, the storage order, the query-fill window, the two-pass budget assembly of
ADR-140, `scan_incomplete`, the mailbox view, and the request parameters. A caller that needs the
stored edge set in storage order reads it with `neighbors`.

### 7. Acceptance for the implementation

- More equal-weight notes on one anchor than `fanout`, with distinct `created_at`: the newest
  `fanout` are returned. A control with the date key removed from the sort returns the UUID-ordered
  subset and fails the check.
- An equal-weight group larger than `W`: `recency_incomplete` names the expanded node. A group inside
  the window: the field is absent.
- A superseded note is returned only as its replacement, with `via_supersedes` and `superseded`, and
  its edge row names the stored edge. A chain of two resolves to the newest note.
- A replacement that is deleted, in a namespace the caller cannot see, or a message not addressed to
  the caller: the superseded note is returned as itself with no supersession field. The same
  replacement made readable is substituted.
- `neighbors` on the same fixture returns the storage order, and its cursor walk visits each
  neighbour once.
- A `context` call whose neighbours all carry distinct weights and include no superseded note
  returns the same records in the same order as before this amendment.
