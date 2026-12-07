# khive-pack-kg

The KG verb pack — entity/note CRUD, graph traversal, hybrid search, and
event-sourced proposals for khive's research knowledge graph substrate. This is
the first-party pack shipped with the khive binary; every other pack in this
workspace declares it as a dependency.

See [event subject history](docs/api/event-target-filter.md) for exact event `target_id` filtering and refusal-event readback.

## Verbs

The [canonical change-set apply](docs/api/apply-changeset.md) verb lands staged identifiers and
captured preimages in one writer transaction.

31 public verbs and one operator-only `kg.proposal_cleanup` subhandler, registered under [ADR-017](https://github.com/ohdearquant/khive/blob/main/docs/adr/ADR-017-pack-standard.md):

| Verb              | What it does                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |
| ----------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `apply_changeset` | Apply a bounded canonical NDJSON change-set atomically, retaining staged IDs and validating captured preimages                                                                                                                                                                                                                                                                                                                                                                                                          |
| `create`          | Create an entity or note (singleton), or a batch of entities (bulk via `items`)                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| `attach`          | Add or replace a role-keyed attachment on an existing entity or note from base64 bytes.                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| `get`             | Fetch any record by UUID (short hex prefix accepted, min 8 chars)                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| `list`            | List records with optional filtering                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `count`           | Count events by stored verb, kind or actor across caller-visible namespaces, with optional time and event filters                                                                                                                                                                                                                                                                                                                                                                                                       |
| `update`          | Patch an entity or edge                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| `delete`          | Soft- or hard-delete a record                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| `restore`         | Restore a caller-owned soft-deleted entity, note, or edge                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| `merge`           | Merge two entities                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| `search`          | Hybrid FTS + vector search over entities or notes                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| `link`            | Create a typed directed edge between two entities                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| `neighbors`       | Immediate graph neighbors of a node                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| `traverse`        | Multi-hop BFS over the graph with relation/depth filters                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| `query`           | GQL or SPARQL pattern query; GQL supports deterministic `SKIP` paging                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| `propose`         | Create an event-sourced KG change proposal                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| `review`          | Approve, reject, or comment on a proposal                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| `withdraw`        | Rescind an open proposal (proposer-only)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| `verbs`           | List all MCP-callable verbs registered on the server                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `stats`           | Aggregate KG substrate counts (entities, edges, notes)                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| `context`         | Entity-anchored graph context in one call (ADR-089)                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| `resolve`         | Resolve natural-language references to record ids                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| `whoami`          | Report the caller identity this request resolved to                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| `scan`            | The secret gate's verdict on a note body without a write: detector, field, refusal text                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| `db_diagnostics`  | Reader/writer contention, graph-edge integrity, and WAL/checkpoint diagnostics: reader admission capacity/availability, pooled checkouts, separately attributed standalone opens, timeouts and hold lifecycle; aggregate plus pooled/standalone/writer-task writer acquisitions, writer-task failures, swallowed audit failures, duplicate edge-ID/list-ledger counts, checkpoint counters, PASSIVE probe, WAL size, and qualified holder census (probe may backfill WAL frames; never TRUNCATE or create/delete files) |

| `stream.append` | Append immutable JSON with a dense sequence and optional expected_seq precondition |
| `stream.read` | Read a retained page, floor_seq, head_seq and next_after from one snapshot |
| `stream.stat` | Read retained count, floor_seq and head_seq from one snapshot |
| `stream.truncate` | Hard-delete an idempotent prefix while retaining the floor and sequence head |
| `stream.batch` | Append over several streams in one request, atomic under a fence or per member |

`propose`/`review`/`withdraw` implement the event-sourced proposal lifecycle from
[ADR-046](https://github.com/ohdearquant/khive/blob/main/docs/adr/ADR-046-event-sourced-proposals.md).

An `add_edge` changeset accepts optional `metadata`, for example
`{"kind":"add_edge","source":"<existing source UUID>","target":"<existing target UUID>","relation":"depends_on","metadata":{"dependency_kind":"runtime","optional":true}}`.
The proposal retains this object and applies the same metadata validation and
dependency-kind inference as `link` when approved. Omitted or null metadata means
no supplied metadata; other values must be objects. `optional` must be a boolean,
and `dependency_kind` is allowed only on `depends_on` with its existing vocabulary.
Other metadata keys remain caller-defined. An invalid object can be recorded as
proposal intent, but its apply attempt records a failure without writing an edge.
Both endpoint UUIDs must already identify existing records; this does not add
step-local references or enable multi-step compounds.

`count(kind="event", group_by="verb")` returns an object such as
`{"create": 3, "update": 2}`. Group by `kind` or `actor` to use those stored keys
instead. Optional `since`/`until` are exclusive UTC-microsecond bounds;
`verb`/`verbs`, `event_kind`/`event_kinds`, `actor`, `substrate`, and `outcome`
filter before aggregation. Empty results are `{}`. Split-event deployments
include both stores and require events protocol v5 on both peers. Counts across
stores and namespaces are sequential reads, not one global snapshot.

## Vocabulary

The pack declares 9 entity kinds (`concept`, `document`, `dataset`, `project`,
`person`, `org`, `artifact`, `service`, `resource`) and 5 note kinds
(`observation`, `insight`, `question`, `decision`, `reference`) — see
`KgPack::NOTE_KINDS` / `KgPack::ENTITY_KINDS` in `src/pack.rs`.

It also extends the base edge endpoint contract ([ADR-002](https://github.com/ohdearquant/khive/blob/main/docs/adr/ADR-002-edge-ontology.md))
with `person`/`org`-specific pairs — e.g. `part_of` and `instance_of` from a
`person` entity to an `org` entity, plus several `org`→`org` pairs
(`depends_on`, `enables`, `contains`, `part_of`, `precedes`). This is
pack-extensible per ADR-017; the edge relation enum itself stays closed.

## Usage

Packs are consumed through the MCP `request` tool
([ADR-016](https://github.com/ohdearquant/khive/blob/main/docs/adr/ADR-016-request-dsl.md)),
not called as a Rust library. A deployment wires `KgPack` onto a
`VerbRegistry` and dispatches verbs by name:

```rust
use khive_pack_kg::KgPack;
use khive_runtime::{KhiveRuntime, RuntimeConfig, VerbRegistryBuilder};
use serde_json::json;

let runtime = KhiveRuntime::new(RuntimeConfig::default())?;

let mut builder = VerbRegistryBuilder::new();
builder.register(KgPack::new(runtime));
let registry = builder.build()?;

let result = registry
    .dispatch(
        "create",
        json!({"kind": "entity", "entity_kind": "concept", "name": "RoPE"}),
    )
    .await?;
```

Over MCP, the same call is issued as a DSL string:

```text
request(ops="create(kind=\"entity\", entity_kind=\"concept\", name=\"RoPE\")")
```

`khive-mcp` loads a default set of fourteen packs: `kg`, `gtd`, `memory`, `brain`,
`comm`, `schedule`, `knowledge`, `session`, `tool`, `exec`, `git`, `code`,
`workspace`, `blob`,
with `kg` always present; `KHIVE_PACKS` / `--pack` select a subset.

### Reading a result from another pack backend

With configured pack runtimes, `get(id=...)` resolves live KG entities and
notes across their backends. A message found by search can therefore be read
even when `comm` and `kg` use different databases:

```text
request(ops='search(kind="message", query="handoff")')
# Replace <message-uuid> with a full UUID returned by search.
request(ops='get(id="<message-uuid>")')
request(ops='brain.feedback(id="<message-uuid>", signal="useful")')
```

The normal Gate still authorizes each operation; by-ID resolution does not
filter the stored namespace. An 8-or-more-character hex prefix must identify
one distinct UUID across the configured backends. Entity, note, edge and event
candidates, including sidecar events, participate in ambiguity detection;
backend failures propagate rather than appearing as a miss.

This shared read resolver fetches entity/note payloads. It does not reroute
`update` or `delete`, name/key lookup, or pack-private records. Existing
`include_deleted` ownership restrictions remain. Embedders install the resolver
through `PackRegistry::register_packs_with_runtimes`; ordinary single-runtime
registration retains its local behavior. See
[ADR-028](../../docs/adr/ADR-028-pack-scoped-backends.md#amendment-a5-shared-kg-handle-reads-across-pack-backends-2026-09-22).

## Where this sits

`khive-pack-kg` depends directly on `khive-types`, `khive-runtime`,
`khive-query`, and `khive-storage`, and is registered into the pack runtime that
`khive-mcp` serves. Every other pack in this workspace requires `kg`; the schedule pack's
`schedule.remind` verb additionally requires the registered `comm.send` delivery
capability at creation time, while the rest of the schedule pack works without `comm`.
Governing ADRs:
[ADR-001](https://github.com/ohdearquant/khive/blob/main/docs/adr/ADR-001-entity-kind-taxonomy.md) (entity kinds),
[ADR-002](https://github.com/ohdearquant/khive/blob/main/docs/adr/ADR-002-edge-ontology.md) (edge relations),
[ADR-013](https://github.com/ohdearquant/khive/blob/main/docs/adr/ADR-013-note-kind-taxonomy.md) (note kinds),
[ADR-016](https://github.com/ohdearquant/khive/blob/main/docs/adr/ADR-016-request-dsl.md) (request DSL),
[ADR-017](https://github.com/ohdearquant/khive/blob/main/docs/adr/ADR-017-pack-standard.md) (pack standard),
[ADR-023](https://github.com/ohdearquant/khive/blob/main/docs/adr/ADR-023-declarative-pack-format.md) (verb surface/visibility),
[ADR-046](https://github.com/ohdearquant/khive/blob/main/docs/adr/ADR-046-event-sourced-proposals.md) (proposals).

## License

Apache-2.0.

## Ordered streams

`stream.append(stream, record, expected_seq=None, note_kind="observation", tags=None)`
stores any JSON value, including a scalar or null, as an immutable note. Stream
names are namespace scoped and at most 512 UTF-8 bytes, with no U+0000. Each stream
starts at sequence 1. `expected_seq` is the number the new entry must receive;
a mismatch returns `conflict` with string-valued `details.reason="seq_conflict"`,
`stream`, `expected_seq` and `next_seq`, without inserting a note or ledger row.
The result is `{seq, id, created_at}`.

`stream.read(stream, after=0, limit=1000)` returns `{entries, floor_seq, head_seq, next_after}`.
Entries carry `{seq, id, record, created_at}` and are ordered by sequence, strictly
after the supplied cursor. `next_after` is the last returned sequence when more
entries remain, otherwise null. An unknown stream is an empty page with head 0.
`stream.stat(stream)` returns `{head_seq, floor_seq, count}` from a single snapshot.
The floor is 1 for a never-truncated stream; retained density is
`count = head_seq - floor_seq + 1`.

`stream.truncate(stream, before_seq)` hard-deletes entries below the exclusive
boundary, their notes and indexes in one writer transaction. It returns
`{removed, floor_seq, head_seq}`. The floor is persisted even after the whole
prefix is removed, so the next append continues at the old head plus one.
Boundaries at or below the floor are no-ops; those above `head_seq + 1` are
clipped. Unknown streams return `{removed:0, floor_seq:1, head_seq:0}`. Namespace
write authority is required. The caller chooses its retention policy; this verb
does not drop a stream. A reader behind the floor starts at that retained prefix.

The last assignable sequence is `i64::MAX - 1`. An `expected_seq` mismatch is
reported before exhaustion, including `seq_conflict` with `next_seq=i64::MAX` on
a retry at the top. A matching or omitted expectation at the exhausted head
returns `stream sequence exhausted` and writes no note. Atomic batches roll back
all members on exhaustion; per-member batches return that refusal as the
member's value with `domain_disposition:not_committed`, retaining its siblings.

Entry content, properties (including tags), kind and namespace are immutable;
soft and hard deletion are refused with `details.reason="stream_member"` and
string-valued `id`, `stream` and `seq`. Display name, salience and decay factor
remain editable. Write a separate annotation note to add information.

To reconcile a lost reply, retry the same `expected_seq`. On conflict, read
`after=expected_seq-1, limit=1` and compare your distinguishable record. A request
chain (`|`) preserves caller order; a request array gives dense numbers in writer
admission order, which need not be array order.

`stream.append`, singleton note `create`/`update`, and `stream.batch` append
members accept a `fence` object
`{key, kind, expected_version, live_until?, id?}` or a non-empty ordered list of
at most 100 distinct `(kind, key)` objects. Each entry requires
`expected_version`: an integer at least 1 asserts the live holder's exact
version in the write namespace; explicit null asserts that no live note holds
that `(kind, key)`. Missing and soft-deleted notes satisfy an absence
assertion.
`version` is accepted as an input alias instead of `expected_version`; supplying
both names, omitting both, or supplying unknown fields is invalid. Serialization
always emits `expected_version`, including an explicit null for absence.

Fences are checked in order in the same writer transaction as the write. A
mismatch returns `fence_conflict`; an absence conflict carries string-valued
`expected_version="absent"` and the live `current_version`. List refusals also
carry a zero-based string `index`. An entry that pins `id` is compared before
anything else: a key held by a different live note refuses `identity_conflict`,
naming the asserted id and the `current_id` holding the key, while an absent
holder has no identity to name and is reported by the version comparison
instead. A `live_until` deadline that has passed is a separate refusal,
`expired`, carrying the deadline read and the writer clock; a path resolving to
nothing or to a value that is not an RFC 3339 timestamp refuses
`live_until_unreadable` naming the value's type and never the value. The order
is identity, then version, then deadline, so a stale version reports
`fence_conflict` even when the deadline has also passed. Oversized lists are
rejected with `invalid_input` naming the cap and count sent before entry
interpretation or writer admission. Empty lists, duplicate `(kind, key)` entries
and outer `fence:null` are invalid on these surfaces.

The batch-wide `stream.batch(fence=...)` accepts one object with the same entry
contract, not a list. An object selects atomic mode and is checked before the
first member writes; `atomic=false` beside it is invalid. Unlike the single-write
and append-member surfaces, top-level `stream.batch(fence=null)` means no fence
and does not select atomic mode. Append-member fences are checked before any
member writes in their transaction; an atomic member refusal also carries its
string `member` position.

`stream.batch(observed=...)` is unchanged: each observation still requires its
`version` field, with no `expected_version` alias. Both of its optional
contracts now apply to a fence entry as well: `live_until` takes the same dotted
document path into the fenced head, resolved inside the writing transaction
against one clock reading shared by every entry in that write, and `id` names
the note that must still hold `(kind, key)`. Each requires a positive
`expected_version`, because an absence assertion has no document to read a
deadline out of and no identity to compare.

```text
request(ops='stream.append(stream="run", record={"step":1}, expected_seq=1)', presentation="verbose")
kkernel exec 'stream.read(stream="run", after=0, limit=1000)' --presentation verbose
```

```python
from khive import Khive, op

client = Khive()
client.batch([op("stream.append", stream="run", record=None, expected_seq=1)])
```

Use verbose JSON for full identifiers and canonical timestamps. Agent presentation
also preserves each stream record exactly and keeps empty pages and terminal cursors.

See [record attachments](docs/api/attachments.md) for base64 publication, selective
hydration, role ownership and the canonical-main limitation.

Optional entity search reranking is described in
[cosine reranking](docs/api/cosine-rerank.md).

### Neighbor scan continuations

A limited `neighbors` call whose page ends at its 10,000-row scan ceiling reports
`scan_incomplete: true` and returns an encrypted `next_after` even when the screened
page is empty. A full page with an ordinary visible JSON cursor omits the flag,
even if a namespace reached its scan ceiling. Continue with that opaque string
and the same query, limit, projection, mailbox selection and caller/read scope. Across visible namespaces, the cursor
advances only through a common examined prefix, so later visible rows remain
available on the next request.

A continuation past screened rows is encrypted and lasts only for the issuing
process and runtime/backend binding; it does not expose screened identifiers.
The format starts with version 1. There are no durable keys. If it can no longer
be opened, `neighbor_cursor_unavailable` says: "This neighbor cursor can expire
when the process restarts or is replaced by a deploy. List again from the start
without after." Retrying that cursor is not useful. Ordinary pages with more
visible rows retain their visible JSON cursor, and existing such cursors remain
accepted. An `after` value that is neither empty nor a JSON object, such as
whitespace or a bare number, is read as an encrypted continuation and receives
the same `neighbor_cursor_unavailable` refusal if it cannot be opened. Calls
without an explicit limit retain their existing response shape.
