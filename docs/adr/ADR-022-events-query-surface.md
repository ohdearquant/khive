# ADR-022: Events Query Surface

**Status**: accepted
**Date**: 2026-05-23
**Authors**: khive maintainers

## Context

[ADR-004](ADR-004-substrate-observables.md) declares Event as the third substrate
alongside Note and Entity, with the explicit semantic "what happened" — the
append-only operation audit log. The `EventStore` trait exists at the storage layer
([ADR-005](ADR-005-storage-capability-traits.md)) and dispatch-time event emission is
wired in via the gate audit path ([ADR-018](ADR-018-authorization-gate.md)).

What is missing: a query surface. Events are appended at the storage level, but no verb
handler exposes them through the agent surface. Downstream consumers that want to:

- Poll for recent audit events ("did anything get denied in the last hour?")
- Build observability dashboards over operation history
- Correlate gate denials with specific entity changes
- Audit a session's full operation log

...have no MCP path. They must reach into the database directly, bypassing the
namespace isolation contract ([ADR-007](ADR-007-namespace.md)) and coupling to SQLite
internals.

[ADR-016](ADR-016-request-dsl.md) anticipated this: events-as-observables become a new
`kind=` value on existing verbs rather than introducing event-specific verbs. This ADR
activates that anticipation.

### Scope

This ADR specifies the MCP query surface for events: which verbs accept `kind="event"`,
the filter shape, what is explicitly excluded, and the storage-layer index addition
required to make the dominant query pattern efficient. It does NOT modify the Event
substrate itself ([ADR-004](ADR-004-substrate-observables.md)) or change which
operations emit events ([ADR-018](ADR-018-authorization-gate.md)).

## Decision

### 1. Verb shape — `list(kind="event")` and `get(id=<uuid>)`

Events are exposed through the existing `list` verb via the `kind="event"` discriminator,
and through `get` via UUID auto-detection. No new top-level verbs are introduced.

**`list(kind="event", ...)`** is the primary access path. It maps to
`EventStore::query_events` with an `EventFilter` constructed from the wire parameters
and a `PageRequest` derived from `limit`/`offset`.

**`get(id=<uuid>)`** already resolves across substrates (entities, notes, edges). This
ADR extends resolution to also check `EventStore::get_event` when the UUID is not found
in the entity, note, or edge tables. The `Resolved::Event` variant already exists in
the runtime but is unreachable from `get` until this wiring lands.

**`get(id=...)`** on the events surface resolves event UUIDs. For aggregate-ID lookup
(e.g., a `proposal_id` that threads multiple lifecycle events together), the pack
owning the aggregate provides its own resolution verb. Do not overload bare
`get(id=...)` for both event-UUID and aggregate-ID lookup — that creates ambiguous
collision policy. See ADR-046 for the proposal pack's resolution path.

**`create(kind="event", ...)`**, **`update`** over events, and **`delete`** over events
are **prohibited**. Events are immutable by construction ([ADR-004](ADR-004-substrate-observables.md))
— the pack handler returns `InvalidParams("events are immutable — create/update/delete
are not permitted")` if called with an event target. For `update` and `delete`, the
check occurs after UUID resolution (to catch callers passing an event UUID without an
explicit `kind`) but before any patch is applied.

Making the constraint explicit (a clear error) rather than implicit (silent no-op) surfaces
agent logic errors immediately. An agent that calls `delete(id=<event_uuid>)` expecting
events to be mutable has a bug; returning a clear error tells them so.

**`search(kind="event", query=...)`** is **out of scope for v1**. Events have a JSON
`data` field but no natural full-text column. FTS over JSON-as-text is awkward, and the
useful queries are predicate-based (filter by verb/outcome/actor/time range), not
similarity-based. The `EventFilter` predicate set covers all practical access patterns.
FTS is tracked as future work; deferring it avoids locking a potentially wrong
text-extraction strategy.

**`query(...)` (GQL/SPARQL)** is **excluded**. Events are tabular with no edges and no
graph structure. GQL pattern matching over events would be gratuitous.

### 2. Filter shape for `list(kind="event", ...)`

The wire parameters map to the existing `EventFilter` struct from the storage layer:

| Wire parameter | Type         | Maps to `EventFilter` field      | Notes                                    |
| -------------- | ------------ | -------------------------------- | ---------------------------------------- |
| `kind`         | string       | `kinds: Vec<EventKind>`          | Single typed event kind; one-element vec |
| `kinds`        | [string]     | `kinds: Vec<EventKind>`          | Multi-value form; merged with `kind`     |
| `verb`         | string       | `verbs: Vec<String>`             | Single verb; stored as one-element vec   |
| `verbs`        | [string]     | `verbs: Vec<String>`             | Multi-value form; merged with `verb`     |
| `outcome`      | string       | (post-filter — see below)        | `"success"` \| `"denied"` \| `"error"`   |
| `actor`        | string       | `actors: Vec<String>`            | Exact match on free-form actor string    |
| `substrate`    | string       | `substrates: Vec<SubstrateKind>` | `"note"` \| `"entity"` \| `"event"`      |
| `since`        | int (μs UTC) | `after: Option<i64>`             | Exclusive lower bound on `created_at`    |
| `until`        | int (μs UTC) | `before: Option<i64>`            | Exclusive upper bound on `created_at`    |
| `limit`        | u32          | `PageRequest::limit`             | Default 100, max 1000                    |
| `offset`       | u32          | `PageRequest::offset`            | Default 0                                |

**Outcome post-filter.** `EventOutcome` is not in `EventFilter` — the existing SQL builder
does not push outcome into the WHERE clause. The handler applies `outcome` as a
post-query scan: iterate raw event pages internally (fetching `limit`-sized batches),
apply the outcome predicate per row, skip the first `offset` matches, collect `limit`
matches, and stop when either `limit` matches are collected or the store returns fewer
rows than requested (EOF).

A bounded-scan ceiling of `(offset + limit) * 20` total raw rows prevents unbounded
iteration; if the ceiling is reached before `limit` matches are collected, the handler
returns a short page.

This avoids a breaking change to `EventFilter` (which is a public storage type) for a
feature that personal-deployment volumes will rarely stress. When volume justifies
index-backed filtering, `EventFilter` can be extended under a semver bump.

_Superseded 2026-12-03 by the note under Tests; the paragraph stays for the record._

**Namespace isolation.** The handler always forces the caller's namespace into the
filter; the wire-level `namespace` parameter (if any) is dropped before reaching the
storage layer. Callers cannot enumerate events from foreign namespaces — this matches
the namespace isolation contract from [ADR-007](ADR-007-namespace.md).

**Default ordering.** `query_events` orders by `(created_at DESC, event_id DESC)` —
the §3b canonical newest-first order — returning the most recent events first and
disambiguating clock ties deterministically. Not overridable in v1.

### 3. Aggregation — original deferral

`count_events` exists on `EventStore` but a `count(kind="event", ...)` verb is **not**
added in this ADR. Downstream consumers needing aggregate counts can issue
`list(kind="event", limit=1000)` and aggregate client-side; typical event volumes
make this feasible.

A future verb `count(kind="event", group_by="verb")` is explicitly deferred — group-by
semantics require a new `GROUP BY` path in the SQL builder that is disproportionate to
the current use case.

### Grouped event counts

The original deferral above is lifted for `count(kind="event", group_by=...)`.
`group_by` is one of `verb`, `kind`, or `actor`; the response is an object mapping
stored group keys to integer counts. An empty result is `{}`, without zero-valued
buckets. The handler sums counts across the sealed caller token's visible namespaces;
it never adds namespaces not already authorized by that token.

Optional filters are `verb`/`verbs`, `event_kind`/`event_kinds`, `actor`, `substrate`,
`outcome`, `since`, and `until`. Singular and plural forms are merged as OR sets;
different fields are ANDed. `since` and `until` are exclusive UTC-microsecond bounds,
matching event-list time filtering. Unknown group keys, event kinds and unsupported
substrates/outcomes refuse before any count. Other substrates are not accepted by
`count`, except notes under the grouped note counts amendment below. These counts use the existing typed `EventFilter`, including its SQL-level
outcome filter; this does not change the historical event-list handler described above.

`EventStore::count_events_grouped` performs SQL `GROUP BY` over the scoped store.
Split-event deployments aggregate both the main and events stores, and the events
socket forwards the typed operation (protocol version 5; upgrade both peers together).
Separate stores/namespaces are read sequentially, so concurrent appends can be observed
between reads; the response does not promise a cross-store snapshot. It does not
materialize or truncate event rows and does not alter append/audit behavior.

### 3a. Cognitive-primitive framing — `EventFilter` ↔ `Objective<Event>`; aggregators are `Fold<Event, State>`

The events query surface (this ADR), the audit-emit path ([ADR-018](ADR-018-authorization-gate.md)),
and the pack-internal aggregators (brain's posteriors per ADR-032, future analytics)
form one pipeline whose layers map cleanly onto the cognitive primitives from
[ADR-024](ADR-024-fold-cognitive-primitives.md):

```
EventStore (ADR-005)              ──  IO layer (append + query)
        │
        ▼
Event substrate (ADR-004)         ──  plain typed records
        │
        ▼   EventFilter (canonical) — SQL WHERE OR in-memory matches()
        ▼   .as_objective() → Objective<Event> adapter view
        ▼
Filtered event stream
        │
        ▼   reduce via Fold<Event, State>
        ▼
Consumer state                    ──  brain posteriors, audit summary, dashboard, etc.
```

**`EventFilter` is canonical for v1 predicates.** It is the SQL-executable predicate
type used by the storage layer (`EventStore::query_events`) and the same predicate
applied in-memory by consumers replaying events. Arbitrary `Objective<Event>` impls are
NOT required to compile to SQL in v1 — that is an explicit non-goal. SQL compilation of
arbitrary objectives requires a partial-compilation story, failure modes, capability
detection, and a predicate AST — out of scope.

**`EventFilter` is a closed struct, not an open trait.** Every field maps to a SQL
predicate that the storage layer knows how to lower. Pack consumers compose filters
by setting fields; they do not extend the type. New predicates require a new field
plus a semver bump on `EventFilter` and on `EventStore::query_events`. The closed
shape is what makes "WHERE pushdown" a contract rather than a hope.

The v1 field set and its SQL lowering:

| Field        | Type                 | SQL fragment                                                                                                                                             |
| ------------ | -------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `kinds`      | `Vec<EventKind>`     | `kind IN (?, ?, …)` (omitted if empty)                                                                                                                   |
| `verbs`      | `Vec<String>`        | `verb IN (?, ?, …)` (omitted if empty)                                                                                                                   |
| `actors`     | `Vec<String>`        | `actor IN (?, ?, …)` (omitted if empty)                                                                                                                  |
| `substrates` | `Vec<SubstrateKind>` | `substrate IN (?, ?, …)` (omitted if empty)                                                                                                              |
| `after`      | `Option<i64>`        | `created_at > ?` (omitted if None)                                                                                                                       |
| `before`     | `Option<i64>`        | `created_at < ?` (omitted if None)                                                                                                                       |
| `session_id` | `Option<Uuid>`       | `session_id = ?` (omitted if None; ADR-041)                                                                                                              |
| `observed`   | `Vec<Uuid>`          | `EXISTS (SELECT 1 FROM event_observations o WHERE o.event_id = events.id AND o.entity_id IN (?, …))` (omitted if empty; ADR-041)                         |
| `selected`   | `Vec<Uuid>`          | `EXISTS (SELECT 1 FROM event_observations o WHERE o.event_id = events.id AND o.role = 'selected' AND o.entity_id IN (?, …))` (omitted if empty; ADR-041) |

The full predicate is the AND of all non-empty/non-None fields, ANDed with the
implicit namespace filter forced by the handler (§2). Match-all is an `EventFilter`
with all fields empty — `WHERE namespace = ?` only.

The `observed` and `selected` fields require the `event_observations` projection
table from ADR-041's migration to exist; the storage layer MUST reject filters
that set these fields against a database whose schema predates that migration.
The `session_id` field requires the `session_id` column on `events` from the same
migration.

### Filter semantics

- `kinds`: typed event discriminants. Use when consumers handle specific `EventKind`
  variants (projections, workers, replay). Example: a brain profile waking only on
  `EventKind::RecallExecuted`.
- `verbs`: causal/audit surface. Use when querying "which events were caused by request
  verb X" (audit, debugging). Example: "show me all events caused by `merge`."
- Within one field, values are OR'd (`kind IN (...)` / `verb IN (...)`).
- Across fields, predicates are AND'd (`kind IN (...) AND verb IN (...)`).
- Namespace scoping is supplied by `&NamespaceToken` at call entry, not as an
  `EventFilter` field.

Wire shape (request DSL):

- `kind=...` or `kinds=[...]` → `kinds: Vec<EventKind>`
- `verb=...` or `verbs=[...]` → `verbs: Vec<String>`

Both forms are accepted on the wire. Internally the filter struct names are plural.

Future predicate kinds become new fields on this struct with their own lowering
rule. Each addition is a semver bump on `EventFilter` and on `EventStore::query_events`
— this is non-negotiable, since the closed shape is what makes "WHERE pushdown"
a contract rather than a hope. Nesting (And/Or/Not trees) is explicitly deferred
— every consumer use case today is expressible as the conjunction of the listed
fields. If a real need for disjunctive event filters emerges, it gets its own ADR.

The `Objective<Event>` connection is provided via an adapter:

```rust
impl EventFilter {
    /// In-memory predicate evaluation. Semantics MUST match the SQL WHERE generator.
    pub fn matches(&self, event: &Event) -> bool { /* ... */ }

    /// View this filter as an Objective<Event>; passes return 1.0, fails return 0.0.
    pub fn as_objective(&self) -> EventFilterObjective<'_> {
        EventFilterObjective { filter: self }
    }
}

pub struct EventFilterObjective<'a> { filter: &'a EventFilter }

impl<'a> Objective<Event> for EventFilterObjective<'a> {
    fn score(&self, event: &Event, _ctx: &ObjectiveContext) -> f64 {
        if self.filter.matches(event) { 1.0 } else { 0.0 }
    }
}
```

This buys shared semantics without making the storage layer depend on arbitrary
objective compilation. Consumers that want a typed Objective surface get one; the
storage path stays SQL-native.

**The effective event predicate is `EventFilter` + handler-level outcome filter.** §2
of this ADR defines `outcome` as a post-query filter (not in `EventFilter` itself). For
consumers that need a single predicate object, future work may introduce:

```rust
pub struct EventQueryPredicate {
    pub filter:   EventFilter,
    pub outcomes: Vec<EventOutcome>,
}
```

with `matches` / `as_objective` semantics. Deferred until a consumer needs it.

**Pack-internal event aggregators SHOULD implement `Fold<Event, State>`** from ADR-024
rather than defining ad-hoc reducer types. Brain's `BalancedRecallProfile` is exactly
this — it accumulates posterior state from feedback events. Future audit summaries,
validation reports over event streams, or dashboard counters fit the same abstraction.
The combinators from ADR-024 (`SequentialFold`, `FilterFold`, `MapFold`, `DualFold`)
compose naturally over event streams.

**Deferred dispatch boundary**: no runtime event-delivery or Fold registry ships in v1.
ADR-017 now records `PackEventConsumer` as deferred design rather than an accepted
dispatch contract. The shipped surface is event append plus explicit event queries. A
future consumer contract may make the runtime responsible for delivery while leaving
Fold execution, state, snapshots, migrations, and cursor persistence with the pack, but
must first satisfy ADR-017's implementation prerequisites.

### 3b. Event ordering — weakly monotonic timestamps + deterministic tiebreaker

Events have **weakly monotonic** `created_at` timestamps. Equal timestamps are legal
(clock-skew, multi-threaded inserts in the same microsecond). Strict monotonicity is
not required and would be expensive to enforce across threads, processes, and storage
backends.

**Canonical replay order** (for `Fold<Event, State>` consumers and any deterministic
catch-up):

```sql
ORDER BY created_at ASC, event_id ASC
```

**Canonical newest-first order** (for human-facing listing):

```sql
ORDER BY created_at DESC, event_id DESC
```

`event_id` is compared by canonical UUID byte order. It does NOT need to encode true
insertion order — it only needs to provide a stable total order among events with
equal `created_at`. UUID v4's randomness is sufficient; UUID v7's time-ordering is
welcome but not required.

**Timestamp-only cursors are unsafe.** A future consumer that resumes with `since=t` after
processing event `(created_at=t, event_id=A)` may skip `(created_at=t, event_id=B)`.
Any future event consumer MUST use a compound cursor. `EventCursor` is an illustrative
design shape here; it is not a shipped storage or runtime type:

```rust
pub struct EventCursor {
    pub created_at: i64,    // microseconds UTC
    pub event_id:   Uuid,
}
```

Ascending catch-up query (the replay form):

```sql
WHERE created_at > :ts
   OR (created_at = :ts AND event_id > :id)
ORDER BY created_at ASC, event_id ASC
```

Newest-first (the list form):

```sql
WHERE created_at < :ts
   OR (created_at = :ts AND event_id < :id)
ORDER BY created_at DESC, event_id DESC
```

`EventStore` implementations that return ordered results MUST include `event_id` as
the deterministic tiebreaker. The shipped newest-first query does so. The ascending
catch-up query above remains deferred with the consumer contract because the current
API has no order or compound-cursor parameter. The `since` / `until` parameters on
`list(kind="event")` remain timestamp-only (human-facing); any future programmatic
consumer must persist the full cursor itself.

**Deferred**: a monotonic append-sequence counter (`event_seq`) is NOT introduced in
v1. The timestamp+id pair gives deterministic replay order. A true commit-order
counter would only be needed if a consumer requires distinct "happened-before" causal
ordering — a different invariant from replay determinism. Add when evidence demands.

### 4. Composite index — schema migration

The existing events table has four single-column indexes (`namespace`, `verb`,
`substrate`, `created_at DESC`). The current and reserved future query patterns are:

1. Unfiltered listing: `WHERE namespace = ? ORDER BY created_at DESC LIMIT ?`
2. Future cursor-based catch-up (§3b): `WHERE namespace = ? AND (created_at > :ts OR
   (created_at = :ts AND event_id > :id)) ORDER BY created_at ASC, event_id ASC`

A composite index covering both `created_at` and `event_id` lets the planner satisfy
the equality predicate, range scan, sort, AND tiebreaker in a single index walk —
without it, the tiebreaker forces a row-by-row lookup or a file sort once
multiple events share a microsecond.

A new versioned migration ([ADR-015](ADR-015-schema-migrations.md)) adds:

```sql
CREATE INDEX IF NOT EXISTS idx_events_ns_created_id
    ON events(namespace, created_at DESC, id DESC);
```

(Use `id` or `event_id` per the storage column name — see `crates/khive-storage/src/event.rs`.)

Additive. No existing index dropped. No data migration. The migration is required at
the time this ADR is implemented; deferring it means every deployment that grows to
non-trivial event counts hits both the file-sort degradation AND the tiebreaker
lookup penalty before a migration is available.

### 5. Runtime operations

A new method `list_events` on the runtime provides the typed bridge from the pack
handler to the store:

```rust
pub async fn list_events(
    &self,
    token: &NamespaceToken,
    filter: EventFilter,
    page: PageRequest,
) -> RuntimeResult<Page<Event>>;
```

Namespace scoping is supplied via `&NamespaceToken`, not via a string parameter on
`EventFilter` or call signatures. Per ADR-007, the token is the authorization proof;
raw namespace strings are not trusted at the events query boundary. The runtime
derives the namespace from the token internally when constructing the store call.

The `get` verb's UUID resolution is extended to fall through to `EventStore::get_event`
after entity/note/edge misses.

No new field on `KhiveRuntime`. `runtime.events(namespace)` already exists at the
storage-trait layer.

## Rationale

### Why `list(kind="event")` instead of dedicated `list_events` / `search_events`

[ADR-016](ADR-016-request-dsl.md) established `kind=` as the substrate discriminator for
exactly this expansion pattern. Adding `kind="event"` is a one-line catalog update;
adding dedicated verbs would split documentation, contradict the single-surface
principle, and force agents to learn a second naming convention for the same operation
shape.

The discoverability concern (dedicated verbs are more explicit) does not apply here —
the dynamic verb catalog in the `request` description already lists all verbs and their
valid `kind` values.

### Why FTS over events is excluded in v1

The `Event.data` field is `Option<serde_json::Value>`. Full-text search over JSON
requires either indexing the serialized string (fragile, key-order-dependent) or
extracting fields explicitly (schema knowledge FTS does not have). The `EventFilter`
predicate set covers every access pattern currently known: filter by verb, outcome,
actor, substrate, time range. Deferring FTS avoids locking a wrong text-extraction
strategy before the use case is concrete.

### Why outcome filter is post-query

`EventFilter` is a public type in the storage crate. Adding an `outcomes` field is a
breaking change to downstream consumers that construct `EventFilter` directly. The
post-query filter avoids that semver event for a feature that personal deployments
rarely stress (most events are `success`; deny events are the interesting minority at
low volume).

When volume justifies index-backed filtering, `EventFilter` can be extended under a
semver bump. The post-query approach in v1 is the right tradeoff between completeness
and stability.

### Why the composite index is added now

The single-column indexes cannot serve the dominant query pattern without a file sort.
At low event volume this is invisible; at thousands of events it degrades to a full
table scan with sort. The composite index is a one-line DDL addition with no schema
risk; deferring it means every deployment that grows beyond the trivial case hits the
degradation before a migration is available.

### Why `create`/`update`/`delete` over events return errors rather than silently no-op

Silent no-ops on a prohibited operation hide bugs in agent code. An agent that calls
`delete(id=<event_uuid>)` expecting events to be mutable has a logic error; returning a
clear error ("events are immutable") surfaces it immediately instead of letting the
agent conclude the operation succeeded.

For `update`, the check must occur after UUID resolution (so callers who pass an event
UUID without explicit `kind` are caught) but before any patch is applied (so no
partial mutation happens before the rejection).

## Alternatives Considered

| Alternative                                            | Why rejected                                                                                      |
| ------------------------------------------------------ | ------------------------------------------------------------------------------------------------- |
| Dedicated verbs `list_events` / `get_event`            | Contradicts ADR-016 verb consolidation; duplicates existing structure; splits documentation.      |
| GQL/SPARQL over events via `query(...)`                | Events are tabular with no edges; graph patterns are meaningless on row data.                     |
| FTS via `search(kind="event", query=...)`              | `data` field is JSON; no natural FTS column; useful queries are predicate-based. Deferred.        |
| `count(kind="event", group_by=...)` now                | Requires new GROUP BY path in storage; disproportionate to current use case. Deferred.            |
| Index-backed outcome filter (extend `EventFilter`)     | Breaking semver event for the storage crate; current volume doesn't justify.                      |
| Skip composite index until needed                      | Predictable degradation as event tables grow; one-line DDL prevents it now.                       |
| Silent no-op on `create`/`update`/`delete` over events | Hides agent logic errors; explicit immutability error is more diagnostic.                         |
| Allow callers to override default ordering             | YAGNI; `created_at DESC` covers every known use case; can be added without breaking the contract. |

## Consequences

### Positive

- The Event substrate becomes fully first-class on the agent surface: created at dispatch
  time, queryable through `list`, retrievable through `get`.
- Downstream audit consumers can poll `list(kind="event", verb="...", since=...)` via the
  standard MCP surface without coupling to SQLite internals.
- The `Resolved::Event` runtime variant becomes reachable from `get`.
- The composite index on `(namespace, created_at DESC)` eliminates file sorts on the
  dominant query path before they become observable.

### Negative

- The list handler grows an event branch. Maintenance surface increases by one match arm
  plus the `EventFilter`-construction sub-struct. Bounded scope.
- Outcome filtering is post-query in v1. A caller filtering on `outcome="denied"` over a
  namespace with many success events fetches more rows than needed. Acceptable at
  typical scale; tracked for future when high-volume deployments stress it.
- The `get` UUID-resolution loop adds a third storage call in the miss path (entity miss
  → note miss → edge miss → event lookup). In practice agents calling `get` know the
  substrate; this degradation is only observable on unknown-UUID calls.

### Neutral

- No new top-level verbs. The MCP surface continues to expose `request` as the only tool
  ([ADR-016](ADR-016-request-dsl.md)). The catalog description gains `kind="event"`
  under `list`.
- Events are never returned by `search(kind="entity")` or `search(kind="note")`. The
  substrates remain independent; cross-substrate navigation for events is not in scope.
- The immutability contract is a new enforcement path, not new behaviour. Events were
  always immutable; the error just makes the boundary explicit.

## Implementation

### Schema migration

Migration V8 (`events_namespace_ts_id_idx`). The new query surface index is owned by this ADR. See ADR-015's Migration Ledger for the full version map.

```rust
// crates/khive-db/src/migrations.rs
VersionedMigration {
    version: 8,
    name: "events_namespace_ts_id_idx",
    up: "CREATE INDEX IF NOT EXISTS idx_events_ns_created_id \
         ON events(namespace, created_at DESC, id DESC);",
}
```

The trailing `id DESC` column serves the §3b tiebreaker — without it, the planner can
range-scan on `(namespace, created_at)` but must do a row-by-row lookup or file sort to
honor the `event_id` tiebreaker once multiple events share a microsecond.

### Runtime additions

```rust
// crates/khive-runtime/src/operations.rs
impl KhiveRuntime {
    pub async fn list_events(
        &self,
        token: &NamespaceToken,
        filter: EventFilter,
        page: PageRequest,
    ) -> RuntimeResult<Page<Event>> {
        let ns = token.namespace();
        let store = self.events(ns)?;
        store.query_events(filter, page).await.map_err(Into::into)
    }
}
```

### Pack handler additions

- `list` handler: add `KindSpec::Event` match arm; construct `EventFilter` from wire
  params; force caller's namespace; apply post-query outcome filter with the bounded
  over-fetch loop
- `get` handler: extend UUID resolution to check `EventStore::get_event` after
  entity/note/edge misses; branch on `Resolved::Event`
- `create`/`update`/`delete` handlers: add immutability guard that returns
  `InvalidParams("events are immutable")` when the target kind/UUID resolves to an event
- Vocab registration: register `"event"` as a valid `kind` for `list`. `get` does not
  use `kind` — UUID resolution does the dispatch

### Tests

| Scenario                                                | Assert                                                                                    |
| ------------------------------------------------------- | ----------------------------------------------------------------------------------------- |
| Dispatch a `create` verb; `list(kind="event", limit=5)` | Returns ≥1 event with the right `verb` and `outcome`                                      |
| `list(kind="event", outcome="denied")`                  | Returns only denied events; post-filter respects offset/limit                             |
| `list(kind="event", since=<t>, until=<t+1h>)`           | Time-bounded results, sorted DESC                                                         |
| `get(id=<event_uuid>)`                                  | Returns the event record                                                                  |
| `create(kind="event", ...)`                             | Returns `InvalidParams` error                                                             |
| `update(id=<event_uuid>, ...)`                          | Returns `InvalidParams("immutable")` error after resolution, before patch                 |
| `delete(id=<event_uuid>)`                               | Returns `InvalidParams("immutable")` error                                                |
| Cross-namespace isolation (superseded, see note)        | Caller in namespace A cannot list events from namespace B even if `namespace=B` is passed |

> **Note (2026-12-03).** The last row of the table above and the **Namespace isolation**
> paragraph in §2 are superseded; both stay for the record. A namespace scopes a request;
> it does not separate one caller from another. What holds:
>
> - A caller reads the namespace it names: `list(kind="event", namespace="B")` returns the
>   events in B to any caller the gate admits.
> - A `list` with no `namespace` reads the caller's configured read scope.
> - `get(id=<event id>)` resolves an event in any namespace ([ADR-007](ADR-007-namespace.md)
>   Rule 2).
>
> Separation between actors is by store, per [ADR-007](ADR-007-namespace.md) Rules 0 and 1:
> an operator who needs actor A unable to read actor B's events gives each its own store, or
> installs a gate that refuses by namespace. Where this ADR calls ADR-007 an isolation
> contract, read it as this scope rule.

## References

- [ADR-004](ADR-004-substrate-observables.md): Substrate observables — Event as the third
  substrate; immutability contract
- [ADR-005](ADR-005-storage-capability-traits.md): Storage capability traits — `EventStore`
  trait this ADR consumes
- [ADR-007](ADR-007-namespace.md): Namespace — isolation contract enforced by the
  handler
- [ADR-014](ADR-014-curation-operations.md): Curation operations — `update`/`delete`
  semantics that this ADR's immutability guard sits in front of
- [ADR-015](ADR-015-schema-migrations.md): Schema migrations — pattern for the composite
  index addition
- [ADR-016](ADR-016-request-dsl.md): Request DSL — `kind=` discriminator expansion this
  ADR uses; single MCP surface
- [ADR-018](ADR-018-authorization-gate.md): Authorization gate — dispatch-time event
  emission this ADR provides the query surface for
- `crates/khive-storage/src/event.rs`: `EventStore` trait, `EventFilter`, `Event` type
- `crates/khive-db/src/stores/event.rs`: `SqlEventStore` — `query_events`, existing DDL
  and indexes
- `crates/khive-runtime/src/operations.rs`: `Resolved::Event` variant
- `crates/khive-pack-kg/src/handlers/`: `handle_list`, `handle_get`, `handle_update`,
  `handle_delete` — extension points

## Amendment: additive compound event pages (2026-10-06, #4118)

**Status: Accepted (2026-10-06).** Acceptance is required before dependent implementation merges.
`brain.event_page` adds a count-free ordered read. Existing KG event list/get and
`brain.events` debugging behavior remain unchanged. This amendment changes no event
producer, historical row, or task lifecycle recording.

The request accepts required inclusive `since`, optional exclusive `until`, optional
`kind` and `kinds`, `namespaces`, `exclude_namespaces`, `actor`, `all_actors`, `limit`,
and `after`. Times use the existing brain time parser. Kind selectors combine and
deduplicate. Limit defaults to 100 and must be an integer from 1 through 1000.
Namespace selections are capped at 16 and exclusions at 32. Default selection is the
token's namespace; an empty selection is empty. Explicit selections intersect the
token's current visibility. Valid invisible or nonexistent names disclose no
existence-specific information. Exclusions apply in storage before ordering/limit.
Actor aliases, explicit-actor authorization and serving-runtime fleet readers follow
the unchanged `brain.event_counts` policy. `all_actors` never broadens namespaces.

The response contains stored event fields, page `count`, `has_more`, nullable
`next_after`, resolved `since`/`until`, authorized nonexcluded namespace `scope`, and
`consistency: "live_ordered_window"`. Event `id` is canonical, distinct from any
payload-level ID; `created_at` is RFC3339 with microsecond precision. Payloads and
metadata are preserved. No full-window total is implied. Current and historical GTD
event-plane audit rows lack task ID and prior/new status; the reader leaves those
fields absent. It must not reconstruct them from current task state or join an
unlinked lifecycle table. Future typed GTD success-audit enrichment is separate work
and is not a prerequisite for this read API.

Pages use the exact ascending `(created_at, physical ID text BINARY)` order specified
in [ADR-005](ADR-005-storage-capability-traits.md)'s compound-page amendment. The
first omitted `until` freezes server time; subsequent omissions reuse the cursor's
bound. A cursor is at most 512 bytes and has the canonical form
`ep1:<until_us>:<last_created_at_us>:<hex physical ID>:<SHA256 binding>`. Integers use
canonical signed decimal and hex is lowercase. The digest binds the version, current
principal kind/ID, window, kinds, authorized actor aliases, authorized requested
namespaces, and exclusions. Limit may change. Invalid, noncanonical or mismatched
cursors are refused before storage reads, without echoing their contents.

The digest detects accidental reuse; it is unsigned and conveys no authority.
Every continuation reauthorizes against the current token and serving actor policy.
Returned rows violating the requested scope, predicates or order cause an invariant
error; post-filtering must not hide a broken storage predicate. Runtime fetches a
bounded peek from every candidate/plane, globally merges them, and derives the next
cursor from the last returned row only when the peek proves `has_more`.
Equal physical time/ID keys in a fetched or merged prefix are refused before clipping
the page, because a strict cursor cannot represent a position between them. This is
an explicit invariant failure, not deduplication or repair of the event plane.

Budget refusals are typed and never silent. A storage leaf that would pass its 1 MiB
raw-text budget stops before that row and names the row's order key (ADR-005). Rows
ordered before the earliest such key across all leaves are servable; later rows are
not, because a stopped leaf's later rows are unknown. If at least `limit` servable
rows precede the key, the page is returned normally with `has_more: true`, subject
to the aggregate and response budgets, because the stopped row proves that more rows
exist. If the aggregate budget permits the fetched windows and the stopped row is the
first row after the cursor, it alone exceeds the leaf budget and no limit can serve it: the
request fails with `row_exceeds_budget`, which carries that row's canonical event
`id` and a server-issued `resume_after` cursor positioned at the row and bound to the
same window, principal, kinds, actors, namespaces and exclusions. A one-row page whose
serialized response exceeds 4 MiB fails the same way. Other multi-row leaf or response
budget failures, and any 32 MiB aggregate failure, return `page_budget_exceeded`
without a cursor. The aggregate charges serialized rows from each namespace's fetched
window, including peek rows, before the merged rows are truncated to `limit`, so it
can refuse even at `limit=1`. Lower `limit` where possible, retaining the same filters
and `after`. If the aggregate budget still refuses at `limit=1`, request fewer
namespaces or a smaller time window in a fresh traversal without `after`. Page any
remaining subsets separately if the original selection is still needed; smaller
queries may still hit a budget. Preserve a known prior `until` by passing it
explicitly. Omitting both `after` and `until` freezes a new server-time bound. Continuing
from `resume_after` skips exactly that row, by the caller's own act, and the row stays
readable by ID through the existing event get. This is the only place the page API
omits a row. Neither refusal carries the row's payload or its raw order key. Whether
production stores hold rows above these budgets has not been measured.

Independent reads form a live view, not a snapshot or sequence/highwater stream.
Only a newly persisted key greater than the cursor and inside the frozen window can
appear later. Backdated inserts and equal-time lower-ID inserts may fall before the
cursor and remain unseen. Tests must demonstrate both the greater-key case and this
limitation. Exhaustive ID parity against `window_event_total` uses a quiescent,
explicitly frozen window with identical namespace, actor and kind selectors and a
successful, untruncated count read. No moving-population parity claim is valid.

The [event-page API guide](../../crates/khive-pack-brain/docs/api/event-pages.md)
contains call examples and resource limits. Acceptance also covers real feedback
and GTD writers through MCP, unchanged payloads, missing GTD fields, sparse filters,
authorization changes, malformed cursors, and explicit budget failures. For budgets
it requires an oversized event that refuses at limit 1 with its ID and cursor and
whose continuation returns the next row; a control that drops `resume_after` and
stays refused at that position; a multi-row page over budget that refuses without a
cursor; and two rows that together exceed the leaf budget, read one per page at
limit 1.

## Amendment: grouped note counts (2026-12-01, #7127)

**Status: Proposed (2026-12-01).** Acceptance is required before dependent implementation merges.

This amendment answers row K52 of the user friction list (#7119), which reads in full:

| ID  | Issue                                                 | Release | Observed behavior                                                                                                                                                         | Generic reproduction                                                                                                                       | Why it matters                                                                          | Frequency and roles                                           | Impact     | Acceptance checks                                                                                                                                                |
| --- | ----------------------------------------------------- | ------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------ | --------------------------------------------------------------------------------------- | ------------------------------------------------------------- | ---------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| K52 | Count graph records by note kind or annotation anchor | 0.20.0  | `count` accepts events. `stats` includes whole-visible graph totals and edges by relation. The checked surfaces lack note-kind or per-anchor totals for a selected scope. | Seed a small graph with two anchors and known counts by note kind, then compare the available aggregate results with those fixture counts. | A coverage check has to fetch and count every row even when it needs only a few totals. | Live count refusal and stats help checked. Graph maintainers. | Costs time | A bounded graph count returns the fixture's expected totals by note kind.<br>Filtering to one annotation anchor and scope excludes all rows outside that filter. |

### 1. Request

`count` accepts a second substrate. `count(kind="note", group_by="note_kind")` counts
notes per stored note kind. The sentence in §Grouped event counts that other substrates
are not accepted by `count` now reads: substrates other than `event` and `note` are not
accepted. Grouped event counts keep their parameters, refusals and response unchanged.

For `kind="note"` (matched case-insensitively, as `event` is) the accepted fields are:

- `group_by`, required. The only value is `note_kind`; any other value is refused before
  any read.
- `annotates`, optional. One record reference in any form `get` resolves.
- `namespace`, optional. One namespace name, applied by dispatch as for every verb (§3).

Every other field, the event filters included, is refused as unknown before any read.

### 2. What is counted

A counted note is live (`deleted_at` is null) in any lifecycle status, active and
archived alike. This is the population of the `notes` total in `stats`, less message
notes (§5). Each counted note falls in exactly one bucket, its stored `kind`, preserved
exactly as stored. The response has the shape of grouped event counts: an object mapping
each observed note kind to an integer count, `{}` when nothing matches, and no
zero-valued buckets. A lifecycle-status selector is not part of this amendment.

### 3. Scope

Without `namespace`, the scope is the sealed caller token's visible namespaces, the same
set `stats` sums over. With `namespace`, the scope is exactly that namespace under the
dispatch's explicit-namespace rule, which every verb follows: dispatch narrows the token to
that one namespace before the handler runs, and the Gate decides whether the caller may read
it. A Gate refusal is the refusal (`PermissionDenied`), returned before any read. A namespace
that holds no matching notes counts `{}`, as `stats` gives zeros for it. This replaces an
earlier wording that admitted an explicit namespace only from the caller's default visible
set, because the handler never sees that set once dispatch has narrowed the token, and a
second read authority beside the Gate, enforced by `count` alone, is not wanted.

### 4. Annotation anchor

`annotates` is resolved through the same by-ID read contract as `get` (ADR-007 Rev 6)
before any count. If the reference resolves to no record the caller can read (absent,
deleted, refused by the read gate, or a message note outside the caller's mailbox view),
`count` refuses with `count: annotates anchor not found or not readable: <reference>`,
quoting the reference as supplied. It is never answered with `{}`, which would read as an
anchor that has no annotations.

With a resolved anchor, a note in scope is counted when it is the source of at least one
live `annotates` edge whose target is the anchor. A note with several such edges counts
once. The scope applies to the counted note. The edge's own namespace is not filtered,
as in the annotation hydration `get` performs for an edge (#803).

### 5. Message notes are excluded

Notes of kind `message` are never counted, and `message` never appears as a bucket, with
or without an anchor. A message note is readable per actor, not per namespace: `get`,
`list` and `neighbors` admit it only through the caller's mailbox view, which grants an
inbound copy to its recipient and an outbound copy to its sender. A namespace count would
include mail between other actors who share the namespace, and the caller would learn how
much mail they exchange. Mailbox totals are comm's question, answered inside the mailbox
view. Counting message notes here would need the store-side mailbox scope inside the
grouped query, and that is a separate amendment.

### 6. Storage

The count is read through the provided `NoteStore::count_notes_by_kind` method defined
in [ADR-005](ADR-005-storage-capability-traits.md)'s grouped note counts amendment of
the same date. Its default answers that grouped note reporting is unavailable. `count`
then refuses with `count: grouped note counts are not supported by this store`. It never
falls back to listing, paging or scanning note rows to build the answer, because that
fallback is the cost K52 reports. A storage error from an implemented method remains an
error. In the SQLite backend the anchor filter and the grouping run as one statement
over one read snapshot; unlike grouped event counts, the namespaces of the scope are
not read one after another.

The statement uses existing indexes. Whether it needs another is measured in the
implementation pull request; a new index comes back as its own amendment.

### 7. What does not change

Grouped event counts, `stats` and its totals (including ADR-023's stats amendment),
`list`, `search`, the storage schema, and every mailbox rule.

### 8. Acceptance

The fixture holds two anchors A and B and notes of known kinds in two visible namespaces,
plus one archived note, one deleted note, a message note that annotates A, a note with
two `annotates` edges to A, a note that annotates only B, and a note whose only
`annotates` edge to A is deleted.

- Without filters, each bucket equals the fixture's count for that kind over the visible
  set: the archived note is counted, the deleted note is not, and `message` is absent.
- With `annotates=A`, only notes annotating A are counted; the two-edge note counts once;
  the note whose edge is deleted and the B-only note are absent.
- With one visible `namespace`, only that namespace's notes are counted.
- With an explicit `namespace` the Gate decides: a namespace the Gate refuses is refused
  before any read, and a namespace that holds no notes counts `{}`.
- An unknown anchor id, and a message note outside the caller's mailbox view used as the
  anchor, are each refused with the reference named; neither returns `{}`.
- A store whose method returns the unavailable default is refused by name, and a counting
  control store shows that no note row was read.
- `verb` with `kind="note"`, and `group_by="verb"` with `kind="note"`, are refused before
  any read.
- On a fixture with known totals, the unfiltered buckets sum to the `stats` `notes` total
  less the fixture's message notes.
- Every existing grouped event count test passes unchanged, and the `count` verb help
  describes both substrates.

## Amendment: committed GTD write evidence (2026-11-28, #6698)

**Status: Proposed (2026-11-28).**

Committed GTD writes carry typed evidence as specified by [ADR-019 Amendment 10][gtd-write-evidence].
The earlier statement about missing task IDs and prior and new statuses describes rows written before that amendment.
The rule above that the reader does not reconstruct those fields from current task state or join an unlinked lifecycle
table stands unchanged.
ADR-019 Amendment 10 supplies the GTD success-audit enrichment deferred in the event-page decision above.

[gtd-write-evidence]: ADR-019-gtd-pack.md#amendment-10-2026-11-28-committed-gtd-transition-evidence-6698
