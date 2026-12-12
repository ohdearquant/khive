# kkernel — usage patterns

`kkernel` is the single khive Rust binary. It is both the **admin/management CLI**
(sync, schema migrations, pack/backend introspection, reindex) and the **MCP server**
(`kkernel mcp`). There is no separate `khive-mcp` binary — `khive-mcp` is now a
library crate consumed by `kkernel`.

All subcommands emit JSON on stdout by default; pass `--human` where supported for a
readable table. `--log <level>` (env `KHIVE_LOG`, default `warn`) is global and goes
to stderr — stdout stays clean for JSON / MCP traffic. Stderr is diagnostic-only and
best-effort; disconnecting its consumer does not terminate the stdin/stdout MCP transport.

`kkernel -V` reports the package version; `kkernel --version` also reports the full source
revision (including `-dirty` when applicable) and UTC build time.

```
kkernel <command> [flags]

  sync      Build a working SQLite DB from .khive/kg/*.ndjson sources
  pack      Introspect registered packs (list, handler <name>)
  kg        KG validation, init, hook management
  db        Schema migration lifecycle (migrate, check)
  engine    Embedding model lifecycle (list, status, migrate, drift-check)
  vector    Vector store capabilities and orphan sweep
  blob      Read-only attachment ownership report
  reindex   Re-embed entities, notes, and the knowledge corpus (multi-engine)
  exec      Run a verb DSL expression through the pack registry
  mcp       Serve the MCP `request` surface (stdio / daemon / transports)
  supervisor Launch a supervised daemon or release its startup marker
  backend   Inspect registered backends (list, info <name>)
  git-annotation-repair  Preview/apply historical commit→project links
  git-dedup              Preview/apply duplicate issue/PR note merges
```

The default database is `~/.khive/khive.db`. Override per-command with `--db`
(or `KHIVE_DB` for `mcp`/`exec`). Use `:memory:` for an ephemeral database.

---

## `kkernel git-dedup` — duplicate issue and pull-request notes

Preview one canonical project with `kkernel git-dedup --project <full-uuid>
--namespace local`; add `--refuse-anchor <full-uuid>` (repeatable) to leave an
anchor's notes untouched, and `--apply` for guarded per-pair merges. `--db` and
`KHIVE_DB` select the store. The plan summary prints to stderr and the JSON
report to stdout. See the [repair contract](../../khive-pack-git/docs/git-note-dedup.md).

## `kkernel git-annotation-repair` — historical project links

Select one live project by full UUID, its local repository source, namespace,
and a full frozen commit tip. The first invocation only previews the
acknowledged commit prefix and prints a `preview_id` with per-project counts.
Apply that exact preview with a second invocation:

```bash
kkernel git-annotation-repair --repo /absolute/repo --project <full-uuid> --frozen-tip <full-oid>
kkernel git-annotation-repair --repo /absolute/repo --project <full-uuid> --frozen-tip <full-oid> --apply-preview <preview-id>
```

Apply refuses an incomplete checkpoint, changed cursor, missing/deleted or
ambiguous commit note, unavailable or diverged Git tip, or stale preview ID.
This implementation reports **incomplete coverage** when the surviving
checkpoint has `base_cursor` other than null: that SHA alone is not the head
of a recorded earlier walk and cannot prove which merge siblings were
previously acknowledged. This is a conservative limit under the
[accepted ADR-088 Amendment 1 rider — historical shared-commit project annotations (#3532)](../../../docs/adr/ADR-088-amendment-1-git-digest.md#adr-088-amendment-1-rider--historical-shared-commit-project-annotations-3532).
The frozen walk is capped at 250,000 SHAs. Preview does not
write repair data, though normal runtime startup may run migrations.
It creates only absent `annotates` edges. Existing live and soft-deleted edges
retain their bytes; the two ingest cursor rows are asserted unchanged.
The JSON response includes the before/after counts and partial-write counter
when a link fails. This is an operator command, not an MCP verb.

---

## `kkernel mcp` — serve the MCP request surface

This is the production entrypoint. The deno/npm distribution invokes it:
`khive mcp …` → `kkernel mcp …`, and the `khive-mcp` command alias → `kkernel mcp …`.

```bash
# stdio MCP server (default transport) — what MCP clients spawn
kkernel mcp --db ~/.khive/khive.db

# restrict this stdio client to reviewed reads, including when it shares a warm daemon
kkernel mcp --read-only

# pick linked packs explicitly (the default build links kg)
kkernel mcp --pack kg --pack gtd --pack knowledge

# warm Unix-socket daemon (owns ANN indexes; stdio clients auto-spawn + forward to it)
kkernel mcp --daemon

# ephemeral in-memory server, no embedding (fast tests)
kkernel mcp --db :memory: --no-embed
```

Key flags: `--db`, `--actor`/`--namespace`, `--no-embed`, `--pack` (repeatable),
`--config`, `--read-only`, `--daemon`, `--transport <name>`, `--bind <addr>`.

For stdio, `KHIVE_MCP_STDIO_MAX_LINE_BYTES` sets the maximum raw JSON-RPC
line length, including its newline. It defaults to 8,454,144 bytes and accepts
1 through 67,108,864; an invalid value fails startup. An oversized line gets
a JSON-RPC Invalid Request error (-32600, without an id) when it crosses the
cap, then the reader discards its remainder and serves the next complete request.
With rmcp 2.2 this replaces the previous Parse Error (-32700) response; the
response deadline and line limits are unchanged.

Every successful startup writes the resolved actor to stderr as
`actor: "<id>" (resolved; attributed)` or explicitly marks the unattributed
`local` fallback. This line is emitted at the forced `khive.boot` log target,
so it remains visible under the default `--log warn` setting without touching
the MCP stdout protocol.

### Transports are registerable

`--transport` selects a foreground transport by name from a registry
(`khive_mcp::transport::TransportRegistry`). `stdio` is the only built-in today;
additional transports (e.g. Streamable HTTP) register with `registry.register(...)`
before serving. An unknown name errors with the registered set. `--bind` is reserved
for network transports and is ignored by stdio.

`--daemon` is a deployment mode, not a transport: it runs the warm Unix-socket server
(`~/.khive/khived.sock`) and takes precedence over `--transport`. On first use, stdio
clients auto-spawn `kkernel mcp --daemon` and forward request frames to it; set
`KHIVE_NO_DAEMON=1` to force local dispatch (used by the smoke/contract tests).
Once demand-mode retirement ([ADR-049](../../../docs/adr/ADR-049-khived-daemon.md)
Amendment 11) ships, an automatically started daemon runs no email channel loops and no
schedules; to run either, start the daemon yourself with `kkernel mcp --daemon` or under a
supervisor.

### Supervised daemon startup

On Unix, configure the process supervisor to launch the binary through its
supervision subcommand:

```bash
kkernel supervisor launch --label ai.khive.kkernel-daemon --restart-interval-secs 10 -- --config /absolute/path/config.toml --pack kg --pack comm
```

The arguments after `--` are the daemon's existing `mcp` options; omit the
`mcp` command name and `--daemon`, which the launcher supplies. Preserve the
deployment's complete pack list, configuration, working directory, and
environment. Set `--restart-interval-secs` to the supervisor's restart interval
(for example, launchd's `ThrottleInterval`). The launcher resolves the
configuration, publishes its marker, then execs the daemon without changing
PID. Non-Unix platforms refuse this launcher explicitly.

A client that starts a daemon holds `<marker>.lock` until that daemon answers
or its startup wait ends. The launcher holds the same lock through publication,
handover, and exec. If a same-uid client-started khive daemon already answers
on the socket, `supervisor launch` sends it SIGTERM, waits up to one restart
interval for it to leave, then starts the supervised daemon. A client waiting
on the lock receives a retryable `supervised_daemon_starting` error if its
deadline or the bounded lock wait ends before dispatch.

A configuration refusal removes the launcher's own marker and exits zero.
A marker owned by another job is a configuration conflict and is left alone.
For a deliberate stop, stop the supervised job first, then release its claim:

```bash
kkernel supervisor release --label ai.khive.kkernel-daemon
```

Release only removes that job's marker; it does not stop a process. Clients
resume ordinary automatic startup when the marker is absent. While a marker
is present, they wait up to three restart intervals before a logged degraded
bootstrap, subject to an earlier caller deadline. See the
[daemon lifecycle contract](../../khive-mcp/docs/api/daemon-lifecycle.md#supervised-startup-adr-185-amendment-1)
for crash, restart, and timeout behavior.

---

## `kkernel exec` — run a verb directly through the registry

Same DSL as the MCP `request` tool, but in-process against a chosen DB and namespace —
ideal for admin verb calls without standing up an MCP client. Defaults to namespace
`local`.

```bash
kkernel exec 'stats()'
kkernel exec 'stats()' --db ~/.khive/khive.db
kkernel exec 'stats()' --config /absolute/path/to/config.toml
kkernel exec '[list(kind="entity", limit=5), stats()]'            # parallel batch
kkernel exec '[create(kind="concept", name="X"), stats()]' --strict  # nonzero exit if any op fails
kkernel exec 'create(kind="entity", entity_kind="concept", name="X") | link(source_id=$prev.id, target_id="<id>", relation="extends")'   # chain ($prev)
kkernel exec 'knowledge.index(help=true)'                         # param schema for any verb
kkernel exec 'knowledge.search(query="...", rerank=true)' --presentation verbose
```

Flags: `--db`, `--config` (env `KHIVE_CONFIG`), `--namespace`, `--actor`, `--expect-actor`,
`--presentation <agent|verbose|human>`, `--strict`.
A request in which every op failed or aborted always exits nonzero after printing the full
response. Without `--strict`, a _partially_ failed request (`status: "partial"` with at least
one success) retains its compatibility behavior and exits zero; `--strict` converts any failed
or aborted op into a nonzero process exit.

### Check grammar without execution

Use `kkernel exec --plan '<ops>'` to parse an operations string and inspect its stages without
executing any verb:

```bash
kkernel exec --plan 'create(kind="note", content="example") | get(id=$prev.id)'
```

This requires an already-running daemon using the same configuration. Start it with
`kkernel mcp --daemon` first, using matching `--db` and `--config` selections when needed.
Planning connects to that daemon directly; it does not start a daemon or construct a local
runtime. An unavailable daemon or a protocol/configuration mismatch is a terminal error.
`KHIVE_NO_DAEMON` does not select local execution for a plan.

The command prints the decoded plan object as JSON. Both `parsed=true` and `parsed=false`
exit successfully: a grammar error appears in the result's `error` field. A plan lists
normalized arguments, literal `$prev` references, stage count and whether each verb is in
the daemon's loaded catalog. It does not establish permission or resolve references.

`--plan` requires positional operations and rejects explicit presentation, output, save,
bulk-file, execution-mode and identity options, including `--presentation verbose` and
`--strict`. The ordinary command's default verbose presentation does not affect plans.
`--db` and `--config` select the matching daemon configuration; no actor or request identity
is sent. Invalid options and transport failures exit nonzero.

### Bulk JSONL execution

`kkernel exec --ops-file batch.jsonl` accepts one independent JSON operation per
non-blank line: `{"tool":"verb","args":{...}}`. It validates the complete
source before runtime construction, with a 96 MiB physical-line limit and a
512 MiB file limit, then dispatches ordered chunks bounded to 100 operations and
32 MiB. One operation larger than the chunk byte target runs alone, still under
the physical-line and total-file ceilings.

Validated chunks use the local typed JSON batch seam. They retain the same
handler, identity, presentation, strict-refusal, audit, ordered-row, and output
format pipeline as ordinary requests, without serializing the decoded values
back through the raw request parser. This separation is intentional: MCP, HTTP,
daemon, and inline `exec` strings retain their independent 1 MiB
`MAX_OPS_INPUT_LEN` safety boundary. The ops-file limits are not a global limit
increase.

The default remains bounded-parallel handler execution. For a backend with a
constrained reader/model resource, add `--serial`:

```bash
kkernel exec --ops-file batch.jsonl --serial --save-file results.jsonl
```

Serial mode still validates and freezes the complete source before runtime
construction or the first write. It then keeps the same single in-process
server, loaded models, 100-op/32 MiB logical chunk boundaries, ordered rows,
save-file publication, strict handling, progress, and reconciliation semantics.
Each complete logical chunk still receives one shared write-conflict preflight
and aggregate response budget; only its trusted handler-concurrency cap changes
from eight to one. `$prev` remains invalid because an ops-file contains
independent JSON operations, not a DSL chain. `--serial` requires `--ops-file`
and conflicts with positional inline ops and `--atomic`; the latter is a
separate whole-file transaction contract.

Serial scheduling does not renew Khive's established request-read deadline per
operation: one logical chunk retains one deadline. A trusted long-running local
model batch or bulk ingest whose work can exceed the 30-second default must opt
into a bounded documented override (1–86400 seconds), for example:

```bash
KHIVE_REQUEST_READ_TIMEOUT_SECS=7200 \
  kkernel exec --ops-file image-batch.jsonl --serial
```

A value above 86400 is clamped to 86400, and zero or a non-integer uses the
30-second default; either correction logs a warning naming the value that was
set. Record this operator setting with run evidence; it is not a wire-limit
bypass.

The deadline that bounds the work is read by the process that runs it. When
`kkernel exec` forwards to a daemon that is already running, the daemon applies
the value from its own environment, and the request carries no deadline; setting
the variable on the `kkernel exec` command changes only how long the client
waits for the answer. The example above therefore applies to local dispatch or
to a daemon that this command starts. For a daemon that is already running, set
the variable in the daemon's environment.

### Stable refusal reasons

Refused invocations retain their existing human-readable error and exit-code
semantics, and additionally write `kkernel-refusal: <token>` to stderr. Failed
per-operation JSON entries carry the same token in a sibling `reason` field.
The following vocabulary is closed and append-only: new classifications may be
added, but an existing token's spelling and meaning never change.

| Token                   | Meaning                                                                              |
| ----------------------- | ------------------------------------------------------------------------------------ |
| `anonymous-actor`       | The resolved actor is anonymous while attributed execution is required.              |
| `expect-actor-mismatch` | The resolved actor differs from `--expect-actor`.                                    |
| `gate-refusal`          | Content was refused by the write-time secret gate.                                   |
| `strict-op-failure`     | `--strict` observed at least one otherwise-unclassified failed or aborted operation. |
| `parse-error`           | The operation expression or JSONL operation failed to parse.                         |
| `verb-refused`          | The requested verb is unknown or is not loaded.                                      |
| `policy-refusal`        | A write was refused by the immutable stream record policy.                           |

For a multi-failure batch, stderr contains one line per classified failed or
aborted operation. A specific dispatch reason (`gate-refusal`, `verb-refused`, or
`policy-refusal`) takes precedence over the aggregate `strict-op-failure` reason
for that entry. An invocation-level actor refusal emits one line and returns
the same normal `results`/`summary` JSON shape over every parsed operation
without dispatching. Those failed rows and the `summary.failed` count describe
not-attempted operations, not per-operation execution failures. A malformed
input expression or source JSONL line has no operation list, so it preserves
the parse-before-envelope boundary and prints a dedicated invocation error
instead of inventing a tool:

```json
{
  "error": {
    "code": "invalid_params",
    "message": "<unchanged parser error>",
    "reason": "parse-error"
  },
  "invocation": { "started": false }
}
```

Carrier parsing precedes actor expectation, attributed-actor gates, and the
explicit `--db` versus multi-backend `database_override_conflict` check. If an
invocation is malformed and would also fail any of those later preflights,
`parse-error` is therefore the deterministic first classification for inline
DSL and JSONL alike.

For a completed, published `--strict --save-file` result, classification happens
before the save sink writes or hashes rows. The stdout manifest's
`failures[].reason` is consequently an exact projection of the corresponding
reason in the checksummed JSONL row.
The non-atomic ops-file path without `--save-file` retains its pre-existing
aggregate summary shape, so its compatibility `failures` objects do not gain a
`reason` field; stable classifications still appear on stderr. Use
`--save-file` when automation needs reasons correlated with durable rows.

Combined `--ops-file --save-file` has two separate commit boundaries. The
destination file is published by one atomic rename, while non-atomic database
chunks commit incrementally. After dispatch starts, success emits the ordinary
manifest unchanged. Any later error that stops the run before the manifest is
finalized, including malformed JSON or a structurally self-contradictory
response envelope, emits an aborted manifest before the non-zero exit. The
aborted manifest's `committed_chunks` are the structurally confirmed prefix;
its `dispatched_chunk`, when present, is unverified and may still have database
effects. Its `summary` covers confirmed rows, while `unconfirmed_ops` accounts
for the remainder without calling them aborted. Its `file_published=false`
means the incomplete temp JSONL was discarded and any previous destination was
preserved. A `--strict` failure or an all-failed file is a policy exit taken
after the ordinary manifest has already been published, so those runs keep the
ordinary manifest, carry none of the aborted-only fields above, and exit
non-zero without an aborted one.

Atomic ops-file preflight and prepare failures use the real per-operation
`results` shape: an unknown or unloaded verb receives `verb-refused`, while a
known verb that is merely ineligible for `--atomic` remains unclassified.
Secret-gate failures during atomic prepare receive `gate-refusal`. Immutable
stream record refusals receive `policy-refusal` during ordinary dispatch and
atomic prepare. These guards refuse before the domain write and report
`domain_disposition: "not_committed"`: inside the structured `error` for ordinary
dispatch, or beside the string `error` on the atomic result entry. This
classification does not cover ordinary sequence precondition conflicts or raw
SQL trigger failures. An atomic
rollback passed with `--strict` receives `strict-op-failure` on each
not-committed result without changing the atomic path's existing process-exit
semantics. Ordinary validation, transport, storage, and authorization-gate
failures remain unclassified unless `--strict` supplies the aggregate reason.

After `atomic.committed=true`, the write must not be replayed. If deferred
reindexing or canonical result rendering then fails, the command exits
successfully with `atomic.status="committed_degraded"`,
`atomic.retryable=false`, and one or more typed `atomic.degradations` entries.
Treat `post_commit_reindex` as an index-repair requirement and
`result_rendering` as a result re-read requirement; neither means the mutation
failed. A render-degraded result remains `ok=true` with `result=null` and its
own non-retryable degradation marker.

When `--atomic` and `--save-file` are combined, a successful stdout manifest
preserves that complete top-level `atomic` block. If JSONL write, flush, or
final publication fails after commit, stdout is instead the full atomic
envelope with `stage="save_file_publish"`, `committed=true`, and
`retryable=false`; the process then exits non-zero because the requested file
was not published. Reconcile from stdout and do not replay the durable unit.

When an explicit `--db` conflicts with a selected multi-backend config,
dispatch does not begin. The command emits
`error.code = "database_override_conflict"` with
`invocation.started = false` in a JSON envelope on stdout, retains the
actionable prose on stderr, and exits nonzero.

`--actor` is a highest-precedence identity pin: it overrides project config and
`KHIVE_ACTOR` for this invocation without changing the storage namespace, and
the configured authorization gate still checks the selected identity.
`--expect-actor` makes scripts fail before dispatch when identity resolution
produces anything else. The two flags compose:

```bash
kkernel exec 'create(kind="concept", name="X")' \
  --actor lambda:worker --expect-actor lambda:worker
kkernel exec 'stats()' --expect-actor lambda:worker  # validate config/env resolution
```

Before a successful dispatch, `exec` also writes the resolved actor line to
stderr. This is symmetrical for attributed and `local` identities and leaves
the JSON result on stdout unchanged.

---

## Reindex — `kkernel reindex`

`kkernel reindex` re-embeds **entities, notes, and the knowledge corpus** in one
pass (namespace-scoped — run once per namespace your data spans). Progress prints
to stderr; the JSON/`--human` report goes to stdout.

After an entity and note pass, a running process can detect memory index changes
during a subsequent vector recall. The check is best effort and runs at most once
every five seconds per model. A process able to build indexes can rebuild in the
background while the existing index serves; there is no guaranteed completion
time. The command reports this on stderr after it records the completion signal.
A failed completion signal is reported as a reindex failure.

```bash
kkernel reindex --db ~/.khive/khive.db --namespace local   # entities + notes + knowledge
kkernel reindex --db ~/.khive/khive.db --namespace khive
kkernel reindex --db ~/.khive/khive.db --sections-only      # backfill only section embeddings
```

| Flag               | Effect                                                                              |
| ------------------ | ----------------------------------------------------------------------------------- |
| `--db <path>`      | database (env `KHIVE_DB`); with `[[backends]]`, must match one declared SQLite path |
| `--config <path>`  | khive TOML config (env `KHIVE_CONFIG`) — resolves engines like `kkernel mcp`        |
| `--knowledge-only` | only the knowledge corpus (skip entities/notes)                                     |
| `--no-knowledge`   | only entities/notes (skip knowledge)                                                |
| `--no-sections`    | within the knowledge pass, embed atoms but skip section embeddings (ADR-051)        |
| `--sections-only`  | embed only knowledge sections (skip entities/notes and atoms)                       |
| `--id <UUID>`      | repair only one live entity or note; retain healthy indexes                         |
| `--model <name>`   | entities/notes use this single engine instead of fanning out                        |
| `--keep-existing`  | skip records already embedded (incremental top-up) instead of replacing them        |
| `--batch-size <n>` | override configured batch size (default 128, max 500)                               |
| `--best-effort`    | downgrade partial failures to a warning and still exit 0 (default fails closed)     |
| `--rebuild-fts`    | rebuild + rank-1 integrity-check both global knowledge FTS indexes (see below)      |
| `--human`          | readable report instead of JSON                                                     |

The batch size is selected from an explicit `--batch-size`, then
`[embed] batch_size` in the selected config file, then 128. It controls entity,
note and knowledge embedding batches. Config values must be positive integers;
values above 500 are capped. A bulk run using a configured value above 500 warns
once with the selected file, configured value and effective value. An explicit
CLI override does not produce this configuration warning. The CLI retains its
zero-to-one clamp. An explicit
`--batch-size`, including 128, conflicts with `--id`; a configured batch size
does not. Invalid config values are refused before the database is opened, even
when a CLI override is present.

This implements only `embed.batch_size`. The other pipeline settings
`embed.auto_embed` and `embed.fields.include` remain pending; they do not change
automatic embedding or entity text selection yet.

There is no `--embeds-only`, `--ids`, or `--dry-run` mode. `--keep-existing` narrows
vector work to missing records, but the selected graph pass still backfills FTS.

**Single-record repair.** `kkernel reindex --id <UUID>` repairs one live entity or
note in the selected namespace. It restores a missing or stale FTS document and
fills only missing vectors selected by the record kind's configured embedding
policy. Healthy model vectors and other records' indexes are preserved. It does
not scan the namespace or process the knowledge corpus. Unknown, deleted, or
out-of-scope IDs are refused.

```bash
kkernel reindex --db ~/.khive/khive.db --namespace local --id <full-record-uuid>
```

The report identifies `id`, `substrate`, and `namespace`, lists completed stages
in `repaired` (`fts` or `vector:<model>`), and lists remaining `failures` as
`{stage, error}` objects. An empty repaired list with no failures means nothing
needed repair. Successful stages stay committed if a later stage fails; retrying
fills the remaining gaps. Partial repair exits nonzero unless `--best-effort` is
explicitly selected. `--human` prints the same outcomes in readable form.

`--id` cannot be combined with `--model`, `--batch-size`, `--knowledge-only`,
`--no-sections`, `--sections-only`, or `--rebuild-fts`. `--keep-existing` and
`--no-knowledge` are accepted but redundant for this mode.

**Config resolution.** Engines, db path, and config file are resolved with the
**same precedence as `kkernel mcp`** — config-file `[[engines]]` (via `--config`
/ `KHIVE_CONFIG` / `./khive.toml` / `./.khive/config.toml` / `~/.khive/config.toml`)
win over the `KHIVE_EMBEDDING_MODEL` env vars and over `RuntimeConfig` defaults.
This guarantees reindex writes vectors for the SAME engine set the MCP server
serves recall from. `--namespace` is the explicit per-namespace target and
always wins over any config `[actor] id`.

When the selected config declares `[[backends]]`, reindex remains a
one-database command: `--db` / `KHIVE_DB` is required and must match one of the
declared SQLite backend paths (including a secondary backend). An omitted,
`:memory:`, or undeclared path is refused before any database is opened. The
canonical path and filesystem identity (device + inode) observed at
validation time are what reindex actually opens, re-checked immediately
before open: a symlink retargeted, or the declared file replaced in place,
after validation is refused rather than silently followed.

**Fail-closed.** By default reindex returns a **non-zero exit** if any requested
engine failed, the knowledge pass errored, any knowledge atom vector insert
failed, the Vamana ANN build/snapshot persist failed, or any knowledge section
embed/write failed — a partial rebuild leaves stale recall/search state, so
automation must not see success. Pass `--best-effort` to downgrade failures to a
warning and exit 0. The report (JSON and `--human`) always reports
attempted/indexed/failed counts honestly (`errors_skipped`,
`knowledge_atoms_failed`, `knowledge_pass_errored`, `knowledge_ann_failed`,
`knowledge_sections_failed`). Note: `knowledge_ann_failed` and
`knowledge_sections_failed` are distinct failure dimensions from
`knowledge_atoms_failed` — atom vectors may have persisted successfully while the
ANN rebuild/snapshot persist or the section embed/write failed.

**Multi-engine semantics.** Entities and notes embed with **every registered
engine** (e.g. `all-minilm-l6-v2` + `paraphrase-multilingual-minilm-l12-v2`),
one vector record per engine — matching the runtime's create/update write path.
`--model` narrows to a single engine. **Knowledge is single-model**: knowledge
search retrieves via the default embedder's ANN, so the knowledge pass always
uses the default embedder (fanning out would write vectors search never reads).

The knowledge pass calls the `khive_pack_knowledge::reindex_knowledge` library
entry directly (the full-corpus `knowledge.index` handler) and rebuilds the
Vamana ANN snapshot — no verb-DSL shell required.

**FTS rebuild is opt-in.** `fts_knowledge` and `fts_sections` are global
tables, not scoped to `--namespace`, so rebuilding them is whole-database
work (and writer contention) whatever the run's scope. No run shape implies
the rebuild: it is off unless `--rebuild-fts` is passed, and passing it
rebuilds both indexes for any scope. The report carries a
`knowledge_fts_rebuild` object (index names, elapsed milliseconds,
integrity-check outcome) whenever the rebuild ran, and omits it otherwise.

```bash
kkernel reindex --db ~/.khive/khive.db --knowledge-only      # just the corpus
kkernel reindex --db ~/.khive/khive.db --no-knowledge        # just graph substrate
```

For ad-hoc / scoped knowledge indexing (specific atoms, no ANN rebuild) the
low-level verb is still available via `exec`:

```bash
kkernel exec 'knowledge.index(ids=["my-slug", "<uuid>"])' --db ~/.khive/khive.db
```

`knowledge.index` does not accept `rebuild_fts` — rebuilding the global FTS
indexes has no per-caller cost admission on the ordinary verb surface, so it
is reachable only through `kkernel reindex --rebuild-fts` above.

> Stop the MCP daemon before a large reindex to avoid SQLite write contention:
> `pkill -f 'kkernel.*--daemon'` (or `KHIVE_NO_DAEMON=1`), then reindex, then let
> the next stdio client re-spawn the daemon.

---

## `kkernel db` — schema lifecycle

```bash
kkernel db check --config ~/.khive/khive.toml --human # report configured topology
kkernel db check --backend archive --strict           # inspect one configured backend
kkernel db check --integrity --strict                # also run PRAGMA integrity_check per file
kkernel db migrate --config ~/.khive/khive.toml       # secondaries, then main
kkernel db migrate --backend archive                  # migrate one named secondary
kkernel db migrate --dry-run                          # read-only topology check
kkernel db move-namespace --source local --route note:observation=team --route edge=team
```

`db move-namespace` moves records out of one namespace by a route map, applied to the same
backends `db check` addresses, one transaction per backend. It stops at the first backend that
refuses or fails and exits nonzero; running the same command again resumes. The operator guide
(`docs/operations.md`) describes the route classes, the refusals and the report.
Sources holding operation or charter rows are refused before writing, with the pack and row
count; earlier builds could leave those rows behind.

The consolidated baseline is a single migration (V1, from `khive-db/sql/schema.sql`).
Both commands load an explicit `--config`/`KHIVE_CONFIG` or use normal khive
config discovery. With declared `[[backends]]`, omitting `--backend` targets the full
configured set and `--backend <name>` is an active selector. Migration
deduplicates physical aliases and prepares every distinct secondary before
canonical `main`; selecting `main` keeps those prerequisites, while selecting a
non-main secondary advances only that empty attachment-authority target. With no
declared topology, the implicit target is `main` at `--db`/`KHIVE_DB` or the
default `~/.khive/khive.db`. A concrete DB override may not conflict with a
declared main path.

The database admin path is core-only: it does not register packs, instantiate
embedding models, or apply pack-auxiliary DDL. It still resolves the configured
BlobStore and bounded hydrator when legacy V20 moodboard evidence must be
authenticated. `db check` and migrate's `--dry-run`/`--check` modes never open a
runtime or mutate the database; absent files report V0. They reuse migration's
target planner, so selecting `main` or its SQLite alias includes every secondary
prerequisite, while an independent secondary remains a single target.

For every database file that exists, `db check` also reports `page_size`,
`page_count` and `freelist_count`. Each is one pragma read through the same
read-only open, so committed frames not yet checkpointed from the `-wal` are
counted and the cost does not grow with the file. `freelist_count` is the number
of pages that later writes can reuse but that stay in the file until a `VACUUM`.
`--integrity` additionally runs `PRAGMA integrity_check` on each file and reports
every row it returns, with no row limit (`["ok"]` for a sound file); it reads
every page, so its time grows with the file. With `--strict`, an integrity
problem fails the command the same way a behind schema does. These fields are
`null` for an absent file or a memory backend. `db check` can read committed
live-WAL schema state through a read-only connection. It reports
`inspection_mode: "wal_reader"` for that access mode. The database and WAL stay
read-only. SQLite may update shared-memory reader slots.

A nonempty WAL without usable shared memory is reported as `recovery_required`.
Other inspection failures are `unavailable`. An unreadable backend has null
`current_version` and `pending`, plus an `inspection_error`. Every selected backend is reported in JSON and `--human`
output. An incomplete inspection sets JSON `complete: false` and exits nonzero
after printing the report, even without `--strict`. A genuinely absent database
keeps its V0 report without being created. Frozen-snapshot inspection remains
available for a complete copy of the database and its sidecars.

Before either command opens a database, the planner rejects physical SQLite
aliases that disagree on `read_only`; a named target cannot bypass that topology
check. `--db :memory:` changes every configured name into a distinct ephemeral
backend, so only the literal `main` name carries main's prerequisite plan in that
mode. Migration output marks `prerequisite` by physical backend identity: every
alias of the selected main is a target, not a prerequisite.

A legacy V20 database with blob-bearing entities uses the same boot-gated V21
coordinator as MCP startup: it backfills role-keyed attachments, verifies any
legacy moodboard bundle/event/FANN evidence through bounded hydration, switches
GC liveness and claim fences, and only then drops `entities.content_ref`.
`kkernel db migrate` waits for that cutover and fails without exposing an
incomplete runtime when evidence or blob storage is unavailable.
A Phase-4b binary must not be allowed to start this cutover until the Phase-4a
GC compatibility build has converged across the fleet and every pre-Phase-4a
process sharing the database/blob root has been drained. Every Phase-4a
application-serving/read-write process must then be quiesced or proven unable
to touch the database for cutover; only a GC-only worker has narrow
compatibility with completed V21. Start the Phase-4b serving fleet only after
`db check --strict` reports the planned topology exact-current. See
`docs/operations.md` for the two-release runbook.
A database whose `_schema_migrations` version is **ahead** of the latest known
migration is rejected at open time — it predates the consolidation or was written by a
newer build. Recreate it from the current schema; in-place downgrade is unsupported.

---

## `kkernel kg import` — import with explicit collision policies

```bash
kkernel kg import archive.json --db knowledge.db
kkernel kg import archive.json --db knowledge.db --on-conflict skip --dry-run
kkernel kg import archive.json --db knowledge.db --on-conflict update --force
```

The default `--on-conflict error` refuses an archive entity or edge UUID already
held by an entity, note, edge or event before importing rows. `skip` preserves
existing rows and omits edges incident to a skipped entity. `update` patches
entities and updates edges under their existing UUIDs, refusing a UUID held by a
different record substrate.
A new edge UUID whose canonical source/relation/target tuple is already stored
refuses every mode. Import never substitutes another UUID or restores a tombstone.

Entity updates preserve kind, namespace, creation time and deletion state. Omitted
or null optional values remain unchanged. Properties merge at the top level, with
an archive value replacing the stored value at each supplied key, including nested
objects. Non-empty tags replace stored tags; empty tags leave them unchanged.
Edge properties replace the stored properties when present. An update with a
different entity kind or different edge endpoints refuses the complete import.

Without `--force`, unresolved edge endpoints and endpoint-contract failures refuse
the complete import. `--force` skips those edges and reports each input edge's UUID
and cause. It still refuses unknown relations, invalid weights, reserved fields,
strict-schema unknown kinds and UUID collisions in `error` mode. Adapter formats
also accept `--continue` as shorthand for `--on-conflict skip`; it cannot be combined
with an explicit conflict mode and is not an archive flag.

Existing endpoints follow the normal by-ID link rules, including stored notes and
events and a stored edge as an `annotates` target. Adapter edges may refer to
endpoints already present in the destination; they need not repeat those records
in the input. The archive still imports entity records and edges only.

`--dry-run` uses the same preflight and outcome counts without importing rows. It
opens an existing target read-only and never creates a missing target. On an
unchanged destination, its inserted/updated/skipped counts and edge skip details
match the real import. A real import refuses a target that changes during preflight,
which can be retried against the new state. Each invocation admits at most 10,000
entities plus edges and 64 MiB of serialized archive data; larger inputs must be
partitioned into separate invocations with the required endpoints available.

In every conflict mode, import skips archive entities carrying tool-registry tags
and edges incident to those entities. It never creates or rewrites a tool-registry
row. Export remains unchanged and may include these records. The JSON summary
reports nonzero `entities_registry_skipped` and `edges_registry_skipped` counts as
subsets of `entities_skipped` and `edges_skipped`; zero subset counts are omitted.
Incident edges have cause `skipped_record`.
Untagged archive entities still cannot overwrite a stored registry row in `update`
mode. Tool registrations must go through the owning tool pack.

The JSON summary retains `entities_imported`, `edges_imported`, `edges_skipped`,
`embedding_truncation` and non-empty `skipped_edges`, adding
`entities_inserted`, `entities_updated`, `entities_skipped`, `edges_inserted`
and `edges_updated`. Missing-source/target reports carry the cause; endpoint-contract
reports additionally carry the validation error. An archive edge whose UUID is
already held by a record uses `existing_edge`; an edge incident to a skipped
record uses `skipped_record`.
Repeated skipped input edges retain separate report entries. Duplicate entity UUIDs,
or duplicate edge UUIDs/tuples among edges that would be written, refuse preflight.

Row writes share one existing atomic storage owner. A concurrent destination change
refuses before row changes; a later SQLite statement failure rolls back that unit.
Index maintenance follows the existing deferred entity update path after commit,
so a later indexing failure can be reported after row changes have committed.
Library `import_kg` and its policy/JSON wrappers retain their existing upsert and
edge-skipping behavior. These CLI rules implement the
[ADR-020 import amendment](../../../docs/adr/ADR-020-git-native-kg-implementation.md).

---

## `kkernel sync` — build a DB from NDJSON sources

```bash
kkernel sync --repo . --db ~/.khive/working.db --namespace local
```

Reads `.khive/kg/{entities,edges}.ndjson`, builds a queryable SQLite DB in a
private sibling staging directory, and renames it over the target after
checkpointing and closing the staging writer.

Close all SQLite clients using the target first. Sync refuses existing `-wal` or
`-shm` sidecars and serializes concurrent sync calls with a sibling lock file.
Errors before the rename leave the previous database intact.
The Deno CLI's `khive kg sync` calls this command.

Sync can carry forward verified entity vectors from the old DB and runs no
embedding inference. It selects models from `--config`, then `KHIVE_CONFIG`,
then the usual config-file discovery. See the [sync report and behavior](../../khive-vcs/docs/api/sync.md).

---

## Investigate attachment rows with `kkernel blob ownerless-rows`

```bash
kkernel blob ownerless-rows --config ~/.khive/khive.toml
kkernel blob ownerless-rows --config ~/.khive/khive.toml --with-db /path/to/retired.db
```

Use the report only after every roster member is quiesced for the whole command,
or against frozen database copies with any required matching WAL and SHM sidecars.
Stop all writers for those files, including local dispatch outside the daemon;
stopping one daemon alone is insufficient. The command has no cross-process
writer lock, so the operator must keep the inputs stable until it exits.

The JSON report reads attachments from canonical main and probes main, every
configured backend, and each extra `--with-db` database for the referenced
entity or note, including soft-deleted records. Duplicate paths to one file
are probed once. Every member must open read-only at the current schema. A WAL
database with a writable `-shm` is refused; a nonempty `-wal` without a frozen
read-only `-shm` is also refused. The writable `-shm` permission check is an
open-time heuristic, not proof that no writer can start later. A missing or
unreadable member or a probe error fails the whole command without printing a
partial row list. A member whose canonical path is not UTF-8 is refused before
opening, with its roster name in the error, because that path cannot be
represented in the JSON header.

The report records which members were probed and when. Its counters describe
observations over stable inputs, not one atomic snapshot across all databases.
The roster is probed as of quiescence or freeze; a record committed after that
snapshot is not visible to this report.
A listed row is a candidate for investigation, never a deletion manifest. The
command has no removal mode and does not reclaim blobs.

---

## Introspection

```bash
kkernel pack list --human                 # all packs: verbs, note kinds, entity kinds
kkernel pack handler knowledge --human     # full handler surface for one pack
kkernel backend list --human               # registered backends
kkernel backend info main --human
kkernel engine list                        # embedding engines + model history
kkernel engine status                      # active model + migration status
kkernel engine retire                      # engines the config dropped; --apply <name>... removes
kkernel vector --help                      # vector store capabilities, orphan sweep
kkernel blob ownerless-rows --help         # read-only attachment ownership report
kkernel kg --help                          # KG validation, init, pre-commit hook
```

---

## Distribution model

`kkernel` is the single shipped binary. Install from a checkout at the repository root:

```bash
cargo install --path crates/kkernel --locked
```

Configure MCP clients to run `kkernel mcp` directly.

### Local development

```bash
make local          # build release kkernel, kill stale procs, codesign, install to ~/.cargo/bin
make ci             # full gate (fmt, clippy -D warnings, tests, contract + smoke)
```

After `make local`, run `/mcp` in Claude Code to reconnect to the rebuilt server.

### Tool-source catalog management

`kkernel mount repin <name> [--config <path>] [--db <path>]` refreshes an
operator-configured stdio source and atomically replaces its pinned catalog with one
audit record. Calls use ordinary `kkernel exec '<mount>.<tool>(...)'` dispatch.
See [mounted tool sources](../../../docs/packs/mounts.md) for configuration and lifecycle.
