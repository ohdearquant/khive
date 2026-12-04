# khive-pack-gtd

The GTD (Getting Things Done) verb pack for khive. Adds the `task` note kind
and nine verbs for task management, scoped task reads, and explicit historical
repair over the notes substrate.

## Verbs

| Verb             | What it does                                                                                 |
| ---------------- | -------------------------------------------------------------------------------------------- |
| `gtd.census`     | Count task timestamp values by raw numeric magnitude without repair or unit inference        |
| `gtd.counts`     | Per-assignee task counts by status, plus open rows of one tag; no task bodies                |
| `gtd.assign`     | Create a task (note with `kind=task`); defaults `status=inbox`, `priority=p2`                |
| `gtd.next`       | List actionable tasks; optionally include blocked/broken dependency states                   |
| `gtd.repair`     | Preview or apply explicit timestamp and legacy-status corrections with observed-value checks |
| `gtd.complete`   | Mark a task `done` (or `cancelled`) with an optional result note                             |
| `gtd.tasks`      | Filtered task listing by status, assignee, priority                                          |
| `gtd.transition` | Explicit lifecycle change, validated against the state machine below                         |
| `gtd.revisit`    | Set or clear the revisit date of a waiting or someday task                                   |

All nine verbs are declared in `GTD_HANDLERS` (`src/vocab.rs`) and dispatched
by `GtdPack::dispatch` (`src/pack.rs`).

`gtd.complete`, `gtd.transition` and `gtd.revisit` are by-ID operations: a full UUID or a
unique 8+ character hexadecimal prefix resolves without a namespace filter,
as required by ADR-007. The task keeps its original namespace attribution;
authorization remains the Gate's responsibility.

`gtd.complete` accepts every non-terminal lifecycle state, matching the same
transition table as `gtd.transition`. Successful state changes report
`audit_persisted`; `false` means the task write committed but the best-effort
lifecycle-audit append failed.

Three parameters accept an input alias: `gtd.transition` takes `to` for
`status`, `gtd.assign` takes `content` for `description`, and `gtd.complete`
takes `note` for `result`. The canonical name stays the one in the schema and
`help` lists the alias beside it. Supplying both spellings is refused with a
message naming both, even when the values agree, and any other unknown field is
refused as before.

## Timestamp census

`gtd.census()` reports counts for live task rows in the caller-visible namespaces
on the bound runtime backend. An explicit `namespace` selects that query scope.
By default it returns only aggregate counts; `include_candidates=true` adds
bounded IDs and exact source values for investigation. It accepts no unit or repair
option and changes no stored values. Magnitude buckets are evidence to investigate;
they do not identify the original units or a correct replacement date. See the
[exact census contract](docs/api/task-timestamp-census.md).

`gtd.repair` previews explicit replacements by default and writes only with
`apply=true`. It never infers units or dates. Observed values must still match,
and applied repairs preserve each field's first original value on the task.
Full IDs resolve without a namespace filter; census scope affects discovery only.
See [task repair](docs/api/task-repair.md) for the request and refusal contract.

## Task lifecycle

The `task` note kind's lifecycle field is `kind_status` (not `status` — that
name is reserved for `Note.status`, the row-visibility field). States and
legal transitions, from `GTD_NOTE_KIND_SPECS`:

```text
inbox ──> next ──> active ──> done
  │         │         │      cancelled
  │         ├──> waiting <───┤
  │         ├──> someday     │
  └─────────┴────────────────┘
```

`inbox` is the initial state; `done` and `cancelled` are terminal — no outgoing
transitions are permitted from either. Common aliases are accepted on write:
`todo=inbox`, `in_progress=active`, `blocked=waiting`, `later=someday`,
`finished=done`.

Waiting and someday tasks can carry a `revisit_at` instant separate from their
deadline. Set it on assignment or when moving into a parked status. Use
`gtd.revisit(id, revisit_at, expected_status)` to edit or clear it while the task
stays parked. Find elapsed dates with `gtd.tasks(revisit_due=true)` and see
per-status date coverage with `gtd.counts(include_revisit=true)`. See the
[revisit date contract](docs/api/task-query.md#parked-task-revisit-dates).

The pack also extends the base `depends_on` edge endpoint contract
([ADR-002](https://github.com/ohdearquant/khive/blob/main/docs/adr/ADR-002-edge-ontology.md))
to allow `task`→`task` edges (`GTD_EDGE_RULES`), so task blockers are
graph-traversable even though the base contract restricts `depends_on` to
entity→entity. Dependency writes reject direct and transitive cycles. Task query
results include `dependency_state`, `actionable`, and structural `blocked_by`
diagnostics; `gtd.next(include_blocked=true)` includes blocked or broken candidates
after ready work for triage.

`gtd.tasks` and `gtd.next` accept `paged=true` for a stable envelope with
`items`, `has_more` and `next_offset`. Pass `include_total=true` with it to
count every eligible match. See [task pages](docs/api/task-query.md#opt-in-page-envelopes).

## Usage

`GtdPack` requires the `kg` pack (`REQUIRES = ["kg"]`) to be registered on the
same runtime — it stores tasks as notes and relies on `kg`'s note substrate.

```rust
use khive_pack_gtd::GtdPack;
use khive_pack_kg::KgPack;
use khive_runtime::{KhiveRuntime, RuntimeConfig, VerbRegistryBuilder};
use serde_json::json;

let runtime = KhiveRuntime::new(RuntimeConfig::default())?;

let mut builder = VerbRegistryBuilder::new();
builder.register(KgPack::new(runtime.clone()));
builder.register(GtdPack::new(runtime));
let registry = builder.build()?;

let result = registry
    .dispatch(
        "gtd.assign",
        json!({"title": "Write crate READMEs", "priority": "p1"}),
    )
    .await?;
```

Over MCP: `request(ops="gtd.assign(title=\"Write crate READMEs\", priority=\"p1\")")`.

## Where this sits

`khive-pack-gtd` sits alongside `khive-pack-memory`, `khive-pack-comm`, and
`khive-pack-schedule` in the pack layer — each depends on `khive-pack-kg` and
plugs into `khive-runtime`'s `VerbRegistry`, consumed in turn by `khive-mcp`.
Governing ADR:
[ADR-019](https://github.com/ohdearquant/khive/blob/main/docs/adr/ADR-019-gtd-pack.md) (GTD pack),
built on [ADR-017](https://github.com/ohdearquant/khive/blob/main/docs/adr/ADR-017-pack-standard.md) (pack standard).

## License

Apache-2.0.
