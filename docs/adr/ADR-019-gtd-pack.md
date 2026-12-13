# ADR-019: GTD Pack

**Status**: accepted\
**Date**: 2026-05-23\
**Authors**: khive maintainers

## Context

The pack standard (ADR-017) specifies how vocabulary, verbs, kind specialization, and
edge endpoint rules compose into a runtime. khive ships three first-party packs as
canonical references for the system. The kg pack carries the foundational vocabulary
(ADR-001, ADR-013). The memory pack covers agent recall (**ADR-021**).

The GTD pack is the third — and the canonical example of a **lifecycle-shape pack**.
Where kg owns structural vocabulary (concepts, documents, observations) and memory
owns temporal recall, GTD owns a state-machine: tasks move through `inbox → next →
active → done | cancelled` over time, with explicit transitions and validation.

This ADR specifies the GTD pack: its kind, verbs, lifecycle, edge endpoints, kind
hook, and storage shape. It demonstrates that the pack standard supports non-KG
domains without forking the substrate.

The system must satisfy:

1. **No substrate fork.** Tasks ride on the existing notes table. No new storage
   trait or parallel CRUD path exists; the `properties` JSON column carries
   GTD-specific fields. V16 adds invariant triggers without changing the task row
   shape.
2. **Five disjoint verbs.** No collision with the kg pack's shared CRUD. GTD's verbs
   express lifecycle intent (`assign`, `next`, `complete`, `tasks`, `transition`),
   not generic CRUD.
3. **Hybrid search reuse.** Tasks ride the existing notes FTS5 + vector pipeline.
   `search(kind="note", query=...)` over task content works the same as for any
   other note kind.
4. **Cross-pack composition.** A task can link into the KG via `implements <concept>`
   or be annotated by an `insight` note. The pack-extensible edge endpoint mechanism
   (ADR-017's `EDGE_RULES`) makes `depends_on: task → task` legal without changes
   to ADR-002.
5. **Two equivalent paths to the same outcome.** `gtd.assign(title="x")` and
   `create(kind="note", note_kind="task", title="x")` produce the same task record.
   The pack-owned verb is a flavored convenience over the shared CRUD path.

## Decision

### Pack identity

```rust
// crates/khive-pack-gtd/src/lib.rs
pub struct GtdPack { ... }

impl Pack for GtdPack {
    const NAME:         &'static str             = "gtd";
    const NOTE_KINDS:   &'static [&'static str]  = &["task"];
    const ENTITY_KINDS: &'static [&'static str]  = &[];
    const HANDLERS:     &'static [HandlerDef]    = &[
        HandlerDef { name: "gtd.assign",     description: "Create a task with optional dependencies.",       visibility: Visibility::Verb },
        HandlerDef { name: "gtd.next",       description: "List actionable tasks (status next or active).", visibility: Visibility::Verb },
        HandlerDef { name: "gtd.complete",   description: "Mark a task done (or cancelled) with an optional result note.", visibility: Visibility::Verb },
        HandlerDef { name: "gtd.tasks",      description: "Filtered task list.",                            visibility: Visibility::Verb },
        HandlerDef { name: "gtd.transition", description: "Explicit GTD status transition.",                visibility: Visibility::Verb },
    ];
    // ADR-023 §4: pack-prefixed verb names — `gtd.assign`, `gtd.next`, etc.
    const EDGE_RULES:   &'static [EdgeEndpointRule] = &[
        EdgeEndpointRule {
            relation: EdgeRelation::DependsOn,
            source:   EndpointKind::NoteOfKind("task"),
            target:   EndpointKind::NoteOfKind("task"),
        },
    ];
}
```

### Notes-as-tasks: zero substrate fork

A `task` is a note. `kind = "task"` is registered with the runtime via `NOTE_KINDS`.
The `properties` JSON column carries every GTD field:

```json
{
  "status": "next",
  "priority": "p1",
  "assignee": "operator",
  "due": "2026-06-01T10:00:00Z",
  "start": null,
  "end": null,
  "depends_on": ["abc12345", "def67890"],
  "tags": ["retrieval", "v1"],
  "description": "...",
  "completed_at": null,
  "transition_note": null,
  "result": null
}
```

The notes table's column shape is unchanged: `"task"` in `note.kind` and the JSON
properties above carry task state. GTD separately owns the auxiliary lifecycle-audit
table described below. Core migration V16 adds cycle-guard triggers to `notes` and
`graph_edges`; it adds no task columns or parallel task table.

### GTD lifecycle

```text
inbox     → next | waiting | someday | active | done | cancelled
next      → active | waiting | someday | done | cancelled
active    → next | waiting | someday | done | cancelled
waiting   → next | active | someday | done | cancelled
someday   → next | active | done | cancelled
done      → (terminal — no outgoing transitions)
cancelled → (terminal — no outgoing transitions)
```

`done` and `cancelled` are **permanently terminal**: `allowed_transitions` returns `&[]`
for both states, and tests assert no transitions are permitted out of them (decision
GTD-AUD-001 / issue #273). Use `gtd.assign` to create a new task when reopening
semantics are required.

Transition validation lives in the `transition` verb handler. Illegal jumps (e.g.,
`done → inbox`) return `RuntimeError::InvalidInput` with the allowed-set message.
A same-status request returns `transitioned: false`, the explanation under `reason`, and a
`note_recorded` flag. Omitted, null, empty or whitespace-only notes leave a guarded read
assertion. Canonical dispatch records a nonblank note as described below. Atomic v1 refuses
a nonblank note under ADR-099.

`gtd.complete` uses this same table, with a target of `done` by default or
`cancelled` when requested. It does not add a narrower "actionable only" gate:
`inbox`, `waiting`, and `someday` all have legal direct terminal transitions above,
so `complete` accepts them just as `transition` does. Terminal source states remain
rejected.

### Status / priority aliases

Aliases normalize at the verb boundary:

| Wire input    | Canonical |
| ------------- | --------- |
| `in_progress` | `active`  |
| `todo`        | `inbox`   |
| `blocked`     | `waiting` |
| `later`       | `someday` |
| `finished`    | `done`    |

Priorities `p0`/`p1`/`p2`/`p3` map to note `salience` `1.0`/`0.75`/`0.5`/`0.25` so
hybrid search (ADR-012) can rank actionable items naturally without needing
task-specific knowledge in retrieval.

### GTD verbs

| Verb             | Purpose                                                                                                                                                         |
| ---------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `gtd.assign`     | Create a task. Args: `title`, `priority?`, `status?`, `assignee?`, `due?`, `depends_on?`, `tags?`, `description?`. Returns the task envelope.                   |
| `gtd.next`       | List actionable tasks (`status ∈ {next, active}`), priority-sorted. Args: `limit?`, `assignee?`, `include_blocked?`.                                            |
| `gtd.complete`   | Validate transition to a terminal state, record `completed_at` and optional `result`. Args: `id`, `status?` (`done` or `cancelled`; default `done`), `result?`. |
| `gtd.tasks`      | Filtered list. Args: `status?`, `assignee?`, `priority?`, `limit?`, `offset?`.                                                                                  |
| `gtd.transition` | Explicit lifecycle change with full transition validation. Args: `id`, `status`, `note?`.                                                                       |
| `gtd.census`     | Read-only raw timestamp evidence counts; optional bounded candidate rows. See Amendments 4 and 6.                                                               |
| `gtd.repair`     | Preview explicit historical corrections (Amendment 7); `apply=true` commits each accepted row with mandatory repair audit. Args: `items`, `apply?`.             |

`gtd.assign` accepts `to` as an alias for `assignee` and refuses a request that supplies both
spellings, even when they agree or one is null.

No collision with kg pack's shared CRUD. ADR-017's `VerbRegistry` registers the
GTD verbs as `gtd`-owned. The kg pack's `create(kind="note", note_kind="task", ...)`
path also produces tasks — see "Two equivalent paths" below.

`gtd.complete` and `gtd.transition` follow ADR-007's by-ID contract. Their `id`
argument accepts a full UUID or a unique 8+ character hexadecimal prefix and
resolves without a namespace filter. A task created under a legacy namespace is
therefore directly transitionable and completable by ID; its stored namespace
remains unchanged attribution, while authorization stays at the Gate.

### `depends_on` as both property and edge

When `assign` (or shared `create`) creates a task with `depends_on: ["abc12345",
"def67890"]`:

1. Each ID accepts a full UUID or unique 8+ character hexadecimal prefix. Prefix
   resolution is scoped to the caller's primary namespace, and the resolved target
   must be a task in that namespace before the dependency write proceeds.
2. The full UUIDs are stored in `properties.depends_on` for self-describing record
   shape.
3. **Plus**: one `depends_on` edge is created per dependency, with the new task as
   source and the dependency as target.

The edge creation is legal because GTD's `EDGE_RULES` declares `depends_on: task →
task`. Without that rule, ADR-002's base contract (entity → entity for `depends_on`)
would reject the link.

Edge creation runs from `TaskHook::after_create`. Per ADR-017, post-write hook
failures are logged via `tracing::warn!` and do not propagate to the caller — the
storage write already succeeded. The property captures the same information; a
missing edge is a degraded result, not a failure.

### Dependency integrity and diagnostics (2026-08-01 amendment)

Task dependency graphs are acyclic at both public write surfaces. Before a generic
`update` writes `properties.depends_on` on a task, the task kind hook validates full
UUIDs in canonical lowercase-hyphenated form, live task targets in the same namespace,
direct self-dependencies, and property reachability. Before the generic `link` verb writes a
task-to-task `depends_on` edge, the same hook checks edge reachability. Atomic bulk-link input is
validated as one proposed graph, so a cycle formed entirely inside one batch is
rejected before any edge is stored. Both walks fail closed at a 20,000-node/edge
safety bound instead of accepting an unverified dependency. The property walk charges
every traversed array entry, including duplicate targets, before adding it to the queue;
high duplicate fanout therefore cannot evade the edge budget through node deduplication.

Typed hooks are necessary for precise request errors but insufficient as the durable
invariant: two processes can both validate against the same pre-write snapshot, and
`kkernel exec --ops-file --atomic` prepares every operation before its single commit
pass. Core migration V16 (`016-gtd-dependency-cycle-guards.sql`) therefore installs
narrow `BEFORE INSERT`/`BEFORE UPDATE` triggers on `notes` and `graph_edges`. The trigger
walk runs inside SQLite's serialized writer transaction, sees earlier writes in the
same atomic unit, and rejects the later direction of an opposite-request race. It
normalizes accepted UUID text spellings to one comparison key so an alternate spelling
cannot bypass that durable check. It traverses only array-valued `depends_on` properties;
legacy scalar/object values remain diagnostically broken data, not phantom edges. It
considers only live task property paths and live task-to-task `depends_on` edges;
soft-deleted rows and unrelated writes are excluded. Existing cyclic data is not
rewritten at migration time. Inserting a live task whose ID already has dangling edge
endpoints, reactivating a tombstoned task, or converting another note kind into a live
task is rejected when those pre-existing `depends_on` edges would thereby expose a live
cycle; acyclic and unrelated edge activations remain valid. An ID replacement excludes
the disappearing old endpoint from reachability while still rejecting cycles in the
post-update graph. A later governed mutation therefore cannot preserve, expose, or close
a cycle.

Reads keep dependency failure distinct from lifecycle status. Task envelopes returned
by `gtd.tasks` and `gtd.next` carry:

- `dependency_state`: `ready`, `blocked`, or `broken`;
- `actionable`: true only for a `next`/`active` task whose dependencies are ready;
- `blocked_by`: one entry per unresolved blocker, with a structural state such as
  `pending`, `cancelled`, `soft_deleted`, `missing`, or `invalid`.

`gtd.next` preserves its default actionable-only behavior. Passing
`include_blocked=true` also returns `next`/`active` tasks whose dependency state is
blocked or broken, sorted after ready work. This gives operators a diagnostic view
without silently scheduling broken tasks. `gtd.tasks` always adds diagnostics to the
tasks on the requested page.

### `TaskHook`: kind specialization for shared CRUD

The kg pack's shared `create` handles `note_kind="task"` through GTD's `KindHook`:

```rust
// crates/khive-pack-gtd/src/hook.rs
pub struct TaskHook;

#[async_trait]
impl KindHook for TaskHook {
    async fn prepare_create(
        &self,
        runtime: &KhiveRuntime,
        args: &mut Value,
    ) -> Result<(), RuntimeError> {
        // Normalize GTD-flavored input (title, priority, status, assignee, ...)
        // into kg's CreateParams shape (name, content, salience, properties).
        // ...
    }

    async fn after_create(
        &self,
        runtime: &KhiveRuntime,
        id: Uuid,
        args: &Value,
    ) -> Result<(), RuntimeError> {
        // Resolve depends_on IDs and create depends_on edges (best-effort).
        // Log on failure; do not propagate.
        // ...
    }

    async fn validate_note_update(/* ... */) -> Result<(), RuntimeError> {
        // Reject direct or transitive properties.depends_on cycles.
        // ...
    }

    async fn normalize_note_update(/* ..., args: &mut Value */) -> Result<(), RuntimeError> {
        // Keep note.content and properties.description synchronized. The
        // dependency-property validator above runs after this returns, through
        // the registry's sequencing -- this method must not call it.
        // ...
    }

    async fn validate_links(/* batch ... */) -> Result<(), RuntimeError> {
        // Reject direct, transitive, and same-batch depends_on edge cycles.
        // ...
    }
}

impl PackRuntime for GtdPack {
    fn kind_hook(&self, kind: &str) -> Option<Arc<dyn KindHook>> {
        match kind {
            "task" => Some(self.task_hook.clone()),
            _ => None,
        }
    }
    // ...
}
```

The kg pack's `create` handler:

1. Validates `note_kind="task"` against the merged vocabulary set (succeeds because
   GTD registered `task`).
2. Calls `registry.find_kind_hook("task")` → returns `Some(TaskHook)`.
3. `TaskHook::prepare_create(args)` normalizes the input.
4. Storage write via `NoteStore::upsert_note`.
5. `TaskHook::after_create(id, args)` fires `depends_on` edges.

### Two equivalent paths to the same task

Both forms produce equivalent task records:

**GTD-native** (flavored):

```text
gtd.assign(title="Implement retrieval", priority="p1", depends_on=["abc12345"])
```

**Shared CRUD** (generic):

```text
create(kind="note", note_kind="task", title="Implement retrieval",
       properties={"priority": "p1", "depends_on": ["abc12345"]})
```

The shared CRUD path runs through `TaskHook`, which normalizes the args. Both arrive
at the same `NoteStore::upsert_note` + `GraphStore::upsert_edge` calls. Agents pick
whichever fits their context: `assign` reads naturally for "I'm creating a task";
`create(kind="note", note_kind="task")` reads naturally for "I'm batching mixed
substrate operations through the request DSL."

The generic path rejects a present GTD field whose JSON type is wrong instead of
treating it as absent and applying a default. This applies to both top-level flavored
fields and their recognized `properties` equivalents. JSON `null` retains normal
optional-field semantics: `title=null` falls back to a valid string `name`, while both
absent/null spellings still fail the required-title check. The shared raw
`CreateParams` shape is validated before the task hook can replace derived `name`,
`content`, or `salience`, and both title spellings are parsed strictly. Top-level values
win when both valid forms are supplied.

Task body text has one mirror contract. With a description, `note.content` and
`properties.description` contain the same string; without one, `note.content` falls
back to the title. The task kind hook applies the same rule to generic `update`: a
content-only patch fills the description mirror, a description-only patch fills
content, conflicting simultaneous values are rejected, clearing a stored non-null
description restores the title fallback, clearing an absent description preserves a
non-fallback body, and renaming a description-less task updates content only while its
stored body is the title fallback. A task title remains required: `name=null` is
rejected before any mirror patch can write,
including when the same request clears `properties.description`. The
canonical and atomic update paths run this same hook before building their writes. The
hook snapshot is also the patch/write snapshot: canonical persistence compare-and-swaps
its revision, while atomic persistence guards the same revision in-transaction. Atomic
v1 does not project one update's new task state into a later update of the same task;
the later stale guard fails and rolls the entire unit back rather than losing ordered
effects.

### Lifecycle verbs stay pack-owned

`complete` and `transition` enforce the GTD state machine. They are not equivalent to
kg `update` — the task hook rejects incoming `properties.status`,
`properties.completed_at`, and `properties.transition_history`, while `transition`
validates against the allowed-set table. Both a generic attempt to patch a done task's
status to inbox and `gtd.transition(id, "inbox")` from done return `InvalidInput`.
The dependency-integrity amendment is deliberately narrower: the task hook validates
`properties.depends_on` updates because graph cycles are a cross-record invariant,
without moving the lifecycle state machine into shared CRUD.

`next` and `tasks` are GTD-specific list queries. `tasks` filters by `status`,
`assignee`, `priority`. `next` is a specialized form of `tasks` returning actionable
items priority-sorted.

These verbs do not have shared-CRUD equivalents. Lifecycle semantics belong in the
pack that defines them.

### Amendment (2026-09-14): dependency diagnostic ownership (#2675)

**Status**: Accepted (2026-09-14).

The task hook rejects incoming `properties.blocked_by`,
`properties.dependency_state`, and `properties.actionable` on generic task updates,
including null values. These are query-derived diagnostics. The refusal names the
field and directs callers to `properties.depends_on`; canonical dispatch and atomic
preparation reject the entire patch before writing. This does not reject unrelated
updates to a legacy task with those stored properties or scrub its historical data.
Other note kinds and generic task creation retain their existing property semantics.

Scheduling dependencies come from the task's `properties.depends_on`, a validated
array of canonical full task UUIDs. Setting it to an empty array clears scheduling
blockers. A generic task-to-task `link(source_id=dependent, target_id=blocker,
relation="depends_on")` creates a traversable graph relationship when KG and GTD are
loaded; it does not update that property or change scheduling state. Generic property
updates likewise do not synchronize the graph edges. Task creation stores the
dependency property and attempts a best-effort edge projection. Completing a blocker
changes derived readiness without rewriting the dependent's lifecycle or its edges.

### Hybrid search composition

Tasks ride the existing notes hybrid retrieval pipeline (ADR-012). The body indexed
for FTS5 + vectors is `task.description` (or the title when no description is
supplied). `search(kind="note", note_kind="task", query=...)` returns task notes
ranked by hybrid similarity.

This means agents can ask "tasks about retrieval" with `search(kind="note",
note_kind="task", query="retrieval")` — no GTD-specific machinery in retrieval.

Cross-substrate composition works the same way:

- `insight` notes annotating tasks: `link(insight_id, task_id, annotates)`
- Tasks linked to KG concepts: `link(task_id, concept_id, implements)` (legal per
  ADR-002 if the concept is an entity; the inverse — concept implements task — is
  not standard)
- Task dependencies: `link(task_a, task_b, depends_on)` (legal per GTD's
  `EDGE_RULES`)

### Storage profile and schema

GTD's `StorageProfile`:

```rust
impl PackRuntime for GtdPack {
    fn storage_profile(&self) -> StorageProfile {
        StorageProfile {
            roles: vec![PlacementRole::Hot],
            default_backend: "main",
        }
    }

    fn schema_plan(&self) -> SchemaPlan {
        SchemaPlan {
            pack: "gtd",
            statements: &[
                // Optional lifecycle audit table (pack-auxiliary, idempotent).
                "CREATE TABLE IF NOT EXISTS gtd_lifecycle_audit (
                    note_id    TEXT NOT NULL,
                    from_state TEXT NOT NULL,
                    to_state   TEXT NOT NULL,
                    note       TEXT,
                    at         INTEGER NOT NULL,
                    namespace  TEXT
                )",
                "ALTER TABLE gtd_lifecycle_audit ADD COLUMN namespace TEXT",
                "CREATE INDEX IF NOT EXISTS idx_gtd_audit_note
                    ON gtd_lifecycle_audit(note_id, at DESC)",
            ],
        }
    }
    // ...
}
```

`gtd_lifecycle_audit` is a pack-auxiliary table. It records each real `transition`
and `complete` invocation for replay and compliance, including the caller namespace.
The `namespace` column is nullable because it was added after the table shipped:
legacy rows may be `NULL`, while new rows always bind the authorized namespace.
Per ADR-015, pack schema uses idempotent declarations by default; GTD's nullable
namespace `ALTER TABLE` is the documented v1 pack-local evolution exception.
The state mutation remains successful when this best-effort append fails, but every
successful real lifecycle response includes `audit_persisted`; `false` makes that
degradation caller-visible instead of silently losing the only operational signal.

`StorageProfile.roles: [Hot]` because task work is interactive — tasks are read and
updated constantly. `default_backend: "main"` keeps tasks on the same backend as kg
data, allowing tasks to link to concepts in the same SQLite file without cross-backend
coordination.

### Wire shape

Every successful op returns a stable task envelope:

```json
{
  "id":         "<8-char short>",
  "full_id":    "<rfc4122 uuid>",
  "kind":       "task",
  "title":      "Implement retrieval",
  "status":     "next",
  "priority":   "p1",
  "assignee": "operator",
  "due":        "2026-06-01T10:00:00Z",
  "namespace":  "local",
  "created_at": "2026-05-23T01:55:00Z",
  "updated_at": "2026-05-23T01:55:00Z",
  "properties": { ... full property bag ... }
}
```

The `gtd.next` and `gtd.tasks` query renderers add
`dependency_state`, `actionable`, and `blocked_by` to this base task envelope.
Creation and by-ID retrieval keep the base envelope because they do not perform
the blocker-resolution read required to classify dependency state.

`transition` returns a delta envelope:

```json
{
  "id": "<8-char short>",
  "from": "next",
  "to": "active",
  "transitioned": true,
  "is_terminal": false,
  "audit_persisted": true
}
```

For the current status, canonical dispatch stores a nonblank note in
`properties.transition_note` under the same task snapshot, expected version and duplicate
partner guards as a transition. Only the general note version and `updated_at` advance.
Status, lifecycle timestamps, transition history, completion and revisit data stay
unchanged. The receipt reports `transitioned: false`, `reason: "already in target status"`,
`note_recorded: true` and the new version. A separate same-status lifecycle audit append is
best effort. Only an attempted append adds `audit_persisted`. A bare assertion returns
`note_recorded: false` and writes nothing.

### Config-driven loading

GTD is opt-in via `RuntimeConfig::packs`:

```bash
KHIVE_PACKS=kg,gtd kkernel mcp
# or
kkernel mcp --pack kg --pack gtd
```

Default (`KHIVE_PACKS` unset) is `["kg"]` only — personal-local users who do not need
task tracking see no GTD verbs in the catalog (ADR-016's dynamic verb catalog reflects
exactly what's loaded).

The GTD plugin (`marketplace/gtd/`) ships a `plugin.json` whose
`mcpServers.gtd.env.KHIVE_PACKS = "gtd"` for a task-only MCP surface (no kg verbs).
This lets agents that only need GTD have a minimal verb set without dragging in
research-KG concerns.

## Rationale

### Why notes-as-tasks instead of a new substrate?

- **Zero migration cost.** The notes table already has every column GTD needs;
  `properties JSON` carries the lifecycle fields without DDL changes.
- **Hybrid search comes for free.** Tasks ride the existing notes FTS5 + vector
  pipeline. Agents recall "tasks about X" the same way they recall observations.
- **Cross-pack composition.** A task note can be linked into the KG via standard
  edges (`implements <concept>`) or annotated by insight notes via `annotates` —
  without bridging substrates.
- **Matches production usage.** This shape has been validated over months of real
  agent workflows.

A new `tasks` substrate would mean a new store trait, new migrations, new validation
paths, new query mechanisms, ~1000 LOC of duplicated machinery for what `properties`
JSON already handles.

### Why five disjoint verbs instead of reusing CRUD?

- **No collision with kg.** ADR-017's `VerbRegistry` rejects duplicate verb names at
  boot. Choosing distinct names (`assign`, `next`, etc.) avoids that constraint
  entirely.
- **GTD-shaped API.** `assign` is the right verb for "make a task." `next` matches
  GTD vocabulary. `complete` enforces the legal-transition gate — `update` would
  not.
- **Two paths, equivalent outcomes.** The shared CRUD path (`create(kind="note",
  note_kind="task", ...)`) produces the same task. Agents that prefer the
  flavored API use `assign`; agents that prefer batching mixed substrate ops
  through the request DSL use `create`. Both work.

### Why store `depends_on` in both properties and edges?

- **Properties keep the record self-describing.** An agent reading a task sees its
  dependencies directly without an extra `neighbors` query.
- **Edges make the dependency graph queryable.** "What blocks task X?" is a one-hop
  traversal via `neighbors(node_id=X, direction="in", relations=["depends_on"])`.
- The redundancy is bounded (only at write time, only on `assign`) and convergent
  (the property is authoritative; edge failures from `after_create` are non-fatal
  per ADR-017).

ADR-017's pack-extensible edge endpoints (`EDGE_RULES`) is what makes the edge legal.
Without that mechanism, ADR-002's base contract would reject `depends_on: task →
task`.

### Why `transition` separately from `update`?

`update` (kg pack) patches arbitrary properties. `transition` enforces the GTD
lifecycle table — illegal jumps (`done → inbox`) are rejected. The two verbs serve
different intents:

- `update(id, properties={"due": "2026-07-01"})` — patch a field, no lifecycle.
- `gtd.transition(id, status="active")` — change lifecycle state with validation.

A future agent might call `update(id, properties={"status": "done"})` and silently
bypass the lifecycle validation. The `transition` verb forces the explicit lifecycle
intent and validates accordingly.

### Why `tasks` not `task_list`?

Symmetric to kg's `list`, but flavored. Underscore-separated tool names read like
database tables; `tasks` reads like a verb of inquiry ("show me tasks"). Agent
benchmark testing shows verb-shaped names outperform table-shaped names for
LLM-generated tool calls.

### Why `next` as a specialized list?

`next` is the GTD-canonical query: "what should I work on right now?" It's a specific
filter (`status ∈ {next, active}`) with a specific sort (priority-descending). Could
be expressed as `gtd.tasks(status=["next", "active"], sort="priority desc")`, but `gtd.next()`
is one of the most-called verbs in practice and deserves its own name.

### Why pack-auxiliary `gtd_lifecycle_audit` table?

Lifecycle transitions are operationally significant. Compliance, retrospectives, and
debugging benefit from a queryable record of "task X went from state A to state B at
time T with note N in namespace NS." The audit table records each `transition` and
`complete` invocation. Legacy rows created before the namespace backfill may have
`NULL` namespace.

The append stays non-fatal because the lifecycle row is already committed. Returning
`audit_persisted` on successful state changes preserves that best-effort boundary while
letting callers alert or reconcile when the auxiliary row was not written.

This is GTD-specific data; it doesn't belong in the core `events` table (which is
governed by ADR-004 and used for system-level events). Pack-auxiliary tables (per
ADR-015) are the right placement.

### Why opt-in loading?

Personal-local users who do not need task tracking shouldn't see five extra verbs in
the catalog (ADR-016 cost) or pay schema overhead. Default `["kg"]` keeps the surface
minimal. Operators who want GTD configure it explicitly.

## Alternatives Considered

| Alternative                                                                          | Why rejected                                                                                         |
| ------------------------------------------------------------------------------------ | ---------------------------------------------------------------------------------------------------- |
| New `tasks` table + dedicated store trait + migration                                | New substrate everywhere (~1000 LOC); notes substrate already covers every query.                    |
| Reuse `create` / `list` / `update` / `delete` with `kind="task"` only (no GTD verbs) | Loses lifecycle semantics; `update` doesn't validate transitions; no `assign` ergonomics.            |
| One mega-verb `task(action="...", args={...})`                                       | Loses per-verb schema; redundant with the request DSL one level up.                                  |
| Bundle GTD into kg pack                                                              | Couples research/KG workflows to task management; kg grows unbounded; violates one-pack-one-concern. |
| `depends_on` as property only (no edge)                                              | Loses graph traversal for blockers ("what blocks task X?" needs full scan).                          |
| `depends_on` as edge only (no property)                                              | Records are not self-describing; every read needs a `neighbors` query for deps.                      |
| Lifecycle validation in shared CRUD                                                  | Forces kg to know about GTD's state machine; couples packs.                                          |
| Always load GTD by default                                                           | Surface bloat for users who don't need tasks; conflicts with the opt-in pack model.                  |
| Audit transitions to the core `events` table                                         | Pack-specific audit data; pollutes core events; pack-auxiliary table is right.                       |

## Consequences

### Positive

- The verb surface gains a production-quality GTD verb set without forking the schema
  or substrate.
- The pack standard (ADR-017) is validated against a non-KG use case — the system
  proves itself extensible.
- Plugin authors get a clean composition story: ship a pack crate, register kinds and
  verbs, optionally specialize via `KindHook`.
- Existing recall/search pipelines transparently surface tasks because they're notes.
- Two paths to the same outcome (`assign` vs `create(kind="note", note_kind="task")`)
  serve different agent contexts without duplicating logic.
- `EDGE_RULES` mechanism is exercised — task dependencies are graph-traversable, not
  just property-encoded.

### Negative

- The `task` note kind is not a compile-time enum value. Validators must consult
  `VerbRegistry::all_note_kinds()`, not hard-coded sets.
  Mitigated: ADR-017's pattern; new packs work the same way.
- `next` and `tasks` both push status/assignee/priority predicates into SQL
  (issue #772) instead of pre-fetching a fixed unfiltered recency window, but
  they bound the candidate set differently:
  - `next` must priority-sort the _entire_ actionable (`next`/`active`) set
    before applying the caller's `limit`, so it fetches every matching row
    in one deterministically-ordered snapshot query
    (`query_notes_filtered_bounded`, capped at 20,001 rows) rather than a
    page loop — a page loop's separate `COUNT(*)` and per-page reads have no
    spanning transaction, so a concurrent insert between pages can duplicate
    or skip a boundary row. If more than 20,000 rows match, `next` returns an
    explicit `InvalidInput` error asking the caller to narrow the filters
    (e.g. add `assignee`) rather than ever sorting and returning a possibly
    priority-incomplete set.
  - `tasks` has no such bound: it is a caller-paginated `list`-style verb —
    the caller supplies `limit`/`offset` via `query_notes_filtered` and pages
    through results themselves, the same as any other paginated query verb.
    There is no server-side row cap or over-bound rejection for `tasks`.

  Fine for personal/agent workloads (typical inboxes < 50 actionable items);
  `next`'s full-scan-then-sort will need property indexes or a v2 SQL path
  (e.g. `ORDER BY` pushed into SQL) at hundreds-of-thousands scale.
- Same-status transitions do not change lifecycle state. Canonical dispatch may
  still persist a supplied note event; atomic v1 instead executes a guarded
  no-effect assertion and discards that note. Mitigated: `transitioned: false` +
  the path distinction documented above.
- `depends_on` redundancy (property + edge) requires both writes to succeed for
  consistency. Edge write is best-effort; on failure, the property still holds.
  Mitigated: documented; future relibilization (atomic two-write transaction) is a
  v2 enhancement.

### Neutral

- The lifecycle verbs are stable. Adding more (`defer`, `activate`, `archive`) is a
  forward-compatible vocabulary extension.
- `gtd_lifecycle_audit` is pack-auxiliary; its presence is invisible to non-GTD
  packs.
- Task properties remain JSON rather than dedicated columns. The task hook still
  validates recognized create-field types, the content/description mirror, and
  dependency invariants before shared CRUD writes.

## Implementation

- `crates/khive-pack-gtd/src/lib.rs`:
  - `GtdPack` struct + `Pack` impl (consts) + `PackRuntime` impl (dispatch).
  - `kind_hook("task")` returns `Some(TaskHook)`.
- `crates/khive-pack-gtd/src/handlers.rs`:
  - `assign`, `next`, `complete`, `tasks`, `transition` handlers.
  - Lifecycle state machine (`can_transition`, allowed-set messages).
  - Status / priority aliasing.
- `crates/khive-pack-gtd/src/hook.rs`:
  - `TaskHook` implementing `KindHook`.
  - `prepare_create`: normalize GTD args into kg shape.
  - `after_create`: fire `depends_on` edges (best-effort, logged on failure).
  - `normalize_note_update`: synchronize task content/description. The validator runs
    after it through the registry's sequencing, so this method does not call it.
  - `validate_note_update` / `validate_links`: reject dependency cycles before writes.
- `crates/khive-pack-gtd/src/dependency.rs`:
  - Bounded property and edge reachability validation.
  - Read-time blocker classification for `next` and `tasks` task envelopes.
- `crates/khive-db/sql/016-gtd-dependency-cycle-guards.sql`:
  - Transaction-time property/edge cycle backstops shared by every SQLite write path.
- `crates/khive-pack-gtd/src/schema.rs`:
  - `gtd_lifecycle_audit` table DDL.
- `crates/khive-mcp/src/serve.rs` (pack registration in `build_registry_for_multi_backend*`):
  - Conditional `GtdPack` registration based on `RuntimeConfig::packs`.
- `marketplace/gtd/plugin.json`:
  - Plugin manifest with `KHIVE_PACKS=gtd` env setting for task-only deployments.

## References

- ADR-002: Edge Ontology — `depends_on` relation and base endpoint contract.
- ADR-005: Storage Capability Traits — `NoteStore`, `GraphStore` used by GTD.
- ADR-012: Retrieval Composition — hybrid search composes tasks via the notes
  pipeline.
- ADR-013: Note Kind Taxonomy — base 5 kinds owned by kg; GTD adds `task`.
- ADR-014: Curation Operations — shared CRUD verbs (`create`, `update`, `delete`)
  handle task notes through `TaskHook`.
- ADR-015: Schema Migrations — pack-auxiliary tables use idempotent
  `CREATE TABLE IF NOT EXISTS` by default; GTD's nullable audit namespace
  backfill is the documented pack-local `ALTER TABLE` exception.
- ADR-016: Request DSL — verb dispatch surface that routes to GTD's verbs.
- ADR-017: Pack Standard — `Pack`, `PackRuntime`, `KindHook`, `VerbRegistry`,
  `EDGE_RULES` — the mechanism GTD demonstrates.
- ADR-018: Authorization Gate — gate enforcement applies to GTD verbs like any
  other.

## Amendment 1 (2026-09-07): plugin packaging

The per-pack plugin this ADR describes (`marketplace/gtd/`, a `plugin.json` pinning
`KHIVE_PACKS=gtd`) no longer exists in the tree. The marketplace ships one umbrella plugin,
`marketplace/khive/`, whose MCP server entry loads the default pack set; a task-only surface is
still reachable by setting `KHIVE_PACKS=gtd` on that server's environment, which is the runtime
selection §Configuration describes. The `marketplace/gtd/plugin.json` lines above are the design at
acceptance and are kept as history; the shipping manifest is `.claude-plugin/marketplace.json`.

## Amendment 2 (2026-09-10): legacy task state boundaries (#2394)

Default `gtd.tasks` includes only the canonical open strings (`inbox`, `next`,
`waiting`, `someday`, `active`). Missing and non-text stored statuses retain the
existing semantic `inbox` fallback. Unknown strings, including legacy `archived`
and unnormalized aliases, are excluded before pagination, like terminal records;
this does not declare them successfully completed or change their stored state.
Explicit filters still accept canonical statuses and normalize caller aliases.

The property-filter adapter adds `TextInOrNonText`: membership for JSON text and
inclusion for missing/non-text values. Existing filters combine only with AND;
the single-value `TextEqOrNonText` cannot express this set, and `In` would discard
the documented legacy fallback. An empty set matches only the non-text branch.
No index-seek or latency improvement is asserted by this correctness change.

The existing empty-default-list envelope now identifies `unrecognized_status`
alongside `done` and `cancelled` in `filter_excluded` when a matching excluded
record exists. Generic `list(kind="task")` and by-ID `get` retain access to the
original records. Lifecycle preparation shared by canonical and atomic
`gtd.transition`/`gtd.complete` rejects a noncanonical stored string explicitly;
it does not reinterpret `archived` as `done` or `cancelled`. Unknown-state blockers
are diagnostically `invalid`/`broken`, not pending actionable work.

Public task creation continues to normalize accepted aliases and reject unknown
statuses. Generic task updates cannot patch the lifecycle-owned `status`,
`completed_at`, or `transition_history` fields; lifecycle changes belong to the
GTD verbs. These rules govern supported writes, not a migration or a reinterpretation
of historical imports. Private-fixture census tests cover both creation forms,
lifecycle writes, and refused generic status updates.

Legacy repair is an evidence-driven curation operation, not a read side effect.
Establish the intended terminal state from the original import or audit evidence
before correcting `archived`, and retain `archived_at` and the original transition
history as provenance. Neither successful completion nor cancellation may be
inferred solely from the old spelling.

Automatic timestamp conversion remains deferred. Storage timestamps are microseconds
since the Unix epoch; the report alone does not establish the import's original
units or a correct replacement instant. There is no `gtd.stats` verb. Do not infer
a replacement `created_at`/`updated_at` from `archived_at` or rewrite dates during
reads or lifecycle validation. Any manual repair requires independently verified
source timestamps/units, an operator-reviewed correction, and preserved original
values; this amendment supplies neither an automatic repair nor speculative
timestamp diagnostics. Amendment 4 permits an evidence census; Amendment 7
specifies an explicit, caller-reviewed repair path. That exception does not
authorize inferred conversions or read-time repair.

## Amendment 3 (2026-09-14): additive task-query filters (#2678)

**Status**: Accepted 2026-11-14. This amendment extends the
`gtd.tasks` input contract. It does not change the accepted response shapes,
status defaults, ordering, limit handling, dependency diagnostics, or timestamps.

`gtd.tasks` accepts three additional optional parameters:

| Parameter           | Contract                                                                                                                                                                                                                                                                                           |
| ------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `tags`              | Array of strings. Omission, JSON null, or an empty array adds no restriction. Tag membership uses the existing note-query SQLite `NOCASE` comparator (ASCII case-insensitive, not general Unicode case folding). Duplicate query tags do not duplicate rows or change membership.                  |
| `tag_mode`          | `any` or `all`; omission or JSON null defaults to `any`. `any` matches at least one requested tag; `all` requires each requested tag. With no tags, either mode adds no restriction. Other spellings and types are invalid.                                                                        |
| `context_entity_id` | A complete UUID spelling accepted by the existing UUID parser, normalized to canonical lowercase dashed form for equality against the stored `properties.context_entity_id` string. Omission or JSON null adds no restriction. Short prefixes, malformed UUIDs, and non-string values are invalid. |

The context parameter compares a stored reference; it neither creates one nor
resolves an entity in the caller's primary namespace. A task can therefore match
its retained context UUID after the context entity is deleted. A supplied UUID
absent from all visible tasks' stored references yields no matches, without
requiring or creating an entity. Tasks with no stored context do not match a
supplied context filter. This query does not rewrite historical property values;
a noncanonical stored string is not silently normalized by the comparison.

All supplied filters combine with AND, including the existing namespace, status,
assignee, and priority filters. Explicit namespace routing remains precise;
omitted routing uses the caller's existing visible task namespaces. The context
parameter itself does not widen or narrow that task-row visibility policy.

Both tag membership and the constant-path context predicate are applied by the
storage query before limit/offset pagination. The bounded one-row query that
explains an empty default-status result applies the same filters, changing only
the status predicate. Unrelated terminal tasks must not cause `filter_excluded`
to appear. Ordinary results remain arrays; the existing special empty-result
object remains limited to a matching excluded task. No response-envelope
migration or storage migration is part of this amendment.

## Amendment 4 (2026-09-22): read-only timestamp evidence census (#2394)

The status boundaries in Amendment 2 stand unchanged. Automatic historical timestamp
conversion remains deferred. This amendment permits only a read-only
`gtd.census` verb that counts raw value shapes on the bound runtime notes backend.
The census does not establish a correction; Amendment 7 separately specifies
explicit repair.

The verb takes no business parameters; the shared `namespace` routing argument
retains its existing meaning. It counts live (`deleted_at IS NULL`) task notes in
the caller-visible namespaces, regardless of their lifecycle status. Explicit
namespace routing restricts that query scope. It returns counts, not row IDs,
payloads, candidate replacement dates, or a selected unit.

Both `created_at` and `properties.archived_at` use the following mutually exclusive
buckets, with `m` denoting the absolute numeric magnitude:

| Bucket                | Exact predicate                                                                       |
| --------------------- | ------------------------------------------------------------------------------------- |
| `null`                | SQL NULL, JSON null, or missing archived_at                                           |
| `nonnumeric`          | Any other nonnumeric SQL/JSON type; numeric strings and JSON booleans stay nonnumeric |
| `epoch_zero`          | Numeric value equals zero                                                             |
| `magnitude_10_digits` | `10^9 <= m < 10^10`                                                                   |
| `magnitude_13_digits` | `10^12 <= m < 10^13`                                                                  |
| `magnitude_16_digits` | `10^15 <= m < 10^16`                                                                  |
| `other`               | All remaining numeric values                                                          |

Integer and real values use the same ranges, including negative values by
magnitude. The implementation uses signed comparisons rather than integer ABS
so the smallest i64 does not overflow. The familiar 10/13/16-digit epoch
magnitudes may inform investigation of seconds/milliseconds/microseconds;
**magnitude never establishes the actual unit or a correct historical instant**.
Current notes storage requires a non-null created_at, but the shared classifier
retains a null bucket for diagnostic compatibility.

`created_at_gt_archived_at_raw` counts rows where both values are numeric and the
raw created_at number is greater. It is explicitly **NOT temporal ordering**: no
unit is selected, inferred, converted, or echoed. The response states this
limitation. No unit parameter is accepted.

The response contains `schema_version: 1`, a `scope` object (`kind: task`,
`rows: live_only`, sorted `namespaces`), `total_tasks`, both seven-bucket count
objects, the raw comparison count, and the interpretation sentence. Empty
counts are zero. Each histogram sums to total_tasks. A single aggregate query
provides one snapshot with at most 15 grouped result rows; it may scan all
matching tasks and does not promise bounded scan cost or an index seek. SQL or
backend failures remain failures rather than successful zero populations.

The handler acquires only a SQL reader. Existing dispatch audit behavior is
unchanged. Gate classification is explicit Read, with a classifier-version bump
so installed policy identity reflects the added operation. No schema migration,
status mutation, history rewrite, or fleet database access is part of this change.

## Amendment 5 (2026-09-22): park active and waiting work directly in someday

`active` and `waiting` each gain a direct transition to `someday`. Before this
amendment a task could reach `someday` only from `inbox` or `next`, so deferring
work that had started or was blocked took two writes, `active → next → someday`
or `waiting → next → someday`. The intermediate `next` state also listed the task
as actionable in `gtd.next` between the two writes, and two transitions submitted
in one parallel batch could run out of order, leaving the second refused.

Deferral is a decision about the work, not about its current state, so the
lifecycle permits it from every non-terminal state. The table in §GTD lifecycle
is updated in place. `someday` keeps its existing outgoing transitions, and the
terminal rule is unchanged. `NoteKindSpec` declares the two new pairs, and the
consistency test that checks every declared pair against `can_transition`
covers them.

## Amendment 6 (2026-09-23): opt-in candidate rows for the timestamp census (#2394)

The aggregate census of Amendment 4 stands and remains the default response.
Amendment 4 excluded row IDs and payloads so that the census could not be read
as a repair plan. Investigating the rows it counts still requires finding them,
and the aggregate offers no way to do that short of reading every task. This
amendment adds an explicit opt-in that returns those rows as evidence. Every
other Amendment 4 exclusion is kept: the response carries no candidate
replacement date, selects or infers no unit, maps no status, and changes no data.

`gtd.census` accepts three optional parameters. The Amendment 4 sentence "The
verb takes no business parameters" now describes a call that passes none of them.

| Parameter            | Type and default         | Meaning                                           |
| -------------------- | ------------------------ | ------------------------------------------------- |
| `include_candidates` | boolean, `false`         | `true` adds a `candidates` object to the response |
| `limit`              | integer `1..=200`, `100` | Candidate page size                               |
| `cursor`             | object `{namespace, id}` | Resume after this key                             |

`limit` and `cursor` require `include_candidates=true`. Explicit nulls, unknown
fields, a malformed cursor, a UUID prefix or noncanonical UUID spelling, and a
cursor namespace outside the request scope are rejected as invalid input. There
is no offset pagination. With `include_candidates` absent or `false` the response
is the Amendment 4 response, unchanged, at `schema_version: 1`.

**Qualification.** A live task in scope is a candidate when its stored
`created_at` or `updated_at` falls outside the `magnitude_16_digits` bucket. That
bucket is the expectation set by the current note writer, which stores
microseconds, and the response names it in `expected_buckets`. It describes
present writers only: a candidate is a row that does not match them, not a row
whose unit or correct instant is known. `archived_at` has no current writer and
therefore no expectation. Its value is reported as evidence and cannot make a row
a candidate by itself.

**Row shape.** Each candidate carries its full canonical `id`, its `namespace`,
`stored_status`, `raw` values for `created_at`, `updated_at` and `archived_at`,
and the Amendment 4 bucket of each of the three. `stored_status` and the `raw`
values are stored JSON source text returned as strings, so large integers and
long decimals keep their lexeme instead of being rounded. An absent JSON property
is reported as null and an explicitly stored JSON null as the string `"null"`.
Unknown or legacy status values are reported as stored and are never mapped to a
lifecycle state. A stored value with no faithful JSON representation (a BLOB or a
nonfinite real) fails the call instead of being approximated.

**Paging.** Candidates are ordered by `(namespace, id)` in binary order.
`next_cursor` names the last row returned, or is null when no qualifying row
follows. A cursor narrows the scope and never widens it. Each page is a separate
read. The aggregate counts and the candidate page are separate queries, and no
snapshot spanning them is promised. The candidate query materializes at most
`limit + 1` rows; like the aggregate, it may scan the whole scoped population.

**Exposure.** Candidate rows come only from the request scope defined in
Amendment 4, where the same task records are already readable through the
generic record read path. The opt-in adds a way to find rows, not access to rows
the caller could not already read. The handler still acquires only a SQL reader,
mutates nothing, and keeps its Read gate classification.

Automatic timestamp conversion remains deferred, as in Amendment 4. A correction
needs row provenance and an independently established source timestamp, and a
candidate row supplies neither. Amendment 7 defines how a caller submits
a reviewed correction; candidate discovery alone never authorizes or applies one.

## Amendment 7 (2026-09-24): explicit historical task repair (#2394)

This amendment defines the narrow repair exception referenced by Amendments 2,
4 and 6. It does not declare the implementation merged. Automatic unit inference,
replacement-date selection, status mapping, read-time repair and schema migration
remain outside this contract.

**Request and eligibility.** The verb is
`gtd.repair(items=[{id, changes:{field:{observed,value}}}], apply=false)`.
`items` contains 1–100 distinct canonical lowercase dashed full UUIDs; prefixes
are not accepted. Each item has a nonempty `changes` object. Only `created_at`,
`updated_at` and `status` may be corrected. Timestamp replacements are explicit
signed 64-bit integers in the storage's microsecond representation, chosen from
independently established source evidence. The verb does not derive them from
`archived_at`, numeric magnitude or another timestamp.

For each requested field the caller supplies the exact observed JSON source
string, using the representation returned by census `raw.created_at`,
`raw.updated_at` or `stored_status`. JSON quotes on a stored string are part of
that source. An absent status member is represented by JSON null; an explicitly
stored null is the string `"null"`. Numerically equivalent values with different
source spellings do not satisfy this check. Candidate output identifies stored
evidence, not the intended replacement; the caller must review both.

A status correction accepts only a stored JSON TEXT string outside the canonical
task vocabulary, and can set only `done` or `cancelled`. The old spelling alone,
including `archived`, cannot determine which. Canonical strings use the ordinary
lifecycle verbs. Absent, null and non-text status values retain their semantic
`inbox` fallback and likewise use `gtd.transition` or `gtd.complete`; repair
refuses their status correction. Timestamp-only repair is eligible regardless of
stored status. The target must be a live task note with object properties (SQL
NULL properties are treated as an empty object). Invalid property documents,
unrepresentable raw timestamp values and malformed preserved repair history
refuse the row rather than reinterpret it.

**Scope and authorization.** Full-ID resolution is namespace-agnostic under
[ADR-007 Rule 2](ADR-007-namespace.md); the stored namespace remains
attribution. Census namespace scope governs discovery, not repair target
authorization. The Gate remains authoritative and classifies `gtd.repair` as
Write even for a dry run. This exception does not widen generic `update` or
permit ordinary lifecycle verbs to reinterpret an unknown stored string.

**Preview and commit.** Omitted `apply` means false. A preview returns acceptance
decisions and stored/proposed values without changing task rows or writing repair
audit entries. It reserves nothing: `apply=true` rereads the evidence. Malformed
request shapes, duplicate IDs and an out-of-bound batch reject the entire request
before effects. Semantic refusal is per row; each accepted row commits in its own
transaction, not one transaction for the batch.

The prepared UPDATE rechecks the task kind, live state, complete properties,
version and both raw timestamps including their SQLite types. A changed decision
snapshot refuses that row without replacing another writer's properties or
resurrecting a deleted task. On a successful guarded UPDATE, one mandatory
`gtd_lifecycle_audit` row is inserted in the same transaction. If that insert
fails, the task correction and provenance update roll back together. This is
stronger than the existing best-effort audit on ordinary lifecycle operations,
whose contract is unchanged. Unexpected storage errors stop the call; earlier
committed rows may remain applied, and an uncertain commit outcome requires a
fresh read before retry. A successful preview is not evidence of a later commit.

**Preserved evidence.** Each first correction of a field stores its original
source in `properties.gtd_repair.originals[field] = {value, at, actor}`. `at` is
the repair time in microseconds and `actor` identifies the acting caller. Later
repairs keep that first original. `properties.gtd_repair.last` records the latest
`{at, actor, changes}`; the mandatory audit records retain previous repairs and
identify `operation="gtd.repair"`. Unrelated property values and their scalar
lexemes, including `archived_at` and transition history, are preserved. Unrequested
timestamps stay unchanged, including `updated_at` on a status-only correction;
repair does not synthesize `completed_at` or an ordinary lifecycle transition.

The response contains `apply`, `accepted`, `applied`, `refused` and an input-ordered
`results` array. Each item reports `id`, `accepted`, `applied`, `stored`, `proposed`
and `reason`; refusals also carry a message. An accepted preview has
`accepted=true, applied=false`; only a committed row has `applied=true`. Per-row
refusals write nothing and do not undo earlier committed rows. The guard protects
this repair's own snapshot; it is not a new concurrency guarantee for other
operations prepared before a timestamp-preserving repair.

This amendment is the named non-CRUD exception in
[ADR-023](ADR-023-declarative-pack-format.md#amendment-explicit-gtd-repair-exception-2026-09-24).
Its writer scope is the GTD repair entry in ADR-091 Amendment 20: prepare
all evidence, provenance and bindings before admission, then execute only the
guarded UPDATE and audit INSERT with bounded result bookkeeping.

## Amendment 8 (2026-11-13): disclose task-page continuation (#6549)

**Status**: Accepted 2026-11-14. This amendment changes the
response of an incomplete `gtd.tasks` page. It does not change the status of
Amendment 3 or alter task lifecycle, visibility, filter, dependency,
ordering, or timestamp policy.

`gtd.tasks` keeps its default limit of 50, effective limit of 1–200, and existing
offset. It requests `effective_limit + 1` rows through the existing count-free
query with the complete task filter and namespace scope. The result order
remains `created_at DESC, id ASC`. If the query returns more than the effective
limit, the handler records that another matching row exists and truncates to
the limit before computing dependency diagnostics.

An incomplete page returns an object with `tasks` containing the retained page
and `has_more: true`. When the requested limit is above 200, the same object
retains `requested_limit`, `effective_limit`, and `limit_clamped: true`. These
signals are independent: a requested limit can be clamped even when the page
contains every matching task. A requested zero still selects one row without
the upper-limit clamp report.

An exhausted page keeps its existing shape: an ordinary complete or empty
array, a limit-clamp object, or the existing `filter_excluded`/`hint` object.
An exactly full final page is exhausted, so equality between the returned row
count and the limit does not establish continuation. No false-valued
`has_more` field is introduced. JSON and table rendering must retain the true
marker when it is present.

This deliberately changes incomplete responses that previously were bare
arrays into objects. Consumers must accept both the bare array and the
object's `tasks` array. `has_more: true` is the continuation signal; an
object alone is not, because exhausted clamp and excluded-status responses
are also objects. A legacy short-page loop remains valid only if it unwraps
both shapes and compares the row count with the effective limit (1–200),
not the requested limit. Such a loop may make an extra empty request after
an exactly full final page. It does not migrate every response to an object,
and it adds neither a cursor protocol nor an exact total.

For a known nonempty object page, a chain selects `$prev.tasks[0].id`:

```text
gtd.tasks(limit=1) | get(id=$prev.tasks[0].id)
```

This example requires an object response, such as when at least two tasks
match. A nonempty exhausted bare array instead requires `$prev[0].id`.
There is no single index path for both shapes: when the shape or presence
of a row is unknown, read the page first, inspect it, then pass the selected
identifier in a separate call.

Applying `get(id=$prev[0])` to an object containing `tasks` produces
`kind: "substitution_error"`, `reason: "path_wrong_type"`. The exact message,
assembled from the current source rather than a runtime transcript, is:

```text
argument "id": $prev[0]: $prev is a object, not an array, so "[0]" cannot be applied to it. $prev resolves only against the immediately preceding op's result — a non-adjacent dependency cannot be expressed inside one chain; split into separate calls and carry the value across yourself.
```

The lookup begins with an empty argument path at
[`types.rs:141–143`](../../crates/khive-request/src/types.rs#L141-L143),
classifies the object/index mismatch at
[`types.rs:188–217`](../../crates/khive-request/src/types.rs#L188-L217),
and formats it at
[`types.rs:310–348`](../../crates/khive-request/src/types.rs#L310-L348).
The MCP wrapper supplies the argument name, reason and suffix at
[`dispatch_helpers.rs:612–640`](../../crates/khive-mcp/src/server/dispatch_helpers.rs#L612-L640).
It does not unwrap `tasks` automatically or list available object fields for
this wrong-type failure. `$prev[0].id` fails at the same index segment, with
that full attempted path in the message.

Callers advance the existing offset by the number of returned tasks and keep
the same filters. The extra row and the retained rows are observed in the same
page-query snapshot; separate offset calls do not share a snapshot, so
concurrent inserts or deletions can shift later pages. Dependency diagnostics
use subsequent reads and annotate matching rows, including blocked and broken
tasks, without excluding them. The lookahead row receives no diagnostics.

The empty-default-page `filter_excluded` probe remains a separate offset-zero
existence check under the same other predicates with an excluded-status
predicate. It is neither a continuation measurement nor a count. No query in
this amendment computes a total, and no read changes stored task data. The
extra returned row is bounded to one; the query's filter and offset work is
not given a new constant-work guarantee.

`gtd.next` is outside this amendment's scope. Its existing priority selection
truncates at the effective limit without a `has_more` signal
([`handlers.rs:1358–1374`](../../crates/khive-pack-gtd/src/handlers.rs#L1358-L1374));
its clamp metadata only reports a requested limit above 200. A full
`gtd.next` result is not evidence that all actionable candidates were returned.
Use paged `gtd.tasks` for a task inventory, retaining its different ordering
and dependency-diagnostic semantics.

## Amendment 9 (2026-11-28): revisit dates for parked tasks (#6697)

**Status**: Accepted 2026-11-28. Issue [#6697](https://github.com/ohdearquant/khive/issues/6697).

The issue asks for revisit dates on assignment and transition, a way to find
due parked tasks, and counts of parked tasks with and without a date.
A caller can ask when to reconsider a task in `waiting` or `someday`. Store the
optional `revisit_at` instant on the task separately from its due date. It has
no effect on task status or deadlines. A parked task may remain undated.

**Writing a date.** `gtd.assign` accepts `revisit_at` when the initial status
is parked. `gtd.transition` accepts it on a real transition into either parked
status. Validate a supplied date before writing, require a timezone-bearing
RFC 3339 instant, and compare instants in UTC. Persist the date together with
the task change. Include it in the existing assignment replay comparison.
An explicit null on a transition between parked states clears the date, as it
does on `gtd.revisit`.
Moving between parked statuses preserves the date when the argument is
omitted. Leaving the parked states clears it in the same write, including on
completion or cancellation. Supplying a date for an unparked status is an
input error. The task-kind hook enforces the same parked-state invariant
where shared creation is supported.

**Editing a parked task.** `gtd.revisit(id, revisit_at, expected_status)`
sets the date in place. `revisit_at` is required and accepts either an instant
or an explicit null to clear it. `expected_status` is required and names one
of the two parked states. Resolve and authorize the task under its usual GTD
scope. The writer compares the live task with the expected status the caller supplied
and the revision read when the task was resolved. The caller passes no
revision. On a match the writer changes only the revisit date. A stale observation,
a terminal task, or a different status refuses the update. An equal date is
an idempotent success after the same guard. The receipt identifies the task
and its resulting date. This edit counts as zero status transitions.

The existing verbs cannot express that write safely. Assignment creates a
task. Transition to the same status is a read assertion under ADR-099. Adding
a date mutation to that assertion would make existing atomic plans advance
the revision at a point where callers rely on a read. A general property
patch has no required parked-status precondition. The new pack-owned verb
provides that precondition and gives a Gate policy a distinct operation to
authorize. The existing atomic verb allowlist continues to govern admission.

A passed revisit date never changes the task's status by itself. The due query
surfaces it for a caller to act.

**Finding parked tasks.** `gtd.tasks(revisit_due=true)` captures one UTC
instant per request and selects live parked tasks whose valid date is at or
before that instant. Apply this condition and the existing visibility,
assignee, status, and tag filters before ordering, offset, limit and
continuation. An undated task stays parked until a caller acts. With
`gtd.counts(include_revisit=true)`, add the counts with and without a usable
date for each parked status, using the same snapshot and scope as the
existing status counts. The two buckets sum to the status count. Missing,
null or malformed legacy values fall in the undated bucket and never match
the due query. The read leaves their stored properties intact. Existing
calls with the new read flags omitted retain their current results. The
optional namespace requirement for a date remains deferred.

**Acceptance.** Exercise assignment and replay, park-to-park preservation,
departure and completion, set/clear, an intervening status change, an
unchanged-date retry, an equal deadline with an input UTC offset, legacy
undated rows, and scoped counts and pagination. Retain the existing atomic
same-status transition assertion including rollback on a stale snapshot.
On the reviewed base the eight public GTD verbs become nine and the default
14-pack MCP surface grows from 173 to 174. When implementing, verify the
increment against live conformance and update the published counts together.

## Amendment 10 (2026-11-28): committed GTD transition evidence (#6698)

**Status**: Proposed. Issue [#6698](https://github.com/ohdearquant/khive/issues/6698).

Every committed GTD write event (assignment, replay, transition, completion,
revisit edit, or repair) carries the resolved `task_id` and calling actor.
Only a real status change contributes the transition status pair.
A GTD write that changes lifecycle state records the resolved full `task_id`,
the authenticated calling actor when available, the event link, and the
actual `from_status` and `to_status` observed by the writer. Evidence for a
new assignment carries its initial status and omits `from_status`. An
assignment replay and a same-status assertion produce no lifecycle evidence.
A historical repair records its own kind, `repair`, and the status facts the
writer can establish. A date-only edit does not produce a transition.

The canonical same-status annotation commits exactly one `GtdWrite::Annotation` as
`NoteUpdated` under `gtd.transition` with the ordinary task and actor evidence in the same
transaction as the note. It carries neither a status pair nor the supplied text and
contributes neither a transition nor a missing-evidence count. Failure to commit this event
rolls back the annotation.

**Commit boundary.** For a canonical write, capture the typed evidence and a
stable event link in the same writer transaction as the task mutation. A
failure rolls back both. For an admitted atomic unit, bind each real change
to the calling actor and the batch event, distinguishing members by their
operation position. A rollback, including a later member's refusal, leaves
no committed evidence for any member. Preserve the existing snapshot guards for operations that touch the same
task. Each successfully committed member carries its own status evidence in
operation order.

The core event plane may live on another database. Capture the source
facts durably with the write and project them only after the commit. Use
stable event/member identity so a retried projection cannot double count a
change or lose the link to its batch. A delayed projection is recoverable
from that committed evidence. A best-effort write to the existing auxiliary
table alone cannot establish this guarantee. Ordinary refusal and request
diagnostics remain available according to their existing policies. They do
not represent a committed lifecycle change.
Projection between separately placed `packs.gtd` and `packs.brain` files is deferred,
so both event readers report that placement as uncovered.

**Uncertain settlement and visibility.** When the writer reports that the domain effects are
unknown, a new GTD write diagnostic records `settlement_unknown` with no status pair or
transition. It has its own count. For coverage, both unknown settlement and missing
evidence mean that a committed change has yet to be established. A later read of the
task cannot distinguish this operation from a concurrent change. When the writer confirms an
event in a different namespace, the local diagnostic reports only the number of such
events withheld, including confirmed repair rows committed before a later failure.
Record that number separately from missing evidence and unknown settlement. It discloses
neither event identifiers nor a namespace name.

**Reading and grouping.** `brain.event_page` returns the typed facts on
eligible GTD write events where recorded. Keep evidence scoped to its event
namespace and to the existing authorized read. Offer an opt-in
`brain.event_counts` grouping by from-status, to-status and actor, counting
each committed status change once. Assignments have a distinct absent prior.
Repairs are excluded from ordinary transition counts. Preserve the present
time window, sampling, truncation and page-coverage indicators. These counts
describe observed events in that selection. A workflow's current lifecycle
rules determine which pairs it can produce.

Historical records retain missing fields. A change with a known status pair
and no recorded actor goes in the unattributed bucket. A legacy
event that lacks the evidence to establish a transition must be reported
as missing transition evidence for that selection. It cannot supply a
status pair or be counted as a known transition. Readers must not fill
gaps from a task's current state, its current assignee, or an unlinked
auxiliary audit row. This extends the event producers described in ADR-022.

**Acceptance.** Cover a canonical assignment and transition to completion,
two tasks changing within one atomic batch, rollback on the final member,
idempotent replay, repair exclusion, a no-op, split event-store projection
retry, and two namespaces with different actors. Pin the distinction
between an unattributed change and an event with an unknown status pair.
Compare grouped totals and coverage flags against the same filtered page,
including a truncated sample and a historical row without typed evidence.

## Amendment 11 (2026-11-28): opt-in task page envelopes (#6695)

**Status**: Accepted 2026-11-28. Issue [#6695](https://github.com/ohdearquant/khive/issues/6695).

Callers can request `paged=true` on either `gtd.tasks` or `gtd.next` to receive
`{items, has_more, next_offset}` in every presentation. Both accept an `offset` starting
at zero in this mode. Return at most the effective limit in `items`, including an empty
array for an empty page. Inspect one additional eligible item to set `has_more`. When a
next page exists, `next_offset` is the supplied offset plus the number returned. A terminal
page carries null. Preserve the existing clamp and default-filter notes where applicable.
On both verbs, offset counts positions in the current order, so a task changed between
two page calls can repeat or be missed. Without `paged=true`, `gtd.tasks` honors its
existing offset and `gtd.next` refuses a supplied offset. When the limit is clamped, the
envelope carries `requested_limit`, `effective_limit` and `limit_clamped`. It also carries the
existing `gtd.tasks` default-filter explanation in `filter_excluded` and `hint`.
`gtd.tasks` uses its filtered limit-plus-one read. `gtd.next` takes the lookahead from
its dependency-filtered, priority-ordered candidates before truncation and retains its
20,000-candidate refusal. The ordinary paged response performs no count query. On either
verb, `include_total=true` requires `paged=true` and adds `total`, the number of eligible
items before offset and limit. Compute it from the same page selection and disclose in help
that a count can require visiting all matches. Omitting both arguments preserves the
default response and cost specified in Amendment 8, including the existing `gtd.next`
behavior described there. A mandatory envelope and always-on total remain an open question.

## Amendment 12 (2026-12-05): context entity resolves within the read set (#7406)

**Status**: Accepted 2026-12-06. Issue [#7406](https://github.com/ohdearquant/khive/issues/7406).

`context_entity_id` is taken by `gtd.assign`, by `create(kind="note", note_kind="task")` and by the task update path. It names the KG entity a task is about. Until this amendment it resolved in the caller's primary namespace only, so a caller whose entities live in a namespace it reads but does not write (a visible namespace under ADR-007 Rule 3b, or one a TenantGate mints into the read set) could not attach any of them to a task.

1. The value is a full UUID, as before. A short prefix, a malformed UUID and a non-string value are refused as invalid input, unchanged.
2. The id resolves within the call's namespace together with the set the same caller reads with no namespace named: the set ADR-007 Rule 3b assembles, or the set a host mints into the request's identity. It is accepted only when it names a live KG entity whose namespace is in that set. Naming a namespace does not narrow this one parameter: the caller reaches the same entity by leaving the namespace off, so narrowing would only refuse a reference, not protect a read.
3. An id that names a record outside the read set and an id that names nothing are refused alike, as not found, with the message `context_entity_id <id> is not a readable entity`. The refusal names no kind, namespace or merge target, so it does not tell the caller whether such a record exists. A soft-deleted or merged entity is refused the same way.
4. A record inside the read set that is not a KG entity (a note, an event, a pack record) keeps its existing invalid-input refusal naming what it is, since the caller can already read it.
5. The task stores the canonical UUID string in `properties.context_entity_id` and, on create, an `annotates` edge from the task to the entity, written in the task's namespace like any edge the call writes. Nothing else is copied from the entity. Storing the reference changes no reader's access to the entity: a reader of the task holds an id, and what it can do with that id is what ADR-007 Rule 9 allows for any id.
6. The stored reference is not checked again on read. An entity deleted later, or one that leaves the caller's read set, stays referenced; the Amendment 3 filter keeps comparing stored strings.
7. `depends_on` is unchanged and stays scoped to the primary namespace (Decision, `depends_on` as both property and edge): a task depends only on tasks in the namespace it is written to.

Acceptance: an entity in the primary namespace is accepted; an entity in a visible non-primary namespace is accepted, and the stored id and the edge both name it; under a request identity whose visible set holds two namespaces, a task write in the first takes an entity from the second, whether or not the call names the first; an entity in a namespace outside the read set and a random UUID give the same refusal text apart from the id; a note in the read set keeps its kind refusal; `depends_on` naming a visible-only task is still refused.
